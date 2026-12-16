//! Native Anthropic Messages API (Phase 7.7, 04-inference §1.2): Orchid
//! builds every request in the OpenAI chat shape; for an `anthropic`
//! provider this module translates it at the HTTP boundary, and translates
//! the event stream back into the chunk shape the stream reader knows.
//!
//! - `system` goes top-level; `tool` messages become `tool_result` blocks in
//!   a user turn; images become base64 `image` blocks.
//! - No sampling fields (the current API version refuses them); effort goes
//!   in `output_config.effort`.
//! - Thinking blocks come back with their signature on the round
//!   (`Round::signed_thinking`) and are replayed unchanged. Orchid edits its
//!   history (task note, compaction, merges), so requests ask the API to drop
//!   a block whose conversation changed instead of failing
//!   (`prefix_mismatch_behavior: drop_block`).
//! - Prompt caching: top-level automatic `cache_control`.
//!
//! The request extras (thinking object, caching, headers) are data in the
//! `anthropic` preset of `defaults/provider-presets.json`.

use crate::inference::providers::ProviderError;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Wire key carrying a round's signed thinking blocks inside an OpenAI-shape
/// assistant message. Only this module reads it; other providers never see
/// it (`strip_private`).
pub const SIGNED_THINKING: &str = "_signed_thinking";

/// Top-level private wire key indicating whether thinking is enabled on this
/// request. Stripped by `strip_private` before sending to non-Anthropic APIs.
pub const THINKING_ENABLED: &str = "_thinking_enabled";

/// Top-level private wire key: what `thinking` must hold for this model to
/// stop thinking (`thinking_off` in families.json; `{}` leaves the field
/// out). Missing: the model can't stop, so it gets the lowest effort
/// (04-inference §1.2, decision 0043).
pub const THINKING_OFF: &str = "_thinking_off";

/// The shipped `anthropic` preset (request extras and headers).
fn preset() -> Value {
    crate::inference::providers::presets()["presets"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["kind"] == "anthropic").cloned())
        .unwrap_or(Value::Null)
}

/// Headers every Anthropic request carries besides the key (`x-api-key`).
pub fn preset_headers() -> Map<String, Value> {
    preset()["default_headers"].as_object().cloned().unwrap_or_default()
}

/// Remove Orchid-only keys before a request goes to any other provider.
pub fn strip_private(payload: &mut Value) {
    if let Some(obj) = payload.as_object_mut() {
        obj.remove(THINKING_ENABLED);
        obj.remove(THINKING_OFF);
    }
    if let Some(msgs) = payload["messages"].as_array_mut() {
        for m in msgs {
            if let Some(o) = m.as_object_mut() {
                o.remove(SIGNED_THINKING);
            }
        }
    }
}

/// A `data:` URL image part as an Anthropic base64 image block.
fn image_block(url: &str) -> Option<Value> {
    let rest = url.strip_prefix("data:")?;
    let (media, data) = rest.split_once(";base64,")?;
    Some(json!({ "type": "image", "source": { "type": "base64", "media_type": media, "data": data } }))
}

fn user_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(t) if !t.trim().is_empty() => vec![json!({ "type": "text", "text": t })],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p["type"].as_str() {
                Some("text") => p["text"].as_str().filter(|t| !t.trim().is_empty()).map(|t| json!({ "type": "text", "text": t })),
                Some("image_url") => p["image_url"]["url"].as_str().and_then(image_block),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `signed`: replay the turn's signed thinking. Only with thinking on, since
/// the setting that allows an edited history goes with it.
fn assistant_blocks(m: &Value, signed: bool) -> Vec<Value> {
    let mut blocks: Vec<Value> = m[SIGNED_THINKING].as_array().filter(|_| signed).cloned().unwrap_or_default();
    if let Some(t) = m["content"].as_str().filter(|t| !t.trim().is_empty()) {
        blocks.push(json!({ "type": "text", "text": t }));
    }
    for c in m["tool_calls"].as_array().into_iter().flatten() {
        let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
        let input: Value = serde_json::from_str(raw).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        blocks.push(json!({ "type": "tool_use", "id": c["id"], "name": c["function"]["name"], "input": input }));
    }
    blocks
}

/// Translate an OpenAI-shape chat payload into a Messages API body.
pub fn to_request(payload: &Value) -> Value {
    let wants_off = payload[THINKING_ENABLED].as_bool() == Some(false)
        || matches!(payload["reasoning_effort"].as_str(), Some("off" | "none"));
    let off_value = payload[THINKING_OFF].as_object();
    let thinking_off = wants_off && off_value.is_some();
    let mut system: Vec<String> = Vec::new();
    let mut messages: Vec<(String, Vec<Value>)> = Vec::new();
    for m in payload["messages"].as_array().into_iter().flatten() {
        let (role, blocks) = match m["role"].as_str() {
            Some("system") => {
                if let Some(t) = m["content"].as_str() {
                    system.push(t.to_string());
                }
                continue;
            }
            Some("user") => ("user", user_blocks(&m["content"])),
            Some("assistant") => ("assistant", assistant_blocks(m, !thinking_off)),
            Some("tool") => {
                let text = match &m["content"] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                ("user", vec![json!({ "type": "tool_result", "tool_use_id": m["tool_call_id"], "content": text })])
            }
            _ => continue,
        };
        if blocks.is_empty() {
            continue;
        }
        // Same role twice (tool results then an image, or a merge): one turn.
        match messages.last_mut() {
            Some((r, b)) if r == role => b.extend(blocks),
            _ => messages.push((role.to_string(), blocks)),
        }
    }
    // No prefill on current models: a trailing assistant turn is dropped.
    if messages.last().is_some_and(|(r, _)| r == "assistant") {
        messages.pop();
    }

    let stream = payload["stream"].as_bool().unwrap_or(false);
    let mut body = Map::new();
    body.insert("model".into(), payload["model"].clone());
    // Anthropic Messages API always requires a positive integer `max_tokens`.
    let max_tokens = payload["max_tokens"]
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or_else(|| crate::profile::config::AppConfig::default().anthropic_default_max_output.into());
    body.insert("max_tokens".into(), json!(max_tokens));
    if !system.is_empty() {
        body.insert("system".into(), json!([{ "type": "text", "text": system.join("\n\n") }]));
    }
    body.insert(
        "messages".into(),
        Value::Array(messages.into_iter().map(|(role, content)| json!({ "role": role, "content": content })).collect()),
    );
    if let Some(tools) = payload["tools"].as_array().filter(|t| !t.is_empty()) {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                let f = &t["function"];
                let schema = if f["parameters"].is_object() { f["parameters"].clone() } else { json!({ "type": "object", "properties": {} }) };
                let mut d = json!({ "name": f["name"], "description": f["description"].as_str().unwrap_or(""), "input_schema": schema });
                if stream {
                    // Large inputs (file contents) stream as they're written.
                    d["eager_input_streaming"] = json!(true);
                }
                d
            })
            .collect();
        body.insert("tools".into(), Value::Array(defs));
    }
    if wants_off && !thinking_off {
        body.insert("output_config".into(), json!({ "effort": "low" }));
    } else if !thinking_off {
        if let Some(effort) = payload["reasoning_effort"].as_str() {
            let mapped = match effort {
                "med" => "medium",
                other => other,
            };
            body.insert("output_config".into(), json!({ "effort": mapped }));
        }
    }
    if stream {
        body.insert("stream".into(), json!(true));
    }
    // Thinking (adaptive, summarized, drop-on-mismatch) and caching: data.
    // When thinking is off, `thinking` holds the model's own off value.
    if let Some(extra) = preset()["request"].as_object() {
        for (k, v) in extra {
            if thinking_off && k == "thinking" {
                if let Some(v) = off_value.filter(|v| !v.is_empty()) {
                    body.insert(k.clone(), json!(v));
                }
                continue;
            }
            body.insert(k.clone(), v.clone());
        }
    }
    Value::Object(body)
}

/// The text of a non-streaming Messages response.
pub fn response_text(v: &Value) -> String {
    v["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
}

enum Block {
    Text,
    Thinking { thinking: String, signature: String },
    Redacted(Value),
    Tool,
    Other,
}

/// Turns Messages API stream events into OpenAI-style chunks.
#[derive(Default)]
pub struct StreamTranslator {
    blocks: HashMap<u64, Block>,
    tool_index: HashMap<u64, usize>,
    input_tokens: u64,
    cache_read: u64,
    cache_write: u64,
    /// `message_stop` seen.
    pub done: bool,
    /// The round's thinking blocks with signatures, in order.
    pub signed_thinking: Vec<Value>,
}

fn delta(d: Value) -> Value {
    json!({ "choices": [{ "index": 0, "delta": d }] })
}

impl StreamTranslator {
    pub fn on_event(&mut self, ev: &Value) -> Result<Vec<Value>, ProviderError> {
        let idx = ev["index"].as_u64().unwrap_or(0);
        Ok(match ev["type"].as_str().unwrap_or("") {
            "message_start" => {
                let u = &ev["message"]["usage"];
                self.input_tokens = u["input_tokens"].as_u64().unwrap_or(0);
                self.cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                self.cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                Vec::new()
            }
            "content_block_start" => {
                let b = &ev["content_block"];
                match b["type"].as_str().unwrap_or("") {
                    "text" => {
                        self.blocks.insert(idx, Block::Text);
                        b["text"].as_str().filter(|t| !t.is_empty()).map(|t| vec![delta(json!({ "content": t }))]).unwrap_or_default()
                    }
                    "thinking" => {
                        let t = b["thinking"].as_str().unwrap_or("").to_string();
                        let out = if t.is_empty() { Vec::new() } else { vec![delta(json!({ "reasoning_content": t }))] };
                        self.blocks.insert(idx, Block::Thinking { thinking: t, signature: b["signature"].as_str().unwrap_or("").to_string() });
                        out
                    }
                    "redacted_thinking" => {
                        self.blocks.insert(idx, Block::Redacted(b.clone()));
                        Vec::new()
                    }
                    "tool_use" => {
                        let n = self.tool_index.len();
                        self.tool_index.insert(idx, n);
                        self.blocks.insert(idx, Block::Tool);
                        vec![delta(json!({ "tool_calls": [{ "index": n, "id": b["id"], "type": "function", "function": { "name": b["name"], "arguments": "" } }] }))]
                    }
                    _ => {
                        self.blocks.insert(idx, Block::Other);
                        Vec::new()
                    }
                }
            }
            "content_block_delta" => {
                let d = &ev["delta"];
                match (d["type"].as_str().unwrap_or(""), self.blocks.get_mut(&idx)) {
                    ("text_delta", _) => vec![delta(json!({ "content": d["text"] }))],
                    ("thinking_delta", Some(Block::Thinking { thinking, .. })) => {
                        let t = d["thinking"].as_str().unwrap_or("");
                        thinking.push_str(t);
                        vec![delta(json!({ "reasoning_content": t }))]
                    }
                    ("signature_delta", Some(Block::Thinking { signature, .. })) => {
                        signature.push_str(d["signature"].as_str().unwrap_or(""));
                        Vec::new()
                    }
                    ("input_json_delta", Some(Block::Tool)) => {
                        let n = self.tool_index.get(&idx).copied().unwrap_or(0);
                        vec![delta(json!({ "tool_calls": [{ "index": n, "function": { "arguments": d["partial_json"] } }] }))]
                    }
                    _ => Vec::new(),
                }
            }
            "content_block_stop" => {
                match self.blocks.remove(&idx) {
                    Some(Block::Thinking { thinking, signature }) => {
                        self.signed_thinking.push(json!({ "type": "thinking", "thinking": thinking, "signature": signature }));
                    }
                    Some(Block::Redacted(b)) => self.signed_thinking.push(b),
                    _ => {}
                }
                Vec::new()
            }
            "message_delta" => {
                let out_tokens = ev["usage"]["output_tokens"].as_u64().unwrap_or(0);
                let prompt = self.input_tokens + self.cache_read + self.cache_write;
                let mut out = vec![json!({ "choices": [], "usage": {
                    "prompt_tokens": prompt,
                    "completion_tokens": out_tokens,
                    "total_tokens": prompt + out_tokens,
                    "prompt_tokens_details": { "cached_tokens": self.cache_read },
                } })];
                match ev["delta"]["stop_reason"].as_str() {
                    Some("max_tokens") => out.push(json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "length" }] })),
                    Some("refusal") => {
                        let why = ev["delta"]["stop_details"]["explanation"].as_str().unwrap_or("");
                        return Err(ProviderError::new("provider", format!("Claude declined this request (refusal). {why}").trim().to_string()));
                    }
                    _ => {}
                }
                out
            }
            "message_stop" => {
                self.done = true;
                Vec::new()
            }
            "error" => {
                let e = &ev["error"];
                let code = if e["type"] == "overloaded_error" || e["type"] == "rate_limit_error" { "quota" } else { "provider" };
                return Err(ProviderError::new(code, format!("Anthropic: {}", e["message"].as_str().unwrap_or("stream error"))));
            }
            _ => Vec::new(),
        })
    }
}
