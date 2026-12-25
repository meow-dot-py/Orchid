//! Running the user's hooks (spec 05 §18, decision 0049): before and after a
//! tool, when an answer ends, when a chat starts. What they are and which
//! call each is for: `profile::hooks`.

use super::changes;
use super::turn::{checkpoint_before, TurnCtx};
use crate::library::schema::HookState;
use crate::library::{files_dir_for, get_meta, read_messages, workspace, HookRun, SessionMeta, ToolCallRecord, ToolStatus};
use crate::platform::paths::{strip_verbatim, RuntimePaths};
use crate::profile::config::load_config;
use crate::profile::hooks::{files_in, in_force, Action, Hook, InForce, Moment};
use crate::tools::exec_web::allow_list::folder_of;
use crate::tools::exec_web::{exec_subprocess, shell_call, workspace_cwd, SubprocOutcome, Subprocess};
use crate::tools::find_tool_def;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// `session.json` key of what `chat_start` hooks printed for the model; a
/// fork copies it.
pub(crate) const CONTEXT_KEY: &str = "hook_context";
/// `session.json` key: this incognito chat was told that a hook is left out.
const LEFT_OUT_KEY: &str = "hooks_left_out_said";
/// Notice code: an incognito chat leaves a `before_tool` command out.
pub(super) const LEFT_OUT: &str = "hooks_left_out";
/// Notice action: open Settings → Hooks.
const OPEN: Option<&str> = Some("open_hooks");

/// The `block` hooks that close files to `tool` in this chat.
pub(super) fn closing(paths: &RuntimePaths, session_id: &str, tool: &str) -> Vec<Hook> {
    let Ok(meta) = get_meta(paths, session_id) else { return Vec::new() };
    let folder = folder_of(&meta);
    in_force(paths).hooks.into_iter().filter(|h| h.is_for(Moment::BeforeTool, &folder) && h.closes(tool)).collect()
}

/// Once per turn, while the hooks file needs a look in Settings.
pub(super) async fn notice_unsettled(ctx: &TurnCtx<'_>) {
    let f = in_force(ctx.paths);
    let text = if f.unreadable.is_some() {
        "The hooks file can't be read, so tools are stopped. Settings → Hooks says why."
    } else if f.waiting {
        "Your hooks wait for your OK in Settings → Hooks. Until then their commands don't run, and the calls they would check are blocked."
    } else if f.unsettled {
        "The hooks file was changed outside Settings. The hooks you saved stay in force. Settings → Hooks shows the difference."
    } else if !f.problems.is_empty() {
        "A hook can't be used as it is written, so the tools it names are stopped. Settings → Hooks says why."
    } else {
        return;
    };
    ctx.notice("hooks_unsettled", text, OPEN).await;
}

// ---- files ------------------------------------------------------------------

/// A file of a call: the names it goes by (as written, cleaned up, and as it
/// is on disk) and its full path.
struct Named {
    names: Vec<String>,
    abs: Option<PathBuf>,
}

/// Characters a `.cmd` or `.bat` acts on when PowerShell hands it a file's
/// name: `x&calc.js` would start `calc`. No file can be called `x|calc`, but
/// a hook gets the name also when the call fails or hasn't run yet.
const CMD_CHARS: &[char] = &['&', '|', '<', '>', '^', '%', '"'];

impl Named {
    /// May a command get this file's name? Only the part inside the root
    /// counts: the user chose the rest.
    fn unsafe_name(&self) -> bool {
        cfg!(windows) && self.names.last().is_some_and(|n| n.contains(CMD_CHARS) || n.contains(char::is_control))
    }
}

fn named(paths: &RuntimePaths, meta: &SessionMeta, raw: &str) -> Named {
    let clean = raw.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`').trim().replace('\\', "/");
    let written = if clean.starts_with("@/") || clean.starts_with("files/") { clean } else { format!("files/{clean}") };
    let mut names = vec![written];
    let Ok(w) = workspace::resolve(paths, meta, raw, false) else { return Named { names, abs: None } };
    let real = real_path(&w.abs);
    let real_rel = real.strip_prefix(&w.root_dir).map(|r| r.to_string_lossy().replace('\\', "/")).ok();
    let real_name = real_rel.map(|rel| workspace::WsPath { rel, ..w.clone() }.display());
    for n in [Some(w.display()), real_name].into_iter().flatten() {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    Named { names, abs: Some(real) }
}

/// The path as it is on disk, also for a file that isn't there yet: links
/// and short names in its folders are followed, and Windows drops dots and
/// spaces at the end of a name.
fn real_path(abs: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = abs;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(strip_verbatim(&real), |p, name: &String| p.join(name));
        }
        let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else { return abs.to_path_buf() };
        let name = name.to_string_lossy();
        rest.push(if cfg!(windows) { name.trim_end_matches(['.', ' ']).to_string() } else { name.into_owned() });
        at = parent;
    }
}

/// What a call names, with the file a skill reads: that one can be in the
/// linked folder.
fn files_of(m: &Moments<'_>, rec: &ToolCallRecord) -> Vec<Named> {
    let (paths, meta) = (m.ctx.paths, &m.meta);
    if rec.name == "load_skill" {
        let real = crate::profile::skills::file_asked_for(paths, meta, &rec.args).map(|p| strip_verbatim(&p));
        let inside = real.and_then(|p| Some(p.strip_prefix(workspace::linked_dir(meta)?).ok()?.to_string_lossy().replace('\\', "/")));
        return inside.into_iter().map(|rel| named(paths, meta, &format!("@/{rel}"))).collect();
    }
    files_in(&rec.name, &rec.args).iter().map(|raw| named(paths, meta, raw)).collect()
}

// ---- one hook -----------------------------------------------------------------

enum End {
    Exit(i32),
    TimedOut(u64),
    NoStart(String),
    Cancelled,
}

struct Ran {
    end: End,
    /// What it printed, cut to `limits.hook_output_max_chars`.
    out: String,
    ms: u64,
}

impl Ran {
    fn ok(&self) -> bool {
        matches!(self.end, End::Exit(0))
    }

    /// Why it failed: its own words, else what happened.
    fn why(&self) -> String {
        let what = match &self.end {
            End::Exit(code) => format!("exit code {code}"),
            End::TimedOut(s) => format!("timed out after {s} s"),
            End::NoStart(e) => format!("could not start: {e}"),
            End::Cancelled => "stopped".into(),
        };
        match &self.end {
            End::Exit(_) if !self.out.is_empty() => self.out.clone(),
            _ if !self.out.is_empty() => format!("{what}\n{}", self.out),
            _ => what,
        }
    }

    fn state(&self, on_failure: HookState) -> HookState {
        if self.ok() { HookState::Done } else { on_failure }
    }
}

/// The start and, mostly, the end: a failing test run says why there.
fn cut(text: &str, cap: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= cap {
        return text.to_string();
    }
    let head = cap / 4;
    let (start, end): (String, String) = (chars[..head].iter().collect(), chars[chars.len() - (cap - head)..].iter().collect());
    format!("{start}\n… ({} characters left out) …\n{end}", chars.len() - cap)
}

/// Everything outside ASCII as `\uXXXX`: PowerShell 5.1 reads its input in
/// the console's old code page.
fn ascii_json(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out.push_str(&format!("\\u{u:04x}")));
        }
    }
    out
}

/// What a hook adds to what the model reads. Its text can't close the tag.
fn block(name: &str, failed: bool, text: &str) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    let text = TAG.get_or_init(|| regex::Regex::new(r"(?i)<(\s*/?\s*hook)").expect("valid regex")).replace_all(text, "&lt;$1");
    let name = name.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    format!("<hook name=\"{name}\"{}>\n{text}\n</hook>", if failed { " failed=\"true\"" } else { "" })
}

/// The hooks of one moment in this chat.
struct Moments<'a> {
    ctx: &'a TurnCtx<'a>,
    on: Moment,
    meta: SessionMeta,
    folder: String,
    call_id: Option<String>,
    stop: &'a CancellationToken,
}

impl<'a> Moments<'a> {
    fn new(ctx: &'a TurnCtx<'a>, on: Moment, call_id: Option<&str>, stop: &'a CancellationToken) -> Option<Self> {
        let meta = get_meta(ctx.paths, ctx.session_id).ok()?;
        Some(Self { folder: folder_of(&meta), ctx, on, meta, call_id: call_id.map(str::to_string), stop })
    }

    /// Commands get everything a call or a chat holds, so an incognito chat
    /// runs only those the user chose for it.
    fn left_out(&self, h: &Hook) -> bool {
        self.meta.incognito && !h.incognito && matches!(h.action, Action::Command(_))
    }

    /// The hooks to run, without those an incognito chat leaves out.
    fn hooks(&self, all: Vec<Hook>) -> Vec<Hook> {
        all.into_iter().filter(|h| h.is_for(self.on, &self.folder) && !self.left_out(h)).collect()
    }

    async fn say(&self, name: &str, state: &str, ran: Option<(u64, &str)>) {
        let mut ev = json!({ "name": name, "event": self.on.as_str(), "state": state });
        if let Some(id) = &self.call_id {
            ev["call_id"] = json!(id);
        }
        if let Some((ms, output)) = ran {
            ev["ms"] = json!(ms);
            ev["output"] = json!(output);
        }
        self.ctx.send("turn.hook", ev).await;
    }

    fn record(&self, name: &str, state: HookState, ms: u64, output: Option<String>) -> HookRun {
        HookRun { name: name.to_string(), event: self.on.as_str().to_string(), state, ms, output: output.filter(|o| !o.is_empty()) }
    }

    /// Run a command hook. `more` joins the fields every hook gets.
    async fn run(&self, h: &Hook, command: &str, more: &Value, files: &[Named], on_failure: HookState) -> Ran {
        let (ctx, paths) = (self.ctx, self.ctx.paths);
        self.say(&h.name, "running", None).await;
        // What it changes belongs to the turn, like a command of the model's.
        let _ = checkpoint_before(ctx, "run_command", &json!({})).await;
        let limits = load_config(paths).unwrap_or_default().limits;
        let timeout_s = h.timeout_s.unwrap_or(limits.hook_timeout_s);
        let shown = |p: &Path| p.to_string_lossy().into_owned();
        let mut input = json!({
            "event": self.on.as_str(),
            "hook": h.name,
            "chat_id": ctx.session_id,
            "incognito": self.meta.incognito,
            "plan_mode": self.meta.plan_mode,
            "workspace": workspace_cwd(paths, ctx.session_id).map(|p| shown(&p)).unwrap_or_default(),
            "files_dir": files_dir_for(paths, ctx.session_id).map(|p| shown(&strip_verbatim(&p))).unwrap_or_default(),
            "model": { "id": ctx.model.id, "provider": ctx.model.provider, "leaves_pc": !ctx.model.sends_to.is_empty() },
            "sub_agent": ctx.sub_agent,
        });
        for (k, v) in more.as_object().into_iter().flatten() {
            input[k] = v.clone();
        }
        // For a move or a copy, the new name.
        let path = files.last().and_then(|f| f.abs.as_deref());
        let env = vec![
            ("ORCHID_HOOK_EVENT", self.on.as_str().to_string()),
            ("ORCHID_HOOK_TOOL", more.pointer("/tool/name").and_then(Value::as_str).unwrap_or("").to_string()),
            ("ORCHID_HOOK_PATH", path.map(shown).unwrap_or_default()),
        ];
        let started = Instant::now();
        let result = match workspace_cwd(paths, ctx.session_id) {
            _ if self.stop.is_cancelled() => Ok((SubprocOutcome::Cancelled, String::new(), false)),
            _ if files.iter().any(Named::unsafe_name) => {
                Err("a file name with & | < > ^ or % could run as a command. Use a name without them.".to_string())
            }
            Err(e) => Err(e),
            Ok(cwd) => {
                let (exe, args) = shell_call(&cwd, command, self.on == Moment::BeforeTool);
                let run = Subprocess { exe, args: &args, cwd: &cwd, timeout_s, stdin: Some(ascii_json(&input)), env, watch_files: false, stop: Some(self.stop.clone()) };
                exec_subprocess(paths, run, ctx.session_id, ctx.ctrl).await
            }
        };
        let ms = started.elapsed().as_millis() as u64;
        let (end, out) = match result {
            Ok((SubprocOutcome::Exited(code), out, _)) => (End::Exit(code), out),
            Ok((SubprocOutcome::TimedOut, out, _)) => (End::TimedOut(timeout_s), out),
            Ok((SubprocOutcome::Cancelled, out, _)) => (End::Cancelled, out),
            Err(e) => (End::NoStart(e), String::new()),
        };
        let ran = Ran { end, out: cut(&out, limits.hook_output_max_chars), ms };
        let state = if ran.ok() { "done" } else if on_failure == HookState::Blocked { "blocked" } else { "failed" };
        let output = if ran.ok() { ran.out.clone() } else { ran.why() };
        self.say(&h.name, state, Some((ms, &output))).await;
        ran
    }
}

fn blocked_by(name: &str, why: &str) -> String {
    format!("Blocked by the user's hook \"{name}\": {why}")
}

// ---- tools --------------------------------------------------------------------

/// The call as hooks get it.
fn tool_input(paths: &RuntimePaths, rec: &ToolCallRecord, files: &[Named]) -> Value {
    let def = find_tool_def(paths, &rec.name);
    let paths: Vec<_> = files.iter().filter_map(|f| f.abs.as_ref()).map(|p| p.to_string_lossy()).collect();
    json!({ "name": rec.name, "group": def.map(|d| d.group_name()), "args": rec.args, "paths": paths })
}

/// `before_tool`: `Err` is what the model gets instead of a result.
pub(super) async fn before_tool(ctx: &TurnCtx<'_>, rec: &mut ToolCallRecord, stop: &CancellationToken) -> Result<(), String> {
    let InForce { hooks, problems, waiting, unreadable, .. } = in_force(ctx.paths);
    if let Some(why) = unreadable {
        return Err(format!("Blocked: the user's hooks can't be read ({why}), so no tool runs. The user can fix that in Settings → Hooks."));
    }
    if hooks.is_empty() && problems.is_empty() {
        return Ok(());
    }
    if let Some(p) = problems.iter().find(|p| p.stops_call(&rec.name, &rec.args)) {
        return Err(blocked_by(&p.name, &format!("it can't be used as it is written ({}) The user can fix it in Settings → Hooks.", p.reason)));
    }
    let Some(m) = Moments::new(ctx, Moment::BeforeTool, Some(&rec.call_id), stop) else {
        return Err("Blocked: the chat can't be read, so the user's hooks can't check this call.".into());
    };
    let files = files_of(&m, rec);
    let names: Vec<Vec<String>> = files.iter().map(|f| f.names.clone()).collect();
    let matching: Vec<Hook> = hooks.into_iter().filter(|h| h.is_for(m.on, &m.folder) && h.is_for_call(&rec.name, &names)).collect();
    if let Some(h) = matching.iter().find(|h| m.left_out(h)) {
        say_left_out(&m, h).await;
    }
    for h in m.hooks(matching) {
        match &h.action {
            Action::Block(why) => {
                m.say(&h.name, "blocked", Some((0, why))).await;
                rec.hooks.push(m.record(&h.name, HookState::Blocked, 0, None));
                return Err(blocked_by(&h.name, why));
            }
            Action::Command(_) if waiting => {
                let why = "it waits for the user's OK in Settings → Hooks, so it can't check this call.";
                m.say(&h.name, "blocked", Some((0, why))).await;
                rec.hooks.push(m.record(&h.name, HookState::Blocked, 0, None));
                return Err(blocked_by(&h.name, why));
            }
            Action::Command(command) => {
                let ran = m.run(&h, command, &json!({ "tool": tool_input(ctx.paths, rec, &files) }), &files, HookState::Blocked).await;
                rec.hooks.push(m.record(&h.name, ran.state(HookState::Blocked), ran.ms, None));
                if !ran.ok() {
                    return Err(blocked_by(&h.name, &ran.why()));
                }
                if !ran.out.is_empty() {
                    rec.hook_text.push_str(&format!("\n{}", block(&h.name, false, &ran.out)));
                }
            }
        }
    }
    Ok(())
}

/// Once per chat: nobody should count on a guard that isn't there.
async fn say_left_out(m: &Moments<'_>, h: &Hook) {
    let mut first = false;
    m.ctx.with_meta(|meta| first = meta.extra.insert(LEFT_OUT_KEY.into(), json!(true)).is_none()).await;
    if first {
        let text = format!("Incognito: the hook \"{}\" doesn't check calls in this chat. Settings → Hooks can turn it on for incognito chats.", h.name);
        m.ctx.notice(LEFT_OUT, &text, OPEN).await;
    }
}

/// A file as it was, to see whether a hook changed it: its text, or its
/// size and time.
#[derive(PartialEq)]
enum Seen {
    Text(Vec<u8>),
    Stamp(u64, Option<std::time::SystemTime>),
}

impl Seen {
    fn of(path: &Path, with_text: bool) -> Option<Self> {
        if with_text {
            return std::fs::read(path).ok().map(Self::Text);
        }
        let md = path.metadata().ok()?;
        Some(Self::Stamp(md.len(), md.modified().ok()))
    }
}

/// `after_tool`: the tool ran, whether it worked or not.
pub(super) async fn after_tool(ctx: &TurnCtx<'_>, rec: &mut ToolCallRecord, stop: &CancellationToken) {
    if !matches!(rec.status, ToolStatus::Done | ToolStatus::Error | ToolStatus::Timeout) || stop.is_cancelled() {
        return;
    }
    let f = in_force(ctx.paths);
    if f.waiting || f.hooks.iter().all(|h| h.on != Moment::AfterTool) {
        return;
    }
    let Some(m) = Moments::new(ctx, Moment::AfterTool, Some(&rec.call_id), stop) else { return };
    let files = files_of(&m, rec);
    let names: Vec<Vec<String>> = files.iter().map(|f| f.names.clone()).collect();
    let hooks: Vec<Hook> = m.hooks(f.hooks).into_iter().filter(|h| h.is_for_call(&rec.name, &names)).collect();
    if hooks.is_empty() {
        return;
    }
    // A formatter would make the model's next edit miss.
    let written = files.last().and_then(|f| f.abs.clone()).filter(|_| find_tool_def(ctx.paths, &rec.name).is_some_and(|d| d.group == "files_write"));
    // A copy can be huge; what the model wrote is not.
    let with_text = matches!(rec.name.as_str(), "write_file" | "edit_file");
    let look = || {
        let written = written.clone();
        async move { tokio::task::spawn_blocking(move || Seen::of(&written?, with_text)).await.ok().flatten() }
    };
    let before = look().await;
    let input = json!({ "tool": tool_input(ctx.paths, rec, &files), "result": { "status": rec.status, "exit_code": rec.exit_code, "output": rec.output } });
    for h in hooks {
        let Action::Command(command) = &h.action else { continue };
        let ran = m.run(&h, command, &input, &files, HookState::Failed).await;
        rec.hooks.push(m.record(&h.name, ran.state(HookState::Failed), ran.ms, None));
        if stop.is_cancelled() {
            break;
        }
        let text = if ran.ok() { ran.out } else { ran.why() };
        if !text.is_empty() {
            let failed = rec.hooks.last().is_some_and(|r| r.state == HookState::Failed);
            rec.hook_text.push_str(&format!("\n{}", block(&h.name, failed, &text)));
        }
    }
    if before.is_some() && look().await != before {
        rec.hook_text.push_str("\nThe hook changed this file: read it again before editing it.");
    }
}

// ---- the answer and the chat ----------------------------------------------------

/// `turn_end`: what the model gets when a check of the user's fails and it
/// may work on (`again`). `at_limit`: the turn used up its rounds.
pub(super) async fn turn_end(ctx: &TurnCtx<'_>, at_limit: bool, again: bool, runs: &mut Vec<HookRun>, stop: &CancellationToken) -> Option<String> {
    let f = in_force(ctx.paths);
    if f.waiting || f.hooks.iter().all(|h| h.on != Moment::TurnEnd) {
        return None;
    }
    let m = Moments::new(ctx, Moment::TurnEnd, None, stop)?;
    let hooks = m.hooks(f.hooks);
    if hooks.is_empty() {
        return None;
    }
    let (paths, session_id, turn_id) = (ctx.paths.clone(), ctx.session_id.to_string(), ctx.turn_id.clone());
    let changed = tokio::task::spawn_blocking(move || changes::of_turn(&paths, &session_id, &turn_id)).await.unwrap_or_default();
    let input = json!({
        "stop_reason": if at_limit { "max_rounds" } else { "done" },
        "changed": changed.iter().map(|(path, status)| json!({ "path": path, "status": status })).collect::<Vec<_>>(),
    });
    let mut for_model = Vec::new();
    for h in hooks.iter().filter(|h| h.matches_file(&[]) || changed.iter().any(|(p, _)| h.matches_file(std::slice::from_ref(p)))) {
        let Action::Command(command) = &h.action else { continue };
        let ran = m.run(h, command, &input, &[], HookState::Failed).await;
        let text = if ran.ok() { ran.out.clone() } else { ran.why() };
        runs.push(m.record(&h.name, ran.state(HookState::Failed), ran.ms, Some(text.clone())));
        if stop.is_cancelled() {
            return None;
        }
        match ran.end {
            End::Exit(0) => {}
            End::Exit(_) if again => for_model.push(block(&h.name, true, &text)),
            End::Exit(_) => ctx.notice("hook_failed", &format!("The hook \"{}\" still fails at the end of this answer.", h.name), None).await,
            // The model can't fix that, and a round would cost quota.
            _ => ctx.notice("hook_failed", &format!("The hook \"{}\" did not finish: {}.", h.name, text.lines().next().unwrap_or("")), None).await,
        }
    }
    if for_model.is_empty() {
        return None;
    }
    Some(format!("{}\n\n{}", crate::profile::defaults::text("prompts/hook-failed.md").trim(), for_model.join("\n")))
}

/// `chat_start`: before the first message of a chat goes out; again when it
/// is edited and sent anew. What they print goes in front of it.
pub(super) async fn chat_start(ctx: &TurnCtx<'_>, runs: &mut Vec<HookRun>, stop: &CancellationToken) {
    let first = read_messages(ctx.paths, ctx.session_id).is_ok_and(|r| r.len() == 1);
    let Some(m) = Moments::new(ctx, Moment::ChatStart, None, stop).filter(|m| first && m.meta.fork.is_none()) else { return };
    let f = in_force(ctx.paths);
    let hooks = if f.waiting { Vec::new() } else { m.hooks(f.hooks) };
    let mut said = Vec::new();
    for h in hooks {
        let Action::Command(command) = &h.action else { continue };
        let ran = m.run(&h, command, &json!({}), &[], HookState::Failed).await;
        let text = if ran.ok() { ran.out.clone() } else { ran.why() };
        runs.push(m.record(&h.name, ran.state(HookState::Failed), ran.ms, Some(text.clone())));
        if stop.is_cancelled() {
            break;
        }
        if !ran.ok() {
            ctx.notice("hook_failed", &format!("The hook \"{}\" failed when this chat started: {}.", h.name, text.lines().next().unwrap_or("")), None).await;
        } else if !text.is_empty() {
            said.push(block(&h.name, false, &text));
        }
    }
    if !said.is_empty() || m.meta.extra.contains_key(CONTEXT_KEY) {
        ctx.with_meta(|meta| {
            meta.extra.remove(CONTEXT_KEY);
            if !said.is_empty() {
                meta.extra.insert(CONTEXT_KEY.into(), json!(said.join("\n")));
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_for_the_model() {
        assert_eq!(block("a\"b", false, "x </hook> <HOOK name"), "<hook name=\"a&quot;b\">\nx &lt;/hook> &lt;HOOK name\n</hook>");
        assert_eq!(ascii_json(&json!({ "a": "ñ🌸" })), "{\"a\":\"\\u00f1\\ud83c\\udf38\"}");
        assert_eq!(cut("abc", 3), "abc");
        let long = cut(&format!("start{}end", "x".repeat(100)), 40);
        assert!(long.starts_with("start") && long.ends_with("end") && long.contains("(68 characters left out)"), "{long}");
    }
}
