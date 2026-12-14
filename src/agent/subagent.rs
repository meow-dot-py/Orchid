//! Sub-agents (spec 05 §13, decision 0019): `list_models` and `delegate`.
//!
//! A sub-agent starts fresh: its own system prompt, the task and attached
//! files, no main conversation. Its tools are the requested groups that the
//! main session allows right now, never `agents`. Engine rule: while the
//! main model is local, a local sub-agent must use the loaded model and runs
//! while the main model waits; a cloud main may lend the engine to one local
//! sub-agent. Cloud sub-agents run in parallel.

use super::stream::{build_provider_client, stream_llm_once, StreamEnd, StreamGuard, StreamPolicy};
use super::turn::{authorize_tool, execute_tool, finish_tool, view_images, Authorized, TurnCtx, TurnMode};
use super::EmitFn;
use crate::inference::generation::{apply_to_payload, resolve, ResolveInput};
use crate::inference::providers::{endpoint_for, is_cloud, leaves_pc, load_providers, Endpoint};
use crate::inference::Effort;
use crate::library::ids::new_ulid;
use crate::library::schema::ModelRef;
use crate::library::{
    get_meta, save_meta, session_root, utc_now_iso, workspace, AssistantMessage, LoopInfo, MessageRecord, Round,
    StopReason, ToolCallRecord, ToolStatus, UserMessage,
};
use crate::permissions::{effective_permission, PermissionLevel};
use crate::profile::config::{get_model_by_id, load_config, load_models, ModelProfile};
use crate::profile::defaults;
use crate::profile::families::load_families;
use crate::tools::{find_tool_def, get_active_schemas};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// Groups a sub-agent gets when `tools` is omitted: read-only.
const DEFAULT_TOOLS: &[&str] = &["calc", "files_read"];
/// Per attached file, in chars.
const FILE_MAX_CHARS: usize = 20_000;
/// Session extra field: providers this session confirmed for delegation.
const CONFIRMED_KEY: &str = "cloud_confirmed_providers";

/// A validated `delegate` call, ready to run.
pub(super) struct Plan {
    pub(super) target: ModelProfile,
    pub(super) task: String,
    pub(super) effort: Effort,
    pub(super) instructions: String,
    pub(super) groups: HashSet<String>,
    pub(super) files: Vec<String>,
    pub(super) cloud: bool,
}

fn target_of(tc_or_args: &Value) -> String {
    let args = match tc_or_args.pointer("/function/arguments").and_then(|v| v.as_str()) {
        Some(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
        None => tc_or_args.clone(),
    };
    args.get("model_id").and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn confirmed_providers(ctx: &TurnCtx<'_>) -> Vec<String> {
    get_meta(ctx.paths, ctx.session_id)
        .ok()
        .and_then(|m| m.extra.get(CONFIRMED_KEY).cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// A delegation to a cloud provider other than the session's own, not yet
/// confirmed in this session, asks once even when `agents` is `auto`.
pub(super) fn needs_cloud_confirmation(ctx: &TurnCtx<'_>, tc: &Value) -> bool {
    // Settings → General can turn the confirmation off (decision 0027).
    if !crate::profile::config::load_config(ctx.paths).map(|c| c.confirm_cloud).unwrap_or(true) {
        return false;
    }
    let Ok(Some(target)) = get_model_by_id(ctx.paths, &target_of(tc)) else { return false };
    if !leaves_pc(ctx.paths, &target) {
        return false;
    }
    let meta = get_meta(ctx.paths, ctx.session_id).ok();
    let own = meta.as_ref().is_some_and(|m| m.model.provider == target.provider && m.cloud_confirmed);
    !own && !confirmed_providers(ctx).contains(&target.provider)
}

pub(super) async fn remember_cloud_confirmation(ctx: &TurnCtx<'_>, plan: &Plan) {
    if !plan.cloud {
        return;
    }
    let mut list = confirmed_providers(ctx);
    if !list.contains(&plan.target.provider) {
        list.push(plan.target.provider.clone());
    }
    let lock = ctx.locks.lock_for(ctx.session_id);
    let _g = lock.lock().await;
    if let Ok(mut m) = get_meta(ctx.paths, ctx.session_id) {
        m.extra.insert(CONFIRMED_KEY.to_string(), json!(list));
        let _ = save_meta(ctx.paths, &mut m);
    }
}

/// Whether `target` can run as a sub-agent now, and why not.
fn availability(ctx: &TurnCtx<'_>, main: &ModelProfile, main_ep: &Endpoint, target: &ModelProfile) -> Result<(), String> {
    let cfg = load_config(ctx.paths).map_err(|e| e.to_string())?;
    if is_cloud(target) {
        let provider = load_providers(ctx.paths).ok().and_then(|f| f.providers.into_iter().find(|p| p.id == target.provider));
        let Some(provider) = provider else {
            return Err(format!("Provider '{}' is not configured.", target.provider));
        };
        if cfg.offline && !provider.on_this_pc {
            return Err("Offline: cloud models are off.".into());
        }
        if !provider.on_this_pc && !ctx.creds.has(&target.provider) {
            return Err(format!("No API key for provider '{}'.", target.provider));
        }
        return Ok(());
    }
    if main_ep.local && target.id != main.id {
        return Err(format!(
            "The main model ({}) runs locally and only one local model can be awake: a local sub-agent must use {} too, or pick a cloud model.",
            main.id, main.id
        ));
    }
    Ok(())
}

/// `list_models`: every model with what it can do and whether it is usable now.
pub(super) fn list_models_output(ctx: &TurnCtx<'_>, main: &ModelProfile, main_ep: &Endpoint) -> String {
    let models = load_models(ctx.paths).map(|r| r.models).unwrap_or_default();
    let list: Vec<Value> = models
        .iter()
        .map(|m| {
            let avail = availability(ctx, main, main_ep, m);
            json!({
                "id": m.id,
                "label": m.label,
                "provider": m.provider,
                "local": !is_cloud(m),
                "thinking": m.supports_thinking,
                "vision": crate::inference::vision::can_see(ctx.paths, m),
                "tools": true,
                "context": m.default_ctx,
                "available": avail.is_ok(),
                "reason": avail.err(),
                "current": m.id == main.id,
            })
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "models": list })).unwrap_or_default()
}

/// Validate a `delegate` call against the engine rule and permissions.
pub(super) fn plan(ctx: &TurnCtx<'_>, main: &ModelProfile, main_ep: &Endpoint, args: &Value) -> Result<Plan, String> {
    let model_id = args.get("model_id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if task.is_empty() {
        return Err("delegate needs a task: say what to do and what to return.".into());
    }
    let target = get_model_by_id(ctx.paths, model_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("No model '{model_id}'. Call list_models to see the ids."))?;
    availability(ctx, main, main_ep, &target)?;
    let meta = get_meta(ctx.paths, ctx.session_id).map_err(|e| e.to_string())?;
    let requested: Vec<String> = args
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_else(|| DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect());
    // Never more than the main session allows right now; never `agents`.
    let groups: HashSet<String> = requested
        .into_iter()
        .filter(|g| g != "agents" && effective_permission(g, &meta.permissions, meta.plan_mode) != PermissionLevel::Off)
        .collect();
    Ok(Plan {
        cloud: is_cloud(&target),
        effort: args.get("effort").and_then(|v| v.as_str()).map(Effort::from).unwrap_or(meta.model.effort),
        instructions: args.get("instructions").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
        files: args.get("files").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        groups,
        task,
        target,
    })
}

/// Run every delegation of a round: cloud ones in parallel (bounded), local
/// ones one after another. Returns `(slot index, record)`.
pub(super) async fn run_all(ctx: &TurnCtx<'_>, main: &ModelProfile, round_idx: usize, delegations: Vec<(usize, ToolCallRecord, Plan)>) -> Vec<(usize, ToolCallRecord)> {
    if delegations.is_empty() {
        return Vec::new();
    }
    let limit = load_config(ctx.paths).map(|c| c.limits.max_parallel_subagents).unwrap_or(1).max(1);
    let (cloud, local): (Vec<_>, Vec<_>) = delegations.into_iter().partition(|(_, _, p)| p.cloud);
    let mut out: Vec<(usize, ToolCallRecord)> = futures_util::stream::iter(cloud.into_iter().map(|(i, rec, plan)| async move {
        (i, run_one(ctx, main, round_idx, rec, plan).await)
    }))
    .buffer_unordered(limit)
    .collect()
    .await;
    for (i, rec, plan) in local {
        out.push((i, run_one(ctx, main, round_idx, rec, plan).await));
    }
    out
}

/// Attached files as text blocks (images and unreadable files are noted).
fn attachments(ctx: &TurnCtx<'_>, files: &[String]) -> String {
    let Ok(meta) = get_meta(ctx.paths, ctx.session_id) else { return String::new() };
    let mut blocks = Vec::new();
    for f in files {
        match workspace::resolve(ctx.paths, &meta, f, false) {
            Ok(w) => match std::fs::read(&w.abs) {
                Ok(bytes) if !bytes.iter().take(8192).any(|b| *b == 0) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let clipped: String = text.chars().take(FILE_MAX_CHARS).collect();
                    let more = if text.chars().count() > FILE_MAX_CHARS { "\n… (truncated)" } else { "" };
                    blocks.push(format!("<file path=\"{}\">\n{clipped}{more}\n</file>", w.display()));
                }
                Ok(_) => blocks.push(format!("<file path=\"{}\">(binary file, not attached)</file>", w.display())),
                Err(e) => blocks.push(format!("<file path=\"{f}\">(could not read: {e})</file>")),
            },
            Err(e) => blocks.push(format!("<file path=\"{f}\">({e})</file>")),
        }
    }
    blocks.join("\n\n")
}

/// Events of the sub-agent go out as `agent.*` (approvals stay
/// `turn.approval_required`), each tagged with its `agent_id`.
fn child_emit(parent: &EmitFn, agent_id: &str) -> EmitFn {
    let parent = parent.clone();
    let agent_id = agent_id.to_string();
    Arc::new(move |kind: String, mut data: Value| {
        let kind = match kind.strip_prefix("turn.") {
            Some("approval_required") | None => kind,
            Some(rest) => format!("agent.{rest}"),
        };
        if let Some(obj) = data.as_object_mut() {
            obj.insert("agent_id".into(), json!(agent_id));
        }
        parent(kind, data)
    })
}

/// Run one sub-agent and turn its outcome into the `delegate` tool record.
async fn run_one(ctx: &TurnCtx<'_>, main: &ModelProfile, round_idx: usize, mut rec: ToolCallRecord, plan: Plan) -> ToolCallRecord {
    let agent_id = new_ulid();
    rec.agent_id = Some(agent_id.clone());
    let started = json!({
        "agent_id": agent_id, "call_id": rec.call_id, "round": round_idx, "model_id": plan.target.id,
        "provider": plan.target.provider, "effort": plan.effort, "task": plan.task,
    });
    ctx.send("agent.started", started).await;
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let timeout = Duration::from_secs(cfg.limits.subagent_timeout_s.max(10));
    let stop = ctx.stop.child_token();
    let outcome = tokio::time::timeout(timeout, run_agent(ctx, main, &agent_id, &plan, &stop)).await;
    let (stop_reason, answer, error) = match outcome {
        Ok(r) => r,
        Err(_) => {
            stop.cancel();
            (StopReason::Error, String::new(), Some(format!("timed out after {} s", timeout.as_secs())))
        }
    };
    ctx.send("agent.finished", json!({ "agent_id": agent_id, "stop_reason": stop_reason, "error": error })).await;
    let label = format!("{} · {}", plan.target.label, plan.effort);
    let cap = cfg.limits.tool_output_max_chars.clamp(crate::tools::TOOL_OUTPUT_CAP_BOUNDS.0, crate::tools::TOOL_OUTPUT_CAP_BOUNDS.1);
    match (stop_reason, error) {
        (_, _) if ctx.stop.is_cancelled() => {
            rec.status = ToolStatus::Cancelled;
            rec.output = "Cancelled by user.".into();
        }
        (StopReason::Done, None) if !answer.trim().is_empty() => {
            rec.status = ToolStatus::Done;
            rec.output = crate::tools::truncate_output(&format!("[Sub-agent {label}]\n{answer}"), cap);
        }
        (reason, err) => {
            rec.status = ToolStatus::Error;
            let why = err.unwrap_or_else(|| format!("stopped: {}", serde_json::to_value(reason).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()));
            let partial = if answer.trim().is_empty() { String::new() } else { format!("\nPartial answer:\n{answer}") };
            rec.output = crate::tools::truncate_output(&format!("[Sub-agent {label}] failed ({why}).{partial}"), cap);
        }
    }
    finish_tool(ctx, round_idx, rec).await
}

/// The sub-agent's own round loop. Returns (stop reason, final answer, error).
async fn run_agent(ctx: &TurnCtx<'_>, main: &ModelProfile, agent_id: &str, plan: &Plan, stop: &tokio_util::sync::CancellationToken) -> (StopReason, String, Option<String>) {
    let paths = ctx.paths;
    let cfg = match load_config(paths) {
        Ok(c) => c,
        Err(e) => return (StopReason::Error, String::new(), Some(e.to_string())),
    };
    let target = &plan.target;
    let ep = match endpoint_for(paths, &cfg, ctx.creds, target) {
        Ok(ep) => ep,
        Err(e) => return (StopReason::Error, String::new(), Some(e.message)),
    };

    // Engine: reuse the loaded model when the main is local; a cloud main
    // lends the engine to this sub-agent (claimed, so other chats wait).
    let claim = format!("agent-{agent_id}");
    let mut claimed = false;
    let ctx_len = if ep.local {
        let st = ctx.engine.status();
        if is_cloud(main) {
            if ctx.ctrl.start_turn(&claim, agent_id, true).is_err() {
                return (StopReason::Error, String::new(), Some("engine busy: another chat is using the local model".into()));
            }
            claimed = true;
            if let Err(e) = ctx.engine.ensure_loaded(paths, &target.id, target.default_ctx, false, Some(stop)).await {
                ctx.ctrl.end_turn(&claim);
                return (StopReason::Error, String::new(), Some(e));
            }
            target.default_ctx
        } else {
            st.ctx
        }
    } else {
        target.default_ctx
    };

    let result = agent_rounds(ctx, agent_id, plan, &ep, ctx_len, stop, &cfg).await;
    if claimed {
        ctx.ctrl.end_turn(&claim);
    }
    result
}

async fn agent_rounds(
    ctx: &TurnCtx<'_>,
    agent_id: &str,
    plan: &Plan,
    ep: &Endpoint,
    ctx_len: u32,
    stop: &tokio_util::sync::CancellationToken,
    cfg: &crate::profile::config::AppConfig,
) -> (StopReason, String, Option<String>) {
    let paths = ctx.paths;
    let target = &plan.target;
    let child = TurnCtx {
        paths,
        engine: ctx.engine,
        ctrl: ctx.ctrl,
        locks: ctx.locks,
        requests: ctx.requests,
        creds: ctx.creds,
        session_id: ctx.session_id,
        turn_id: ctx.turn_id.clone(),
        mode: TurnMode::Normal,
        stop: stop.clone(),
        emit: child_emit(&ctx.emit, agent_id),
    };

    let started_at = utc_now_iso();
    let mut system = defaults::text("prompts/subagent.md").trim().to_string();
    if let Some(freshness) = super::prompt::load_prompt_file(paths, "prompts/freshness.md") {
        system.push_str("\n\n");
        system.push_str(&freshness);
    }
    if !plan.instructions.is_empty() {
        system.push_str("\n\n");
        system.push_str(&plan.instructions);
    }
    let files = attachments(ctx, &plan.files);
    let user_text = if files.is_empty() { plan.task.clone() } else { format!("{files}\n\n{}", plan.task) };
    let wire_user_text = match super::history::format_wire_timestamp(&started_at) {
        Some(stamp) => format!("{stamp}\n{user_text}"),
        None => user_text.clone(),
    };
    let mut wire = vec![json!({ "role": "system", "content": system }), json!({ "role": "user", "content": wire_user_text })];

    let meta = get_meta(paths, ctx.session_id).ok();
    let schemas: Vec<Value> = meta
        .as_ref()
        .map(|m| get_active_schemas(&m.permissions, m.plan_mode))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| {
            let name = s.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("");
            find_tool_def(name).is_some_and(|d| plan.groups.contains(d.group))
        })
        .collect();

    let families = load_families(paths);
    let mut resolved = resolve(ResolveInput { families: &families, model: target, effort: plan.effort, custom: None, ctx_len, prompt_tokens_estimate: ((system.len() + wire_user_text.len()) / 3) as u32 });
    let http = match build_provider_client(cfg, ep.local, None) {
        Ok(c) => c,
        Err(e) => return (StopReason::Error, String::new(), Some(e)),
    };
    let stream_policy = StreamPolicy::from_config(cfg, ep.local);
    crate::inference::generation::apply_guards(&mut resolved, &cfg.guards);
    // 0 = no limit (05-agent §14); the sub-agent timeout still applies.
    let max_rounds = if cfg.limits.subagent_max_rounds == 0 { usize::MAX } else { cfg.limits.subagent_max_rounds };
    let mut rounds: Vec<Round> = Vec::new();
    let mut stop_reason = StopReason::Done;
    let mut error: Option<String> = None;

    for r in 0..=max_rounds {
        if stop.is_cancelled() {
            stop_reason = StopReason::User;
            break;
        }
        let tools_allowed = r < max_rounds && !schemas.is_empty();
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
        if tools_allowed {
            payload.insert("tools".into(), Value::Array(schemas.clone()));
            payload.insert("tool_choice".into(), json!("auto"));
        }
        rounds.push(Round::default());
        let round = rounds.last_mut().expect("just pushed");
        child.send("turn.round_started", json!({ "round": r, "max_tokens": resolved.max_tokens, "thinking_budget": resolved.thinking_budget })).await;
        let think_limit = resolved.thinking_budget.filter(|_| ep.local).map(|b| b + 96.max(b / 4));
        let mut guard = StreamGuard::for_round(&resolved, think_limit);
        let res = match stream_llm_once(&http, ep, &Value::Object(payload), &stream_policy, stop, &child.emit, r, round, &mut guard).await {
            Ok(res) => res,
            Err(e) => {
                stop_reason = if stop.is_cancelled() { StopReason::User } else { StopReason::Error };
                error = (!stop.is_cancelled()).then_some(e.message);
                break;
            }
        };
        match &res.end {
            StreamEnd::Loop { channel, hit } => {
                round.loop_guard = Some(LoopInfo { channel: channel.to_string(), sample: hit.sample.clone(), repeats: hit.repeats });
                stop_reason = StopReason::LoopGuard;
                break;
            }
            StreamEnd::Length => {
                stop_reason = StopReason::MaxTokens;
                break;
            }
            StreamEnd::ThinkingBudget => {
                stop_reason = StopReason::ThinkingBudget;
                break;
            }
            // Template text was cut off: the round ends like a normal one.
            StreamEnd::Leak | StreamEnd::Done => {}
        }
        if res.tool_calls.is_empty() && round.content.trim().is_empty() && !round.thinking.trim().is_empty() {
            round.content = std::mem::take(&mut round.thinking);
        }
        if res.tool_calls.is_empty() {
            if !tools_allowed && r == max_rounds {
                stop_reason = StopReason::MaxRounds;
            }
            break;
        }
        wire.push(json!({ "role": "assistant", "content": round.content, "tool_calls": res.tool_calls }));
        let mut round_images: Vec<Value> = Vec::new();
        for tc in &res.tool_calls {
            if stop.is_cancelled() {
                break;
            }
            let name = tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("");
            let allowed = find_tool_def(name).is_some_and(|d| plan.groups.contains(d.group));
            let mut rec = if !allowed {
                let mut blocked = ToolCallRecord {
                    call_id: tc.get("id").and_then(|v| v.as_str()).unwrap_or("call_0").to_string(),
                    name: name.to_string(),
                    args: json!({}),
                    status: ToolStatus::Blocked,
                    output: format!("Blocked: '{name}' is not among this sub-agent's tools."),
                    exit_code: None,
                    checkpoint: None,
                    artifacts_changed: false,
                    agent_id: None,
                };
                blocked.args = tc.pointer("/function/arguments").and_then(|v| v.as_str()).and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
                finish_tool(&child, r, blocked).await
            } else {
                match authorize_tool(&child, tc, r, stop, super::turn::asks_for_install(&child, cfg, tc)).await {
                    Authorized::Finished(rec) => rec,
                    Authorized::Ready(rec, def) => execute_tool(&child, rec, def, r, stop).await,
                }
            };
            // A local sub-agent shares the loaded model, so its projector;
            // a cloud one follows its own model (04 §2.4).
            let vision = if ep.local {
                crate::inference::vision::Vision { can_see: crate::inference::vision::can_see(paths, target), on: ctx.engine.status().vision }
            } else {
                crate::inference::vision::effective(paths, cfg, target, None)
            };
            round_images.extend(view_images(ctx.paths, ctx.session_id, std::iter::once(&mut rec), vision));
            wire.push(json!({ "role": "tool", "tool_call_id": rec.call_id, "content": rec.output }));
            rounds[r].tool_calls.push(rec);
        }
        // After all of the round's tool results, which must stay together.
        if !round_images.is_empty() {
            wire.push(json!({ "role": "user", "content": std::mem::take(&mut round_images) }));
        }
    }

    let answer = rounds.last().map(|r| r.content.clone()).unwrap_or_default();
    save_transcript(ctx, agent_id, plan, &started_at, &user_text, rounds, stop_reason, error.clone());
    (stop_reason, answer, error)
}

/// `agents/<agent_id>.jsonl`: a header, the task as a user record, the
/// sub-agent's answer as an assistant record (spec 03 §5.1).
fn save_transcript(ctx: &TurnCtx<'_>, agent_id: &str, plan: &Plan, started_at: &str, user_text: &str, rounds: Vec<Round>, stop_reason: StopReason, error: Option<String>) {
    let Ok(root) = session_root(ctx.paths, ctx.session_id) else { return };
    let dir = root.join("agents");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let header = json!({
        "type": "agent", "id": agent_id, "at": started_at, "parent_turn_id": ctx.turn_id,
        "model": { "provider": plan.target.provider, "model_id": plan.target.id }, "effort": plan.effort,
        "task": plan.task, "instructions": plan.instructions, "tools": plan.groups.iter().collect::<Vec<_>>(), "files": plan.files,
    });
    let user = MessageRecord::User(UserMessage { id: new_ulid(), at: started_at.to_string(), text: user_text.to_string(), mentions: Vec::new() });
    let assistant = MessageRecord::Assistant(AssistantMessage {
        id: new_ulid(),
        at: utc_now_iso(),
        turn_id: ctx.turn_id.clone(),
        model: ModelRef { provider: plan.target.provider.clone(), model_id: plan.target.id.clone() },
        rounds,
        stop_reason,
        error,
        error_code: None,
        telemetry: json!({}),
        migrated: false,
        continues: None,
    });
    let lines = [header, json!(user), json!(assistant)].iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n") + "\n";
    let _ = crate::platform::paths::write_text_atomic(&dir.join(format!("{agent_id}.jsonl")), &lines);
}
