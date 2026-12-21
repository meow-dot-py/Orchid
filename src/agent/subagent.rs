//! Sub-agents (spec 05 §13, decision 0019): `list_models` and `delegate`.
//!
//! A sub-agent starts fresh: its own system prompt, the task and attached
//! files, no main conversation. Its tools are the requested groups that the
//! main session allows right now, never `agents`. Engine rule: while the
//! main model is local, a local sub-agent must use the loaded model and runs
//! while the main model waits; a cloud main may lend the engine to one local
//! sub-agent. Cloud sub-agents run in parallel.

use super::changes::{self, Changes, Scope};
use super::stream::{build_provider_client, stream_llm_once, StreamEnd, StreamGuard, StreamPolicy};
use super::history::{estimate_tokens, CHARS_PER_TOKEN};
use super::turn::{authorize_tool, complete_tool, execute_tool, finish_tool, view_images, Authorized, TurnCtx, TurnMode, TurnModel};
use super::EmitFn;
use crate::inference::generation::{apply_to_payload, resolve, GenerationPolicy, ResolveInput};
use crate::inference::providers::{endpoint_for, is_cloud, leaves_pc, load_providers, Endpoint};
use crate::inference::Effort;
use crate::library::ids::new_ulid;
use crate::library::schema::ModelRef;
use crate::library::{
    get_meta, save_meta, session_root, utc_now_iso, workspace, AssistantMessage, LoopInfo, MessageRecord, Round,
    StopReason, ToolCallRecord, ToolStatus, UserMessage,
};
use crate::permissions::{effective_permission, ExecutionController, PermissionLevel};
use crate::profile::config::{get_model_by_id, load_config, load_models, ModelProfile};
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
/// How long a timed-out sub-agent gets to stop its tool and save its work.
const WRAP_UP: Duration = Duration::from_secs(10);
/// Cap recorded opened files in provenance metadata.
const MAX_PROVENANCE_FILES: usize = 50;

/// Releases a local-engine sub-agent claim on drop, including when
/// `tokio::time::timeout` cancels `run_agent` mid-flight.
struct ClaimGuard<'a> {
    ctrl: &'a ExecutionController,
    claim: String,
}

impl Drop for ClaimGuard<'_> {
    fn drop(&mut self) {
        self.ctrl.end_turn(&self.claim);
    }
}

/// A validated `delegate` call, ready to run.
pub(super) struct Plan {
    pub(super) target: ModelProfile,
    pub(super) task: String,
    pub(super) effort: Effort,
    pub(super) instructions: String,
    pub(super) groups: HashSet<String>,
    pub(super) files: Vec<String>,
    pub(super) cloud: bool,
    /// The diff to review, built before the approval card.
    pub(super) changes: Option<Changes>,
}

/// The model a `delegate` call names, read the same way wherever it matters:
/// the card, the cloud confirmation and the run.
pub(crate) fn target_of(args: &Value) -> &str {
    args.get("model_id").and_then(|v| v.as_str()).unwrap_or("").trim()
}

/// Providers that would get what a `delegate` call sends: the sub-agent's,
/// and the main model's, which gets its answer (05 §5.1).
pub(super) fn sends_to(ctx: &TurnCtx<'_>, args: &Value) -> Vec<String> {
    match get_model_by_id(ctx.paths, target_of(args)) {
        Ok(Some(target)) => TurnModel::new(ctx.paths, &target, Some(&ctx.model)).sends_to,
        _ => ctx.model.sends_to.clone(),
    }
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
pub(super) fn needs_cloud_confirmation(ctx: &TurnCtx<'_>, args: &Value) -> bool {
    // Settings → General can turn the confirmation off (decision 0027).
    if !crate::profile::config::load_config(ctx.paths).map(|c| c.confirm_cloud).unwrap_or(true) {
        return false;
    }
    let Ok(Some(target)) = get_model_by_id(ctx.paths, target_of(args)) else { return false };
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

/// Whether `target` can run as a sub-agent now, and `(kind, reason, hint)` why not.
fn availability(
    ctx: &TurnCtx<'_>,
    main: &ModelProfile,
    main_ep: &Endpoint,
    target: &ModelProfile,
) -> Result<(), (&'static str, String, &'static str)> {
    let cfg = load_config(ctx.paths).map_err(|e| ("config_error", e.to_string(), "check Profile/config.json"))?;
    if is_cloud(target) {
        let provider = load_providers(ctx.paths).ok().and_then(|f| f.providers.into_iter().find(|p| p.id == target.provider));
        let Some(provider) = provider else {
            return Err((
                "provider_missing",
                format!("Provider '{}' is not configured.", target.provider),
                "add the provider in Settings → Providers or pick another model from list_models",
            ));
        };
        if cfg.offline && !provider.on_this_pc {
            return Err((
                "offline",
                "Offline: cloud models are off.".into(),
                "turn Offline off or delegate to a local model",
            ));
        }
        if !provider.on_this_pc && !ctx.creds.has(&target.provider) {
            return Err((
                "missing_key",
                format!("No API key for provider '{}'.", target.provider),
                "add an API key in Settings → Providers or pick another model from list_models",
            ));
        }
        return Ok(());
    }
    if main_ep.local && target.id != main.id {
        return Err((
            "engine_conflict",
            format!(
                "The main model ({}) runs locally and only one local model can be awake: a local sub-agent must use {} too, or pick a cloud model.",
                main.id, main.id
            ),
            "delegate to the active local model or a cloud model from list_models",
        ));
    }
    Ok(())
}

/// `list_models`: every model with what it can do and whether it is usable now.
pub(super) fn list_models_output(ctx: &TurnCtx<'_>, main: &ModelProfile, main_ep: &Endpoint) -> String {
    let models = load_models(ctx.paths).map(|r| r.models).unwrap_or_default();
    let families = load_families(ctx.paths);
    let reviewer = load_config(ctx.paths).map(|c| c.reviewer_model_id).unwrap_or_default();
    let list: Vec<Value> = models
        .iter()
        .map(|m| {
            let avail = availability(ctx, main, main_ep, m);
            let mut v = json!({
                "id": m.id,
                "label": m.label,
                "provider": m.provider,
                "local": !is_cloud(m),
                "thinking": m.supports_thinking,
                "effort_levels": families.effort_levels_for(m),
                "vision": crate::inference::vision::can_see(ctx.paths, m),
                "tools": true,
                "context": m.default_ctx,
                "available": avail.is_ok(),
                "reason": avail.err().map(|(_, reason, _)| reason),
                "current": m.id == main.id,
            });
            // The user's preferred reviewer (05 §14); never the model itself.
            if m.id == reviewer && m.id != main.id {
                v["reviewer"] = json!(true);
            }
            v
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "models": list })).unwrap_or_default()
}

/// Validate a `delegate` call against the engine rule and permissions.
pub(super) fn plan(ctx: &TurnCtx<'_>, main: &ModelProfile, main_ep: &Endpoint, args: &Value) -> Result<Plan, String> {
    let model_id = target_of(args);
    let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if task.is_empty() {
        return Err("Error [invalid_arg]: delegate needs a task: say what to do and what to return. Hint: provide a clear, self-contained task string.".into());
    }
    let target = get_model_by_id(ctx.paths, model_id)
        .map_err(|e| format!("Error [config_error]: {e}"))?
        .ok_or_else(|| format!("Error [not_found]: No model '{model_id}'. Hint: call list_models to see available model ids."))?;
    availability(ctx, main, main_ep, &target)
        .map_err(|(kind, reason, hint)| format!("Error [{kind}]: {reason} Hint: {hint}."))?;
    let meta = get_meta(ctx.paths, ctx.session_id).map_err(|e| e.to_string())?;
    let requested: Vec<String> = args
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_else(|| DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect());
    // Never more than the main session allows right now; never `agents`.
    let groups: HashSet<String> = requested
        .into_iter()
        // Never a question card: nobody is there to answer a sub-agent (05 §16).
        .filter(|g| g != "agents" && g != "questions" && effective_permission(g, &meta.permissions, meta.plan_mode) != PermissionLevel::Off)
        .collect();
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let families = load_families(ctx.paths);
    let supported = families.effort_levels_for(&target);
    let raw_effort = args
        .get("effort")
        .and_then(|v| v.as_str())
        .map(Effort::from)
        .unwrap_or_else(|| meta.model.effort.clone());
    let effort = raw_effort
        .resolve_for(&supported, &cfg.effort_fallback)
        .unwrap_or(raw_effort);
    Ok(Plan {
        cloud: is_cloud(&target),
        changes: None,
        effort,
        instructions: args.get("instructions").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
        files: args.get("files").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        groups,
        task,
        target,
    })
}

/// The context a sub-agent on `target` gets: a local one shares the loaded
/// model when the main model is local too.
fn context_of(ctx: &TurnCtx<'_>, main: &ModelProfile, target: &ModelProfile) -> u32 {
    if is_cloud(target) || is_cloud(main) {
        target.default_ctx
    } else {
        ctx.engine.status().ctx
    }
}

/// Everything of a `delegate` call that comes before its approval card:
/// whether it can run, and the diff it asks for with `changes`.
pub(super) async fn prepare(
    ctx: &TurnCtx<'_>,
    main: &ModelProfile,
    main_ep: &Endpoint,
    args: &Value,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<Option<Changes>, String> {
    let plan = plan(ctx, main, main_ep, args)?;
    let Some(scope) = Scope::from_args(args)? else { return Ok(None) };
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let half_context = context_of(ctx, main, &plan.target) as usize * CHARS_PER_TOKEN / 2;
    let limits = changes::Limits {
        max_bytes: cfg.limits.delegate_changes_max_chars.min(half_context),
        per_file: Duration::from_secs(cfg.limits.delegate_diff_timeout_s.max(1)),
    };
    let (paths, session_id, turn_id) = (ctx.paths.clone(), ctx.session_id.to_string(), ctx.turn_id.clone());
    let build = tokio::task::spawn_blocking(move || changes::build(&paths, &session_id, &turn_id, scope, &limits));
    tokio::select! {
        _ = stop.cancelled() => Err("Cancelled by user.".into()),
        built = build => built.map_err(|e| format!("Error [changes_failed]: {e}"))?.map(Some),
    }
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

/// Events of the sub-agent go out as `agent.*` (approvals and hooks stay
/// `turn.approval_required` and `turn.hook`), each tagged with its `agent_id`.
fn child_emit(parent: &EmitFn, agent_id: &str) -> EmitFn {
    let parent = parent.clone();
    let agent_id = agent_id.to_string();
    Arc::new(move |kind: String, mut data: Value| {
        let kind = match kind.strip_prefix("turn.") {
            Some("approval_required" | "hook") | None => kind,
            // Said once per chat, so it can't get lost here.
            Some("notice") if data["code"] == super::hooks::LEFT_OUT => kind,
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
    let mut started = json!({
        "agent_id": agent_id, "call_id": rec.call_id, "round": round_idx, "model_id": plan.target.id,
        "provider": plan.target.provider, "effort": plan.effort, "task": plan.task,
    });
    if let Some(c) = &plan.changes {
        started["changes"] = c.summary();
    }
    ctx.send("agent.started", started).await;
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let timeout = Duration::from_secs(cfg.limits.subagent_timeout_s.max(10));
    let stop = ctx.stop.child_token();
    let mut run = std::pin::pin!(run_agent(ctx, main, &agent_id, &plan, &stop));
    let (outcome, timed_out) = match tokio::time::timeout(timeout, &mut run).await {
        Ok(r) => (Some(r), false),
        Err(_) => {
            // Stop it and let it wrap up, so its rounds, files, partial answer
            // and transcript survive (05-agent §13, decision 0043).
            stop.cancel();
            (tokio::time::timeout(WRAP_UP, &mut run).await.ok(), true)
        }
    };
    let (mut stop_reason, answer, mut error, rounds_used, files_opened) =
        outcome.unwrap_or((StopReason::Error, String::new(), None, 0, Vec::new()));
    if timed_out {
        stop_reason = StopReason::Error;
        error = Some(format!("timed out after {} s", timeout.as_secs()));
    }
    rec.agent_rounds = Some(rounds_used);
    ctx.send(
        "agent.finished",
        json!({
            "agent_id": agent_id,
            "stop_reason": stop_reason,
            "error": error,
            "rounds_used": rounds_used,
            "files_opened": files_opened,
        }),
    )
    .await;
    let label = format!("{} · {}", plan.target.label, plan.effort);
    let cap = cfg.limits.tool_output_max_chars.clamp(crate::tools::TOOL_OUTPUT_CAP_BOUNDS.0, crate::tools::TOOL_OUTPUT_CAP_BOUNDS.1);
    let partial = if answer.trim().is_empty() {
        String::new()
    } else {
        format!("\nPartial answer:\n{answer}")
    };
    match (stop_reason, error) {
        (_, _) if ctx.stop.is_cancelled() => {
            rec.status = ToolStatus::Cancelled;
            rec.output = format!("[Sub-agent {label}] Error [cancelled]: Cancelled by user.");
        }
        (_, err) if timed_out => {
            rec.status = ToolStatus::Timeout;
            let detail = err.unwrap_or_else(|| format!("timed out after {} s", timeout.as_secs()));
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [timeout]: {detail}. Hint: reduce scope, split the task, or pick a faster model.{partial}"
                ),
                cap,
            );
        }
        (StopReason::Done, None) if !answer.trim().is_empty() => {
            rec.status = ToolStatus::Done;
            rec.output = crate::tools::truncate_output(&format!("[Sub-agent {label}]\n{answer}"), cap);
        }
        (StopReason::Done, None) => {
            rec.status = ToolStatus::Error;
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [empty_answer]: sub-agent finished with no answer after {rounds_used} rounds. Hint: clarify the expected output or retry with another model."
                ),
                cap,
            );
        }
        (StopReason::MaxRounds, _) => {
            rec.status = ToolStatus::Error;
            let max_tool_rounds = cfg.limits.subagent_max_rounds;
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [max_rounds]: reached round limit ({max_tool_rounds} tool rounds; {rounds_used} total). Hint: split the task, narrow scope, or pass explicit search-first instructions.{partial}"
                ),
                cap,
            );
        }
        (StopReason::LoopGuard, _) => {
            rec.status = ToolStatus::Error;
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [loop_guard]: stopped due to repeated output. Hint: simplify the task or try another model.{partial}"
                ),
                cap,
            );
        }
        (StopReason::ThinkingBudget, _) => {
            rec.status = ToolStatus::Error;
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [thinking_budget]: exhausted thinking budget before answering. Hint: raise effort or ask for a narrower output.{partial}"
                ),
                cap,
            );
        }
        (StopReason::MaxTokens, _) => {
            rec.status = ToolStatus::Error;
            rec.output = crate::tools::truncate_output(
                &format!(
                    "[Sub-agent {label}] Error [max_tokens]: answer truncated at output token limit. Hint: ask for a shorter response or split the task.{partial}"
                ),
                cap,
            );
        }
        (_, err) => {
            rec.status = ToolStatus::Error;
            let detail = err.unwrap_or_else(|| "unknown error".to_string());
            let (kind, hint) = if detail.to_ascii_lowercase().contains("engine busy") {
                ("engine_busy", "wait for the active local turn to finish or delegate to a cloud model")
            } else {
                ("model_error", "inspect the error or retry with another model")
            };
            rec.output = crate::tools::truncate_output(
                &format!("[Sub-agent {label}] Error [{kind}]: {detail}. Hint: {hint}.{partial}"),
                cap,
            );
        }
    }
    complete_tool(ctx, round_idx, rec, &ctx.stop).await
}

/// The sub-agent's own round loop. Returns (stop reason, final answer, error, rounds_used, files_opened).
async fn run_agent(
    ctx: &TurnCtx<'_>,
    main: &ModelProfile,
    agent_id: &str,
    plan: &Plan,
    stop: &tokio_util::sync::CancellationToken,
) -> (StopReason, String, Option<String>, usize, Vec<String>) {
    let paths = ctx.paths;
    let cfg = match load_config(paths) {
        Ok(c) => c,
        Err(e) => return (StopReason::Error, String::new(), Some(e.to_string()), 0, Vec::new()),
    };
    let target = &plan.target;
    let ep = match endpoint_for(paths, &cfg, ctx.creds, target) {
        Ok(ep) => ep,
        Err(e) => return (StopReason::Error, String::new(), Some(e.message), 0, Vec::new()),
    };

    // Engine: reuse the loaded model when the main is local; a cloud main
    // lends the engine to this sub-agent (claimed via RAII guard so timeout
    // cancellation also releases it).
    let mut _claim_guard: Option<ClaimGuard<'_>> = None;
    let ctx_len = if ep.local {
        if is_cloud(main) {
            let claim = format!("agent-{agent_id}");
            if ctx.ctrl.start_turn(&claim, agent_id, true).is_err() {
                return (
                    StopReason::Error,
                    String::new(),
                    Some("engine busy: another chat is using the local model".into()),
                    0,
                    Vec::new(),
                );
            }
            _claim_guard = Some(ClaimGuard { ctrl: ctx.ctrl, claim });
            if let Err(e) = ctx.engine.ensure_loaded(paths, &target.id, target.default_ctx, false, Some(stop)).await {
                return (StopReason::Error, String::new(), Some(e), 0, Vec::new());
            }
        }
        context_of(ctx, main, target)
    } else {
        target.default_ctx
    };

    agent_rounds(ctx, agent_id, plan, &ep, ctx_len, stop, &cfg).await
}

fn record_opened_files(files_opened: &mut Vec<String>, rec: &ToolCallRecord) {
    if rec.status != ToolStatus::Done || files_opened.len() >= MAX_PROVENANCE_FILES {
        return;
    }
    let keys: &[&str] = match rec.name.as_str() {
        "read_file" | "search_files" | "list_files" | "view_image" | "write_file" | "edit_file" | "delete_file" => &["path"],
        "move_file" | "copy_file" => &["from", "to"],
        _ => return,
    };
    for k in keys {
        if files_opened.len() >= MAX_PROVENANCE_FILES {
            break;
        }
        if let Some(p) = rec.args.get(*k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            if !files_opened.iter().any(|x| x == p) {
                files_opened.push(p.to_string());
            }
        }
    }
}

async fn agent_rounds(
    ctx: &TurnCtx<'_>,
    agent_id: &str,
    plan: &Plan,
    ep: &Endpoint,
    ctx_len: u32,
    stop: &tokio_util::sync::CancellationToken,
    cfg: &crate::profile::config::AppConfig,
) -> (StopReason, String, Option<String>, usize, Vec<String>) {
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
        wrote: ctx.wrote.clone(),
        checkpoint: ctx.checkpoint.clone(),
        model: TurnModel::new(paths, target, Some(&ctx.model)),
        sub_agent: true,
    };

    let started_at = utc_now_iso();
    let mut sys_parts: Vec<String> = Vec::new();
    if let Some(base) = super::prompt::load_prompt_file(paths, "prompts/subagent.md") {
        sys_parts.push(base);
    }
    if let Some(freshness) = super::prompt::load_prompt_file(paths, "prompts/freshness.md") {
        sys_parts.push(freshness);
    }
    // Skills only with the group (05 §15).
    if plan.groups.contains("skills") {
        if let Ok(meta) = get_meta(paths, ctx.session_id) {
            if let Some(text) = crate::profile::skills::catalog(&crate::profile::skills::for_chat(paths, cfg, &meta)) {
                sys_parts.push(text);
            }
        }
    }
    if !plan.instructions.is_empty() {
        sys_parts.push(plan.instructions.clone());
    }
    let system = sys_parts.join("\n\n");
    let files = attachments(ctx, &plan.files);
    let changes = plan.changes.as_ref().map(|c| c.block.as_str()).unwrap_or_default();
    let user_text = [files.as_str(), changes, plan.task.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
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
    let mut resolved = resolve(ResolveInput {
        families: &families,
        model: target,
        effort: plan.effort.clone(),
        custom: None,
        ctx_len,
        // Sized before every round (below).
        prompt_tokens_estimate: 0,
        local: ep.local,
        anthropic: ep.anthropic,
        policy: GenerationPolicy::from_config(cfg),
    });
    let max_tokens_cap = resolved.max_tokens;
    let http = match build_provider_client(cfg, ep.local, None) {
        Ok(c) => c,
        Err(e) => return (StopReason::Error, String::new(), Some(e), 0, Vec::new()),
    };
    let stream_policy = StreamPolicy::from_config(cfg, ep);
    crate::inference::generation::apply_guards(&mut resolved, &cfg.guards);
    // 0 = no limit (05-agent §14); the sub-agent timeout still applies.
    let max_rounds = if cfg.limits.subagent_max_rounds == 0 { usize::MAX } else { cfg.limits.subagent_max_rounds };
    let mut rounds: Vec<Round> = Vec::new();
    let mut files_opened: Vec<String> = Vec::new();
    let mut stop_reason = StopReason::Done;
    let mut error: Option<String> = None;

    // The server's own count of the last round, and how many messages it covers.
    let mut used: Option<(u32, usize)> = None;

    for r in 0..=max_rounds {
        if stop.is_cancelled() {
            stop_reason = StopReason::User;
            break;
        }
        let tools_allowed = r < max_rounds && !schemas.is_empty();
        let est = match used {
            Some((tokens, sent)) => tokens.saturating_add(estimate_tokens(&wire[sent..], cfg.limits.image_tokens_estimate)),
            None => estimate_tokens(&wire, cfg.limits.image_tokens_estimate),
        };
        let room = ctx_len.saturating_sub(est).saturating_sub(256);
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
        let count = |k: &str| res.usage["usage"][k].as_u64().unwrap_or(0) as u32;
        if count("prompt_tokens") > 0 {
            used = Some((count("prompt_tokens").saturating_add(count("completion_tokens")), wire.len() + 1));
        }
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
            round.promoted_thinking = true;
        }
        if res.tool_calls.is_empty() {
            if !tools_allowed && r == max_rounds {
                stop_reason = StopReason::MaxRounds;
            }
            break;
        }
        let wire_content = if cfg.guards.strip_thinking_history {
            super::history::sanitize_thinking_text(&round.content, &resolved.think_open, &resolved.think_close)
        } else {
            round.content.clone()
        };
        wire.push(json!({ "role": "assistant", "content": wire_content, "tool_calls": res.tool_calls }));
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
                    agent_rounds: None,
                    allowed_by: None,
                    hooks: Vec::new(),
                    hook_text: String::new(),
                    wire_extras: Default::default(),
                };
                blocked.args = tc.pointer("/function/arguments").and_then(|v| v.as_str()).and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
                finish_tool(&child, r, blocked).await
            } else {
                match authorize_tool(&child, tc, r, stop).await {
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
            record_opened_files(&mut files_opened, &rec);
            wire.push(json!({ "role": "tool", "tool_call_id": rec.call_id, "content": rec.output }));
            rounds[r].tool_calls.push(rec);
        }
        // After all of the round's tool results, which must stay together.
        if !round_images.is_empty() {
            wire.push(json!({ "role": "user", "content": std::mem::take(&mut round_images) }));
        }
    }

    let rounds_used = rounds.len();
    // Only the time limit stops a sub-agent whose main turn is still running.
    if stop.is_cancelled() && !ctx.stop.is_cancelled() {
        stop_reason = StopReason::Error;
        error = Some(format!("timed out after {} s", cfg.limits.subagent_timeout_s.max(10)));
    }
    // Cut short: the last text it wrote is the partial answer.
    let cut = matches!(stop_reason, StopReason::Error | StopReason::User);
    let answer = rounds.iter().rev().map(|r| r.content.clone()).find(|c| !cut || !c.trim().is_empty()).unwrap_or_default();
    save_transcript(ctx, agent_id, plan, &started_at, &user_text, rounds, rounds_used, &files_opened, stop_reason, error.clone());
    (stop_reason, answer, error, rounds_used, files_opened)
}

/// `agents/<agent_id>.jsonl`: a header, the task as a user record, the
/// sub-agent's answer as an assistant record (spec 03 §5.1).
#[allow(clippy::too_many_arguments)]
fn save_transcript(
    ctx: &TurnCtx<'_>,
    agent_id: &str,
    plan: &Plan,
    started_at: &str,
    user_text: &str,
    rounds: Vec<Round>,
    rounds_used: usize,
    files_opened: &[String],
    stop_reason: StopReason,
    error: Option<String>,
) {
    let Ok(root) = session_root(ctx.paths, ctx.session_id) else { return };
    let dir = root.join("agents");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut header = json!({
        "type": "agent", "id": agent_id, "at": started_at, "parent_turn_id": ctx.turn_id,
        "model": { "provider": plan.target.provider, "model_id": plan.target.id }, "effort": plan.effort,
        "task": plan.task, "instructions": plan.instructions, "tools": plan.groups.iter().collect::<Vec<_>>(), "files": plan.files,
        "rounds_used": rounds_used, "files_opened": files_opened,
    });
    if let Some(c) = &plan.changes {
        header["changes"] = c.summary();
    }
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
        hooks: Vec::new(),
    });
    let lines = [header, json!(user), json!(assistant)].iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n") + "\n";
    let _ = crate::platform::paths::write_text_atomic(&dir.join(format!("{agent_id}.jsonl")), &lines);
}
