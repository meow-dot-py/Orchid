//! One streamed llama-server round: SSE parsing, deltas, tool-call assembly, telemetry.

use super::loop_guard::{LoopDetector, LoopHit};
use super::think_split::ThinkStreamSplitter;
use crate::inference::providers::{http_error, Endpoint, ProviderError};
use super::{now_millis, EmitFn};
use crate::library::Round;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

pub(crate) struct LlmTurnResult {
    pub(crate) tool_calls: Vec<Value>,
    pub(crate) usage: Value,
    pub(crate) elapsed: f64,
    pub(crate) end: StreamEnd,
}

/// Why a round's stream stopped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StreamEnd {
    Done,
    /// The engine stopped at `max_tokens` (`finish_reason: length`).
    Length,
    /// Orchid aborted a repeating stream.
    Loop { channel: &'static str, hit: LoopHit },
    /// Orchid aborted reasoning past its budget (the engine ignored it).
    ThinkingBudget,
    /// The model wrote chat-template text (a fake next turn); the content
    /// was cut there and the round ends as if done.
    Leak,
}

/// Per-request watch over the stream: loop detection, the thinking-budget
/// watchdog, and first-token timings for the latency breakdown.
pub(crate) struct StreamGuard {
    think_loop: LoopDetector,
    content_loop: LoopDetector,
    /// Abort reasoning beyond this many tokens; `None` = no limit.
    pub(crate) think_limit: Option<u32>,
    pub(crate) think_tokens: u32,
    pub(crate) first_think_ms: Option<u64>,
    pub(crate) first_content_ms: Option<u64>,
    leak_markers: Vec<String>,
    leak_replies: Vec<String>,
    /// Off when the user turned the loop guard off (05-agent §14).
    loops: bool,
}

impl StreamGuard {
    pub(crate) fn for_round(resolved: &crate::inference::generation::Resolved, think_limit: Option<u32>) -> Self {
        Self {
            leak_markers: resolved.leak_markers.clone(),
            leak_replies: resolved.leak_replies.clone(),
            loops: resolved.loop_guard_on,
            think_loop: LoopDetector::new(resolved.loop_guard),
            content_loop: LoopDetector::new(resolved.loop_guard),
            think_limit,
            think_tokens: 0,
            first_think_ms: None,
            first_content_ms: None,
        }
    }

}

/// The content starts with one of `roles` alone on its first line.
fn opens_with_role(content: &str, roles: &[String]) -> bool {
    let t = content.trim_start();
    let Some((first, _)) = t.split_once('\n') else { return false };
    roles.iter().any(|r| first.trim().eq_ignore_ascii_case(r))
}

/// Thinking time bookkeeping for one round: starts at the first thinking
/// delta, stops at the first content delta (or the end of the round).
struct ThinkClock {
    started: Option<Instant>,
}

impl ThinkClock {
    fn think(&mut self) {
        self.started.get_or_insert_with(Instant::now);
    }
    fn stop(&mut self, round: &mut Round) {
        if let Some(st) = self.started.take() {
            round.think_ms += st.elapsed().as_millis() as u64;
        }
    }
}

async fn emit_think(emit: &EmitFn, idx: usize, round: &mut Round, clock: &mut ThinkClock, text: &str) {
    clock.think();
    round.thinking.push_str(text);
    emit("turn.delta".to_string(), json!({ "round": idx, "channel": "thinking", "text": text })).await;
}

async fn emit_content(emit: &EmitFn, idx: usize, round: &mut Round, clock: &mut ThinkClock, text: &str) {
    clock.stop(round);
    round.content.push_str(text);
    emit("turn.delta".to_string(), json!({ "round": idx, "channel": "content", "text": text })).await;
}

/// Stream one round from llama-server into `round` (thinking, content,
/// think time). Returns the assembled tool calls and usage.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_llm_once(
    http: &reqwest::Client,
    ep: &Endpoint,
    payload: &Value,
    cancel: &CancellationToken,
    emit: &EmitFn,
    round_idx: usize,
    round: &mut Round,
    guard: &mut StreamGuard,
) -> Result<LlmTurnResult, ProviderError> {
    let stopped = || ProviderError::new("user", "Stopped by user");
    let net = |e: reqwest::Error| {
        ProviderError::new(if ep.local { "error" } else { "provider" }, format!("{} request failed: {e}", ep.label))
    };
    let mut splitter = ThinkStreamSplitter::new();
    let mut clock = ThinkClock { started: None };
    let mut tool_calls_map: BTreeMap<usize, Value> = BTreeMap::new();
    let mut usage_data = Map::new();
    let started_at = Instant::now();
    let mut saw_done = false;
    let mut end = StreamEnd::Done;
    let ms = |t: &Instant| t.elapsed().as_millis() as u64;

    // The Anthropic Messages API gets its own body; every other provider the
    // OpenAI one, minus Orchid-only keys (04-inference §1.2).
    let body = if ep.anthropic {
        crate::inference::anthropic::to_request(payload)
    } else {
        let mut p = payload.clone();
        crate::inference::anthropic::strip_private(&mut p);
        p
    };
    let mut anth = ep.anthropic.then(crate::inference::anthropic::StreamTranslator::default);
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err(stopped()),
        r = http.post(ep.url()).headers(ep.headers.clone()).json(&body).send() => r.map_err(net)?,
    };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(http_error(ep, code, &body));
    }

    let mut stream = resp.bytes_stream();
    let mut raw_bytes = Vec::new();

    'outer: loop {
        let next_chunk = tokio::select! {
            _ = cancel.cancelled() => {
                clock.stop(round);
                return Err(stopped());
            }
            c = stream.next() => c,
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = chunk_res.map_err(|e| ProviderError::new(if ep.local { "error" } else { "provider" }, format!("{} stream error: {e}", ep.label)))?;
        raw_bytes.extend_from_slice(&chunk);

        while let Some(pos) = raw_bytes.iter().position(|&b| b == b'\n') {
            let line_raw = raw_bytes.drain(..=pos).collect::<Vec<u8>>();
            let line_owned = String::from_utf8_lossy(&line_raw).into_owned();
            let line = line_owned.trim_end_matches(&['\r', '\n'][..]);
            if line.is_empty() || !line.starts_with("data:") {
                continue;
            }
            let data_str = line[5..].trim();
            if data_str == "[DONE]" {
                saw_done = true;
                break 'outer;
            }
            let Ok(raw_json) = serde_json::from_str::<Value>(data_str) else {
                continue;
            };
            // Anthropic events become OpenAI-style chunks (none, one or two).
            let chunks = match anth.as_mut() {
                Some(t) => {
                    let c = t.on_event(&raw_json)?;
                    if t.done {
                        saw_done = true;
                    }
                    c
                }
                None => vec![raw_json],
            };
            for chunk_json in chunks {
            if let Some(pp) = chunk_json.get("prompt_progress").filter(|v| v.is_object()) {
                emit(
                    "turn.prompt_progress".to_string(),
                    json!({
                        "round": round_idx,
                        "total": pp["total"],
                        "cached": pp["cache"],
                        "processed": pp["processed"],
                        "ms": pp["time_ms"],
                    }),
                )
                .await;
            }
            for key in ["usage", "timings"] {
                if let Some(v) = chunk_json.get(key).filter(|v| !v.is_null()) {
                    usage_data.insert(key.to_string(), v.clone());
                }
            }
            let choice = chunk_json
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|c| c.first());
            if choice.and_then(|c| c.get("finish_reason")).and_then(|v| v.as_str()) == Some("length") {
                end = StreamEnd::Length;
            }
            let Some(delta) = choice.and_then(|c| c.get("delta")).and_then(|v| v.as_object()) else {
                continue;
            };

            let mut pieces: Vec<(&'static str, String)> = Vec::new();
            if let Some(rc) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                if !rc.is_empty() {
                    pieces.push(("think", rc.to_string()));
                }
            }
            if let Some(text_piece) = delta.get("content").and_then(|v| v.as_str()) {
                for (kind, piece) in splitter.feed(text_piece) {
                    pieces.push((if kind == "think" { "think" } else { "content" }, piece));
                }
            }
            for (kind, piece) in pieces {
                if kind == "think" {
                    guard.first_think_ms.get_or_insert_with(|| ms(&started_at));
                    guard.think_tokens += 1;
                    emit_think(emit, round_idx, round, &mut clock, &piece).await;
                    if let Some(hit) = guard.think_loop.feed(&piece).filter(|_| guard.loops) {
                        end = StreamEnd::Loop { channel: "thinking", hit };
                        break 'outer;
                    }
                    if guard.think_limit.is_some_and(|l| guard.think_tokens > l) {
                        end = StreamEnd::ThinkingBudget;
                        break 'outer;
                    }
                } else {
                    guard.first_content_ms.get_or_insert_with(|| ms(&started_at));
                    emit_content(emit, round_idx, round, &mut clock, &piece).await;
                    if let Some(hit) = guard.content_loop.feed(&piece).filter(|_| guard.loops) {
                        end = StreamEnd::Loop { channel: "content", hit };
                        break 'outer;
                    }
                    // Chat-template text: cut it off and end the round.
                    if let Some(pos) = guard.leak_markers.iter().filter(|m| !m.is_empty()).filter_map(|m| round.content.find(m.as_str())).min() {
                        round.content.truncate(pos);
                        let kept = round.content.trim_end().len();
                        round.content.truncate(kept);
                        end = StreamEnd::Leak;
                        break 'outer;
                    }
                    // A reply that opens with a role-name line ("user\n…"):
                    // the template's turn header with its special token
                    // stripped, then a fake user turn (often the last nudge,
                    // repeated). Nothing of it is the answer.
                    if opens_with_role(&round.content, &guard.leak_replies) {
                        round.content.clear();
                        end = StreamEnd::Leak;
                        break 'outer;
                    }
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let entry = tool_calls_map.entry(idx).or_insert_with(|| {
                        json!({
                            "id": format!("call_{idx}_{}", now_millis()),
                            "type": "function",
                            "function": { "name": "", "arguments": "" }
                        })
                    });
                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        entry["id"] = Value::String(id.to_string());
                    }
                    if let Some(fn_obj) = tc.get("function").and_then(|v| v.as_object()) {
                        for field in ["name", "arguments"] {
                            if let Some(piece) = fn_obj.get(field).and_then(|v| v.as_str()) {
                                let cur = entry["function"][field].as_str().unwrap_or("");
                                entry["function"][field] = Value::String(format!("{cur}{piece}"));
                            }
                        }
                    }
                }
            }
            }
            if saw_done {
                break 'outer;
            }
        }
    }
    if let Some(t) = anth {
        round.signed_thinking = t.signed_thinking;
    }

    for (kind, piece) in splitter.flush() {
        if kind == "think" {
            emit_think(emit, round_idx, round, &mut clock, &piece).await;
        } else {
            emit_content(emit, round_idx, round, &mut clock, &piece).await;
        }
    }
    clock.stop(round);
    // A reply that is only a role name ("user"): the model began a fake next
    // turn and stopped, or a leak marker cut the rest of it ("user" + a tool
    // schema; live test, 2026-12-10).
    // Content held back by the thinking-tag splitter arrives only now: the
    // markers and the role-line check run on it too.
    if end == StreamEnd::Done {
        if let Some(pos) = guard.leak_markers.iter().filter(|m| !m.is_empty()).filter_map(|m| round.content.find(m.as_str())).min() {
            round.content.truncate(pos);
            let kept = round.content.trim_end().len();
            round.content.truncate(kept);
            end = StreamEnd::Leak;
        }
    }
    // The fake turn can come as reasoning with no answer; the turn would then
    // promote it to the answer. Drop it here instead.
    if matches!(end, StreamEnd::Done | StreamEnd::Leak)
        && tool_calls_map.is_empty()
        && round.content.trim().is_empty()
        && (opens_with_role(&round.thinking, &guard.leak_replies)
            || guard.leak_replies.iter().any(|w| round.thinking.trim().eq_ignore_ascii_case(w)))
    {
        round.thinking.clear();
        end = StreamEnd::Leak;
    }
    if matches!(end, StreamEnd::Done | StreamEnd::Leak)
        && tool_calls_map.is_empty()
        && (opens_with_role(&round.content, &guard.leak_replies)
            || guard.leak_replies.iter().any(|w| round.content.trim().eq_ignore_ascii_case(w)))
    {
        round.content.clear();
        end = StreamEnd::Leak;
    }

    let aborted = matches!(end, StreamEnd::Loop { .. } | StreamEnd::ThinkingBudget | StreamEnd::Leak);
    if !saw_done && !aborted && !cancel.is_cancelled() {
        return Err(ProviderError::new(
            if ep.local { "error" } else { "provider" },
            format!("{} stream closed unexpectedly before [DONE]", ep.label),
        ));
    }
    Ok(LlmTurnResult {
        // An aborted stream's half-assembled tool calls are not run.
        tool_calls: if aborted { Vec::new() } else { tool_calls_map.into_values().collect() },
        usage: Value::Object(usage_data),
        elapsed: started_at.elapsed().as_secs_f64().max(0.05),
        end,
    })
}

pub(crate) fn compute_telemetry(usage_blob: &Value, elapsed_s: f64, model_id: &str) -> Value {
    let u = usage_blob.get("usage");
    let t = usage_blob.get("timings");

    let prompt_tokens = u
        .and_then(|x| x.get("prompt_tokens"))
        .or_else(|| t.and_then(|x| x.get("prompt_n")))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion_tokens = u
        .and_then(|x| x.get("completion_tokens"))
        .or_else(|| t.and_then(|x| x.get("predicted_n")))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_tokens = u
        .and_then(|x| x.get("prompt_tokens_details"))
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| t.and_then(|x| x.get("cache_n")))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let total_ctx = prompt_tokens + completion_tokens;
    let tok_per_sec = t
        .and_then(|x| x.get("predicted_per_second"))
        .and_then(|v| v.as_f64())
        .unwrap_or_else(|| completion_tokens as f64 / elapsed_s.max(0.1));
    let cache_pct = if prompt_tokens > 0 {
        ((cached_tokens as f64 / prompt_tokens as f64) * 100.0).round() as u64
    } else {
        0
    };

    json!({
        "tok_per_sec": (tok_per_sec * 10.0).round() / 10.0,
        "completion_tokens": completion_tokens,
        "prompt_tokens": prompt_tokens,
        "cached_tokens": cached_tokens,
        "cache_hit_pct": cache_pct,
        "total_ctx": total_ctx,
        "model_id": model_id,
    })
}
