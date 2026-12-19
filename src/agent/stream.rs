//! One streamed llama-server round: SSE parsing, deltas, tool-call assembly, telemetry.

use super::loop_guard::{LoopDetector, LoopHit};
use super::think_split::ThinkStreamSplitter;
use crate::inference::providers::{http_error, Endpoint, ProviderError};
use crate::profile::config::AppConfig;
use super::{now_millis, EmitFn};
use crate::library::Round;
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Retry and timeout policy for provider HTTP calls, built from `AppConfig`
/// (05-agent §14). Disabled for Orchid's own local `llama-server`.
#[derive(Debug, Clone)]
pub(crate) struct StreamPolicy {
    pub(crate) retries: usize,
    pub(crate) base_delay: Duration,
    pub(crate) max_wait: Duration,
    pub(crate) idle_timeout: Option<Duration>,
    pub(crate) retry_statuses: Vec<u16>,
    pub(crate) quota_cues: Vec<String>,
    pub(crate) unclear_cues: Vec<String>,
    pub(crate) wait_patterns: Vec<String>,
}

impl StreamPolicy {
    pub(crate) fn from_config(cfg: &AppConfig, ep: &Endpoint) -> Self {
        if ep.local {
            return Self {
                retries: 0,
                base_delay: Duration::ZERO,
                max_wait: Duration::ZERO,
                idle_timeout: None,
                retry_statuses: Vec::new(),
                quota_cues: Vec::new(),
                unclear_cues: Vec::new(),
                wait_patterns: Vec::new(),
            };
        }
        let idle_s = if ep.on_this_pc { cfg.limits.stream_idle_timeout_on_pc_s } else { cfg.limits.stream_idle_timeout_s };
        Self {
            retries: cfg.limits.provider_retries,
            base_delay: Duration::from_secs(cfg.limits.provider_retry_base_s),
            max_wait: Duration::from_secs(cfg.limits.provider_retry_max_wait_s.max(1)),
            idle_timeout: (idle_s > 0).then(|| Duration::from_secs(idle_s)),
            retry_statuses: cfg.retry_status_codes.clone(),
            quota_cues: cfg.quota_exhausted_cues.clone(),
            unclear_cues: cfg.quota_unclear_cues.clone(),
            wait_patterns: cfg.retry_after_patterns.clone(),
        }
    }
}

/// Build an HTTP client for provider requests with `no_proxy` and the
/// configured connect timeout (non-local providers only).
pub(crate) fn build_provider_client(
    cfg: &AppConfig,
    local: bool,
    total_timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().no_proxy();
    if !local && cfg.limits.provider_connect_timeout_s > 0 {
        builder = builder.connect_timeout(Duration::from_secs(cfg.limits.provider_connect_timeout_s));
    }
    if let Some(t) = total_timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(|e| format!("HTTP client error: {e}"))
}

/// Parse an HTTP `Retry-After` header (seconds or IMF-fixdate / RFC 2822).
pub(crate) fn parse_retry_after(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    if let Ok(secs) = s.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 {
            return Some(Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX));
        }
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(s) {
        let delta = dt.with_timezone(&Utc).signed_duration_since(Utc::now());
        return Some(delta.to_std().unwrap_or(Duration::ZERO));
    }
    None
}

/// The wait a 429 body names, for providers that don't send `Retry-After`.
pub(crate) fn wait_in_body(body: &str, patterns: &[String]) -> Option<Duration> {
    patterns
        .iter()
        .filter_map(|p| regex::Regex::new(p).ok())
        .find_map(|re| re.captures(body)?.get(1)?.as_str().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// True when `body` contains one of `cues` (any case).
pub(crate) fn is_quota_exhausted(body: &str, cues: &[String]) -> bool {
    let low = body.to_ascii_lowercase();
    cues.iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .any(|c| low.contains(&c.to_ascii_lowercase()))
}

/// Exponential backoff (`base * 2^attempt`) with up to +25% jitter, clamped to
/// `max_wait`. When `base` is zero (used in fast tests), sleeps 20ms.
pub(crate) fn backoff_delay(attempt: usize, base: Duration, max_wait: Duration) -> Duration {
    if base.is_zero() {
        return Duration::from_millis(20).min(max_wait.max(Duration::from_millis(1)));
    }
    let shift = attempt.min(10) as u32;
    let base_ms = (base.as_millis() as u64).saturating_mul(1u64 << shift);
    let jitter_span = (base_ms / 4).max(1);
    let jitter = (now_millis() as u64) % jitter_span;
    let total_ms = base_ms.saturating_add(jitter);
    Duration::from_millis(total_ms).min(max_wait)
}

fn format_wait(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 1 {
        format!("{secs}s")
    } else {
        format!("{}ms", d.as_millis().max(1))
    }
}

async fn sleep_cancellable(delay: Duration, cancel: &CancellationToken) -> Result<(), ProviderError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(ProviderError::new("user", "Stopped by user")),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

/// POST `body` to `ep`, retrying transient HTTP statuses (`retry_statuses`)
/// and connection failures before any stream bytes have been emitted. A
/// request that ran out of time is not sent again: it already waited minutes
/// and may have been billed (05-agent §1 item 12, decision 0043).
pub(crate) async fn send_with_retry<F, Fut>(
    http: &reqwest::Client,
    ep: &Endpoint,
    body: &Value,
    policy: &StreamPolicy,
    cancel: &CancellationToken,
    mut on_retry: F,
) -> Result<(reqwest::Response, Instant), ProviderError>
where
    F: FnMut(usize, usize, Duration, &str) -> Fut,
    Fut: Future<Output = ()>,
{
    let stopped = || ProviderError::new("user", "Stopped by user");
    let net = |e: reqwest::Error| {
        ProviderError::new(
            if ep.local { "error" } else { "provider" },
            format!("{} request failed: {e}", ep.label),
        )
    };
    // An attempt that itself took longer than the longest wait allowed (a
    // gateway's 504 after minutes) counts as out of time.
    let ran_long = |since: Instant| since.elapsed() > policy.max_wait;
    let read_body_timeout = policy.idle_timeout.unwrap_or(Duration::from_secs(15)).min(Duration::from_secs(30));

    for attempt in 0..=policy.retries {
        if cancel.is_cancelled() {
            return Err(stopped());
        }
        let attempt_started = Instant::now();
        let send_fut = http.post(ep.url()).headers(ep.headers.clone()).json(body).send();
        let sent: Result<reqwest::Response, Result<reqwest::Error, Duration>> = match policy.idle_timeout {
            Some(idle) => tokio::select! {
                _ = cancel.cancelled() => return Err(stopped()),
                r = tokio::time::timeout(idle, send_fut) => match r {
                    Ok(Ok(resp)) => Ok(resp),
                    Ok(Err(e)) => Err(Ok(e)),
                    Err(_) => Err(Err(idle)),
                },
            },
            None => tokio::select! {
                _ = cancel.cancelled() => return Err(stopped()),
                r = send_fut => match r {
                    Ok(resp) => Ok(resp),
                    Err(e) => Err(Ok(e)),
                },
            },
        };

        let resp = match sent {
            Ok(resp) => resp,
            Err(Err(idle)) => {
                return Err(ProviderError::new(
                    "provider",
                    format!("{} timed out after {}s waiting for a response.", ep.label, idle.as_secs()),
                ));
            }
            Err(Ok(e)) => {
                if attempt < policy.retries && !e.is_builder() && (e.is_connect() || !e.is_timeout()) && !ran_long(attempt_started) {
                    let delay = backoff_delay(attempt, policy.base_delay, policy.max_wait);
                    let reason = if e.is_timeout() {
                        "connection timed out"
                    } else if e.is_connect() {
                        "connection error"
                    } else {
                        "network error"
                    };
                    on_retry(attempt + 1, policy.retries, delay, reason).await;
                    sleep_cancellable(delay, cancel).await?;
                    continue;
                }
                return Err(net(e));
            }
        };

        if resp.status().is_success() {
            return Ok((resp, attempt_started));
        }

        let status = resp.status().as_u16();
        let header_wait = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(stopped()),
            r = tokio::time::timeout(read_body_timeout, resp.text()) => match r {
                Ok(Ok(t)) => t,
                _ => String::new(),
            },
        };

        let retry_after = header_wait.or_else(|| (status == 429).then(|| wait_in_body(&text, &policy.wait_patterns)).flatten());
        // Used-up quota: the sure cues win even over a stated wait (Gemini
        // gives one with a spent daily quota); the unclear ones decide only
        // when there is none.
        let spent = status == 429
            && (is_quota_exhausted(&text, &policy.quota_cues) || (retry_after.is_none() && is_quota_exhausted(&text, &policy.unclear_cues)));
        let can_retry = attempt < policy.retries && policy.retry_statuses.contains(&status) && !spent && !ran_long(attempt_started);

        if can_retry {
            let delay = match retry_after {
                Some(ra) if ra > policy.max_wait => {
                    return Err(http_error(ep, status, &text));
                }
                Some(ra) if ra.is_zero() && !policy.base_delay.is_zero() => Duration::from_millis(250),
                Some(ra) => ra,
                None => backoff_delay(attempt, policy.base_delay, policy.max_wait),
            };
            let reason = format!("HTTP {status}");
            on_retry(attempt + 1, policy.retries, delay, &reason).await;
            sleep_cancellable(delay, cancel).await?;
            continue;
        }

        return Err(http_error(ep, status, &text));
    }

    unreachable!("retry loop always returns on the final attempt")
}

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
    policy: &StreamPolicy,
    cancel: &CancellationToken,
    emit: &EmitFn,
    round_idx: usize,
    round: &mut Round,
    guard: &mut StreamGuard,
) -> Result<LlmTurnResult, ProviderError> {
    let stopped = || ProviderError::new("user", "Stopped by user");
    let mut splitter = ThinkStreamSplitter::new();
    let mut clock = ThinkClock { started: None };
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut slots: HashMap<u64, usize> = HashMap::new();
    let mut usage_data = Map::new();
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
        crate::inference::providers::fit_tool_call_extras(&mut p, &ep.tool_call_extras);
        p
    };
    let mut anth = ep.anthropic.then(crate::inference::anthropic::StreamTranslator::default);
    let (resp, started_at) = send_with_retry(http, ep, &body, policy, cancel, |attempt, max, delay, reason| {
        let msg = format!(
            "{} ({reason}); retrying in {} ({attempt}/{max})…",
            ep.label,
            format_wait(delay)
        );
        emit(
            "turn.notice".to_string(),
            json!({ "level": "info", "code": "provider_retry", "message": msg }),
        )
    })
    .await?;

    let mut stream = resp.bytes_stream();
    let mut raw_bytes = Vec::new();

    'outer: loop {
        let next_chunk = match policy.idle_timeout {
            Some(idle) => tokio::select! {
                _ = cancel.cancelled() => {
                    clock.stop(round);
                    return Err(stopped());
                }
                r = tokio::time::timeout(idle, stream.next()) => match r {
                    Ok(c) => c,
                    Err(_) => {
                        clock.stop(round);
                        return Err(ProviderError::new(
                            "provider",
                            format!("{} stopped responding (no data for {}s).", ep.label, idle.as_secs()),
                        ));
                    }
                },
            },
            None => tokio::select! {
                _ = cancel.cancelled() => {
                    clock.stop(round);
                    return Err(stopped());
                }
                c = stream.next() => c,
            },
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                clock.stop(round);
                return Err(ProviderError::new(
                    if ep.local { "error" } else { "provider" },
                    format!("{} stream error: {e}", ep.label),
                ));
            }
        };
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
                    let c = match t.on_event(&raw_json) {
                        Ok(c) => c,
                        Err(e) => {
                            clock.stop(round);
                            return Err(e);
                        }
                    };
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
                    merge_tool_call_delta(&mut tool_calls, &mut slots, tc);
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
        && tool_calls.is_empty()
        && round.content.trim().is_empty()
        && (opens_with_role(&round.thinking, &guard.leak_replies)
            || guard.leak_replies.iter().any(|w| round.thinking.trim().eq_ignore_ascii_case(w)))
    {
        round.thinking.clear();
        end = StreamEnd::Leak;
    }
    if matches!(end, StreamEnd::Done | StreamEnd::Leak)
        && tool_calls.is_empty()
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
        tool_calls: if aborted { Vec::new() } else { tool_calls },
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

/// Add one streamed `tool_calls` piece to the calls so far, in the order
/// they started. `slots` maps the stream's `index` to its call. A new id with
/// a function name starts a new call even when `index` is missing (Gemini
/// sends each parallel call whole, without one) or repeated; a piece without
/// `index` otherwise continues the last call (04 §1.2).
fn merge_tool_call_delta(calls: &mut Vec<Value>, slots: &mut HashMap<u64, usize>, tc: &Value) {
    let text = |p: &str| tc.pointer(p).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let (id, name) = (text("/id"), text("/function/name"));
    let index = tc.get("index").and_then(|v| v.as_u64());
    let known = id.and_then(|id| calls.iter().position(|c| c["id"] == id));
    let current = match index {
        // An unseen index on a nameless piece belongs to the last call.
        Some(i) => slots.get(&i).copied().or_else(|| calls.len().checked_sub(1).filter(|_| id.is_none() && name.is_none())),
        None => known.or(calls.len().checked_sub(1)),
    };
    let starts_new = id.is_some() && name.is_some() && known.is_none();
    let at = match current {
        Some(at) if !(starts_new && calls[at]["function"]["name"] != "") => at,
        _ => {
            calls.push(json!({
                "id": format!("call_{}_{}", calls.len(), now_millis()),
                "type": "function",
                "function": { "name": "", "arguments": "" }
            }));
            calls.len() - 1
        }
    };
    if let Some(i) = index {
        slots.insert(i, at);
    }
    let call = &mut calls[at];
    if let Some(id) = id {
        call["id"] = json!(id);
    }
    // Fields beyond the standard ones (Gemini's thought signature) go back
    // with the call; objects merge, so a later empty one erases nothing.
    for (k, v) in crate::inference::providers::tool_call_extras_of(tc) {
        if call[&k].is_object() && v.is_object() {
            crate::profile::defaults::merge_json(&mut call[&k], v);
        } else {
            call[&k] = v;
        }
    }
    for field in ["name", "arguments"] {
        if let Some(piece) = tc["function"][field].as_str() {
            let cur = call["function"][field].as_str().unwrap_or("");
            call["function"][field] = json!(format!("{cur}{piece}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_pieces_join_the_right_call() {
        let join = |pieces: Value| -> Vec<Value> {
            let (mut calls, mut slots) = (Vec::new(), HashMap::new());
            for p in pieces.as_array().unwrap() {
                merge_tool_call_delta(&mut calls, &mut slots, p);
            }
            calls
        };
        let brief = |calls: &[Value]| -> Vec<String> {
            calls.iter().map(|c| format!("{}:{}{}", c["id"].as_str().unwrap(), c["function"]["name"].as_str().unwrap(), c["function"]["arguments"].as_str().unwrap())).collect()
        };
        let f = |n: &str, a: &str| json!({ "name": n, "arguments": a });
        // The OpenAI shape: index on every piece, id and name on the first.
        let c = join(json!([{ "index": 0, "id": "a", "function": f("x", "") }, { "index": 1, "id": "b", "function": f("y", "{") },
            { "index": 0, "function": { "arguments": "1" } }, { "index": 1, "function": { "arguments": "}" } }]));
        assert_eq!(brief(&c), ["a:x1", "b:y{}"]);
        // Gemini: whole calls, no index; only the first one is signed.
        let c = join(json!([{ "id": "a", "extra_content": { "s": 1 }, "function": f("x", "1") }, { "id": "b", "function": f("x", "2") }]));
        assert_eq!(brief(&c), ["a:x1", "b:x2"]);
        assert!(c[0]["extra_content"]["s"] == 1 && c[1].get("extra_content").is_none());
        // Every call on index 0, and fragments without index or id.
        let c = join(json!([{ "index": 0, "id": "a", "function": f("x", "1") }, { "index": 0, "id": "b", "function": f("y", "2") }, { "index": 0, "function": { "arguments": "3" } }]));
        assert_eq!(brief(&c), ["a:x1", "b:y23"]);
        let c = join(json!([{ "id": "a", "function": f("x", "1") }, { "function": { "arguments": "2" } }, { "id": "a", "function": { "arguments": "3" } }, { "id": "z", "function": { "arguments": "4" } }]));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0]["function"]["arguments"], "1234");
        // The first piece without an index, the rest with one.
        let c = join(json!([{ "id": "a", "function": f("x", "1") }, { "index": 0, "function": { "arguments": "2" } }]));
        assert_eq!(brief(&c), ["a:x12"]);
        // The id may come after the name; a null or empty extra erases nothing.
        let c = join(json!([{ "index": 0, "function": f("x", "") }, { "index": 0, "id": "late", "extra_content": { "s": 1 } }, { "index": 0, "extra_content": null }, { "index": 0, "extra_content": {} }]));
        assert_eq!(brief(&c), ["late:x"]);
        assert_eq!(c[0]["extra_content"], json!({ "s": 1 }));
    }
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn test_endpoint(url: String) -> Endpoint {
        Endpoint {
            tool_call_extras: Map::new(),
            local: false,
            on_this_pc: false,
            provider_id: "test".into(),
            label: "TestCloud".into(),
            chat_url: url,
            models_url: String::new(),
            model_name: "m".into(),
            headers: HeaderMap::new(),
            anthropic: false,
            local_port: None,
        }
    }

    fn fast_policy() -> StreamPolicy {
        StreamPolicy {
            retries: 2,
            base_delay: Duration::ZERO,
            max_wait: Duration::from_secs(5),
            idle_timeout: Some(Duration::from_secs(5)),
            retry_statuses: vec![408, 429, 502, 503, 504, 529],
            quota_cues: vec!["insufficient_quota".into()],
            unclear_cues: vec!["quota exceeded".into()],
            wait_patterns: AppConfig::default().retry_after_patterns,
        }
    }

    fn make_emit(log: Arc<Mutex<Vec<(String, Value)>>>) -> EmitFn {
        Arc::new(move |ev, data| {
            let log = log.clone();
            Box::pin(async move {
                log.lock().unwrap().push((ev, data));
            })
        })
    }

    fn ok_sse_response(text: &'static str) -> Response {
        let body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": text } }] })
        );
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "text/event-stream")
            .body(Body::from(body))
            .unwrap()
    }

    fn dummy_guard() -> StreamGuard {
        let cfg = crate::inference::generation::LoopGuardCfg {
            span_chars: 64,
            repeats: 4,
            distinct_ratio: 0.2,
            window_words: 120,
        };
        StreamGuard {
            think_loop: LoopDetector::new(cfg),
            content_loop: LoopDetector::new(cfg),
            think_limit: None,
            think_tokens: 0,
            first_think_ms: None,
            first_content_ms: None,
            leak_markers: Vec::new(),
            leak_replies: Vec::new(),
            loops: false,
        }
    }

    #[test]
    fn retry_after_parsing() {
        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("1.5"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_retry_after("-3"), None);
        assert_eq!(parse_retry_after("NaN"), None);
        assert_eq!(parse_retry_after("inf"), None);
        assert_eq!(parse_retry_after("1e30"), Some(Duration::MAX));
        assert_eq!(parse_retry_after("99999999999999999999"), Some(Duration::MAX));
        assert_eq!(parse_retry_after("not-a-date"), None);
        assert_eq!(parse_retry_after(""), None);
        // Past RFC 2822 date clamps to zero; future date returns a positive wait.
        assert_eq!(parse_retry_after("Wed, 01 Jan 2020 00:00:00 GMT"), Some(Duration::ZERO));
        let future = (Utc::now() + chrono::Duration::seconds(10)).to_rfc2822();
        let parsed = parse_retry_after(&future).expect("future RFC 2822 date");
        assert!(parsed >= Duration::from_secs(7) && parsed <= Duration::from_secs(12), "{parsed:?}");
    }

    #[test]
    fn quota_exhaustion_matching() {
        let cues = vec!["insufficient_quota".into(), "Credit Balance".into()];
        assert!(is_quota_exhausted("Error: INSUFFICIENT_QUOTA for org", &cues));
        assert!(is_quota_exhausted("Your credit balance is too low", &cues));
        assert!(!is_quota_exhausted("Rate limit reached: 10 requests per minute", &cues));
    }

    /// Gemini's 429 bodies: a per-minute limit says "exceeded your current
    /// quota" too, and a spent daily quota still names a short wait.
    #[tokio::test]
    async fn gemini_minute_limit_waits_and_daily_quota_fails() {
        const MINUTE: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details. Please retry in 0.05s.","status":"RESOURCE_EXHAUSTED","details":[{"quotaId":"GenerateRequestsPerMinutePerProjectPerModel-FreeTier"},{"retryDelay": "0.05s"}]}}"#;
        const DAY: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota.","status":"RESOURCE_EXHAUSTED","details":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"},{"retryDelay": "1s"}]}}"#;
        const NO_WAIT: &str = r#"{"error":{"message":"You exceeded your current quota."}}"#;
        let cfg = AppConfig::default();
        let mut policy = StreamPolicy::from_config(&cfg, &test_endpoint(String::new()));
        policy.base_delay = Duration::ZERO;
        for (body, want) in [(MINUTE, 2usize), (DAY, 1), (NO_WAIT, 1)] {
            let hits = Arc::new(AtomicUsize::new(0));
            let srv = hits.clone();
            let app = Router::new().route("/c", post(move || {
                let n = srv.fetch_add(1, Ordering::SeqCst);
                async move { if n == 0 { (StatusCode::TOO_MANY_REQUESTS, body).into_response() } else { ok_sse_response("ok") } }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/c", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.ok() });
            let res = stream_llm_once(
                &reqwest::Client::builder().no_proxy().build().unwrap(), &test_endpoint(url), &json!({}), &policy, &CancellationToken::new(),
                &make_emit(Arc::new(Mutex::new(Vec::new()))), 0, &mut Round::default(), &mut dummy_guard(),
            ).await;
            assert_eq!((hits.load(Ordering::SeqCst), res.is_ok()), (want, want == 2), "{body}");
        }
        let p = &cfg.retry_after_patterns;
        assert_eq!(wait_in_body("Please retry in 45.07s.", p), Some(Duration::from_millis(45070)));
        assert_eq!(wait_in_body("try again in 6m0s", p), None);
    }

    /// A gateway error after a long attempt is out of time, not transient.
    #[tokio::test]
    async fn slow_gateway_error_is_not_sent_again() {
        let hits = Arc::new(AtomicUsize::new(0));
        let srv = hits.clone();
        let app = Router::new().route("/c", post(move || {
            srv.fetch_add(1, Ordering::SeqCst);
            async { tokio::time::sleep(Duration::from_millis(250)).await; (StatusCode::GATEWAY_TIMEOUT, "").into_response() }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/c", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });
        let mut policy = fast_policy();
        policy.max_wait = Duration::from_millis(100);
        let res = stream_llm_once(
            &reqwest::Client::builder().no_proxy().build().unwrap(), &test_endpoint(url), &json!({}), &policy, &CancellationToken::new(),
            &make_emit(Arc::new(Mutex::new(Vec::new()))), 0, &mut Round::default(), &mut dummy_guard(),
        ).await;
        assert!(res.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn backoff_respects_max_wait_and_zero_base() {
        let d0 = backoff_delay(0, Duration::from_secs(2), Duration::from_secs(60));
        assert!(d0 >= Duration::from_secs(2) && d0 <= Duration::from_millis(2500));
        let d_cap = backoff_delay(8, Duration::from_secs(2), Duration::from_secs(10));
        assert_eq!(d_cap, Duration::from_secs(10));
        let d_fast = backoff_delay(0, Duration::ZERO, Duration::from_secs(5));
        assert_eq!(d_fast, Duration::from_millis(20));
    }

    #[test]
    fn local_policy_disables_retries_and_idle_timeout() {
        let cfg = AppConfig::default();
        let mut ep = test_endpoint(String::new());
        let remote = StreamPolicy::from_config(&cfg, &ep);
        ep.on_this_pc = true;
        let on_pc = StreamPolicy::from_config(&cfg, &ep);
        assert_eq!((on_pc.idle_timeout, on_pc.retries), (None, cfg.limits.provider_retries), "Ollama may load for minutes");
        ep.local = true;
        let local = StreamPolicy::from_config(&cfg, &ep);
        assert_eq!(local.retries, 0);
        assert_eq!(local.idle_timeout, None);
        assert_eq!(remote.retries, cfg.limits.provider_retries);
        assert_eq!(remote.idle_timeout, Some(Duration::from_secs(cfg.limits.stream_idle_timeout_s)));
    }

    #[tokio::test]
    async fn retries_transient_429_and_529_then_succeeds() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new().route(
            "/chat",
            post(move || {
                let hits = hits_srv.clone();
                async move {
                    match hits.fetch_add(1, Ordering::SeqCst) {
                        0 => Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("Retry-After", "0")
                            .body(Body::from("rate limit slow down"))
                            .unwrap(),
                        1 => Response::builder()
                            .status(StatusCode::from_u16(529).unwrap())
                            .body(Body::from("overloaded_error"))
                            .unwrap(),
                        _ => ok_sse_response("Recovered!"),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let ep = test_endpoint(url);
        let events = Arc::new(Mutex::new(Vec::new()));
        let emit = make_emit(events.clone());
        let mut round = Round::default();
        let mut guard = dummy_guard();

        let res = stream_llm_once(
            &http,
            &ep,
            &json!({ "model": "m", "messages": [] }),
            &fast_policy(),
            &CancellationToken::new(),
            &emit,
            0,
            &mut round,
            &mut guard,
        )
        .await
        .expect("should succeed on 3rd attempt");

        assert_eq!(res.end, StreamEnd::Done);
        assert_eq!(round.content, "Recovered!");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let notices: Vec<_> = events
            .lock()
            .unwrap()
            .iter()
            .filter(|(ev, d)| ev == "turn.notice" && d["code"] == "provider_retry")
            .cloned()
            .collect();
        assert_eq!(notices.len(), 2, "expected 2 retry notices: {notices:?}");
    }

    #[tokio::test]
    async fn hard_quota_429_and_excessive_retry_after_fail_fast() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new()
            .route(
                "/quota",
                post({
                    let hits = hits_srv.clone();
                    move || {
                        let hits = hits.clone();
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::TOO_MANY_REQUESTS, "insufficient_quota").into_response()
                        }
                    }
                }),
            )
            .route(
                "/long-wait",
                post(move || {
                    let hits = hits_srv.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("Retry-After", "999")
                            .body(Body::from("try again tomorrow"))
                            .unwrap()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let emit = make_emit(Arc::new(Mutex::new(Vec::new())));

        // 1. Hard quota cue fails on first attempt without retrying.
        let mut round = Round::default();
        let err = stream_llm_once(
            &http,
            &test_endpoint(format!("http://{addr}/quota")),
            &json!({}),
            &fast_policy(),
            &CancellationToken::new(),
            &emit,
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("hard quota should fail");
        assert_eq!(err.code, "quota");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 2. Retry-After > max_wait fails fast on first attempt.
        let err = stream_llm_once(
            &http,
            &test_endpoint(format!("http://{addr}/long-wait")),
            &json!({}),
            &fast_policy(),
            &CancellationToken::new(),
            &emit,
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("excessive Retry-After should fail fast");
        assert_eq!(err.code, "quota");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancel_interrupts_retry_backoff_immediately() {
        let app = Router::new().route(
            "/chat",
            post(|| async move {
                Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header("Retry-After", "30")
                    .body(Body::from("rate limit"))
                    .unwrap()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            c2.cancel();
        });

        let mut policy = fast_policy();
        policy.max_wait = Duration::from_secs(60);
        let t0 = Instant::now();
        let mut round = Round::default();
        let err = stream_llm_once(
            &http,
            &test_endpoint(url),
            &json!({}),
            &policy,
            &cancel,
            &make_emit(Arc::new(Mutex::new(Vec::new()))),
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("cancelled turn should error");
        assert_eq!(err.code, "user");
        assert!(t0.elapsed() < Duration::from_secs(2), "cancel took too long: {:?}", t0.elapsed());
    }

    #[tokio::test]
    async fn mid_stream_stall_times_out_without_retrying() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new().route(
            "/stall",
            post(move || {
                let hits = hits_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let stream = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(format!(
                            "data: {}\n\n",
                            json!({ "choices": [{ "delta": { "content": "partial " } }] })
                        ));
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        yield Ok("data: [DONE]\n\n".to_string());
                    };
                    Response::builder()
                        .header("Content-Type", "text/event-stream")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/stall", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let mut policy = fast_policy();
        policy.idle_timeout = Some(Duration::from_millis(120));
        let mut round = Round::default();
        let err = stream_llm_once(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &test_endpoint(url),
            &json!({}),
            &policy,
            &CancellationToken::new(),
            &make_emit(Arc::new(Mutex::new(Vec::new()))),
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("stalled stream should time out");
        assert_eq!(err.code, "provider");
        assert!(err.message.contains("stopped responding"), "{}", err.message);
        assert_eq!(round.content, "partial ");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "mid-stream stalls must never retry");
    }

    #[tokio::test]
    async fn pre_header_timeout_is_not_sent_again() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new().route(
            "/slow-first",
            post(move || {
                let hits = hits_srv.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    ok_sse_response("After retry")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/slow-first", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let mut policy = fast_policy();
        policy.idle_timeout = Some(Duration::from_millis(120));
        let mut round = Round::default();
        let err = stream_llm_once(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &test_endpoint(url),
            &json!({}),
            &policy,
            &CancellationToken::new(),
            &make_emit(Arc::new(Mutex::new(Vec::new()))),
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("a request out of time ends the round");
        assert!(err.message.contains("timed out"), "{}", err.message);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn non_retryable_statuses_fail_on_first_attempt() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new()
            .route(
                "/bad",
                post({
                    let hits = hits_srv.clone();
                    move || {
                        let hits = hits.clone();
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::BAD_REQUEST, "bad request").into_response()
                        }
                    }
                }),
            )
            .route(
                "/unauth",
                post({
                    let hits = hits_srv.clone();
                    move || {
                        let hits = hits.clone();
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::UNAUTHORIZED, "bad key").into_response()
                        }
                    }
                }),
            )
            .route(
                "/err500",
                post(move || {
                    let hits = hits_srv.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let emit = make_emit(Arc::new(Mutex::new(Vec::new())));
        for (idx, (path, expected_code)) in [("/bad", "provider"), ("/unauth", "auth"), ("/err500", "provider")].into_iter().enumerate() {
            let mut round = Round::default();
            let err = stream_llm_once(
                &http,
                &test_endpoint(format!("http://{addr}{path}")),
                &json!({}),
                &fast_policy(),
                &CancellationToken::new(),
                &emit,
                0,
                &mut round,
                &mut dummy_guard(),
            )
            .await
            .err()
            .expect("non-retryable status should fail");
            assert_eq!(err.code, expected_code);
            assert_eq!(hits.load(Ordering::SeqCst), idx + 1, "must not retry {path}");
        }
    }

    #[tokio::test]
    async fn retry_exhaustion_returns_final_error_after_all_attempts() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let app = Router::new().route(
            "/always503",
            post(move || {
                let hits = hits_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::SERVICE_UNAVAILABLE, "still down").into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/always503", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });

        let mut round = Round::default();
        let err = stream_llm_once(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &test_endpoint(url),
            &json!({}),
            &fast_policy(),
            &CancellationToken::new(),
            &make_emit(Arc::new(Mutex::new(Vec::new()))),
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("should fail after exhausting retries");
        assert_eq!(err.code, "provider");
        assert!(err.message.contains("503"), "{}", err.message);
        assert_eq!(hits.load(Ordering::SeqCst), 3, "1 initial + 2 retries");
    }

    #[tokio::test]
    async fn connect_error_retries_and_returns_provider_error() {
        // Bind and immediately drop a listener to get an unused local port.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let events = Arc::new(Mutex::new(Vec::new()));
        let mut round = Round::default();
        let err = stream_llm_once(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &test_endpoint(format!("http://127.0.0.1:{port}/chat")),
            &json!({}),
            &fast_policy(),
            &CancellationToken::new(),
            &make_emit(events.clone()),
            0,
            &mut round,
            &mut dummy_guard(),
        )
        .await
        .err()
        .expect("closed port should fail");
        assert_eq!(err.code, "provider");
        let notices: Vec<_> = events
            .lock()
            .unwrap()
            .iter()
            .filter(|(ev, d)| ev == "turn.notice" && d["code"] == "provider_retry")
            .cloned()
            .collect();
        assert_eq!(notices.len(), 2, "expected 2 retry notices on connect error");
    }
}
