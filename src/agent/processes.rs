//! The model's side of background processes (spec 05 §20): starting one with
//! `run_command`, `check_process`, `stop_process`, and the `<processes>`
//! note.

use super::history::left_out;
use super::turn::TurnCtx;
use crate::library::schema::{ProcessSeen, ProcessesNote};
use crate::library::{read_messages, rewrite_messages, MessageRecord, ToolCallRecord, ToolStatus};
use crate::processes::{short, Process, Reading, State};
use crate::profile::config::load_config;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const CHECK: &str = "check_process";
pub(crate) const STOP: &str = "stop_process";
/// Left of a result for what is said about the output.
const HEAD_CHARS: usize = 700;
/// How long a check waits when the model doesn't say.
const DEFAULT_WAIT_S: u64 = 5;

/// A `run_command` that asks to go on in the background. Small models write
/// the word instead of the value.
pub(crate) fn in_background(name: &str, args: &Value) -> bool {
    name == "run_command" && args.get("background").is_some_and(|b| b.as_bool().unwrap_or_else(|| b.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))))
}

pub(super) fn handles(name: &str, args: &Value) -> bool {
    is_about_one(name) || in_background(name, args)
}

/// They only reach what the chat started with the user's yes, so the level
/// `ask` doesn't apply to them.
pub(super) fn is_about_one(name: &str) -> bool {
    matches!(name, CHECK | STOP)
}

fn id_of(args: &Value) -> String {
    match args.get("id") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => format!("p{n}"),
        _ => String::new(),
    }
}

/// A whole number, also written as text.
fn number(args: &Value, key: &str) -> Option<u64> {
    let v = args.get(key)?;
    v.as_u64().or_else(|| v.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64)).or_else(|| v.as_str()?.trim().replace(',', "").parse().ok())
}

/// The command whose output a check would send, and the providers it goes to
/// that had no yes for it yet.
pub(super) fn output_for(ctx: &TurnCtx<'_>, rec: &ToolCallRecord) -> Option<(String, Vec<String>)> {
    let p = (rec.name == CHECK).then(|| ctx.processes.get(ctx.session_id, &id_of(&rec.args)))??;
    let to = p.not_allowed(&ctx.model.sends_to);
    Some((p.command.clone(), to))
}

/// The user said yes to a card about it.
pub(super) fn allowed(ctx: &TurnCtx<'_>, rec: &ToolCallRecord) {
    if let Some(p) = ctx.processes.get(ctx.session_id, &id_of(&rec.args)) {
        p.allow(&p.not_allowed(&ctx.model.sends_to));
    }
}

pub(super) async fn run(ctx: &TurnCtx<'_>, rec: &mut ToolCallRecord, stop: &CancellationToken) {
    let cfg = load_config(ctx.paths).unwrap_or_default();
    let (cap_min, cap_max) = crate::tools::TOOL_OUTPUT_CAP_BOUNDS;
    let max = cfg.limits.tool_output_max_chars.clamp(cap_min, cap_max).saturating_sub(HEAD_CHARS).max(200);
    if !is_about_one(&rec.name) {
        return start(ctx, rec, Duration::from_secs(cfg.limits.background_first_wait_s), max, stop).await;
    }
    let id = id_of(&rec.args);
    let Some(p) = ctx.processes.get(ctx.session_id, &id) else {
        (rec.status, rec.output) = (ToolStatus::Error, format!("{}: Error [not_found]: no process with the id \"{id}\" is known here; it ended with Orchid, or belongs to the chat this one was forked from.{}", rec.name, known(ctx)));
        return;
    };
    if rec.name == STOP {
        let ran = p.now().state.active();
        ctx.processes.stop(&p, "by the model").await;
        rec.artifacts_changed = ran;
        // Its command names a private file this model has had no yes for.
        let to = p.not_allowed(&ctx.model.sends_to);
        if !to.is_empty() && super::private::ask_for(ctx, "run_command", &serde_json::json!({ "command": p.command }), &to, stop).await.is_some() {
            rec.output = format!("{}\nIts output isn't shown: the command names a private file. check_process asks the user for it.", headline(&p));
        } else {
            rec.output = answer(&p, &p.read(None, max), None);
        }
        rec.status = ToolStatus::Done;
        rec.process = Some(seen(&p));
        return;
    }
    let offset = number(&rec.args, "offset");
    let longest = cfg.limits.background_max_wait_s;
    let wait = number(&rec.args, "wait_s").unwrap_or(if offset.is_some() { 0 } else { DEFAULT_WAIT_S }).min(longest);
    let text = rec.args.get("wait_for").and_then(Value::as_str).filter(|t| !t.is_empty());
    let began = std::time::Instant::now();
    p.wait(Duration::from_secs(wait), text, stop).await;
    if stop.is_cancelled() {
        (rec.status, rec.output) = (ToolStatus::Cancelled, format!("Cancelled by user. {id} goes on."));
        return;
    }
    let r = p.read(offset, max);
    // One that waits as long as it may isn't polling (05 §20.1).
    rec.fresh = r.fresh || began.elapsed() >= Duration::from_secs(longest);
    rec.output = answer(&p, &r, offset);
    if let (Some(t), true) = (text, p.now().state == State::Running) {
        if !r.part.text.contains(t) && r.part.skipped == 0 {
            rec.output.push_str(&format!("\n[\"{t}\" has not appeared after {}.]", span(began.elapsed())));
        }
    }
    rec.exit_code = p.now().exit_code.map(i64::from);
    rec.status = ToolStatus::Done;
    rec.process = Some(seen(&p));
}

async fn start(ctx: &TurnCtx<'_>, rec: &mut ToolCallRecord, first_wait: Duration, max: usize, stop: &CancellationToken) {
    let command = rec.args.get("command").and_then(Value::as_str).unwrap_or("").to_string();
    let p = match ctx.processes.start(ctx.session_id, &command, ctx.model.sends_to.clone()).await {
        Ok(p) => p,
        Err(e) => {
            (rec.status, rec.output) = (ToolStatus::Error, format!("run_command: {e}"));
            return;
        }
    };
    p.wait(first_wait, None, stop).await;
    // The model never gets its id, so nobody would ask after it.
    if stop.is_cancelled() {
        ctx.processes.stop(&p, "the answer was stopped before it had started").await;
        (rec.status, rec.output) = (ToolStatus::Cancelled, "Cancelled by user.".into());
        return;
    }
    let text = answer(&p, &p.read(None, max), None);
    let now = p.now();
    rec.process = Some(seen(&p));
    rec.exit_code = now.exit_code.map(i64::from);
    rec.artifacts_changed = true;
    let failed = now.exit_code.is_some_and(|c| c != 0) || now.state == State::Stopped;
    rec.status = if failed { ToolStatus::Error } else { ToolStatus::Done };
    rec.output = match now.state {
        State::Running => format!("Started {} in the background.\n{text}\n[It goes on after your answer. check_process shows more, stop_process ends it.]", p.id),
        _ => text,
    };
}

fn known(ctx: &TurnCtx<'_>) -> String {
    let ids: Vec<String> = ctx.processes.list(ctx.session_id).iter().map(|p| p.id.clone()).collect();
    if ids.is_empty() { String::new() } else { format!(" Known: {}.", ids.join(", ")) }
}

fn seen(p: &Process) -> ProcessSeen {
    ProcessSeen { id: p.id.clone(), command: p.command.clone(), state: p.now().state }
}

/// `2h 5m`, `3m 20s`, `0.4s`.
fn span(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=9 => format!("{:.1}s", d.as_secs_f32()),
        10..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

/// Its state in words, after "p1 " or "p1 (command): ".
fn state_of(p: &Process) -> String {
    let (now, ran) = (p.now(), span(p.ran()));
    let code = now.exit_code.map_or("without an exit code".into(), |c| format!("with exit code {c}"));
    match now.state {
        State::Running => format!("is running, for {ran} so far"),
        State::Left => format!("ended {code} after {ran}, but something it started still runs"),
        State::Stopped => format!("was stopped ({}) after {ran}", now.reason.unwrap_or_default()),
        State::Ended | State::Gone => format!("ended {code} after {ran}"),
    }
}

fn headline(p: &Process) -> String {
    format!("{} {}.", p.id, state_of(p))
}

/// What a read found, in words the model can act on.
fn answer(p: &Process, r: &Reading, offset: Option<u64>) -> String {
    let mut out = headline(p);
    let part = &r.part;
    if part.gone > 0 {
        out.push_str(&format!("\n[… {} KB earlier are gone: only the end is kept.]", part.gone.div_ceil(1024)));
    }
    if part.text.trim().is_empty() {
        out.push_str(match (offset, r.total) {
            (Some(_), _) => "\nNothing is there.",
            (None, 0) => "\nIt has printed nothing yet.",
            _ => "\nNo new output.",
        });
        return out;
    }
    out.push_str(&format!("\nOutput {}–{} of {}:", grouped(part.from), grouped(part.to), grouped(r.total)));
    if part.skipped > 0 {
        out.push_str(&format!("\n[… {} before this left out; offset {} reads them.]", grouped(part.skipped), part.from - part.skipped));
    }
    out.push('\n');
    out.push_str(part.text.trim_end());
    if offset.is_some() && part.to < r.total {
        out.push_str(&format!("\n[… goes on: offset {}.]", part.to));
    }
    out
}

fn grouped(n: u64) -> String {
    crate::tools::format_with_commas(n as usize)
}

/// What the model was told of each process in what it still reads, with
/// `but_last` leaving out the note of the last user message.
fn told(records: &[MessageRecord], but_last: bool) -> BTreeMap<String, ProcessSeen> {
    let last = records.iter().rposition(|r| matches!(r, MessageRecord::User(_)));
    let mut out = BTreeMap::new();
    for (i, r) in records.iter().enumerate().filter(|(i, _)| !left_out(records, *i)) {
        match r {
            MessageRecord::User(u) if !(but_last && Some(i) == last) => {
                out.extend(u.processes_note.iter().flat_map(|n| &n.processes).map(|p| (p.id.clone(), p.clone())));
            }
            MessageRecord::Assistant(a) => {
                out.extend(a.rounds.iter().flat_map(|r| &r.tool_calls).filter_map(|c| c.process.as_ref()).map(|p| (p.id.clone(), p.clone())));
            }
            _ => {}
        }
    }
    out
}

/// The `<processes>` note: what runs, and what isn't as the model was told
/// last (05 §20.5).
pub(super) fn note(ctx: &TurnCtx<'_>, records: &[MessageRecord], but_last: bool) -> Option<ProcessesNote> {
    let told = told(records, but_last);
    let now = ctx.processes.list(ctx.session_id);
    let clean = |c: &str| short(c).replace("</", "< /");
    let (mut lines, mut processes) = (Vec::new(), Vec::new());
    for p in &now {
        let s = seen(p);
        let news = told.get(&p.id).is_some_and(|t| t.state != s.state);
        if s.state.active() || news {
            let unread = if p.unread() { " It printed something you haven't read." } else { "" };
            lines.push(format!("- {} ({}) {}.{unread}", p.id, clean(&p.command), state_of(p)));
            processes.push(s);
        }
    }
    for t in told.into_values().filter(|t| t.state.active() && !now.iter().any(|p| p.id == t.id)) {
        lines.push(format!("- {} ({}) is gone: it ended with Orchid, or belongs to the chat this one was forked from.", t.id, clean(&t.command)));
        processes.push(ProcessSeen { state: State::Gone, ..t });
    }
    (!lines.is_empty()).then(|| ProcessesNote { text: format!("<processes>\n{}\n</processes>", lines.join("\n")), processes })
}

/// Continue and Retry send no message: the last one's note is written again,
/// as things are now.
pub(super) async fn renew_note(ctx: &TurnCtx<'_>) {
    let lock = ctx.locks.lock_for(ctx.session_id);
    let _g = lock.lock().await;
    if ctx.locks.is_deleted(ctx.session_id) {
        return;
    }
    let Ok(mut records) = read_messages(ctx.paths, ctx.session_id) else { return };
    let new = note(ctx, &records, true);
    let last = records.iter_mut().rev().find_map(|r| match r {
        MessageRecord::User(u) => Some(u),
        _ => None,
    });
    if let Some(u) = last.filter(|u| u.processes_note != new) {
        u.processes_note = new;
        let _ = rewrite_messages(ctx.paths, ctx.session_id, &records);
    }
}
