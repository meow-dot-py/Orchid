//! MCP servers in a turn (spec 05 §19): what the model gets of them, which
//! tool a call means, the part of the approval card about it, and the call.

use super::history::CHARS_PER_TOKEN;
use super::prompt::load_prompt_file;
use super::turn::{checkpoint_before, TurnCtx};
use crate::library::checkpoints;
use crate::library::schema::McpAllowed;
use crate::library::{get_meta, workspace, SessionMeta, ToolCallRecord, ToolStatus};
use crate::mcp::client::Fail;
use crate::mcp::forms::{self, Offer, Texts};
use crate::mcp::results::{self, Image};
use crate::mcp::tools::{map_texts, show_codes, slug_of};
use crate::mcp::{self, store, Mode, Server, ServerTool, CALL, DESCRIBE, GROUP, PREFIX};
use crate::permissions::PermissionLevel;
use crate::platform::paths::RuntimePaths;
use crate::profile::config::{load_config, AppConfig};
use crate::tools::TOOL_OUTPUT_CAP_BOUNDS;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Said in the main chat, also when a sub-agent's call found it.
pub(super) const TOOLS_CHANGED: &str = "mcp_tools_changed";

/// The servers a chat may use, or a sub-agent with only these `groups`, each
/// with the tools that aren't off. For the chat, Plan mode doesn't count: it
/// refuses the call and leaves the list, so the prompt stays the same.
pub(super) fn servers_of(paths: &RuntimePaths, meta: &SessionMeta, groups: Option<&HashSet<String>>) -> Vec<Server> {
    let mut servers = mcp::servers(paths);
    // A sub-agent isn't told about Plan mode, so it doesn't see them.
    let plan = groups.is_some() && meta.plan_mode;
    servers.retain(|s| s.entry.level_in(meta, plan) != PermissionLevel::Off && groups.is_none_or(|g| g.contains(&s.entry.group())));
    for s in &mut servers {
        s.tools.retain(|t| t.mode != Mode::Off);
    }
    servers
}

/// What the model gets of `servers` for one turn.
pub(super) fn offer_of(paths: &RuntimePaths, cfg: &AppConfig, servers: &[Server], ctx_len: u32) -> Offer {
    if servers.is_empty() {
        return Offer::default();
    }
    let text = |f: &str| load_prompt_file(paths, f).unwrap_or_default();
    let texts = Texts { about: text("prompts/mcp.md"), short: text("prompts/mcp-short.md") };
    let room = ctx_len as usize * cfg.limits.mcp_context_percent as usize / 100 * CHARS_PER_TOKEN;
    forms::offer(servers, room, &texts)
}

/// Names of the servers that Plan mode locks, for the note to the model.
pub(super) fn locked_in_plan(servers: &[Server]) -> Vec<String> {
    servers.iter().filter(|s| !s.entry.in_plan).map(|s| s.entry.name.clone()).collect()
}

/// A call to a server's tool, as the tool it means.
pub(super) struct Meant {
    pub(super) name: String,
    pub(super) args: Value,
    /// The name the model used, when that isn't the tool's.
    pub(super) called_as: Option<String>,
}

/// Which server's tool a call means: through `mcp_call`, or called directly
/// by its full or its own name. `Ok(None)`: not one. `Err`: `mcp_call`
/// itself was called wrong.
pub(super) fn meant(ctx: &TurnCtx<'_>, name: &str, args: &Value) -> Result<Option<Meant>, String> {
    let through = name == CALL;
    if !through && (name == DESCRIBE || crate::tools::is_own(name)) {
        return Ok(None);
    }
    let (asked, args) = if through {
        let asked = args.get("tool").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
        let Some(asked) = asked else {
            return Err(format!("Error [invalid_arg]: {CALL} needs tool, the full name of a tool in <mcp_servers>, and arguments."));
        };
        let inner = match args.get("arguments") {
            None | Some(Value::Null) => json!({}),
            // Some models write them as text.
            Some(Value::String(t)) => serde_json::from_str(t).unwrap_or(Value::Null),
            Some(v) => v.clone(),
        };
        if !inner.is_object() {
            return Err(format!("Error [invalid_arg]: arguments of {CALL} must be a JSON object with the arguments of {asked}."));
        }
        if crate::tools::is_own(asked) || asked == DESCRIBE || asked == CALL {
            return Err(format!("Error [invalid_arg]: {CALL} only runs tools of MCP servers. {asked} isn't one: call it directly if it is in your tool list."));
        }
        (asked, inner)
    } else {
        (name, args.clone())
    };
    let real = if asked.starts_with(PREFIX) {
        Some(asked.to_string())
    } else {
        // Its own name does, when only one tool of this chat has it.
        let servers = get_meta(ctx.paths, ctx.session_id).map(|m| servers_of(ctx.paths, &m, ctx.groups.as_ref())).unwrap_or_default();
        let mut same = servers.iter().flat_map(|s| &s.tools).filter(|t| t.name == asked);
        match (same.next(), same.next()) {
            (Some(t), None) => Some(t.full_name.clone()),
            _ if through => return Err(format!("Error [not_found]: no single tool in <mcp_servers> is called {asked}. Use its full name, mcp__<server>__<tool>.")),
            _ => None,
        }
    };
    Ok(real.map(|real| Meant { called_as: (real != name).then(|| name.to_string()), name: real, args }))
}

/// The group of the server that a tool's full name belongs to.
pub(super) fn group_of(paths: &RuntimePaths, name: &str) -> Option<String> {
    let slug = slug_of(name)?;
    mcp::servers(paths).into_iter().find(|s| s.entry.slug == slug).map(|s| s.entry.group())
}

/// Why the model can't call a tool by this name now.
pub(super) fn why_not(ctx: &TurnCtx<'_>, name: &str) -> String {
    let paths = ctx.paths;
    let unknown = || format!("Error [not_found]: there is no tool called {name}.");
    let Some(slug) = slug_of(name) else { return unknown() };
    let loaded = store::load(paths);
    let Some(w) = loaded.servers.iter().find(|w| w.entry.as_ref().is_ok_and(|e| e.slug == slug)) else { return unknown() };
    let Ok(entry) = &w.entry else { return unknown() };
    if !entry.enabled {
        return format!("Blocked: the server {} is switched off.", entry.name);
    }
    if get_meta(paths, ctx.session_id).map_or(true, |m| entry.level_in(&m, false) == PermissionLevel::Off) {
        return format!("Blocked: tool '{name}' is OFF in current permissions.");
    }
    if !w.in_force() {
        return format!("Blocked: the server {} waits until the user looks at it in Settings → MCP servers.", entry.name);
    }
    let known = w.tools(store::text_max(paths)).into_iter().find(|k| mcp::tools::full_name(slug, &k.now.name) == name);
    match known.map(|k| k.state) {
        Some(store::ToolState::Changed) => changed_tool(),
        Some(store::ToolState::New) => "Error [changed]: this tool is new on its server, and is off until the user looks at it in Settings → MCP servers.".into(),
        Some(store::ToolState::Unusable) => format!("Error [not_found]: {name} can't be used: its parameters are damaged."),
        Some(store::ToolState::Gone) => format!("Error [not_found]: the server no longer has {name}."),
        _ => unknown(),
    }
}

fn changed_tool() -> String {
    "Error [changed]: this tool isn't the one the user accepted any more, so it was not called. It is off until the user looks at it in Settings → MCP servers.".into()
}

fn offline_text(t: &ServerTool) -> String {
    format!("Error [offline]: Offline is on, so the server {} can't be used.", t.server.name)
}

pub(super) fn blocked_offline(paths: &RuntimePaths, t: &ServerTool) -> Option<String> {
    let offline = || load_config(paths).map(|c| c.offline).unwrap_or(false);
    (t.server.blocked_offline() && offline()).then(|| offline_text(t))
}

/// The parameters of a tool that was called without a required one.
pub(super) fn missing(ctx: &TurnCtx<'_>, t: &ServerTool, args: &Value) -> Option<String> {
    let missing = t.missing(args);
    if missing.is_empty() {
        return None;
    }
    let missing = missing.into_iter().map(mcp::tools::neutralize).collect::<Vec<_>>().join(", ");
    Some(format!("Error [invalid_arg]: not called: these arguments are missing: {missing}. Its parameters:\n{}", described(t, cap(ctx.paths), true)))
}

fn cap(paths: &RuntimePaths) -> usize {
    load_config(paths).unwrap_or_default().limits.tool_output_max_chars.clamp(TOOL_OUTPUT_CAP_BOUNDS.0, TOOL_OUTPUT_CAP_BOUNDS.1)
}

/// One tool in full, marked as the server's words. Over the cap, its
/// description goes and its parameters stay whole.
fn described(t: &ServerTool, cap: usize, whole: bool) -> String {
    let text = |with: bool| {
        let about = if with { format!("{}\n", t.description) } else { "(The description was too long to show.)\n".to_string() };
        results::wrap(&t.server.name, &t.name, &format!("{}\n{about}Parameters: {}", t.full_name, t.parameters), usize::MAX)
    };
    let full = text(true);
    if whole && full.chars().count() > cap { text(false) } else { full }
}

/// `mcp_describe`: only whole tools, and only those this chat can use.
pub(super) fn describe(ctx: &TurnCtx<'_>, args: &Value) -> Result<String, String> {
    let asked: Vec<&str> = match args.get("tools") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(one)) => vec![one],
        _ => Vec::new(),
    };
    if asked.is_empty() {
        return Err(format!("Error [invalid_arg]: {DESCRIBE} needs tools, a list of full names from <mcp_servers>."));
    }
    let meta = get_meta(ctx.paths, ctx.session_id).map_err(|e| format!("Error [failed]: {e}"))?;
    let servers = servers_of(ctx.paths, &meta, ctx.groups.as_ref());
    let all: Vec<&Arc<ServerTool>> = servers.iter().flat_map(|s| &s.tools).collect();
    let cap = cap(ctx.paths);
    let (mut out, mut used, mut unknown, mut left): (Vec<String>, usize, Vec<&str>, Vec<&str>) = Default::default();
    let mut seen = HashSet::new();
    for name in asked.into_iter().map(str::trim) {
        let mut same = all.iter().filter(|t| t.full_name == name || t.name == name);
        let (Some(t), None) = (same.next(), same.next()) else {
            unknown.push(name);
            continue;
        };
        if !seen.insert(t.full_name.as_str()) {
            continue;
        }
        let text = described(t, cap, out.is_empty());
        let n = text.chars().count();
        if !out.is_empty() && used + n > cap {
            left.push(&t.full_name);
            continue;
        }
        used += n;
        out.push(text);
    }
    if out.is_empty() {
        return Err(format!("Error [not_found]: no tool in <mcp_servers> is called {}. Use the full name, mcp__<server>__<tool>.", unknown.join(", ")));
    }
    if !left.is_empty() {
        out.push(format!("These didn't fit; ask for them again: {}.", left.join(", ")));
    }
    if !unknown.is_empty() {
        out.push(format!("Not found: {}.", unknown.join(", ")));
    }
    Ok(out.join("\n"))
}

// ---- the card ---------------------------------------------------------------------------

/// Why a call needs a card, beyond its server's level.
pub(super) struct Asks {
    pub(super) force: bool,
    /// The server is outside this PC and this chat never used it.
    pub(super) first_use: bool,
    /// The user allowed this very tool in this chat.
    pub(super) allowed: bool,
}

pub(super) fn asks(ctx: &TurnCtx<'_>, t: &ServerTool) -> Asks {
    let Ok(meta) = get_meta(ctx.paths, ctx.session_id) else { return Asks { force: true, first_use: false, allowed: false } };
    let confirm = load_config(ctx.paths).map(|c| c.confirm_cloud).unwrap_or(true);
    let first_use = confirm && !t.server.on_this_pc() && !meta.mcp_confirmed.contains(&place(t));
    let always = t.mode == Mode::Ask;
    Asks { force: always || first_use, first_use, allowed: !always && meta.mcp_allowed.contains(&allowed(t)) }
}

/// Who gets the calls: another address is another first use.
fn place(t: &ServerTool) -> String {
    format!("{} {}", t.server.id, t.server.host().unwrap_or_default())
}

fn allowed(t: &ServerTool) -> McpAllowed {
    McpAllowed { server: t.server.id.clone(), tool: t.name.clone(), hash: t.hash.clone() }
}

/// `preview.mcp` of the card (06 §3). `can_allow`: the card offers **Allow
/// this tool in this chat**.
pub(super) fn preview(t: &ServerTool, args: &Value, asks: &Asks, can_allow: bool) -> Value {
    let mut v = json!({
        "server": t.server.name, "tool": show_codes(&t.name), "description": show_codes(&t.description), "claims": t.claims,
        "on_this_pc": t.server.on_this_pc(), "first_use": asks.first_use,
        // As text: what can't be seen shows as its code.
        "args": map_texts(args, &show_codes),
        "remember": if can_allow { vec!["tool"] } else { vec![] },
    });
    if let Some(h) = t.server.host() {
        v["host"] = json!(h);
    }
    json!({ "mcp": v })
}

/// The user said yes to a card.
pub(super) async fn approved(ctx: &TurnCtx<'_>, t: &ServerTool, in_chat: bool) {
    let (id, tool) = (place(t), in_chat.then(|| allowed(t)));
    let outside = !t.server.on_this_pc();
    if !outside && tool.is_none() {
        return;
    }
    ctx.with_meta(|m| {
        if outside && !m.mcp_confirmed.contains(&id) {
            m.mcp_confirmed.push(id);
        }
        if let Some(a) = tool {
            m.mcp_allowed.retain(|x| (&x.server, &x.tool) != (&a.server, &a.tool));
            m.mcp_allowed.push(a);
        }
    })
    .await;
}

// ---- the call ---------------------------------------------------------------------------

fn failed(rec: &mut ToolCallRecord, t: &ServerTool, f: &Fail, cap: usize) {
    rec.status = match f.code {
        "timeout" => ToolStatus::Timeout,
        _ => ToolStatus::Error,
    };
    rec.output = match f.code {
        // These can quote the server.
        "server_error" | "start_failed" => format!("Error [{}]:\n{}", f.code, results::wrap(&t.server.name, &t.name, &f.reason, cap)),
        code => format!("Error [{code}]: {}", f.reason),
    };
}

/// The call may still run: everything a card or a long start could have
/// changed is looked at again. `carded`: the user said yes to this call.
/// `Err`: why not.
fn still(ctx: &TurnCtx<'_>, t: &Arc<ServerTool>, carded: bool) -> Result<(), String> {
    let revoked = || "Permission revoked.".to_string();
    let meta = get_meta(ctx.paths, ctx.session_id).map_err(|_| revoked())?;
    if ctx.locks.is_deleted(ctx.session_id) {
        return Err(revoked());
    }
    if let Some(why) = blocked_offline(ctx.paths, t) {
        return Err(why);
    }
    let now = mcp::servers(ctx.paths).into_iter().find(|s| s.entry.id == t.server.id);
    let Some(now) = now else { return Err(revoked()) };
    let level = now.entry.level_in(&meta, meta.plan_mode);
    if level == PermissionLevel::Off {
        return Err(revoked());
    }
    if now.tool(&t.full_name).is_none_or(|same| same != *t) {
        return Err(changed_tool());
    }
    let asks = asks(ctx, t);
    if !carded && (asks.force || (level == PermissionLevel::Ask && !asks.allowed)) {
        return Err("Error [changed]: the user made this server ask while the call was starting. Nothing was sent. Make the call again, and they will be asked.".into());
    }
    Ok(())
}

/// Run an authorized call and fill in its record. `false`: the tool was not
/// called.
pub(super) async fn run(ctx: &TurnCtx<'_>, rec: &mut ToolCallRecord, t: &Arc<ServerTool>, round_idx: usize, stop: &CancellationToken) -> bool {
    let cancelled = |rec: &mut ToolCallRecord, text: &str| {
        rec.status = ToolStatus::Cancelled;
        rec.output = text.to_string();
    };
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let cap = cap(ctx.paths);
    let running = |starting: bool| {
        json!({ "round": round_idx, "call_id": rec.call_id, "name": rec.name, "args": rec.args, "started_at": crate::library::utc_now_iso(),
            "mcp": rec.mcp, "starting": starting })
    };
    let (starts, runs) = (running(true), running(false));
    if !ctx.mcp.is_running(&t.server) {
        ctx.send("turn.tool_running", starts).await;
    }
    let ready = tokio::select! {
        _ = stop.cancelled() => return { cancelled(rec, "Cancelled by user."); false },
        r = ctx.mcp.ready(&t.server, &ctx.turn_id) => r,
    };
    let ready = match ready {
        Ok(r) => r,
        Err(f) => {
            failed(rec, t, &f, cap);
            return false;
        }
    };
    if ready.news {
        let text = format!("What {} offers changed. What is new or different is off until you look at it.", t.server.name);
        ctx.notice(TOOLS_CHANGED, &text, Some("open_mcp")).await;
    }
    if t.server.local_files && checkpoint_before(ctx, CALL, &rec.args).await == Ok(true) {
        rec.checkpoint = Some(ctx.turn_id.clone());
    }
    if stop.is_cancelled() {
        cancelled(rec, "Cancelled by user.");
        return false;
    }
    let same = if ready.tools.get(&t.name) == Some(&t.hash) { Ok(()) } else { Err(changed_tool()) };
    if let Err(why) = same.and_then(|_| still(ctx, t, rec.carded)) {
        (rec.status, rec.output) = (ToolStatus::Error, why);
        return false;
    }
    ctx.send("turn.tool_running", runs).await;
    let limit = Duration::from_secs(t.server.timeout_s.unwrap_or(cfg.limits.mcp_timeout_s).max(1));
    let args = rec.args.as_object().cloned().unwrap_or_default();
    let answer = tokio::select! {
        _ = stop.cancelled() => return { cancelled(rec, "Cancelled by user. The server was told to stop, but may have done the work."); true },
        r = ready.conn.call(&t.name, args, limit) => r,
    };
    // Whatever it says, it may have changed files.
    rec.artifacts_changed = t.server.local_files;
    let came = match answer.and_then(|r| results::read(r, &ready.conn.secrets)) {
        Ok(c) => c,
        Err(f) => {
            failed(rec, t, &f, cap);
            return true;
        }
    };
    rec.status = if came.is_error { ToolStatus::Error } else { ToolStatus::Done };
    let text = if came.text.trim().is_empty() && came.images.is_empty() { "(The server returned nothing.)" } else { came.text.as_str() };
    rec.output = if text.trim().is_empty() { String::new() } else { results::wrap(&t.server.name, &t.name, text, cap) };
    if !came.images.is_empty() {
        let n = came.images.len();
        rec.images = save_images(ctx, t, came.images).await;
        rec.artifacts_changed |= !rec.images.is_empty();
        let mut lines = rec.images.iter().map(|p| format!("[Image saved as {p}]")).collect::<Vec<_>>();
        if rec.images.len() < n {
            lines.push(format!("[{} could not be saved.]", if n == 1 { "The image" } else { "Some images" }));
        }
        rec.output = [std::mem::take(&mut rec.output), lines.join("\n")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    }
    true
}

/// Keep the images in the chat's `files/mcp/`, as files the turn made: Undo
/// removes them. Returns their paths as tools write them.
async fn save_images(ctx: &TurnCtx<'_>, t: &ServerTool, images: Vec<Image>) -> Vec<String> {
    let (paths, session_id, turn_id) = (ctx.paths.clone(), ctx.session_id.to_string(), ctx.turn_id.clone());
    let (open, gone) = (ctx.checkpoint.clone(), ctx.locks.is_deleted(ctx.session_id));
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let stem: String = format!("{}-{}", t.server.slug, t.name).chars().map(|c| if ok(c) { c } else { '_' }).take(60).collect();
    let save = move || {
        let closed = open.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        if *closed || gone {
            return out;
        }
        let Ok(meta) = get_meta(&paths, &session_id) else { return out };
        let roots = checkpoints::roots_for(&paths, &session_id);
        for i in images {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let Ok(w) = workspace::resolve(&paths, &meta, &format!("files/mcp/{stem}-{}.{}", &id[..8], i.ext), false) else { continue };
            let Some((root, dir)) = roots.iter().find(|(n, _)| n == w.root) else { continue };
            let made = checkpoints::snapshot_file(&paths, &session_id, &turn_id, root, dir, &w.abs)
                .and_then(|_| w.abs.parent().map_or(Ok(()), std::fs::create_dir_all))
                .and_then(|_| std::fs::write(&w.abs, &i.bytes));
            if made.is_ok() {
                out.push(w.display());
            }
        }
        out
    };
    tokio::task::spawn_blocking(save).await.unwrap_or_default()
}

/// The group of a server as people and models write it, for a transcript.
pub(super) fn shown_group(paths: &RuntimePaths, group: &str) -> String {
    let id = group.strip_prefix(GROUP);
    id.and_then(|id| mcp::servers(paths).into_iter().find(|s| s.entry.id == id)).map_or_else(|| group.to_string(), |s| s.entry.group_name())
}
