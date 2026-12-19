//! Providers (spec 04-inference §1): where a chat request goes. `local` is the
//! llama-server Orchid owns; every other provider is an OpenAI-compatible
//! endpoint from `Profile/providers.json`, with its key in the credential store.

use crate::platform::credentials::CredentialStore;
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use crate::profile::config::{AppConfig, ModelProfile};
use crate::profile::defaults;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io;

pub const LOCAL: &str = "local";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    pub id: String,
    /// `openai`, `gemini` or `anthropic`: picks the preset. `anthropic`
    /// speaks the native Messages API (§1.2); the others the OpenAI wire.
    pub kind: String,
    pub label: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub default_headers: Map<String, Value>,
    /// The server runs on this PC (decision 0032): no key needed, no cloud
    /// confirmation, allowed with Offline on. Loopback base URLs only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_this_pc: bool,
}

/// `127.x`, `::1` or `localhost`: an address that never leaves this PC.
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProvidersFile {
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
}

pub fn load_providers(paths: &RuntimePaths) -> io::Result<ProvidersFile> {
    let p = paths.providers_path();
    if !p.exists() {
        return Ok(ProvidersFile::default());
    }
    read_json_file(&p)
}

pub fn save_providers(paths: &RuntimePaths, file: &ProvidersFile) -> io::Result<()> {
    write_json_atomic(&paths.providers_path(), file)
}

/// Shipped `defaults/provider-presets.json`.
pub fn presets() -> Value {
    serde_json::from_str(&defaults::text("provider-presets.json")).unwrap_or(Value::Null)
}

/// `tool_call_extras` of the shipped preset for `kind` (04 §1.2), without
/// the stand-ins for a model `no_stand_in_for` names.
pub fn preset_tool_call_extras(kind: &str, model: &str) -> Map<String, Value> {
    let all = presets();
    let Some(preset) = all["presets"].as_array().and_then(|a| a.iter().find(|p| p["kind"] == kind)) else { return Map::new() };
    let mut extras = preset["tool_call_extras"].as_object().cloned().unwrap_or_default();
    if preset["no_stand_in_for"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).any(|s| model.starts_with(s)) {
        extras.values_mut().for_each(|v| *v = Value::Null);
    }
    extras
}

/// Keys of a wire tool call that every OpenAI-style provider knows.
const TOOL_CALL_KEYS: [&str; 3] = ["id", "type", "function"];

/// The fields of a tool call beyond the standard ones (and the stream's
/// `index`), kept so they can go back to the provider that sent them.
/// Nulls say nothing and are left out.
pub fn tool_call_extras_of(tc: &Value) -> Map<String, Value> {
    tc.as_object()
        .map(|o| o.iter().filter(|(k, v)| !TOOL_CALL_KEYS.contains(&k.as_str()) && k.as_str() != "index" && !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// Make replayed tool calls fit this provider: drop the fields `extras`
/// doesn't name (one provider's signature must not reach another), and give
/// the first call of each step in the current turn the stand-in for a named
/// field it lacks (a step another model made; Gemini checks only those).
pub fn fit_tool_call_extras(payload: &mut Value, extras: &Map<String, Value>) {
    // `get_mut`, not `[..]`: indexing would add a null key where it is missing.
    let Some(msgs) = payload.get_mut("messages").and_then(|v| v.as_array_mut()) else { return };
    let turn_start = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
    for (i, m) in msgs.iter_mut().enumerate() {
        for (n, tc) in m.get_mut("tool_calls").and_then(|v| v.as_array_mut()).into_iter().flatten().enumerate() {
            let Some(o) = tc.as_object_mut() else { continue };
            o.retain(|k, _| TOOL_CALL_KEYS.contains(&k.as_str()) || extras.contains_key(k));
            if n == 0 && i > turn_start {
                for (k, stand_in) in extras.iter().filter(|(_, v)| !v.is_null()) {
                    o.entry(k.clone()).or_insert_with(|| stand_in.clone());
                }
            }
        }
    }
}

/// Provider ids: lowercase letters, digits and dashes, not `local`.
pub fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id != LOCAL
        && id.len() <= 48
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn validate(file: &ProvidersFile) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for p in &file.providers {
        if !valid_provider_id(&p.id) {
            return Err(format!("Invalid provider id '{}': use lowercase letters, digits and dashes", p.id));
        }
        if !seen.insert(p.id.as_str()) {
            return Err(format!("Duplicate provider id '{}'", p.id));
        }
        let u = url::Url::parse(&p.base_url).map_err(|_| format!("Provider '{}': base URL is not a URL", p.id))?;
        if u.scheme() != "https" && u.scheme() != "http" {
            return Err(format!("Provider '{}': base URL must be http(s)", p.id));
        }
        if p.on_this_pc && !is_loopback_url(&p.base_url) {
            return Err(format!(
                "Provider '{}': \"Runs on this PC\" needs a 127.0.0.1, localhost or ::1 address; a server elsewhere is not on this PC",
                p.id
            ));
        }
    }
    Ok(())
}

/// A failure that maps to `turn.finished.error_code` (spec 04 §1.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub code: &'static str,
    pub message: String,
}

impl ProviderError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl From<String> for ProviderError {
    fn from(message: String) -> Self {
        Self { code: "error", message }
    }
}

/// Where one model's chat requests go.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub local: bool,
    /// A provider that runs on this PC (Ollama, LM Studio; 04 §1.3).
    pub on_this_pc: bool,
    pub provider_id: String,
    pub label: String,
    /// `.../chat/completions`.
    pub chat_url: String,
    /// `.../models` (cloud only).
    pub models_url: String,
    /// Model name sent in the request body.
    pub model_name: String,
    pub headers: HeaderMap,
    /// The native Anthropic Messages API instead of the OpenAI wire.
    pub anthropic: bool,
    /// Tool-call fields this provider needs back on the next request
    /// (`tool_call_extras` in its preset; Gemini's thought signature), each
    /// with the stand-in to send when a call has none.
    pub tool_call_extras: Map<String, Value>,
    /// Local only: the engine's live port and config's, so the URL follows a
    /// reload onto another port (decision 0030).
    pub local_port: Option<(std::sync::Arc<std::sync::atomic::AtomicU16>, u16)>,
}

impl Endpoint {
    /// Where to send the chat request now.
    pub fn url(&self) -> String {
        match &self.local_port {
            Some((now, configured)) => {
                let p = match now.load(std::sync::atomic::Ordering::Relaxed) {
                    0 => *configured,
                    p => p,
                };
                format!("http://127.0.0.1:{p}/v1/chat/completions")
            }
            None => self.chat_url.clone(),
        }
    }
}

/// Served by a provider rather than Orchid's own engine (it may still run on
/// this PC: see [`leaves_pc`]).
pub fn is_cloud(model: &ModelProfile) -> bool {
    model.provider != LOCAL && !model.provider.is_empty()
}

/// The provider entry serving `model`, if it is a configured provider.
pub fn provider_of(paths: &RuntimePaths, model: &ModelProfile) -> Option<ProviderConfig> {
    if !is_cloud(model) {
        return None;
    }
    load_providers(paths).ok()?.providers.into_iter().find(|p| p.id == model.provider)
}

/// Do this model's requests leave the PC? False for the local engine and for
/// providers marked *runs on this PC* (decision 0032): those need no cloud
/// confirmation and work with Offline on.
pub fn leaves_pc(paths: &RuntimePaths, model: &ModelProfile) -> bool {
    is_cloud(model) && !provider_of(paths, model).is_some_and(|p| p.on_this_pc)
}

fn headers_for(p: &ProviderConfig, key: &str) -> Result<HeaderMap, ProviderError> {
    let mut h = HeaderMap::new();
    for (k, v) in &p.default_headers {
        let (Ok(name), Some(val)) = (HeaderName::from_bytes(k.as_bytes()), v.as_str()) else { continue };
        if let Ok(val) = HeaderValue::from_str(val) {
            h.insert(name, val);
        }
    }
    let bad_key = || ProviderError::new("no_key", format!("The key for {} is not a valid header value", p.label));
    if p.kind == "anthropic" {
        if !key.is_empty() {
            h.insert(HeaderName::from_static("x-api-key"), HeaderValue::from_str(key).map_err(|_| bad_key())?);
        }
        // anthropic-version, the beta list: from the preset unless the
        // provider sets its own.
        for (k, v) in crate::inference::anthropic::preset_headers() {
            let (Ok(name), Some(val)) = (HeaderName::from_bytes(k.as_bytes()), v.as_str()) else { continue };
            if !h.contains_key(&name) {
                if let Ok(val) = HeaderValue::from_str(val) {
                    h.insert(name, val);
                }
            }
        }
        return Ok(h);
    }
    if key.is_empty() {
        return Ok(h);
    }
    let auth = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| bad_key())?;
    h.insert(AUTHORIZATION, auth);
    Ok(h)
}

/// A cloud provider's endpoint with its key, for provider-level calls
/// (test, fetch models).
pub fn provider_endpoint(p: &ProviderConfig, creds: &CredentialStore) -> Result<Endpoint, ProviderError> {
    // A server on this PC may need no key (decision 0032); one is sent if stored.
    let key = match creds.get(&p.id).filter(|k| !k.is_empty()) {
        Some(k) => k,
        None if p.on_this_pc => String::new(),
        None => return Err(ProviderError::new("no_key", format!("No API key for {}. Add it in Settings → Providers.", p.label))),
    };
    let base = p.base_url.trim_end_matches('/');
    let anthropic = p.kind == "anthropic";
    Ok(Endpoint {
        local: false,
        on_this_pc: p.on_this_pc,
        provider_id: p.id.clone(),
        label: p.label.clone(),
        chat_url: if anthropic { format!("{base}/messages") } else { format!("{base}/chat/completions") },
        // The Models API pages at 20 by default: ask for all of them.
        models_url: if anthropic { format!("{base}/models?limit=1000") } else { format!("{base}/models") },
        model_name: String::new(),
        headers: headers_for(p, &key)?,
        anthropic,
        tool_call_extras: Map::new(),
        local_port: None,
    })
}

/// Resolve where `model` is served. Cloud models fail fast when Orchid is
/// offline, the provider is unknown, or it has no key.
pub fn endpoint_for(paths: &RuntimePaths, cfg: &AppConfig, creds: &CredentialStore, model: &ModelProfile) -> Result<Endpoint, ProviderError> {
    if !is_cloud(model) {
        return Ok(Endpoint {
            local: true,
            on_this_pc: true,
            provider_id: LOCAL.into(),
            label: "llama-server".into(),
            chat_url: format!("http://127.0.0.1:{}/v1/chat/completions", paths.llama_port(cfg.llama_port)),
            models_url: String::new(),
            model_name: model.id.clone(),
            headers: HeaderMap::new(),
            anthropic: false,
            tool_call_extras: Map::new(),
            local_port: Some((paths.llama_port_now.clone(), cfg.llama_port)),
        });
    }
    let file = load_providers(paths).map_err(|e| ProviderError::new("provider", format!("providers.json: {e}")))?;
    let p = file
        .providers
        .iter()
        .find(|p| p.id == model.provider)
        .ok_or_else(|| ProviderError::new("provider", format!("Provider '{}' is not configured.", model.provider)))?;
    if cfg.offline && !p.on_this_pc {
        return Err(ProviderError::new("offline", "Offline: cloud models are off. Switch model or go online."));
    }
    let mut ep = provider_endpoint(p, creds)?;
    ep.model_name = model.remote_model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| model.id.clone());
    ep.tool_call_extras = preset_tool_call_extras(&p.kind, &ep.model_name);
    Ok(ep)
}

/// Map an HTTP failure from a provider to an error code.
/// "Too big for this model", with llama-server's own counts when it gives
/// them (e.g. after switching from a large cloud context to a small local
/// model; Phase 7.7).
fn context_full_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let err = if v.get("error").is_some() { &v["error"] } else { &v };
    match (err["n_prompt_tokens"].as_u64(), err["n_ctx"].as_u64()) {
        (Some(p), Some(c)) => format!(
            "This conversation needs {p} tokens, but this model's context holds {c}. Compact it (older messages become a summary) and retry, or raise the context in the model's settings."
        ),
        _ => "The conversation no longer fits in this model's context. Compact it (older messages become a summary) and retry.".to_string(),
    }
}

pub fn http_error(ep: &Endpoint, status: u16, body: &str) -> ProviderError {
    let clipped: String = body.chars().take(400).collect();
    let low = body.to_ascii_lowercase();
    let too_long = ["exceed_context_size", "exceeds the available context", "context_length_exceeded", "maximum context length", "context size"]
        .iter()
        .any(|k| low.contains(k));
    let code = match status {
        400 | 413 if too_long => "context_full",
        401 | 403 if !ep.local => "auth",
        429 => "quota",
        _ if ep.local => "error",
        _ => "provider",
    };
    let what = match code {
        "auth" => format!("{} rejected the API key (HTTP {status}).", ep.label),
        "quota" => format!("{} says the quota or rate limit is used up (HTTP {status}).", ep.label),
        "context_full" => return ProviderError::new(code, context_full_message(body)),
        _ => format!("{} HTTP {status}", ep.label),
    };
    ProviderError::new(code, if clipped.is_empty() { what } else { format!("{what} {clipped}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gemini's stand-in goes only on the first unsigned call of each step
    /// in the current turn, and never to Gemini 2 (04 §1.2).
    #[test]
    fn stand_in_signature_only_where_gemini_checks() {
        use serde_json::json;
        let step = |sig: Value| json!({ "role": "assistant", "tool_calls": [
            { "id": "a", "type": "function", "function": {}, "extra_content": sig, "other": 1 }, { "id": "b", "type": "function", "function": {} }] });
        let mut unsigned = step(Value::Null);
        unsigned["tool_calls"][0].as_object_mut().unwrap().remove("extra_content");
        let body = json!({ "messages": [{ "role": "user" }, unsigned.clone(), { "role": "user" }, unsigned, step(json!("real"))] });
        let sent = |kind: &str, model: &str| {
            let mut b = body.clone();
            fit_tool_call_extras(&mut b, &preset_tool_call_extras(kind, model));
            [1, 3, 4].map(|i| b["messages"][i]["tool_calls"].clone())
        };
        let [old, now, signed] = sent("gemini", "gemini-3.5-flash");
        assert!(old[0].get("extra_content").is_none(), "earlier turns aren't checked");
        assert!(now[0]["extra_content"]["google"]["thought_signature"].is_string() && now[1].get("extra_content").is_none());
        assert_eq!(signed[0]["extra_content"], "real");
        assert!(signed[0].get("other").is_none());
        let [_, now, signed] = sent("gemini", "gemini-2.5-flash");
        assert!(now[0].get("extra_content").is_none() && signed[0]["extra_content"] == "real");
        let [_, now, signed] = sent("openai", "gpt");
        assert!(now[0].get("extra_content").is_none() && signed[0].get("extra_content").is_none());
    }
}
