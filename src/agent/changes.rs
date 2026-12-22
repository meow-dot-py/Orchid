//! `changes` on `delegate` (spec 05 §13): the real diff of what the model
//! changed, taken from the checkpoints, so a reviewer doesn't depend on what
//! the delegating model says it changed. Nothing here writes to the
//! checkpoints. It reads every snapshotted file, so run it off the async
//! threads.

use crate::library::checkpoints::{self, Manifest, Now};
use crate::library::private::Names;
use crate::library::workspace::GitIgnore;
use crate::library::{get_meta, read_messages, MessageRecord, ToolCallRecord};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::load_config;
use crate::tools::find_tool_def;
use serde_json::{json, Value};
use similar::{ChangeTag, TextDiff};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    /// Since the user's last message.
    Turn,
    /// Everything this chat changed and nobody undid.
    Chat,
}

impl Scope {
    /// The `changes` argument: `None` when it wasn't given.
    pub(super) fn from_args(args: &Value) -> Result<Option<Self>, String> {
        match args.get("changes") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_str().map(str::trim) {
                Some("") => Ok(None),
                Some("turn") => Ok(Some(Self::Turn)),
                Some("chat") => Ok(Some(Self::Chat)),
                _ => Err("Error [invalid_arg]: changes must be \"turn\" or \"chat\". Hint: \"turn\" is what changed since the user's last message, \"chat\" is everything this chat changed.".into()),
            },
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Chat => "chat",
        }
    }
}

pub(super) struct ChangedFile {
    /// `files/x` or `@/x`.
    path: String,
    status: &'static str,
    /// Lines added and removed, when a diff was made.
    lines: Option<(usize, usize)>,
    /// Why its content is not in the block.
    left_out: Option<&'static str>,
}

pub(super) struct Changes {
    pub(super) scope: Scope,
    /// The `<changes>` block, exactly as the sub-agent gets it.
    pub(super) block: String,
    files: Vec<ChangedFile>,
}

impl Changes {
    /// For the approval card.
    pub(super) fn preview(&self) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|f| json!({ "path": f.path, "status": f.status, "added": f.lines.map(|l| l.0), "removed": f.lines.map(|l| l.1), "left_out": f.left_out }))
            .collect();
        json!({ "scope": self.scope.as_str(), "files": files })
    }

    /// For the sub-agent's card and transcript.
    pub(super) fn summary(&self) -> Value {
        json!({ "scope": self.scope.as_str(), "files": self.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>() })
    }
}

pub(super) struct Limits {
    /// Size of the whole block, in bytes (never fewer than its characters).
    pub(super) max_bytes: usize,
    /// Longest time one file's diff may take.
    pub(super) per_file: Duration,
}

const IGNORED: &str = "ignored by .gitignore";
const SECRET: &str = "named like a secret";
const CLOSED: &str = "closed by a hook of the user's";
const DELETED: &str = "deleted";
const TOO_BIG: &str = "no room";
const TOO_SLOW: &str = "too slow to compare";
/// Share of the block kept for the list of files that didn't fit.
const NAMES_SHARE: usize = 5;
/// All diffs together may take this many times one file's limit.
const TOTAL_TIME: u32 = 10;

/// Text from a file can't open or close the block, as with fetched pages
/// (05 §9, decision 0043).
fn neutralize(text: &str) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    TAG.get_or_init(|| regex::Regex::new(r"(?i)<(\s*/?\s*changes)").expect("valid regex")).replace_all(text, "&lt;$1").into_owned()
}

fn as_text(bytes: &[u8]) -> Option<&str> {
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// A file that differs from how it was, before its diff is made. The texts
/// are empty when its content must not go out.
struct Raw {
    path: String,
    status: &'static str,
    before: Vec<u8>,
    now: Vec<u8>,
    left_out: Option<&'static str>,
}

struct Collected {
    raw: Vec<Raw>,
    missing: Vec<String>,
}

fn calls_of(r: &MessageRecord) -> Vec<&ToolCallRecord> {
    match r {
        MessageRecord::Assistant(a) => a.rounds.iter().flat_map(|r| &r.tool_calls).collect(),
        _ => Vec::new(),
    }
}

/// Which files differ from before the scope's first change, with both texts,
/// and what this can't know.
fn collect(paths: &RuntimePaths, session_id: &str, turn_id: &str, scope: Scope) -> Result<Collected, String> {
    let meta = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let records = read_messages(paths, session_id).map_err(|e| e.to_string())?;
    let roots = checkpoints::roots_for(paths, session_id);
    // Ids are ULIDs: every turn after the answer before the user's last
    // message belongs to that message (a continued answer is several turns).
    let asked = records.iter().rposition(|r| matches!(r, MessageRecord::User(_))).unwrap_or(0);
    let answered = records[..asked].iter().rev().find(|r| matches!(r, MessageRecord::Assistant(_))).map(|r| r.id().to_string());
    let in_scope = |m: &Manifest| scope == Scope::Chat || m.turn_id == turn_id || answered.as_ref().is_none_or(|a| m.turn_id > *a);

    let mut base: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    let mut rules: Vec<(String, GitIgnore)> = roots.iter().map(|(n, d)| (n.clone(), GitIgnore::private_in(n, d))).collect();
    let mut elsewhere: BTreeSet<String> = BTreeSet::new();
    let (mut cut_short, mut commands, mut folder_unknown) = (false, false, false);
    for m in checkpoints::list_all(paths, session_id).into_iter().filter(|m| in_scope(m)) {
        let live = m.turn_id == turn_id;
        if m.tree.is_some() && !live {
            cut_short = true;
            continue;
        }
        let here = |root: &str| root != "linked" || m.linked.as_deref().is_none_or(|l| roots.iter().any(|(n, d)| n == "linked" && d.as_path() == Path::new(l)));
        rules.extend(checkpoints::rules_at_start(paths, session_id, &m).into_iter().filter(|(root, _)| here(root)));
        for e in m.entries.iter().filter(|e| !e.undone) {
            // From before Phase 8.4: it may be another folder's file.
            if e.root == "linked" && m.linked.is_none() {
                folder_unknown = true;
                continue;
            }
            if here(&e.root) {
                base.entry((e.root.clone(), e.path.clone())).or_insert_with(|| e.before.clone());
            } else if let Some(name) = m.linked.as_deref().and_then(|l| Path::new(l).file_name()) {
                elsewhere.insert(name.to_string_lossy().into_owned());
            }
        }
        if live && m.tree.is_some() {
            commands = true;
            let its = checkpoints::turn_roots(paths, session_id, turn_id);
            for (root, path, before) in checkpoints::changed_since_tree(paths, session_id, &m, &its, &checkpoints::ignored_in(&its)) {
                if here(&root) {
                    base.entry((root, path)).or_insert(before);
                }
            }
        }
    }

    // Files named like a secret too (05 §5.1).
    let secrets = load_config(paths).unwrap_or_default().guards.ask_on_private_files.then(|| Names::load(paths));
    let closed = super::hooks::closing(paths, session_id, "read_file");
    let mut raw = Vec::new();
    for ((root, path), before) in base {
        let shown = if root == "linked" { format!("@/{path}") } else { format!("{root}/{path}") };
        let hidden = if closed.iter().any(|h| h.matches_file(std::slice::from_ref(&shown))) {
            Some(CLOSED)
        } else if rules.iter().any(|(n, g)| *n == root && g.is_ignored(&path, false)) {
            Some(IGNORED)
        } else {
            secrets.as_ref().filter(|s| s.is_secret(&path)).map(|_| SECRET)
        };
        let old = before.as_ref().map(|b| checkpoints::read_blob(paths, session_id, b));
        let mut f = Raw {
            path: shown,
            status: if before.is_some() { "changed" } else { "new" },
            before: Vec::new(),
            now: Vec::new(),
            left_out: None,
        };
        match checkpoints::file_now(&roots, &root, &path) {
            Now::Absent if before.is_none() => continue,
            Now::Absent => (f.status, f.left_out) = (DELETED, Some(DELETED)),
            Now::Unreadable(why) => f.left_out = Some(why),
            Now::Bytes(now) => {
                match old {
                    Some(Ok(old)) if old == now => continue,
                    Some(Ok(old)) => f.before = old,
                    Some(Err(_)) => f.left_out = Some("its earlier content is gone"),
                    None => {}
                }
                f.now = now;
            }
        }
        if hidden.is_some() {
            (f.before, f.now, f.left_out) = (Vec::new(), Vec::new(), hidden);
        }
        raw.push(f);
    }

    // What the list may not show, said only when it applies.
    let mut missing = Vec::new();
    let past = if scope == Scope::Chat { &records[..] } else { &records[asked..] };
    commands |= past.iter().flat_map(calls_of).any(|c| c.checkpoint.is_some() && (c.mcp.is_some() || find_tool_def(paths, &c.name).is_some_and(|d| d.is_subprocess)));
    if commands {
        missing.push("changes that commands made to ignored files or to files over 20 MB".to_string());
    }
    if cut_short {
        missing.push("changes of an answer that a crash cut short".into());
    }
    if folder_unknown {
        missing.push("changes in the linked folder from before Orchid noted which folder it was".into());
    }
    if scope == Scope::Chat {
        if checkpoints::was_pruned(paths, session_id) {
            missing.push("changes of the oldest answers, whose undo data was already removed".into());
        }
        let forked = meta.fork.as_ref().and_then(|f| records.iter().position(|r| r.id() == f.from_message_id));
        if forked.is_some_and(|at| records[..=at].iter().flat_map(calls_of).any(|c| c.checkpoint.is_some())) {
            missing.push("changes made before this chat was forked from another".into());
        }
    }
    if !elsewhere.is_empty() {
        missing.push(format!("changes made in another folder the chat was linked to then ({})", elsewhere.into_iter().collect::<Vec<_>>().join(", ")));
    }
    Ok(Collected { raw, missing })
}

/// What this turn has changed so far: how tools write each file, and its
/// status. For the `turn_end` hooks (05 §18).
pub(super) fn of_turn(paths: &RuntimePaths, session_id: &str, turn_id: &str) -> Vec<(String, &'static str)> {
    let Some(m) = checkpoints::get(paths, session_id, turn_id) else { return Vec::new() };
    let roots = checkpoints::turn_roots(paths, session_id, turn_id);
    let mut base: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    for e in m.entries.iter().filter(|e| !e.undone) {
        base.entry((e.root.clone(), e.path.clone())).or_insert_with(|| e.before.clone());
    }
    for (root, path, before) in checkpoints::changed_since_tree(paths, session_id, &m, &roots, &checkpoints::ignored_in(&roots)) {
        base.entry((root, path)).or_insert(before);
    }
    base.into_iter()
        .filter_map(|((root, path), before)| {
            let status = match (&before, checkpoints::file_now(&roots, &root, &path)) {
                (None, Now::Absent) => return None,
                (Some(_), Now::Absent) => DELETED,
                (None, _) => "new",
                (Some(b), Now::Bytes(now)) if checkpoints::read_blob(paths, session_id, b).is_ok_and(|old| old == now) => return None,
                (Some(_), _) => "changed",
            };
            Some((if root == "linked" { format!("@/{path}") } else { format!("{root}/{path}") }, status))
        })
        .collect()
}

/// Build the block, or the typed error the model gets instead.
pub(super) fn build(paths: &RuntimePaths, session_id: &str, turn_id: &str, scope: Scope, limits: &Limits) -> Result<Changes, String> {
    let Collected { raw, missing } = collect(paths, session_id, turn_id, scope).map_err(|e| format!("Error [changes_failed]: {e}"))?;
    let not_shown = if missing.is_empty() { String::new() } else { format!(" Not shown: {}.", missing.join("; ")) };
    let what = if scope == Scope::Turn { "since the user's last message" } else { "in this chat" };
    if raw.is_empty() {
        let hint = if scope == Scope::Turn { "if the work is from earlier in the chat, use changes: \"chat\"" } else { "to have existing files reviewed, attach them with files" };
        return Err(format!("Error [no_changes]: no file change is recorded {what}, so there is nothing to review.{not_shown} Hint: {hint}."));
    }

    let until = Instant::now() + limits.per_file * TOTAL_TIME;
    let mut files = Vec::with_capacity(raw.len());
    // Index into `files`, and the diff's text.
    let mut diffs: Vec<(usize, String)> = Vec::new();
    for (i, f) in raw.into_iter().enumerate() {
        let mut file = ChangedFile { path: f.path, status: f.status, lines: None, left_out: f.left_out };
        if file.left_out.is_none() {
            match diff(&file.path, &f.before, &f.now, until.saturating_duration_since(Instant::now()).min(limits.per_file)) {
                Ok((text, lines)) => {
                    if text.is_empty() {
                        file.left_out = Some("empty file");
                        files.push(file);
                        continue;
                    }
                    file.lines = Some(lines);
                    if text.len() <= limits.max_bytes {
                        diffs.push((i, text));
                    } else {
                        // Not kept in memory meanwhile: it can't fit.
                        file.left_out = Some(TOO_BIG);
                    }
                }
                Err(why) => file.left_out = Some(why),
            }
        }
        files.push(file);
    }

    let head = format!(
        "<changes scope=\"{}\">\n{}\n{} file{} changed {what}.{}",
        scope.as_str(),
        crate::profile::defaults::text("prompts/changes.md").trim(),
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        neutralize(&not_shown),
    );
    const TAIL: &str = "\n</changes>";
    const LIST: &str = "\n\nNamed without their content:";
    let line = |f: &ChangedFile| {
        let lines = f.lines.map(|(a, r)| format!(", +{a} -{r} lines")).unwrap_or_default();
        let why = f.left_out.filter(|w| *w != f.status).map(|w| format!(", {w}")).unwrap_or_default();
        let open = if matches!(f.left_out, Some(TOO_BIG | TOO_SLOW)) { ": open it with read_file" } else { "" };
        neutralize(&format!("\n- {} ({}{lines}{why}){open}", f.path, f.status))
    };

    // The smallest diffs first, so one generated file can't push out the
    // rest; a diff goes in whole or not at all.
    let room = limits.max_bytes.saturating_sub(head.len() + TAIL.len() + LIST.len());
    let names: usize = files.iter().map(|f| line(f).len() + TOO_BIG.len() + 26).sum();
    let mut room_for_diffs = if names + diffs.iter().map(|(_, d)| d.len() + 2).sum::<usize>() <= room { room } else { room - names.min(room / NAMES_SHARE) };
    diffs.sort_by_key(|(_, d)| d.len());
    let mut inside: BTreeMap<usize, String> = BTreeMap::new();
    for (i, d) in diffs {
        if d.len() + 2 <= room_for_diffs {
            room_for_diffs -= d.len() + 2;
            inside.insert(i, d);
        } else {
            files[i].left_out = Some(TOO_BIG);
        }
    }

    let mut block = head;
    for d in inside.values() {
        block.push_str("\n\n");
        block.push_str(d.trim_end_matches('\n'));
    }
    let outside: Vec<String> = files.iter().enumerate().filter(|(i, _)| !inside.contains_key(i)).map(|(_, f)| line(f)).collect();
    if !outside.is_empty() {
        block.push_str(LIST);
        // Room for the "and N more" line itself.
        const MORE: usize = 40;
        for (n, l) in outside.iter().enumerate() {
            if block.len() + l.len() + TAIL.len() + MORE > limits.max_bytes {
                block.push_str(&format!("\n- … and {} more files", outside.len() - n));
                break;
            }
            block.push_str(l);
        }
    }
    block.push_str(TAIL);
    Ok(Changes { scope, block, files })
}

/// One file's unified diff with its added and removed lines, or why not.
fn diff(path: &str, before: &[u8], now: &[u8], limit: Duration) -> Result<(String, (usize, usize)), &'static str> {
    let (Some(a), Some(b)) = (as_text(before), as_text(now)) else { return Err("not text") };
    if limit.is_zero() {
        return Err(TOO_SLOW);
    }
    let t0 = Instant::now();
    // Past its time limit `similar` gives a coarse diff: not worth sending.
    let d = TextDiff::configure().timeout(limit).diff_lines(a, b);
    if t0.elapsed() >= limit {
        return Err(TOO_SLOW);
    }
    let count = |tag| d.iter_all_changes().filter(|c| c.tag() == tag).count();
    let text = d.unified_diff().context_radius(3).header(path, path).to_string();
    Ok((neutralize(&text), (count(ChangeTag::Insert), count(ChangeTag::Delete))))
}
