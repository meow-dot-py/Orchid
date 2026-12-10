//! "Last requests" diagnostics (spec 04-inference §4.4 items 4–5): the last
//! few chat requests per session, with bulky content elided, the resolved
//! settings, the stop reason and where the wait went.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Requests kept per session.
const KEEP: usize = 5;
/// Message text longer than this is shortened (inlined files, long pastes).
const MAX_TEXT: usize = 2000;

#[derive(Debug, Clone, Serialize, Default)]
pub struct Latency {
    /// Engine load time when this turn had to (re)load the model.
    pub load_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub prompt_per_second: Option<f64>,
    pub first_thinking_ms: Option<u64>,
    pub first_answer_ms: Option<u64>,
    pub generated_tokens: Option<u64>,
    pub generation_per_second: Option<f64>,
}

impl Latency {
    /// Fill the engine-side numbers from llama.cpp's `timings` (or OpenAI
    /// `usage`) blob.
    pub fn absorb(&mut self, usage_blob: &Value) {
        let t = usage_blob.get("timings");
        let u = usage_blob.get("usage");
        let num = |v: Option<&Value>, k: &str| v.and_then(|x| x.get(k)).and_then(|x| x.as_f64());
        self.prompt_tokens = num(t, "prompt_n").or_else(|| num(u, "prompt_tokens")).map(|x| x as u64);
        self.cached_tokens = num(t, "cache_n").map(|x| x as u64);
        self.prompt_ms = num(t, "prompt_ms");
        self.prompt_per_second = num(t, "prompt_per_second");
        self.generated_tokens = num(t, "predicted_n").or_else(|| num(u, "completion_tokens")).map(|x| x as u64);
        self.generation_per_second = num(t, "predicted_per_second");
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestRecord {
    pub at: String,
    pub turn_id: String,
    pub round: usize,
    pub provider: String,
    pub model_id: String,
    pub payload: Value,
    pub resolved: Value,
    /// How this request's stream ended (`done`, `length`, `loop_guard`,
    /// `thinking_budget`, `error`, `user`).
    pub outcome: String,
    pub latency: Latency,
}

#[derive(Clone, Default)]
pub struct RequestLog {
    inner: Arc<Mutex<HashMap<String, VecDeque<RequestRecord>>>>,
}

impl RequestLog {
    pub fn push(&self, session_id: &str, mut rec: RequestRecord) {
        elide(&mut rec.payload);
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = map.entry(session_id.to_string()).or_default();
        q.push_back(rec);
        while q.len() > KEEP {
            q.pop_front();
        }
    }

    /// Newest first.
    pub fn list(&self, session_id: &str) -> Vec<RequestRecord> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.get(session_id).map(|q| q.iter().rev().cloned().collect()).unwrap_or_default()
    }

    pub fn forget(&self, session_id: &str) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).remove(session_id);
    }
}

fn shorten(s: &str) -> Option<String> {
    let n = s.chars().count();
    if n <= MAX_TEXT {
        return None;
    }
    let head: String = s.chars().take(MAX_TEXT / 2).collect();
    let tail: String = s.chars().skip(n - MAX_TEXT / 4).collect();
    Some(format!("{head}\n…[{} chars elided]…\n{tail}", n - MAX_TEXT / 2 - MAX_TEXT / 4))
}

/// Replace images with a marker and shorten long text, in place.
fn elide(payload: &mut Value) {
    let Some(msgs) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };
    for m in msgs {
        match m.get_mut("content") {
            Some(Value::String(s)) => {
                if let Some(short) = shorten(s) {
                    *s = short;
                }
            }
            Some(Value::Array(parts)) => {
                for part in parts {
                    if part.get("type").and_then(|t| t.as_str()) == Some("image_url") {
                        *part = json!({ "type": "image_url", "image_url": "[image elided]" });
                    } else if let Some(Value::String(s)) = part.get_mut("text") {
                        if let Some(short) = shorten(s) {
                            *s = short;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(Value::Array(tools)) = payload.get_mut("tools") {
        let names: Vec<Value> = tools.iter().filter_map(|t| t.pointer("/function/name").cloned()).collect();
        payload["tools"] = json!({ "elided": names });
    }
}
