//! Providers (spec 06 §2): endpoints without keys, key operations against
//! the credential store, connection test, model listing and adding models.

use super::{api_code, ApiResult, AppState};
use crate::inference::providers::{load_providers, presets, provider_endpoint, save_providers, validate, ProviderConfig, ProvidersFile};
use crate::profile::config::{load_models, save_models, ModelProfile};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

/// Providers as the UI sees them: config plus `has_key`, never the key.
pub(crate) fn providers_view(state: &AppState) -> Value {
    let file = load_providers(&state.paths).unwrap_or_default();
    let list: Vec<Value> = file
        .providers
        .iter()
        .map(|p| {
            let mut v = json!(p);
            v["has_key"] = json!(state.creds.has(&p.id));
            v
        })
        .collect();
    json!({ "providers": list, "presets": presets()["presets"] })
}

fn find(state: &AppState, id: &str) -> ApiResult<ProviderConfig> {
    load_providers(&state.paths)
        .unwrap_or_default()
        .providers
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", format!("No provider '{id}'")))
}

pub(crate) async fn get_providers_ep(State(state): State<AppState>) -> Json<Value> {
    Json(providers_view(&state))
}

pub(crate) async fn put_providers_ep(State(state): State<AppState>, Json(body): Json<ProvidersFile>) -> ApiResult<Json<Value>> {
    validate(&body).map_err(|e| api_code(StatusCode::BAD_REQUEST, "invalid", e))?;
    let old = load_providers(&state.paths).unwrap_or_default();
    save_providers(&state.paths, &body).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()))?;
    // Keys of removed providers go too.
    for p in old.providers.iter().filter(|p| !body.providers.iter().any(|n| n.id == p.id)) {
        let _ = state.creds.delete(&p.id);
    }
    Ok(Json(providers_view(&state)))
}

#[derive(Deserialize)]
pub(crate) struct KeyReq {
    key: String,
}

pub(crate) async fn put_key_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(body): Json<KeyReq>) -> ApiResult<Json<Value>> {
    find(&state, &id)?;
    let key = body.key.trim();
    if key.is_empty() {
        return Err(api_code(StatusCode::BAD_REQUEST, "invalid", "The key is empty"));
    }
    state.creds.set(&id, key).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "credential_store", e))?;
    Ok(Json(json!({ "has_key": true })))
}

pub(crate) async fn delete_key_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    state.creds.delete(&id).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "credential_store", e))?;
    Ok(Json(json!({ "has_key": false })))
}

/// `GET {base_url}/models` with the key: model ids with their context size
/// when the API reports one, or a coded error.
/// One listed model: id, context size and whether it takes images, when the
/// API says.
type Listed = (String, Option<u64>, Option<bool>);

async fn list_remote(state: &AppState, id: &str) -> Result<Vec<Listed>, (String, String)> {
    let p = find(state, id).map_err(|_| ("not_found".to_string(), format!("No provider '{id}'")))?;
    let ep = provider_endpoint(&p, &state.creds).map_err(|e| (e.code.to_string(), e.message))?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().map_err(|e| ("provider".into(), e.to_string()))?;
    let resp = http
        .get(&ep.models_url)
        .headers(ep.headers.clone())
        .send()
        .await
        .map_err(|e| ("provider".to_string(), format!("{}: {e}", p.label)))?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let e = crate::inference::providers::http_error(&ep, status, &body);
        return Err((e.code.to_string(), e.message));
    }
    let v: Value = resp.json().await.map_err(|e| ("provider".to_string(), e.to_string()))?;
    let mut ids: Vec<Listed> = v["data"]
        .as_array()
        .or_else(|| v["models"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    let id = m["id"].as_str().or_else(|| m["name"].as_str())?.trim_start_matches("models/").to_string();
                    // OpenRouter: context_length; Groq: context_window; Gemini native: inputTokenLimit.
                    // Anthropic: max_input_tokens.
                    let ctx = ["context_length", "context_window", "inputTokenLimit", "max_context_length", "max_input_tokens"]
                        .iter()
                        .find_map(|k| m[*k].as_u64().or_else(|| m["top_provider"][*k].as_u64()));
                    // OpenRouter: architecture.input_modalities (04 §2.4).
                    let vision = m["architecture"]["input_modalities"]
                        .as_array()
                        .map(|a| a.iter().any(|x| x.as_str() == Some("image")));
                    Some((id, ctx, vision))
                })
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup_by(|a, b| a.0 == b.0);
    Ok(ids)
}

pub(crate) async fn test_provider_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    match list_remote(&state, &id).await {
        Ok(models) => Json(json!({ "ok": true, "models": models.len() })),
        Err((code, message)) => Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
    }
}

pub(crate) async fn fetch_models_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    let models = list_remote(&state, &id).await.map_err(|(code, msg)| {
        let status = if code == "not_found" { StatusCode::NOT_FOUND } else { StatusCode::BAD_GATEWAY };
        api_code(status, &code, msg)
    })?;
    let contexts: serde_json::Map<String, Value> = models.iter().filter_map(|(id, c, _)| c.map(|c| (id.clone(), json!(c)))).collect();
    let vision: serde_json::Map<String, Value> = models.iter().filter_map(|(id, _, v)| v.map(|v| (id.clone(), json!(v)))).collect();
    let ids: Vec<&String> = models.iter().map(|(id, _, _)| id).collect();
    Ok(Json(json!({ "models": ids, "contexts": contexts, "vision": vision })))
}

#[derive(Deserialize)]
pub(crate) struct AddModelsReq {
    remote_models: Vec<String>,
    /// Context sizes from Fetch models, when the provider reported them.
    #[serde(default)]
    contexts: std::collections::HashMap<String, u64>,
    /// Whether each takes images, when Fetch models said (04 §2.4).
    #[serde(default)]
    vision: std::collections::HashMap<String, bool>,
}

/// Model entry ids: `<provider>-<remote>`, lowercase, safe characters.
fn entry_id(provider: &str, remote: &str) -> String {
    let slug: String = remote
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' })
        .collect();
    format!("{provider}-{}", slug.trim_matches('-'))
}

pub(crate) async fn add_models_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(body): Json<AddModelsReq>) -> ApiResult<Json<Value>> {
    find(&state, &id)?;
    let mut reg = load_models(&state.paths).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()))?;
    let mut added = Vec::new();
    for remote in body.remote_models.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
        let eid = entry_id(&id, remote);
        if reg.models.iter().any(|m| m.id == eid) {
            continue;
        }
        let mut m = ModelProfile {
            id: eid.clone(),
            label: remote.to_string(),
            provider: id.clone(),
            remote_model: Some(remote.to_string()),
            ..ModelProfile::default()
        };
        m.vision = body.vision.get(remote).copied();
        if let Some(c) = body.contexts.get(remote).filter(|c| **c >= 1024) {
            m.default_ctx = (*c).min(u32::MAX as u64) as u32;
        }
        reg.models.push(m);
        added.push(eid);
    }
    let reg = save_models(&state.paths, reg).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()))?;
    Ok(Json(json!({ "models": reg.models, "added": added })))
}

#[derive(Deserialize)]
struct LocalServer {
    label: String,
    port: u16,
    #[serde(default)]
    path: String,
}

/// Detect local servers (04-inference §1.3, decision 0032): ask each loopback
/// port of `local-servers.json` (Profile copy, else the shipped one) for
/// `<path>/models`. User-started,
/// loopback only, Orchid's own ports skipped.
pub(crate) async fn detect_local_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    // A copy in Profile/ (more ports, other servers) wins over the shipped list.
    let parse = |t: &str| serde_json::from_str::<Value>(t).ok().and_then(|d| serde_json::from_value::<Vec<LocalServer>>(d["servers"].clone()).ok());
    let list = std::fs::read_to_string(state.paths.profile_dir().join("local-servers.json"))
        .ok()
        .and_then(|t| parse(&t))
        .or_else(|| parse(&crate::profile::defaults::text("local-servers.json")))
        .unwrap_or_default();
    let cfg = crate::profile::config::load_config(&state.paths).unwrap_or_default();
    let mut own = vec![cfg.port, cfg.llama_port, state.paths.llama_port(cfg.llama_port)];
    if let Some(info) = crate::platform::instance::read_info(&state.paths.home) {
        own.push(info.port);
    }
    let existing = load_providers(&state.paths).unwrap_or_default().providers;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
        .map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()))?;
    let mut seen = std::collections::HashSet::new();
    let probes = list.into_iter().filter(|s| !own.contains(&s.port) && seen.insert(s.port)).map(|s| {
        let http = http.clone();
        async move {
            let base = format!("http://127.0.0.1:{}{}", s.port, s.path.trim_end_matches('/'));
            let v: Value = http.get(format!("{base}/models")).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
            let models = v["data"].as_array().or_else(|| v["models"].as_array())?.len();
            Some((s.label, base, models))
        }
    });
    let found = futures_util::future::join_all(probes).await;
    let norm = |u: &str| u.trim_end_matches('/').replace("://localhost", "://127.0.0.1").to_ascii_lowercase();
    let servers: Vec<Value> = found
        .into_iter()
        .flatten()
        .map(|(label, base, models)| {
            let added = existing.iter().any(|p| norm(&p.base_url) == norm(&base));
            json!({ "label": label, "base_url": base, "models": models, "added": added })
        })
        .collect();
    Ok(Json(json!({ "servers": servers })))
}
