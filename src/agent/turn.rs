//! The chat turn (spec 05 §1): engine wake, round loop with fresh permission
//! checks, tool execution, and persistence as `messages.jsonl` records.
//! Generation safety (spec 04 §4): resolved budgets, the thinking-budget
//! watchdog, the loop guard, the output cap and repeated-tool-call blocking.

use super::history::{estimate_tokens, history_to_wire, sanitize_thinking_text, HistoryOpts};
use super::think_split::find_lone_close_tag;
use super::subagent;
use super::mentions::resolve_mentions;
use super::prompt::ForServers;
use super::{hooks, mcp, private, processes};
use super::stream::{build_provider_client, compute_telemetry, stream_llm_once, StreamEnd, StreamGuard, StreamPolicy};
use super::EmitFn;
use crate::inference::diagnostics::{Latency, RequestLog, RequestRecord};
use crate::inference::engine::{EngineState, LlamaEngine};
use crate::inference::generation::{anti_repeat, apply_guards, apply_to_payload, resolve, GenerationPolicy, ResolveInput, Resolved};
use crate::inference::providers::{endpoint_for, leaves_pc, Endpoint, ProviderError};
use crate::platform::credentials::CredentialStore;
use crate::library::checkpoints;
use crate::library::ids::new_ulid;
use crate::library::workspace;
use crate::library::schema::{GenerationMode, ModelRef};
use crate::library::{
    append_message, get_meta, read_messages, save_meta, truncate_messages, utc_now_iso,
    AssistantMessage, LoopInfo, MessageRecord, Round, SessionLocks, SessionMeta, StopReason,
    HookRun, ToolCallRecord, ToolStatus, UserMessage,
};
use crate::permissions::{ExecutionController, PermissionLevel};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::{get_model_by_id, load_config, ModelProfile};
use crate::profile::families::load_families;
use crate::tools::{build_approval_preview, dispatch_tool_with, find_tool_def, get_active_schemas, level_of};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Same tool with the same arguments this many times in one turn is a loop;
/// the next identical call is blocked (spec 04 §4.4 item 3).
const MAX_IDENTICAL_TOOL_CALLS: usize = 3;
/// Extra thinking tokens allowed past the engine-enforced budget before
/// Orchid steps in (the engine also writes its budget message).
const THINK_WATCHDOG_SLACK: u32 = 96;

/// What a turn does with the conversation (spec 06 §2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnMode {
    /// A new user message.
    #[default]
    Normal,
    /// Continue the last assistant message after a `max_tokens` or
    /// `thinking_budget` stop. No user message is added.
    Continue,
    /// Drop the last assistant message and answer the same user message
    /// again with stronger anti-repetition (after a `loop_guard` stop).
    RetryAntiRepeat,
}

/// The model that gets a call's result.
#[derive(Debug, Clone, Default)]
pub struct TurnModel {
    pub id: String,
    pub provider: String,
    /// Providers outside this PC that the result goes to: the model's own,
    /// and for a sub-agent also the main model's, which gets its answer.
    /// Empty: nothing leaves this PC (05 §5.1).
    pub sends_to: Vec<String>,
}

impl TurnModel {
    pub(super) fn new(paths: &RuntimePaths, model: &ModelProfile, main: Option<&TurnModel>) -> Self {
        let mut sends_to: Vec<String> = leaves_pc(paths, model).then(|| model.provider.clone()).into_iter().collect();
        for p in main.map(|m| m.sends_to.as_slice()).unwrap_or_default() {
            if !sends_to.contains(p) {
                sends_to.push(p.clone());
            }
        }
        Self { id: model.id.clone(), provider: model.provider.clone(), sends_to }
    }
}

/// Everything a turn needs, shared by its helpers.
pub struct TurnCtx<'a> {
    pub paths: &'a RuntimePaths,
    pub engine: &'a LlamaEngine,
    pub ctrl: &'a ExecutionController,
    pub locks: &'a SessionLocks,
    pub requests: &'a RequestLog,
    pub creds: &'a CredentialStore,
    pub mcp: &'a crate::mcp::Manager,
    pub processes: &'a crate::processes::Processes,
    pub session_id: &'a str,
    pub turn_id: String,
    pub mode: TurnMode,
    /// Claimed by the API with `ExecutionController::start_turn`.
    pub stop: CancellationToken,
    pub emit: EmitFn,
    /// Set when a `files_write` tool of this turn, or of one of its
    /// sub-agents, changed something (04 §4.4 item 3).
    pub wrote: Arc<AtomicBool>,
    /// Held for every change to this turn's checkpoint, which its sub-agents
    /// share: they run in parallel. `true` once the turn has closed it.
    pub checkpoint: Arc<Mutex<bool>>,
    /// Filled in once the turn knows its model.
    pub model: TurnModel,
    pub sub_agent: bool,
    /// The only groups a sub-agent may use. `None`: whatever the chat allows.
    pub groups: Option<std::collections::HashSet<String>>,
}

impl TurnCtx<'_> {
    pub(super) async fn send(&self, event: &str, data: Value) {
        (self.emit)(event.to_string(), data).await;
    }

    /// End a turn that failed before producing a message.
    async fn fail(&self, err: impl Into<ProviderError>) {
        let err = err.into();
        self.send(
            "turn.finished",
            json!({ "stop_reason": StopReason::Error, "message_id": null, "error": err.message, "error_code": err.code }),
        )
        .await;
        self.ctrl.end_turn(self.session_id);
    }

    /// Run `f` on the session's metadata under its lock, unless deleted.
    pub(super) async fn with_meta(&self, f: impl FnOnce(&mut SessionMeta)) {
        let lock = self.locks.lock_for(self.session_id);
        let _g = lock.lock().await;
        if self.locks.is_deleted(self.session_id) {
            return;
        }
        if let Ok(mut m) = get_meta(self.paths, self.session_id) {
            f(&mut m);
            let _ = save_meta(self.paths, &mut m);
        }
    }

    async fn append(&self, record: &MessageRecord) -> Result<(), String> {
        let lock = self.locks.lock_for(self.session_id);
        let _g = lock.lock().await;
        if self.locks.is_deleted(self.session_id) {
            return Err("Session was deleted".to_string());
        }
        append_message(self.paths, self.session_id, record).map_err(|e| e.to_string())
    }

    pub(super) async fn notice(&self, code: &str, message: &str, action: Option<&str>) {
        self.send("turn.notice", json!({ "level": "warn", "code": code, "message": message, "action": action })).await;
    }
}

/// Resolve the model profile for a session (its own, else the default).
fn session_model(paths: &RuntimePaths, meta: &SessionMeta, default_id: &str) -> Result<ModelProfile, String> {
    let model_id = if meta.model.model_id.is_empty() {
        default_id
    } else {
        &meta.model.model_id
    };
    if model_id.is_empty() {
        return Err("No model selected. Open Settings -> Models & Engine to add a GGUF model.".into());
    }
    match get_model_by_id(paths, model_id) {
        Ok(Some(m)) => Ok(m),
        Ok(None) => Err(format!("Model '{model_id}' not found in models.json.")),
        Err(e) => Err(format!("models.json error: {e}")),
    }
}

fn resolved_json(r: &Resolved, mode: TurnMode) -> Value {
    json!({
        "samplers": r.samplers,
        "max_tokens": r.max_tokens,
        "thinking_budget": r.thinking_budget,
        "effective_effort": r.effective_effort,
        "loop_guard": r.loop_guard,
        "loop_guard_on": r.loop_guard_on,
        "output_cleanup": !r.leak_markers.is_empty() || !r.leak_replies.is_empty(),
        "mode": format!("{mode:?}"),
    })
}

fn outcome_name(end: &StreamEnd) -> &'static str {
    match end {
        StreamEnd::Done => "done",
        StreamEnd::Length => "length",
        StreamEnd::Loop { .. } => "loop_guard",
        StreamEnd::ThinkingBudget => "thinking_budget",
        StreamEnd::Leak => "template_leak",
    }
}

/// The last turn's assistant message must be the last record (Continue and
/// Retry act on it).
fn last_assistant(records: &[MessageRecord]) -> Option<&AssistantMessage> {
    match records.last() {
        Some(MessageRecord::Assistant(a)) => Some(a),
        _ => None,
    }
}

pub async fn stream_chat_turn(mut ctx: TurnCtx<'_>, user_text: &str, mentions: &[String]) {
    let paths = ctx.paths;
    let cfg = match load_config(paths) {
        Ok(c) => c,
        Err(e) => return ctx.fail(format!("Config error: {e}")).await,
    };
    let meta = match get_meta(paths, ctx.session_id) {
        Ok(m) => m,
        Err(e) => return ctx.fail(format!("Session error: {e}")).await,
    };
    let model = match session_model(paths, &meta, &cfg.default_model_id) {
        Ok(m) => m,
        Err(e) => return ctx.fail(e).await,
    };
    ctx.model = TurnModel::new(paths, &model, None);
    let ctx = ctx;
    let ctx_len = if meta.model.ctx > 0 { meta.model.ctx } else { model.default_ctx };
    let ep = match endpoint_for(paths, &cfg, ctx.creds, &model) {
        Ok(ep) => ep,
        Err(e) => return ctx.fail(e).await,
    };

    // Continue / Retry act on the last assistant message: check before
    // touching the engine.
    let mut continues: Option<String> = None;
    if ctx.mode != TurnMode::Normal {
        let records = read_messages(paths, ctx.session_id).unwrap_or_default();
        let Some(last) = last_assistant(&records) else {
            return ctx.fail("Nothing to continue or retry: the last message is not an answer.".to_string()).await;
        };
        if ctx.mode == TurnMode::Continue {
            continues = Some(last.id.clone());
        } else {
            let keep = records.len() - 1;
            let lock = ctx.locks.lock_for(ctx.session_id);
            let _g = lock.lock().await;
            if let Err(e) = truncate_messages(paths, ctx.session_id, keep) {
                return ctx.fail(format!("Could not drop the looping answer: {e}")).await;
            }
        }
    }

    let stop = ctx.stop.clone();
    let turn_id = ctx.turn_id.clone();
    let mut rounds: Vec<Round> = Vec::new();
    let mut telemetry = Value::Null;
    let mut stop_reason = StopReason::Done;
    let mut servers_in_full = false;
    let mut user_saved = ctx.mode != TurnMode::Normal;
    let mut hook_runs: Vec<HookRun> = Vec::new();

    let result: Result<(), ProviderError> = async {
        // 1. Engine (local models only): wake or reload as needed.
        // Vision follows the model unless this chat chose (04 §2.4).
        let mut vision = crate::inference::vision::effective(paths, &cfg, &model, meta.model.vision);
        let vision_on = vision.on;
        let mut load_ms: Option<u64> = None;
        let st = ctx.engine.status();
        if ep.local && (st.state != EngineState::Ready
            || !ctx.engine.proc_alive()
            || st.model_id.as_deref() != Some(model.id.as_str())
            || st.ctx != ctx_len
            || st.vision != vision_on)
        {
            ctx.send("engine.status", json!({ "state": "loading", "model_id": model.id, "message": format!("Loading {}...", model.label) })).await;
            let t0 = Instant::now();
            if let Err(err) = ctx.engine.ensure_loaded(paths, &model.id, ctx_len, vision_on, Some(&stop)).await {
                if stop.is_cancelled() {
                    let _ = ctx.engine.unload().await;
                    return Err(err.into());
                }
                // A load that failed says why, with fixes (04 §2.3).
                return Err(ProviderError::new("engine", err));
            }
            load_ms = Some(t0.elapsed().as_millis() as u64);
            ctx.send("engine.status", json!(ctx.engine.status())).await;
        }
        if ep.local && vision.on && !ctx.engine.status().vision {
            vision.on = false;
            ctx.notice("vision_unavailable", "Vision unavailable: the projector did not load.", None).await;
        }

        // 2. Persist the user message (new turns only), then rebuild the
        // wire history from disk.
        if ctx.mode == TurnMode::Normal {
            let (_, _, notices) = resolve_mentions(paths, ctx.session_id, mentions, vision);
            for n in notices {
                ctx.notice("mention", &n, None).await;
            }
            let earlier = read_messages(paths, ctx.session_id).map_err(|e| e.to_string())?;
            ctx.append(&MessageRecord::User(UserMessage {
                id: new_ulid(),
                at: utc_now_iso(),
                text: user_text.trim().to_string(),
                mentions: mentions.to_vec(),
                processes_note: processes::note(&ctx, &earlier, false),
            }))
            .await?;
            user_saved = true;
            private::allow_mentioned(&ctx, mentions).await;
            hooks::chat_start(&ctx, &mut hook_runs, &stop).await;
        } else {
            processes::renew_note(&ctx).await;
        }
        // What one of the chat's processes writes meanwhile belongs to this
        // answer's changes, also when it only talks (05 §20.6).
        if !ctx.processes.running(ctx.session_id).is_empty() {
            let _ = checkpoint_before(&ctx, "run_command", &json!({})).await;
        }
        hooks::notice_unsettled(&ctx).await;

        let meta = get_meta(paths, ctx.session_id).map_err(|e| e.to_string())?;
        let records = read_messages(paths, ctx.session_id).map_err(|e| e.to_string())?;

        let families = load_families(paths);
        let custom = match (&meta.generation.mode, &meta.generation.custom) {
            (GenerationMode::Custom, Some(c)) => Some(c),
            _ => None,
        };
        let mut resolved = resolve(ResolveInput {
            families: &families,
            model: &model,
            effort: meta.model.effort.clone(),
            custom,
            ctx_len,
            // Clamped to the context left before every round (below).
            prompt_tokens_estimate: 0,
            local: ep.local,
            anthropic: ep.anthropic,
            policy: GenerationPolicy::from_config(&cfg),
        });
        apply_guards(&mut resolved, &cfg.guards);
        // The servers' tools, once for the whole turn: the system prompt is
        // built once too (05 §19).
        let servers = mcp::servers_of(paths, &meta, None);
        let offer = mcp::offer_of(paths, &cfg, &servers, ctx_len);
        servers_in_full = offer.schemas.iter().any(|s| s.pointer("/function/name").and_then(Value::as_str).is_some_and(|n| n.starts_with(crate::mcp::PREFIX)));
        let history_opts = HistoryOpts {
            servers: ForServers { block: offer.block, full_paths: servers.iter().any(|s| s.entry.local_files) },
            locked_in_plan: mcp::locked_in_plan(&servers),
            strip_thinking: cfg.guards.strip_thinking_history,
            think_open: resolved.think_open.clone(),
            think_close: resolved.think_close.clone(),
        };
        let mut wire = history_to_wire(paths, &meta, &records, vision, &history_opts);
        let max_tokens_cap = resolved.max_tokens;
        // Context used so far: the last round's prompt + completion tokens
        // from the server, plus what was appended since (estimated).
        let mut ctx_used: Option<u32> = None;
        let mut added_since: Vec<Value> = Vec::new();
        let mut nudges = 0usize;
        let mut step_nudges = 0usize;
        // A typed skill that isn't done without one certain call (05 §15).
        // Plan mode can't get that far.
        // Continue goes on with the message before it, and what was done for it.
        let asked = records.iter().rposition(|r| matches!(r, MessageRecord::User(_))).unwrap_or(0);
        let typed = match records.get(asked) {
            Some(MessageRecord::User(u)) if !meta.plan_mode => u.mentions.as_slice(),
            _ => &[],
        };
        let must_call = crate::profile::skills::typed_finish(paths, &meta, typed);
        // How the calls went that really started, or that the user declined.
        let outcomes = |rounds: &[Round], tool: &str| -> Vec<ToolStatus> {
            let earlier = records[asked..].iter().flat_map(|r| match r {
                MessageRecord::Assistant(a) => a.rounds.as_slice(),
                _ => &[],
            });
            let refused = |c: &ToolCallRecord| tool == "delegate" && c.agent_id.is_none() && matches!(c.status, ToolStatus::Error | ToolStatus::Blocked);
            earlier.chain(rounds).flat_map(|r| &r.tool_calls).filter(|c| c.name == tool && !refused(c)).map(|c| c.status).collect()
        };
        let mut skill_nudged = false;
        let mut hook_continues = 0usize;
        if ctx.mode == TurnMode::RetryAntiRepeat {
            resolved.samplers = anti_repeat(resolved.samplers);
        }
        // Continue: intentional single-turn prefill injection so an answer cut
        // inside its reasoning can resume as the answer; never re-sent on
        // subsequent normal turns (`history_to_wire` excludes thinking).
        if ctx.mode == TurnMode::Continue {
            if let Some(last_round) = last_assistant(&records).and_then(|a| a.rounds.last()) {
                if last_round.content.trim().is_empty() && !last_round.thinking.trim().is_empty() {
                    wire.push(json!({ "role": "assistant", "content": format!("{}{}{}", resolved.think_open, last_round.thinking.trim(), resolved.think_close) }));
                }
            }
        }
        // Cloud providers enforce their own budget; the watchdog guards the
        // local engine only.
        let think_limit = resolved.thinking_budget.filter(|_| ep.local).map(|b| {
            if cfg.thinking_budget_field.is_empty() { b } else { b + THINK_WATCHDOG_SLACK.max(b / 4) }
        });
        let http = build_provider_client(&cfg, ep.local, None)?;
        let stream_policy = StreamPolicy::from_config(&cfg, &ep);
        let mut identical_calls: HashMap<String, usize> = HashMap::new();
        // After an edit the same call can give another result. The writes
        // themselves keep their count: one repeated over and over is a loop.
        let recount = |calls: &mut HashMap<String, usize>| {
            if ctx.wrote.swap(false, Ordering::Relaxed) {
                calls.retain(|key, _| find_tool_def(paths, key.split('\u{0}').next().unwrap_or("")).is_some_and(|d| d.group == "files_write"));
            }
        };

        // 3. Round loop. The final allowed round runs without tools so the
        // model can say where it stopped (spec 05 §1).
        // 0 = no limit (05-agent §14): the turn runs until the model stops.
        let max_rounds = if cfg.limits.max_tool_rounds == 0 { usize::MAX } else { cfg.limits.max_tool_rounds };
        // Rounds that only update the task list don't count (Phase 7.7), up
        // to as many as the limit itself, so a list-only loop still ends.
        let free_cap = max_rounds;
        let mut free_rounds = 0usize;
        for round_idx in 0..=max_rounds.saturating_add(free_cap) {
            if stop.is_cancelled() {
                break;
            }
            let tools_allowed = round_idx - free_rounds < max_rounds;
            // Plan mode keeps the same list: templates render tools into the
            // prompt prefix, and changing it re-reads the whole prompt. A
            // locked tool called anyway is refused in authorize_tool.
            let active_tools = if tools_allowed {
                get_meta(paths, ctx.session_id)
                    .map(|m| get_active_schemas(&m.permissions, false, &cfg.limits, false))
                    .unwrap_or_default()
                    .into_iter()
                    .chain(offer.schemas.iter().cloned())
                    .collect()
            } else {
                Vec::new()
            };

            // Context per round (05 §1 item 6).
            let used = match ctx_used {
                Some(u) => u.saturating_add(estimate_tokens(&added_since, cfg.limits.image_tokens_estimate)),
                None => estimate_tokens(&wire, cfg.limits.image_tokens_estimate).saturating_add(estimate_tokens(&active_tools, 0)),
            };
            let room = ctx_len.saturating_sub(used).saturating_sub(256);
            if ctx_used.is_some() && room < cfg.limits.min_answer_tokens {
                stop_reason = StopReason::ContextFull;
                ctx.notice("context_full", "The context is full. Compact the chat to keep going.", Some("compact_continue")).await;
                break;
            }
            resolved.max_tokens = max_tokens_cap.map(|cap| cap.min(room.max(256)).max(1));

            let mut payload = Map::new();
            payload.insert("model".into(), json!(ep.model_name));
            payload.insert("messages".into(), Value::Array(wire.clone()));
            payload.insert("stream".into(), json!(true));
            payload.insert("stream_options".into(), json!({ "include_usage": true }));
            apply_to_payload(&resolved, &mut payload, ep.local, ctx_len, &cfg.thinking_budget_field);
            if ep.local {
                for (k, v) in &cfg.local_request_extra {
                    payload.insert(k.clone(), v.clone());
                }
            }
            if !active_tools.is_empty() {
                payload.insert("tools".into(), Value::Array(active_tools));
                payload.insert("tool_choice".into(), json!("auto"));
            }

            let used_tools_before = rounds.iter().any(|r| !r.tool_calls.is_empty());
            rounds.push(Round::default());
            let round = rounds.last_mut().expect("just pushed");
            ctx.send("turn.round_started", json!({ "round": round_idx, "max_tokens": resolved.max_tokens, "thinking_budget": resolved.thinking_budget })).await;

            let mut payload = Value::Object(payload);
            let mut guard = StreamGuard::for_round(&resolved, think_limit);
            let mut res = stream_llm_once(&http, &ep, &payload, &stream_policy, &stop, &ctx.emit, round_idx, round, &mut guard).await;
            log_request(&ctx, &ep, &model, round_idx, &payload, &resolved, &res, &guard, load_ms.take());

            // Reasoning past its budget: close it with a prefill and ask for
            // the answer, once (spec 04 §4.3).
            if matches!(res.as_ref().map(|r| &r.end), Ok(StreamEnd::ThinkingBudget)) && !stop.is_cancelled() {
                ctx.send("turn.notice", json!({ "level": "info", "code": "thinking_budget", "message": "Thinking budget reached: asking for the answer now." })).await;
                let mut msgs = payload["messages"].as_array().cloned().unwrap_or_default();
                msgs.push(json!({ "role": "assistant", "content": format!("{}{}{}", resolved.think_open, round.thinking.trim(), resolved.think_close) }));
                payload["messages"] = Value::Array(msgs);
                let mut guard2 = StreamGuard::for_round(&resolved, Some(THINK_WATCHDOG_SLACK));
                res = stream_llm_once(&http, &ep, &payload, &stream_policy, &stop, &ctx.emit, round_idx, round, &mut guard2).await;
                log_request(&ctx, &ep, &model, round_idx, &payload, &resolved, &res, &guard2, None);
            }
            let res = res?;

            // A stray `</think>` in the text (no opening tag this round) means
            // the model reasoned in plain text first: move that part to thinking.
            // A tag the answer only mentions stays in it (04 §4.3).
            if let Some(pos) = find_lone_close_tag(&round.content, "</think>") {
                let before = round.content[..pos].trim().to_string();
                let after = round.content[pos + "</think>".len()..].trim_start().to_string();
                if after.trim().is_empty() {
                    round.content = before;
                } else {
                    if !before.is_empty() {
                        if !round.thinking.is_empty() {
                            round.thinking.push_str("\n\n");
                        }
                        round.thinking.push_str(&before);
                    }
                    round.content = after;
                }
            }
            if res.usage.as_object().map(|m| !m.is_empty()).unwrap_or(false) {
                telemetry = compute_telemetry(&res.usage, res.elapsed, &model.id);
                // The stream keeps `{ usage, timings }` side by side.
                let p = res.usage["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
                let c = res.usage["usage"]["completion_tokens"].as_u64().unwrap_or(0);
                if p > 0 {
                    ctx_used = Some((p + c) as u32);
                    added_since.clear();
                }
            }

            match &res.end {
                StreamEnd::Loop { channel, hit } => {
                    round.loop_guard = Some(LoopInfo { channel: channel.to_string(), sample: hit.sample.clone(), repeats: hit.repeats });
                    stop_reason = StopReason::LoopGuard;
                    ctx.notice("loop_guard", "The model was repeating itself, so Orchid stopped it.", Some("retry_anti_repeat")).await;
                    break;
                }
                StreamEnd::Length => {
                    stop_reason = StopReason::MaxTokens;
                    ctx.notice("max_tokens", "The answer reached its length limit.", Some("continue")).await;
                    break;
                }
                StreamEnd::ThinkingBudget => {
                    stop_reason = StopReason::ThinkingBudget;
                    ctx.notice("thinking_budget", "The model kept thinking past its budget.", Some("continue")).await;
                    break;
                }
                StreamEnd::Leak => {
                    ctx.send("turn.notice", json!({ "level": "info", "code": "template_leak", "message": "The model started writing its own prompt format; Orchid cut that part off." })).await;
                }
                StreamEnd::Done => {}
            }

            // Some templates (seen with Qwen3.5 after a tool round) let the
            // model answer without closing its think block, so the server
            // files the whole answer as reasoning. Show it as the answer
            // rather than an empty reply.
            if res.tool_calls.is_empty()
                && !stop.is_cancelled()
                && res.end != StreamEnd::Leak
                && round.content.trim().is_empty()
                && !round.thinking.trim().is_empty()
            {
                round.content = std::mem::take(&mut round.thinking);
                round.promoted_thinking = true;
                ctx.send("turn.delta", json!({ "round": round_idx, "channel": "content", "text": round.content })).await;
            }
            let wire_content_for = |r: &Round| -> String {
                if !cfg.guards.strip_thinking_history {
                    return r.content.clone();
                }
                sanitize_thinking_text(&r.content, &resolved.think_open, &resolved.think_close)
            };
            // Open tasks: a text-only round mid-work gets one nudge (05 §1 item 8).
            if res.tool_calls.is_empty() && !stop.is_cancelled() && tools_allowed && nudges < cfg.limits.open_tasks_nudges {
                let open: Vec<String> = crate::library::tasks::read_tasks(paths, ctx.session_id)
                    .items
                    .iter()
                    .filter(|t| t.status == "in_progress" || t.status == "pending")
                    .map(|t| format!("\"{}\"", t.text))
                    .collect();
                if !open.is_empty() {
                    nudges += 1;
                    let nudge = crate::profile::defaults::text("prompts/continue-open-tasks.md").trim().replace("{open}", &open.join(", "));
                    let mut said = json!({ "role": "assistant", "content": wire_content_for(round) });
                    if !round.signed_thinking.is_empty() {
                        said[crate::inference::anthropic::SIGNED_THINKING] = Value::Array(round.signed_thinking.clone());
                    }
                    let asked = json!({ "role": "user", "content": nudge });
                    wire.push(said.clone());
                    wire.push(asked.clone());
                    added_since.push(said);
                    added_since.push(asked);
                    ctx.send("turn.notice", json!({ "level": "info", "code": "open_tasks", "message": "Tasks were still open, so Orchid asked the model to keep going." })).await;
                    continue;
                }
            }
            // Announced a step but didn't take it (or said nothing) after using
            // tools in this turn: one nudge (05 §1 item 9; live test 2026-12-10).
            if res.tool_calls.is_empty() && !stop.is_cancelled() && tools_allowed && step_nudges < cfg.limits.next_step_nudges {
                let used_tools = used_tools_before;
                let text = round.content.trim().to_string();
                let tail: String = text.chars().rev().take(240).collect::<Vec<_>>().into_iter().rev().collect();
                let announces = text.ends_with(':') || cfg.next_step_cues.iter().any(|c| tail.contains(c.as_str()));
                if used_tools && (text.is_empty() || (text.chars().count() < 600 && announces)) {
                    step_nudges += 1;
                    let nudge = crate::profile::defaults::text("prompts/continue-next-step.md").trim().to_string();
                    let said_text = if cfg.guards.strip_thinking_history {
                        wire_content_for(round)
                    } else {
                        text
                    };
                    let mut said = json!({ "role": "assistant", "content": said_text });
                    if !round.signed_thinking.is_empty() {
                        said[crate::inference::anthropic::SIGNED_THINKING] = Value::Array(round.signed_thinking.clone());
                    }
                    let asked = json!({ "role": "user", "content": nudge });
                    wire.push(said.clone());
                    wire.push(asked.clone());
                    added_since.push(said);
                    added_since.push(asked);
                    ctx.send("turn.notice", json!({ "level": "info", "code": "next_step", "message": "The model stopped before doing what it described, so Orchid asked it to carry on." })).await;
                    continue;
                }
            }
            let unfinished = must_call.as_ref().filter(|(_, tool)| outcomes(&rounds, tool).is_empty());
            if let (Some((name, tool)), true) = (unfinished, res.tool_calls.is_empty() && !stop.is_cancelled()) {
                if tools_allowed && !skill_nudged && cfg.limits.open_tasks_nudges > 0 {
                    skill_nudged = true;
                    let round = &rounds[round_idx];
                    let mut said = json!({ "role": "assistant", "content": wire_content_for(round) });
                    if !round.signed_thinking.is_empty() {
                        said[crate::inference::anthropic::SIGNED_THINKING] = Value::Array(round.signed_thinking.clone());
                    }
                    let nudge = crate::profile::defaults::text("prompts/skill-unfinished.md").trim().replace("{name}", name).replace("{tool}", tool);
                    for m in [said, json!({ "role": "user", "content": nudge })] {
                        wire.push(m.clone());
                        added_since.push(m);
                    }
                    ctx.send("turn.notice", json!({ "level": "info", "code": "skill_unfinished", "message": format!("The model stopped before finishing /{name}, so Orchid asked it to carry on.") })).await;
                    continue;
                }
                ctx.notice("skill_unfinished", &format!("/{name} was not finished: the model never got to its \"{tool}\" step."), None).await;
            }
            // Asked, but no call worked (a declined one is the user's answer).
            if let (Some((name, tool)), true) = (&must_call, res.tool_calls.is_empty() && !stop.is_cancelled()) {
                let made = outcomes(&rounds, tool);
                if !made.is_empty() && !made.iter().any(|s| matches!(s, ToolStatus::Done | ToolStatus::Declined)) {
                    ctx.notice("skill_unfinished", &format!("/{name} was not finished: its \"{tool}\" step failed every time."), None).await;
                }
            }
            // The user's checks at the end of an answer (05 §18).
            if res.tool_calls.is_empty() && !stop.is_cancelled() {
                // Without tools left it could fix nothing.
                let tools_next = round_idx + 1 - free_rounds < max_rounds;
                let again = tools_next && hook_continues < cfg.limits.hook_continues;
                let failed = hooks::turn_end(&ctx, !tools_allowed, again, &mut hook_runs, &stop).await;
                if let Some(text) = failed.filter(|_| !stop.is_cancelled()) {
                    hook_continues += 1;
                    let round = &rounds[round_idx];
                    let mut said = json!({ "role": "assistant", "content": wire_content_for(round) });
                    if !round.signed_thinking.is_empty() {
                        said[crate::inference::anthropic::SIGNED_THINKING] = Value::Array(round.signed_thinking.clone());
                    }
                    for m in [said, json!({ "role": "user", "content": text })] {
                        wire.push(m.clone());
                        added_since.push(m);
                    }
                    continue;
                }
            }
            let round = &rounds[round_idx];
            if res.tool_calls.is_empty() || stop.is_cancelled() {
                if !tools_allowed {
                    stop_reason = StopReason::MaxRounds;
                }
                // Work done, nudges spent, and still no closing words: say so
                // rather than leave a blank reply (live test, 2026-12-10).
                if !stop.is_cancelled() && used_tools_before && round.content.trim().is_empty() && round.thinking.trim().is_empty() {
                    ctx.send("turn.notice", json!({ "level": "info", "code": "no_answer", "message": "The model finished without a final answer. What it did is in the tool calls and the Changes panel." })).await;
                }
                break;
            }

            let mut call_msg = json!({ "role": "assistant", "content": wire_content_for(round), "tool_calls": res.tool_calls });
            if !round.signed_thinking.is_empty() {
                call_msg[crate::inference::anthropic::SIGNED_THINKING] = Value::Array(round.signed_thinking.clone());
            }
            added_since.push(call_msg.clone());
            wire.push(call_msg);
            // Authorize every call in order; ordinary tools run right away,
            // delegations run after (cloud ones in parallel, 05 §13).
            let mut slots: Vec<Option<ToolCallRecord>> = vec![None; res.tool_calls.len()];
            let mut delegations: Vec<(usize, ToolCallRecord, subagent::Plan)> = Vec::new();
            for (i, tc) in res.tool_calls.iter().enumerate() {
                if stop.is_cancelled() {
                    break;
                }
                let (real, args) = real_call(&ctx, tc);
                let key = format!("{real}\u{0}{args}");
                let seen = identical_calls.entry(key.clone()).or_insert(0);
                *seen += 1;
                if cfg.guards.repeat_call_block && *seen > MAX_IDENTICAL_TOOL_CALLS {
                    slots[i] = Some(blocked_repeat(&ctx, tc, round_idx, cfg.limits.background_max_wait_s).await);
                    continue;
                }
                let name = tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("");
                if name == "delegate" {
                    match authorize_delegate(&ctx, &model, &ep, tc, round_idx, &stop).await {
                        Ok((rec, plan)) => delegations.push((i, rec, plan)),
                        Err(rec) => slots[i] = Some(*rec),
                    }
                    continue;
                }
                match authorize_tool(&ctx, tc, round_idx, &stop).await {
                    Authorized::Finished(rec) => slots[i] = Some(rec),
                    Authorized::Ready(mut rec, def) => match &*def.name {
                        "list_models" => {
                            rec.output = subagent::list_models_output(&ctx, &model, &ep);
                            rec.status = ToolStatus::Done;
                            slots[i] = Some(complete_tool(&ctx, round_idx, rec, &stop).await);
                        }
                        "ask_user" => slots[i] = Some(ask_user(&ctx, rec, round_idx, &stop).await),
                        // Earlier in this turn (earlier turns: load_skill_tool).
                        "load_skill" if rounds.iter().flat_map(|r| &r.tool_calls).any(|c| c.name == "load_skill" && c.status == ToolStatus::Done && c.args == rec.args) => {
                            rec.status = ToolStatus::Done;
                            rec.output = format!("Already loaded earlier in this chat: skill {}.", rec.args["name"].as_str().unwrap_or(""));
                            slots[i] = Some(complete_tool(&ctx, round_idx, rec, &stop).await);
                        }
                        _ => {
                            let done = execute_tool(&ctx, rec, def, round_idx, &stop).await;
                            recount(&mut identical_calls);
                            if done.fresh {
                                identical_calls.remove(&key);
                            }
                            // It may have changed what the server's other
                            // calls return (04 §4.4 item 3).
                            if let Some(slug) = crate::mcp::tools::slug_of(&done.name).filter(|_| done.status == ToolStatus::Done) {
                                let same_server = crate::mcp::tools::prefix(slug);
                                identical_calls.retain(|k, _| *k == key || !k.starts_with(&same_server));
                            }
                            slots[i] = Some(done);
                        }
                    },
                }
            }
            if delegations.iter().any(|(_, _, p)| p.groups.iter().any(|g| g.starts_with(crate::mcp::GROUP))) {
                identical_calls.retain(|k, _| !k.starts_with(crate::mcp::PREFIX));
            }
            for (i, rec) in subagent::run_all(&ctx, &model, round_idx, delegations).await {
                slots[i] = Some(rec);
            }
            recount(&mut identical_calls);
            let images = view_images(paths, ctx.session_id, slots.iter_mut().flatten(), vision);
            for rec in slots.into_iter().flatten() {
                let tool_msg = json!({ "role": "tool", "tool_call_id": rec.call_id, "content": rec.output });
                added_since.push(tool_msg.clone());
                wire.push(tool_msg);
                rounds[round_idx].tool_calls.push(rec);
            }
            if !images.is_empty() {
                let shown = json!({ "role": "user", "content": images });
                added_since.push(shown.clone());
                wire.push(shown);
            }
            let only_tasks = rounds[round_idx].tool_calls.iter().all(|c| FREE_ROUND_TOOLS.contains(&c.name.as_str()));
            if only_tasks && !rounds[round_idx].tool_calls.is_empty() && free_rounds < free_cap {
                free_rounds += 1;
            }
        }
        Ok(())
    }
    .await;

    let cancelled = stop.is_cancelled();
    if cancelled && !user_saved {
        // Stopped while its model was loading: what the user wrote stays.
        let message = UserMessage { id: new_ulid(), at: utc_now_iso(), text: user_text.trim().to_string(), mentions: mentions.to_vec(), processes_note: None };
        user_saved = ctx.append(&MessageRecord::User(message)).await.is_ok();
    }
    // A user stop is a stop reason, not an error (spec 03 §5).
    let error = match &result {
        _ if cancelled => {
            stop_reason = StopReason::User;
            None
        }
        Err(e) => {
            stop_reason = StopReason::Error;
            Some(e.clone())
        }
        Ok(()) => None,
    };
    let error_code = error.as_ref().map(|e| e.code);
    let error = error.map(|e| match e.code {
        // Some providers refuse a tool's shape, or how many there are.
        "provider" if servers_in_full && e.message.contains("HTTP 400") => {
            format!("{} If the provider refuses the tools of your MCP servers, lower their share of the context (Settings → Agent), or switch on \"Never send in full\" for the server.", e.message)
        }
        _ => e.message,
    });

    // Fold this turn's file changes into its checkpoint and apply retention.
    let roots = checkpoints::turn_roots(paths, ctx.session_id, &turn_id);
    // A deleted chat gets no new checkpoints: they would make its folder again.
    let changes = {
        let mut closed = ctx.checkpoint.lock().unwrap_or_else(PoisonError::into_inner);
        *closed = true;
        if ctx.locks.is_deleted(ctx.session_id) {
            Vec::new()
        } else {
            checkpoints::finish_turn(paths, ctx.session_id, &turn_id, &roots, &checkpoints::ignored_in(&roots)).unwrap_or_default()
        }
    };
    let _ = checkpoints::prune(paths, ctx.session_id, cfg.limits.checkpoint_max_age_days, cfg.limits.checkpoint_max_mb.saturating_mul(1024 * 1024));

    let changed: Vec<Value> = changes.iter().map(|e| json!({ "root": e.root, "path": e.path, "status": e.status() })).collect();
    let mut finished = json!({ "stop_reason": stop_reason, "message_id": null, "error": error, "error_code": error_code, "changes": changed });
    if error_code == Some("engine") {
        finished["diagnosis"] = json!(ctx.engine.status().diagnosis);
        finished["model_id"] = json!(model.id);
    }
    // Saved even when it failed with no output, so the error survives a
    // reload; history rebuild skips that pair (05 §1 item 7).
    if user_saved {
        // A failure before any output is stored with no rounds (03 §5).
        if rounds.iter().all(|r| r.content.is_empty() && r.thinking.is_empty() && r.tool_calls.is_empty()) && error.is_some() {
            rounds.clear();
        }
        let record = AssistantMessage {
            id: new_ulid(),
            at: utc_now_iso(),
            turn_id,
            model: ModelRef { provider: model.provider.clone(), model_id: model.id.clone() },
            rounds,
            stop_reason,
            error: error.clone(),
            error_code: error_code.map(str::to_string),
            telemetry: if telemetry.is_null() { json!({}) } else { telemetry.clone() },
            migrated: false,
            continues,
            hooks: hook_runs,
        };
        if let Some(tot) = telemetry.get("total_ctx").and_then(|v| v.as_u64()) {
            ctx.with_meta(|m| m.usage.context_tokens = tot).await;
        }
        if !telemetry.is_null() {
            let used = get_meta(paths, ctx.session_id).map(|m| m.usage.context_tokens).unwrap_or(0);
            let mut usage = telemetry.clone();
            usage["context_tokens"] = json!(used);
            ctx.send("turn.usage", usage).await;
        }
        if ctx.append(&MessageRecord::Assistant(record.clone())).await.is_ok() {
            finished["message_id"] = json!(record.id);
        }
        finished["message"] = json!(MessageRecord::Assistant(record));
    }
    ctx.ctrl.end_turn(ctx.session_id);
    ctx.send("turn.finished", finished).await;
}

/// Snapshot what a tool may change before it runs (spec 05 §7). Returns
/// whether a checkpoint covers this call.
/// Off the async threads: it can walk and read the whole linked folder.
/// Whether the turn's checkpoint covers this call. `Err`: a file it would
/// change is there and can't be read, so there would be no way back.
pub(super) async fn checkpoint_before(ctx: &TurnCtx<'_>, name: &str, args: &Value) -> Result<bool, String> {
    let (paths, session_id, turn_id) = (ctx.paths.clone(), ctx.session_id.to_string(), ctx.turn_id.clone());
    let (name, args, open) = (name.to_string(), args.clone(), ctx.checkpoint.clone());
    tokio::task::spawn_blocking(move || {
        let closed = open.lock().unwrap_or_else(PoisonError::into_inner);
        // A sub-agent dropped at its time limit can get here late.
        if *closed { Ok(false) } else { checkpoint_call(&paths, &session_id, &turn_id, &name, &args) }
    })
    .await
    .unwrap_or(Ok(false))
}

fn checkpoint_call(paths: &RuntimePaths, session_id: &str, turn_id: &str, name: &str, args: &Value) -> Result<bool, String> {
    let roots = checkpoints::roots_for(paths, session_id);
    // Every path the tool may change is snapshotted first (05 §7).
    let snap = |rel: &str| -> Result<bool, String> {
        let Ok(meta) = get_meta(paths, session_id) else { return Ok(false) };
        let Ok(w) = workspace::resolve(paths, &meta, rel, false) else { return Ok(false) };
        let Some((root, dir)) = roots.iter().find(|(n, _)| n == w.root) else { return Ok(false) };
        match checkpoints::snapshot_file(paths, session_id, turn_id, root, dir, &w.abs) {
            Err(e) if crate::platform::in_use::is_in_use(&e) => Err(format!("{} Tell the user, or try again later.", crate::platform::in_use::message(&w.display()))),
            Err(e) if w.abs.is_file() && std::fs::File::open(&w.abs).is_err() => {
                Err(format!("{} can't be read ({e}), so a change to it couldn't be undone. Nothing was changed.", w.display()))
            }
            r => Ok(r.is_ok()),
        }
    };
    let arg = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match name {
        "write_file" | "edit_file" | "delete_file" => snap(&arg("path")),
        "move_file" => {
            let a = snap(&arg("from"))?;
            Ok(snap(&arg("to"))? && a)
        }
        "copy_file" => snap(&arg("to")),
        // The last one: a server that works with files here.
        "run_python" | "run_command" | crate::mcp::CALL => {
            let roots = checkpoints::turn_roots(paths, session_id, turn_id);
            Ok(checkpoints::snapshot_tree(paths, session_id, turn_id, &roots, &checkpoints::ignored_in(&roots)).is_ok())
        }
        _ => Ok(false),
    }
}

/// view_image (05 §7): the pixels go to the next round as a user message
/// (tool messages can't carry images on most APIs) and are never stored.
/// `can_see`: a cloud model, or a local one with Vision on.
pub(super) fn view_images<'a>(paths: &RuntimePaths, session_id: &str, recs: impl Iterator<Item = &'a mut ToolCallRecord>, vision: crate::inference::vision::Vision) -> Vec<Value> {
    let mut parts: Vec<Value> = Vec::new();
    for rec in recs {
        // Images an MCP server returned, saved in the chat (05 §19).
        if !rec.images.is_empty() && !vision.on {
            rec.output.push_str("\n[You can't see images in this chat.]");
        }
        for shown in rec.images.iter().filter(|_| vision.on) {
            let read = crate::tools::files::check_view_image(paths, session_id, shown).ok();
            if let Some((bytes, mime)) = read.and_then(|(_, abs, mime)| std::fs::read(&abs).ok().map(|b| (b, mime))) {
                image_parts(&mut parts, shown, &bytes, mime);
            }
        }
        if rec.name != "view_image" || rec.status != ToolStatus::Done {
            continue;
        }
        if !vision.on {
            let why = if vision.can_see {
                "Vision is off for this chat, so the model can't see images. The user can turn it on with /vision."
            } else {
                "This model can't see images. Describe what you need from the file in words, or ask the user to switch to a model that sees images."
            };
            rec.status = ToolStatus::Error;
            rec.output = format!("{why}{}", rec.hook_text);
            continue;
        }
        let rel = rec.args.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match crate::tools::files::check_view_image(paths, session_id, &rel)
            .and_then(|(shown, abs, mime)| std::fs::read(&abs).map(|b| (shown, b, mime)).map_err(|e| e.to_string()))
        {
            Ok((shown, bytes, mime)) => image_parts(&mut parts, &shown, &bytes, mime),
            Err(e) => {
                rec.status = ToolStatus::Error;
                rec.output = format!("{e}{}", rec.hook_text);
            }
        }
    }
    parts
}

fn image_parts(parts: &mut Vec<Value>, shown: &str, bytes: &[u8], mime: &str) {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    parts.push(json!({ "type": "text", "text": format!("Image {shown}:") }));
    parts.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{b64}") } }));
}

/// The tool a call means and its arguments, the same for the same call
/// however it was written.
fn real_call(ctx: &TurnCtx<'_>, tc: &Value) -> (String, String) {
    let of = |k: &str| tc.pointer(k).and_then(Value::as_str).unwrap_or("");
    let (name, raw) = (of("/function/name"), of("/function/arguments"));
    match serde_json::from_str(raw).ok().and_then(|args| mcp::meant(ctx, name, &args).ok().flatten()) {
        Some(m) => (m.name, m.args.to_string()),
        None => (name.to_string(), canonical_args(raw)),
    }
}

/// Arguments as compact JSON with sorted keys, so `{"a":1,"b":2}` and
/// `{ "b": 2, "a": 1 }` count as the same call.
fn canonical_args(raw: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .map(|v| v.to_string())
        .unwrap_or_else(|_| raw.trim().to_string())
}

/// The arguments' text, when writing `args` out would give another one.
fn kept_text(raw: &str, args: &Value) -> Option<String> {
    let written = args.to_string();
    (!raw.trim().is_empty() && written != raw).then(|| raw.to_string())
}

/// Tools whose rounds don't count toward the round limit: bookkeeping that
/// does no work of its own (05-agent §1 item 4).
const FREE_ROUND_TOOLS: &[&str] = &["update_tasks"];

/// The 4th identical call in a turn: not run, and the model is told why.
async fn blocked_repeat(ctx: &TurnCtx<'_>, tc: &Value, round_idx: usize, longest_wait: u64) -> ToolCallRecord {
    let raw_args = tc.pointer("/function/arguments").and_then(|v| v.as_str()).unwrap_or("{}");
    let name = tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
    let meant = mcp::meant(ctx, &name, &args).ok().flatten();
    let raw = serde_json::from_str::<Value>(raw_args).ok().and_then(|args| kept_text(raw_args, &args));
    let (name, args, called_as) = meant.map_or((name, args, None), |m| (m.name, m.args, m.called_as));
    let output = match &*name {
        processes::CHECK => format!("Blocked: {MAX_IDENTICAL_TOOL_CALLS} checks like this one brought nothing new. Wait for it in one call instead: wait_s (up to {longest_wait}), with wait_for if you know what it will print. Or go on with something else."),
        _ => format!("Blocked: this exact call already ran {MAX_IDENTICAL_TOOL_CALLS} times in this turn and its result will not change. Use the earlier results, or try something different."),
    };
    let rec = ToolCallRecord {
        call_id: tc.get("id").and_then(|v| v.as_str()).unwrap_or("call_0").to_string(),
        raw_args: if called_as.is_some() { Some(raw_args.to_string()) } else { raw },
        mcp: find_tool_def(ctx.paths, &name).and_then(|d| d.mcp).map(|t| t.record()),
        name,
        args,
        called_as,
        status: ToolStatus::Blocked,
        output,
        wire_extras: crate::inference::providers::tool_call_extras_of(tc),
        ..ToolCallRecord::default()
    };
    ctx.send("turn.tool_result", json!({ "round": round_idx, "call": rec })).await;
    rec
}

#[allow(clippy::too_many_arguments)]
fn log_request(
    ctx: &TurnCtx<'_>,
    ep: &Endpoint,
    model: &ModelProfile,
    round_idx: usize,
    payload: &Value,
    resolved: &Resolved,
    res: &Result<super::stream::LlmTurnResult, ProviderError>,
    guard: &StreamGuard,
    load_ms: Option<u64>,
) {
    let mut latency = Latency { load_ms, first_thinking_ms: guard.first_think_ms, first_answer_ms: guard.first_content_ms, ..Latency::default() };
    let outcome = match res {
        Ok(r) => {
            latency.absorb(&r.usage);
            outcome_name(&r.end).to_string()
        }
        Err(_) if ctx.stop.is_cancelled() => "user".to_string(),
        Err(e) => format!("{}: {}", e.code, e.message),
    };
    let mut logged_payload = payload.clone();
    crate::inference::anthropic::strip_private(&mut logged_payload);
    crate::inference::providers::fit_tool_call_extras(&mut logged_payload, &ep.tool_call_extras);
    ctx.requests.push(
        ctx.session_id,
        RequestRecord {
            at: utc_now_iso(),
            turn_id: ctx.turn_id.clone(),
            round: round_idx,
            provider: ep.provider_id.clone(),
            model_id: model.id.clone(),
            payload: logged_payload,
            resolved: resolved_json(resolved, ctx.mode),
            outcome,
            latency,
        },
    );
}

/// Result of the permission step of a tool call.
pub(super) enum Authorized {
    /// Allowed (and approved if needed): run it.
    Ready(ToolCallRecord, crate::tools::ToolDef),
    /// Blocked, declined or cancelled: this record is final.
    Finished(ToolCallRecord),
}

/// A tool ran: the user's `after_tool` hooks, then its final record.
pub(super) async fn complete_tool(ctx: &TurnCtx<'_>, round_idx: usize, mut rec: ToolCallRecord, stop: &CancellationToken) -> ToolCallRecord {
    hooks::after_tool(ctx, &mut rec, stop).await;
    finish_tool(ctx, round_idx, rec).await
}

/// Send the tool's final record to the UI and return it.
pub(super) async fn finish_tool(ctx: &TurnCtx<'_>, round_idx: usize, mut rec: ToolCallRecord) -> ToolCallRecord {
    if matches!(rec.status, ToolStatus::Done | ToolStatus::Error | ToolStatus::Timeout) {
        rec.output.push_str(&rec.hook_text);
    }
    ctx.send("turn.tool_result", json!({ "round": round_idx, "call": rec })).await;
    rec
}

fn group_level(ctx: &TurnCtx<'_>, group: &str) -> PermissionLevel {
    get_meta(ctx.paths, ctx.session_id)
        .map(|m| level_of(ctx.paths, &m, group, m.plan_mode))
        .unwrap_or(PermissionLevel::Off)
}

/// Remove any of `trailers` from the end of every string in the arguments.
fn strip_trailers(v: &mut Value, trailers: &[String]) {
    match v {
        Value::String(t) => {
            for tr in trailers.iter().filter(|t| !t.is_empty()) {
                let trimmed = t.trim_end();
                if let Some(rest) = trimmed.strip_suffix(tr.as_str()) {
                    *t = rest.trim_end().to_string();
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| strip_trailers(x, trailers)),
        Value::Object(o) => o.values_mut().for_each(|x| strip_trailers(x, trailers)),
        _ => {}
    }
}

/// Some string in the arguments holds one of `markers`.
fn has_markup(v: &Value, markers: &[String]) -> bool {
    match v {
        Value::String(t) => markers.iter().any(|m| !m.is_empty() && t.contains(m.as_str())),
        Value::Array(a) => a.iter().any(|x| has_markup(x, markers)),
        Value::Object(o) => o.values().any(|x| has_markup(x, markers)),
        _ => false,
    }
}

/// With `guards.ask_on_installs`, a `run_command` / `run_python` call flagged
/// as installing or downloading asks even when its group is `auto`
/// (05-agent §5, decision 0038).
fn asks_for_install(ctx: &TurnCtx<'_>, rec: &ToolCallRecord) -> bool {
    load_config(ctx.paths).unwrap_or_default().guards.ask_on_installs && crate::tools::exec_web::installs_flagged(ctx.paths, &rec.name, &rec.args)
}

/// Permission step: fresh level check, and an approval card when the level
/// is `ask`, or when something in the call asks whatever the level is.
pub(super) async fn authorize_tool(ctx: &TurnCtx<'_>, tc: &Value, round_idx: usize, stop: &CancellationToken) -> Authorized {
    let checked = match check_tool(ctx, tc, round_idx).await {
        Ok(c) => c,
        Err(rec) => return Authorized::Finished(*rec),
    };
    let checked = match pass_hooks(ctx, checked, round_idx, stop).await {
        Ok(c) => c,
        Err(rec) => return Authorized::Finished(*rec),
    };
    // A server elsewhere opens no file here.
    let elsewhere = checked.def.mcp.as_ref().is_some_and(|t| !t.server.on_this_pc());
    let private = match processes::output_for(ctx, &checked.rec) {
        _ if elsewhere => None,
        // What it returns was printed by that command (05 §20.2).
        Some((command, to)) => private::ask_for(ctx, "run_command", &json!({ "command": command }), &to, stop).await,
        None => private::ask_for(ctx, &checked.rec.name, &checked.rec.args, &ctx.model.sends_to, stop).await,
    };
    let force_ask = asks_for_install(ctx, &checked.rec);
    let answer = approve_tool(ctx, checked, round_idx, stop, Card { force_ask, private, ..Card::default() }).await;
    if let Authorized::Ready(rec, _) = &answer {
        if rec.carded && processes::is_about_one(&rec.name) {
            processes::allowed(ctx, rec);
        }
    }
    answer
}

/// What a call's approval card is about, beyond the call itself.
#[derive(Default)]
struct Card {
    /// Shown even on `auto` (e.g. a first cloud delegation).
    force_ask: bool,
    /// Private files a cloud model would see: these always ask.
    private: Option<private::Ask>,
    /// More fields for the preview.
    preview: Option<Value>,
}

/// A call whose arguments are readable and whose group is not off.
struct Checked {
    rec: ToolCallRecord,
    def: crate::tools::ToolDef,
    level: PermissionLevel,
}

/// The part of the permission step that needs no card. `Err`: refused.
async fn check_tool(ctx: &TurnCtx<'_>, tc: &Value, round_idx: usize) -> Result<Checked, Box<ToolCallRecord>> {
    let call_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("call_0").to_string();
    let name = tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let raw_args = tc.pointer("/function/arguments").and_then(|v| v.as_str()).unwrap_or("{}");
    let parsed: Result<Value, String> = if raw_args.trim().is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_str(raw_args).map_err(|e| e.to_string())
    };
    let cfg = load_config(ctx.paths).unwrap_or_default();
    // Some tool-call parsers leave the format's closing tag on a value
    // ("@/brand.docx</parameter>"; live test, 2026-12-10): drop it.
    let mut args = parsed.clone().unwrap_or_else(|_| json!({}));
    if cfg.guards.output_cleanup {
        strip_trailers(&mut args, &cfg.call_arg_trailers);
    }
    let mut clean = parsed.as_ref().ok().filter(|p| **p == args).and_then(|p| kept_text(raw_args, p));
    // A server's tool, also when it was called through `mcp_call`: from here
    // on the call is the real tool's.
    let (mut name, mut called_as, mut refused) = (name, None, None);
    match mcp::meant(ctx, &name, &args) {
        Ok(None) => {}
        Ok(Some(m)) => {
            if m.called_as.is_some() {
                clean = Some(if parsed.as_ref().is_ok_and(|p| *p == args) { raw_args.to_string() } else { args.to_string() });
            }
            (name, args, called_as) = (m.name, m.args, m.called_as);
        }
        Err(why) => refused = Some(why),
    }
    let def = find_tool_def(ctx.paths, &name);
    let group = def.as_ref().map(|d| d.group.clone()).unwrap_or("unknown".into());
    let mut rec = ToolCallRecord {
        call_id: call_id.clone(),
        name: name.clone(),
        // Cleaned arguments go back to the model clean.
        raw_args: clean,
        args: args.clone(),
        called_as,
        mcp: def.as_ref().and_then(|d| d.mcp.as_ref()).map(|t| t.record()),
        status: ToolStatus::Blocked,
        output: String::new(),
        wire_extras: crate::inference::providers::tool_call_extras_of(tc),
        ..ToolCallRecord::default()
    };

    // Arguments that aren't JSON: say why, so the model can fix the call.
    if let Err(e) = &parsed {
        rec.status = ToolStatus::Error;
        rec.output = format!("The arguments for {name} were not valid JSON ({e}). Call it again with valid JSON arguments.");
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    }
    // Tool-call markup inside the arguments: several calls written into one
    // (seen live: a garbled PowerShell line was run). Refuse it.
    if cfg.guards.output_cleanup && has_markup(&args, &cfg.call_markup_markers) {
        rec.status = ToolStatus::Error;
        rec.output = format!("The arguments for {name} contain tool-call markup (several calls written into one), so it was not run. Make one call per tool, each with plain arguments.");
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    }

    if let Some(why) = refused {
        (rec.status, rec.output) = (ToolStatus::Error, why);
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    }
    // A sub-agent has its own list, shorter than the chat's.
    if let Some(groups) = &ctx.groups {
        let has_servers = || groups.iter().any(|g| g.starts_with(crate::mcp::GROUP));
        // One of its servers, whose tool changed or is gone: said below.
        let its_own = || def.is_none() && mcp::group_of(ctx.paths, &name).is_some_and(|g| groups.contains(&g));
        if !groups.contains(&*group) && !(name == crate::mcp::DESCRIBE && has_servers()) && !its_own() {
            rec.output = format!("Blocked: '{name}' is not among this sub-agent's tools.");
            return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
        }
    }
    // Nor can it leave anything running (05 §20.1).
    if ctx.sub_agent && processes::handles(&name, &args) {
        rec.output = "Blocked: a sub-agent can't start or read background processes. Run the command without background.".into();
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    }
    let level = group_level(ctx, &group);
    let meta = get_meta(ctx.paths, ctx.session_id).ok();
    let locks = |d: &crate::tools::ToolDef, m: &SessionMeta| match &d.mcp {
        Some(t) => t.server.level_in(m, false) != PermissionLevel::Off && !t.server.in_plan,
        None => crate::permissions::PLAN_LOCKED_GROUPS.contains(&&*d.group),
    };
    let plan_locked = meta.as_ref().is_some_and(|m| m.plan_mode && def.as_ref().is_some_and(|d| locks(d, m)));
    if def.is_none() && name.starts_with(crate::mcp::PREFIX) {
        rec.output = mcp::why_not(ctx, &name);
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    }
    let off = |d: &crate::tools::ToolDef| level == PermissionLevel::Off || d.mcp.as_ref().is_some_and(|t| t.mode == crate::mcp::Mode::Off);
    let Some(def) = def.filter(|d| !off(d)) else {
        rec.output = if plan_locked {
            format!("Plan mode is on, so {name} can't run. Describe this step in the plan instead; it can run after the user leaves Plan mode.")
        } else {
            format!("Blocked: tool '{name}' is OFF in current permissions.")
        };
        return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
    };
    if let Some(t) = &def.mcp {
        if let Some(why) = mcp::blocked_offline(ctx.paths, t).or_else(|| mcp::missing(ctx, t, &rec.args)) {
            (rec.status, rec.output) = (ToolStatus::Error, why);
            return Err(Box::new(finish_tool(ctx, round_idx, rec).await));
        }
    }
    Ok(Checked { rec, def, level })
}

/// The user's `before_tool` hooks. `Err`: one of them blocked the call.
async fn pass_hooks(ctx: &TurnCtx<'_>, mut checked: Checked, round_idx: usize, stop: &CancellationToken) -> Result<Checked, Box<ToolCallRecord>> {
    let Err(why) = hooks::before_tool(ctx, &mut checked.rec, stop).await else {
        // They can take a while: Plan mode or a permission may have changed.
        checked.level = group_level(ctx, &checked.def.group);
        if checked.level != PermissionLevel::Off {
            return Ok(checked);
        }
        checked.rec.output = "Permission revoked.".into();
        return Err(Box::new(finish_tool(ctx, round_idx, checked.rec).await));
    };
    let mut rec = checked.rec;
    (rec.status, rec.output) = if stop.is_cancelled() { (ToolStatus::Cancelled, "Cancelled by user.".into()) } else { (ToolStatus::Blocked, why) };
    Err(Box::new(finish_tool(ctx, round_idx, rec).await))
}

/// The approval card, when one is due.
async fn approve_tool(ctx: &TurnCtx<'_>, checked: Checked, round_idx: usize, stop: &CancellationToken, about: Card) -> Authorized {
    let Card { force_ask, private, preview } = about;
    let Checked { mut rec, def, level } = checked;
    let server = def.mcp.clone().map(|t| (mcp::asks(ctx, &t), t));
    let force_ask = force_ask || private.is_some() || server.as_ref().is_some_and(|(a, _)| a.force);
    let (name, args, call_id, group) = (rec.name.clone(), rec.args.clone(), rec.call_id.clone(), def.group.clone());
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let cancelled = |mut rec: ToolCallRecord| async move {
        rec.status = ToolStatus::Cancelled;
        rec.output = "Cancelled by user.".to_string();
        Authorized::Finished(finish_tool(ctx, round_idx, rec).await)
    };
    // Stop came while the checks before this ran.
    if stop.is_cancelled() {
        return cancelled(rec).await;
    }

    // Always-allowed commands (05 §5, decision 0046): only on `ask`, only
    // for the command that would run, and never when something else asks.
    let background = processes::in_background(&name, &args);
    if level == PermissionLevel::Ask && !force_ask && name == "run_command" {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        let folder = crate::tools::exec_web::allow_list::chat_folder(ctx.paths, ctx.session_id);
        if let Some(entry) = crate::tools::exec_web::allow_list::allowed_by(Some(ctx.paths), &cfg.always_allowed_commands, &folder, command, background) {
            rec.allowed_by = Some(entry);
            return Authorized::Ready(rec, def);
        }
    }

    let allowed_here = server.as_ref().is_some_and(|(a, _)| a.allowed) || processes::is_about_one(&name);
    if (level == PermissionLevel::Ask && !allowed_here) || force_ask {
        let handle = ctx.ctrl.create_approval(ctx.session_id, &group);
        if name == "run_command" {
            ctx.ctrl.set_approval_command(&handle.approval_id, args.get("command").and_then(|v| v.as_str()).unwrap_or(""), background);
        }
        let approval_id = handle.approval_id.clone();
        let mut card = build_approval_preview(ctx.paths, ctx.session_id, &name, &args);
        if let Some(ask) = &private {
            ctx.ctrl.set_approval_in_chat(&approval_id, &ask.offers);
        }
        // Not on a card that is also about a private file, nor for a tool
        // that always asks: it would promise what doesn't hold.
        let can_allow = server.as_ref().is_some_and(|(_, t)| private.is_none() && level == PermissionLevel::Ask && t.mode == crate::mcp::Mode::On);
        if can_allow {
            ctx.ctrl.set_approval_in_chat(&approval_id, &["tool"]);
        }
        let about_server = server.as_ref().map(|(a, t)| mcp::preview(t, &args, a, can_allow));
        for more in preview.into_iter().chain(about_server).chain(private.as_ref().map(|a| a.preview(ctx))) {
            crate::profile::defaults::merge_json(&mut card, more);
        }
        ctx.send(
            "turn.approval_required",
            json!({
                "round": round_idx,
                "approval_id": approval_id,
                "call_id": call_id,
                "name": name,
                "args": args,
                "preview": card,
                "is_subprocess": def.is_subprocess,
            }),
        )
        .await;
        // Stop also ends a card made just after it.
        let approved = tokio::select! {
            _ = stop.cancelled() => false,
            a = handle.rx => a.unwrap_or(false),
        };
        let in_chat = ctx.ctrl.pop_approval(&approval_id);
        if stop.is_cancelled() {
            return cancelled(rec).await;
        }
        if !approved {
            rec.status = ToolStatus::Declined;
            rec.output = "The user declined this action. Don't try it again unless they ask.".to_string();
            return Authorized::Finished(finish_tool(ctx, round_idx, rec).await);
        }
        rec.carded = true;
        if let Some((_, t)) = &server {
            mcp::approved(ctx, t, in_chat.as_deref() == Some("tool")).await;
        }
        if let (Some(ask), Some(what)) = (&private, in_chat) {
            ask.remember(ctx, &what).await;
        }
    }
    Authorized::Ready(rec, def)
}

/// `delegate`: a call that can't run, or has nothing to review, is refused
/// before any card; the card then names what will be sent, and exactly that
/// is sent (05 §13).
async fn authorize_delegate(
    ctx: &TurnCtx<'_>,
    model: &ModelProfile,
    ep: &Endpoint,
    tc: &Value,
    round_idx: usize,
    stop: &CancellationToken,
) -> Result<(ToolCallRecord, subagent::Plan), Box<ToolCallRecord>> {
    let refused = |mut rec: ToolCallRecord, why: String| async move {
        rec.status = if stop.is_cancelled() { ToolStatus::Cancelled } else { ToolStatus::Error };
        rec.output = why;
        Err(Box::new(finish_tool(ctx, round_idx, rec).await))
    };
    let checked = check_tool(ctx, tc, round_idx).await?;
    let mut checked = pass_hooks(ctx, checked, round_idx, stop).await?;
    let changes = match subagent::prepare(ctx, model, ep, &checked.rec.args, stop).await {
        Ok(c) => c,
        Err(e) => return refused(checked.rec, e).await,
    };
    // Read again: building the diff can take a while.
    checked.level = group_level(ctx, &checked.def.group);
    if checked.level == PermissionLevel::Off {
        return refused(checked.rec, "Permission revoked.".into()).await;
    }
    let force_ask = subagent::needs_cloud_confirmation(ctx, &checked.rec.args);
    let preview = changes.as_ref().map(|c| json!({ "changes": c.preview() }));
    let private = private::ask_for(ctx, "delegate", &checked.rec.args, &subagent::sends_to(ctx, &checked.rec.args), stop).await;
    match approve_tool(ctx, checked, round_idx, stop, Card { force_ask, private, preview }).await {
        Authorized::Finished(rec) => Err(Box::new(rec)),
        // Checked again: a setting may have changed while the card waited.
        Authorized::Ready(rec, _) => match subagent::plan(ctx, model, ep, &rec.args) {
            Ok(mut plan) => {
                if force_ask {
                    subagent::remember_cloud_confirmation(ctx, &plan).await;
                }
                plan.changes = changes;
                Ok((rec, plan))
            }
            Err(e) => refused(rec, e).await,
        },
    }
}

/// `ask_user` (05 §16): show the card and wait, with no time limit, for the
/// answers or Stop.
async fn ask_user(ctx: &TurnCtx<'_>, mut rec: ToolCallRecord, round_idx: usize, stop: &CancellationToken) -> ToolCallRecord {
    let questions = match super::questions::validate(&rec.args) {
        Ok(q) => q,
        Err(e) => {
            rec.status = ToolStatus::Error;
            rec.output = format!("{e} Fix the call and ask again.");
            return finish_tool(ctx, round_idx, rec).await;
        }
    };
    let handle = ctx.ctrl.create_question(ctx.session_id, questions.clone());
    let question_id = handle.question_id.clone();
    ctx.send("turn.question", json!({ "round": round_idx, "question_id": question_id, "call_id": rec.call_id, "questions": questions })).await;
    let answer = tokio::select! {
        _ = stop.cancelled() => None,
        a = handle.rx => a.ok(),
    };
    ctx.ctrl.pop_question(&question_id);
    match answer {
        Some(text) => {
            rec.status = ToolStatus::Done;
            rec.output = text;
            return complete_tool(ctx, round_idx, rec, stop).await;
        }
        None => {
            rec.status = ToolStatus::Cancelled;
            rec.output = "Cancelled by user.".to_string();
        }
    }
    finish_tool(ctx, round_idx, rec).await
}

/// Run an authorized tool: checkpoint, dispatch, record.
pub(super) async fn execute_tool(ctx: &TurnCtx<'_>, mut rec: ToolCallRecord, def: crate::tools::ToolDef, round_idx: usize, stop: &CancellationToken) -> ToolCallRecord {
    let (name, args) = (rec.name.clone(), rec.args.clone());
    if def.is_subprocess {
        let mut ev = json!({ "round": round_idx, "call_id": rec.call_id, "name": name, "args": args, "started_at": utc_now_iso() });
        if let Some(entry) = &rec.allowed_by {
            ev["allowed_by"] = json!(entry);
        }
        ctx.send("turn.tool_running", ev).await;
    }
    if let Some(t) = &def.mcp {
        return match mcp::run(ctx, &mut rec, t, round_idx, stop).await {
            true => complete_tool(ctx, round_idx, rec, stop).await,
            false => finish_tool(ctx, round_idx, rec).await,
        };
    }
    if name == crate::mcp::DESCRIBE {
        (rec.status, rec.output) = match mcp::describe(ctx, &args) {
            Ok(text) => (ToolStatus::Done, text),
            Err(why) => (ToolStatus::Error, why),
        };
        return complete_tool(ctx, round_idx, rec, stop).await;
    }
    // Re-check after the approval wait: Plan mode or a revoked group wins.
    let ran = !stop.is_cancelled() && group_level(ctx, &def.group) != PermissionLevel::Off;
    let result = if !ran {
        json!({ "error": true, "output": "Permission revoked." })
    } else {
        match checkpoint_before(ctx, &name, &args).await {
            Ok(covered) => rec.checkpoint = covered.then(|| ctx.turn_id.clone()),
            Err(why) => {
                (rec.status, rec.output) = (ToolStatus::Error, why);
                return complete_tool(ctx, round_idx, rec, stop).await;
            }
        }
        if processes::handles(&name, &args) {
            processes::run(ctx, &mut rec, stop).await;
            return complete_tool(ctx, round_idx, rec, stop).await;
        }
        let closed: Option<Arc<dyn crate::tools::files::Closed>> = if name == "search_files" { Some(Arc::new(private::ClosedFiles::of(ctx))) } else { None };
        dispatch_tool_with(ctx.paths, ctx.session_id, &name, &args, ctx.ctrl, closed).await
    };
    rec.status = if stop.is_cancelled() {
        ToolStatus::Cancelled
    } else if result.get("timed_out").and_then(|v| v.as_bool()).unwrap_or(false) {
        ToolStatus::Timeout
    } else if result.get("error").and_then(|v| v.as_bool()).unwrap_or(false) {
        ToolStatus::Error
    } else {
        ToolStatus::Done
    };
    rec.output = result.get("output").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if ctx.sub_agent && rec.status == ToolStatus::Timeout {
        rec.output = rec.output.replacen(crate::tools::exec_web::RUN_IT_IN_THE_BACKGROUND, "", 1);
    }
    if let Some(tasks) = result.get("tasks") {
        ctx.send("tasks.updated", json!({ "tasks": tasks })).await;
    }
    rec.exit_code = result.get("exit_code").and_then(|v| v.as_i64());
    rec.artifacts_changed = result.get("artifacts_changed").and_then(|v| v.as_bool()).unwrap_or(false);
    if def.group == "files_write" && rec.artifacts_changed {
        ctx.wrote.store(true, Ordering::Relaxed);
    }
    if ran {
        return complete_tool(ctx, round_idx, rec, stop).await;
    }
    finish_tool(ctx, round_idx, rec).await
}

