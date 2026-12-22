//! The user's hooks (spec 05 §18, 03 §2.2, decision 0049): what is in
//! `Profile/hooks.json`, the copy of it that Orchid goes by, the rules an
//! entry must follow, and which call each is for. Running them:
//! `agent::hooks`.

use super::config::AGENT_RANGES;
use crate::library::ids::new_ulid;
use crate::library::workspace::glob_to_regex;
use crate::platform::paths::{strip_verbatim, write_json_atomic, RuntimePaths};
use crate::mcp;
use crate::tools::all_tool_defs;
use crate::tools::exec_web::allow_list::{folder_applies, norm_folder};
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Added to the entries the API returns; never saved.
const STATE: &str = "state";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    BeforeTool,
    AfterTool,
    TurnEnd,
    ChatStart,
}

impl Moment {
    const ALL: [Self; 4] = [Self::BeforeTool, Self::AfterTool, Self::TurnEnd, Self::ChatStart];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BeforeTool => "before_tool",
            Self::AfterTool => "after_tool",
            Self::TurnEnd => "turn_end",
            Self::ChatStart => "chat_start",
        }
    }

    fn of_tools(self) -> bool {
        matches!(self, Self::BeforeTool | Self::AfterTool)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Refuse the call, with this reason.
    Block(String),
    Command(String),
}

/// `*.rs` (a file name) or `@/secrets/**` (a place).
#[derive(Debug, Clone)]
struct Pattern {
    place: bool,
    re: Regex,
}

/// An entry that follows the rules.
#[derive(Debug, Clone)]
pub struct Hook {
    pub name: String,
    pub on: Moment,
    pub enabled: bool,
    pub incognito: bool,
    pub action: Action,
    pub timeout_s: Option<u64>,
    /// Tool names, groups or `*`.
    tools: Vec<String>,
    paths: Vec<Pattern>,
    folder: String,
}

/// A rule an entry breaks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    /// Empty when the entry has none.
    pub id: String,
    pub name: String,
    /// The field to fix; empty for the whole entry.
    pub field: &'static str,
    pub reason: String,
    /// The tools it stops until it is fixed; `*` for all.
    #[serde(skip)]
    pub stops: Vec<String>,
}

/// Tools whose arguments name files, and the argument.
const FILE_ARGS: &[(&str, &[&str])] = &[
    ("read_file", &["path"]),
    ("view_image", &["path"]),
    ("edit_file", &["path"]),
    ("write_file", &["path"]),
    ("delete_file", &["path"]),
    ("move_file", &["from", "to"]),
    ("copy_file", &["from", "to"]),
    ("delegate", &["files"]),
];

/// Tools outside `files_read` that hand the model a file's text, or take it
/// where nothing closes it: the first file they name counts as read.
const ALSO_READ: &[&str] = &["view_image", "edit_file", "move_file", "copy_file", "load_skill"];

/// Can a hook for certain files be for this tool? A search names none, but
/// skips those a hook closes.
pub fn names_files(tool: &str) -> bool {
    tool == "search_files" || FILE_ARGS.iter().any(|(t, _)| *t == tool)
}

/// The files a call names, as the model wrote them.
pub fn files_in(tool: &str, args: &Value) -> Vec<String> {
    let keys = FILE_ARGS.iter().find(|(t, _)| *t == tool).map(|(_, k)| *k).unwrap_or_default();
    keys.iter()
        .filter_map(|k| args.get(k))
        .flat_map(|v| match v {
            Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            other => other.as_str().map(str::to_string).into_iter().collect::<Vec<_>>(),
        })
        .collect()
}

/// `tools` of an entry covers the tool `name`.
fn covers(tools: &[String], name: &str) -> bool {
    let group = all_tool_defs().into_iter().find(|t| t.name == name).map_or(Cow::Borrowed(""), |t| t.group);
    tools.iter().any(|t| t == "*" || t == name || *t == group || mcp::covers(t, name))
}

impl Hook {
    /// For a chat linked to `chat_folder`, and switched on.
    pub fn is_for(&self, on: Moment, chat_folder: &str) -> bool {
        self.enabled && self.on == on && folder_applies(&self.folder, chat_folder)
    }

    pub fn covers(&self, tool: &str) -> bool {
        covers(&self.tools, tool)
    }

    /// One of a file's names (`@/x`, `files/x`) matches, or the hook is for
    /// any file.
    pub fn matches_file(&self, names: &[String]) -> bool {
        self.paths.is_empty()
            || names.iter().any(|n| {
                self.paths.iter().any(|p| p.re.is_match(if p.place { n } else { n.rsplit('/').next().unwrap_or(n) }))
            })
    }

    /// Is this `before_tool` hook for a call that names `files` (each with
    /// all its names)? One that covers `read_file` is also for the other
    /// ways to read a file: attaching it to a sub-agent, and `ALSO_READ`
    /// when it is about certain files.
    pub fn is_for_call(&self, tool: &str, files: &[Vec<String>]) -> bool {
        let named = self.paths.is_empty() || files.iter().any(|f| self.matches_file(f));
        if named && self.covers(tool) {
            return true;
        }
        if self.on != Moment::BeforeTool || !self.covers("read_file") {
            return false;
        }
        if tool == "delegate" {
            return named && !files.is_empty();
        }
        !self.paths.is_empty() && ALSO_READ.contains(&tool) && files.first().is_some_and(|f| self.matches_file(f))
    }

    /// Closes the files it matches to `tool`: one that closes them to
    /// `read_file` closes them to every other way of reading them.
    pub fn closes(&self, tool: &str) -> bool {
        matches!(self.action, Action::Block(_)) && !self.paths.is_empty() && (self.covers("read_file") || self.covers(tool))
    }
}

/// Where `folder` leads, through a link or another drive letter: chats go by
/// the real path. It can wait on a network drive, so it is looked up when a
/// list is saved, not at each call.
fn real_folder(folder: &str) -> Option<String> {
    if matches!(folder.trim(), "" | "*") {
        return None;
    }
    fs::canonicalize(folder.trim()).ok().map(|p| strip_verbatim(&p).to_string_lossy().into_owned())
}

fn pattern(raw: &str) -> Result<Pattern, String> {
    let p = raw.trim().replace('\\', "/");
    if p.is_empty() {
        return Err("A pattern is empty.".into());
    }
    let place = p.contains('/');
    if place && !p.starts_with("@/") && !p.starts_with("files/") {
        return Err(format!("`{raw}` names a folder, so it must start with `@/` (the linked folder) or `files/` (the chat's own files)."));
    }
    let re = RegexBuilder::new(&format!("^(?:{})$", glob_to_regex(&p))).case_insensitive(cfg!(windows)).build();
    Ok(Pattern { place, re: re.map_err(|_| format!("`{raw}` is not a pattern Orchid can read."))? })
}

/// Read one entry and check it against the rules of 05 §18.
pub fn check(raw: &Value) -> Result<Hook, Problem> {
    let text = |k: &str| raw.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let bad = |field: &'static str, reason: String| Problem { id: text("id"), name: text("name"), field, reason, stops: stopped_by(raw) };
    let flag = |k: &'static str, default: bool| match raw.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| bad(k, format!("`{k}` must be true or false."))),
    };
    let list = |k: &'static str| -> Result<Vec<String>, Problem> {
        match raw.get(k) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(v) => v
                .as_array()
                .and_then(|a| a.iter().map(|x| x.as_str().map(|s| s.trim().to_string())).collect())
                .ok_or_else(|| bad(k, format!("`{k}` must be a list of texts."))),
        }
    };
    if !raw.is_object() {
        return Err(bad("", "This is not a hook.".into()));
    }
    let name = text("name");
    if name.is_empty() || name.contains(['\n', '\r']) {
        return Err(bad("name", "Give it a name, on one line.".into()));
    }
    let on = text("on");
    let Some(on) = Moment::ALL.into_iter().find(|m| m.as_str() == on) else {
        return Err(bad("on", format!("`on` must be one of {}.", Moment::ALL.map(Moment::as_str).join(", "))));
    };
    let (enabled, incognito) = (flag("enabled", true)?, flag("incognito", false)?);

    let tools = list("tools")?;
    if on.of_tools() {
        if tools.is_empty() {
            return Err(bad("tools", "Pick at least one tool.".into()));
        }
        if let Some(t) = tools.iter().find(|t| !is_known(t)) {
            return Err(bad("tools", format!("There is no tool or group called `{t}`.")));
        }
    }
    let paths = list("paths")?;
    if !paths.is_empty() && on == Moment::ChatStart {
        return Err(bad("paths", "Nothing has a file yet when a chat starts.".into()));
    }
    let paths = paths.iter().map(|p| pattern(p)).collect::<Result<Vec<_>, _>>().map_err(|e| bad("paths", e))?;

    let Some(folder) = raw.get("folder").and_then(Value::as_str).map(|f| f.trim().to_string()) else {
        return Err(bad("folder", "Say where it applies.".into()));
    };
    if !matches!(folder.as_str(), "" | "*") && !Path::new(&folder).is_absolute() {
        return Err(bad("folder", "Use a folder's full path, `*` for everywhere, or nothing for chats without a linked folder.".into()));
    }

    let action = match (raw.get("command").filter(|v| !v.is_null()), raw.get("block").filter(|v| !v.is_null())) {
        (Some(_), Some(_)) => return Err(bad("command", "It can run a command or block, not both.".into())),
        (None, None) => return Err(bad("command", "Say what it does: a command to run, or a reason to block.".into())),
        (Some(_), None) if text("command").is_empty() => return Err(bad("command", "The command is empty.".into())),
        (None, Some(_)) if text("block").is_empty() => return Err(bad("block", "Give the reason the model gets.".into())),
        (None, Some(_)) if on != Moment::BeforeTool => return Err(bad("block", "Only a hook that runs before a tool can block it.".into())),
        (Some(_), None) => Action::Command(text("command")),
        (None, Some(_)) => Action::Block(text("block")),
    };
    // Commands and most other tools name no file, so it would never act.
    if on.of_tools() && !paths.is_empty() {
        let searches = matches!(action, Action::Block(_)) && covers(&tools, "search_files");
        if !searches && !FILE_ARGS.iter().any(|(t, _)| covers(&tools, t)) {
            return Err(bad("paths", "None of these tools names a file, so a hook for certain files would never run. Commands don't either: read the command in a hook, or leave them on Ask.".into()));
        }
    }

    let timeout_s = match raw.get("timeout_s") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let (min, max) = AGENT_RANGES.iter().find(|r| r.field == "limits.hook_timeout_s").map_or((1, u64::MAX), |r| (r.min, r.max));
            Some(v.as_u64().filter(|n| (min..=max).contains(n)).ok_or_else(|| bad("timeout_s", format!("Between {min} and {max} seconds.")))?)
        }
    };
    Ok(Hook { name, on, enabled, incognito, action, timeout_s, tools, paths, folder })
}

fn is_known(tool: &str) -> bool {
    tool == "*" || tool == mcp::DESCRIBE || mcp::is_hook_target(tool) || all_tool_defs().iter().any(|t| t.name == tool || t.group == tool)
}

/// The tools an entry that breaks the rules stops: those it names, or all
/// when that can't be read. One that is off, or is for a moment that guards
/// nothing, stops none.
fn stopped_by(raw: &Value) -> Vec<String> {
    let on = raw.get("on").and_then(Value::as_str).map(str::trim);
    if raw.get("enabled") == Some(&Value::Bool(false)) || matches!(on, Some("turn_end" | "chat_start")) {
        return Vec::new();
    }
    let named: Option<Vec<String>> = raw.get("tools").and_then(Value::as_array).and_then(|a| a.iter().map(|t| t.as_str().map(|t| t.trim().to_string())).collect());
    named.filter(|t| !t.is_empty() && t.iter().all(|t| is_known(t))).unwrap_or_else(|| vec!["*".into()])
}

impl Problem {
    /// Does it stop this call until it is fixed? One that covers `read_file`
    /// also stops the other ways to a file's text.
    pub fn stops_call(&self, tool: &str, args: &Value) -> bool {
        let other_way = tool == "search_files" || ALSO_READ.contains(&tool) || (tool == "delegate" && ["files", "changes"].iter().any(|k| args.get(k).is_some_and(|v| !v.is_null())));
        covers(&self.stops, tool) || (other_way && covers(&self.stops, "read_file"))
    }
}

// ---- the file and the saved copy ---------------------------------------------

/// What `hooks.json` holds, when it isn't what is in force.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct Loaded {
    /// The entries in force, as written.
    pub hooks: Vec<Value>,
    /// The user saved this list in Settings on this PC.
    pub saved: bool,
    pub file: Option<FileState>,
}

fn file_path(paths: &RuntimePaths) -> PathBuf {
    paths.profile_dir().join("hooks.json")
}

fn saved_path(paths: &RuntimePaths) -> PathBuf {
    paths.runtime.join("hooks-saved.json")
}

/// Two Homes can share one Runtime.
fn home_key(paths: &RuntimePaths) -> String {
    norm_folder(&paths.home.to_string_lossy())
}

fn read_doc(path: &Path) -> Result<Option<Value>, String> {
    match fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        // Notepad and PowerShell put a mark in front.
        Ok(bytes) => serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).map(Some).map_err(|e| e.to_string()),
    }
}

fn list_of(doc: &Value) -> Result<Vec<Value>, String> {
    let list = doc.get("hooks").and_then(Value::as_array).ok_or("it has no list called \"hooks\"")?;
    if list.iter().any(|h| !h.is_object()) {
        return Err("something in its list is not a hook".into());
    }
    Ok(list.clone())
}

/// The same list, whatever way its numbers are written: a browser sends
/// `1.0` back as `1`.
fn same(a: &[Value], b: &[Value]) -> bool {
    fn plain(v: &Value) -> Value {
        match v {
            Value::Number(n) => json!(n.as_f64()),
            Value::Array(a) => a.iter().map(plain).collect(),
            Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), plain(v))).collect::<Map<_, _>>().into(),
            other => other.clone(),
        }
    }
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| plain(a) == plain(b))
}

/// This Home's list in the saved copy; `None` when nothing was saved.
fn saved_list(paths: &RuntimePaths) -> Result<Option<Vec<Value>>, String> {
    let Some(doc) = read_doc(&saved_path(paths))? else { return Ok(None) };
    let homes = doc.get("homes").and_then(Value::as_object).ok_or("it has no list called \"homes\"")?;
    homes.get(&home_key(paths)).map(list_of).transpose()
}

/// Read on every use: the files are small, and a change counts at once.
pub fn load(paths: &RuntimePaths) -> Loaded {
    let file: Result<Option<Vec<Value>>, String> = match read_doc(&file_path(paths)) {
        Ok(None) => Ok(None),
        Ok(Some(doc)) => list_of(&doc).map(Some),
        Err(e) => Err(e),
    };
    let saved = match saved_list(paths) {
        Ok(s) => s,
        // It was saved, and what it said is lost: nothing may run on a guess.
        Err(e) => {
            let error = Some(format!("{}: {e}", saved_path(paths).display()));
            return Loaded { hooks: file.ok().flatten().unwrap_or_default(), saved: false, file: Some(FileState { hooks: None, error }) };
        }
    };
    match (saved, file) {
        (Some(hooks), Ok(f)) => {
            let now = f.unwrap_or_default();
            let file = (!same(&now, &hooks)).then_some(FileState { hooks: Some(now), error: None });
            Loaded { hooks, saved: true, file }
        }
        (Some(hooks), Err(e)) => Loaded { hooks, saved: true, file: Some(FileState { hooks: None, error: Some(e) }) },
        // Nothing to give an OK to.
        (None, Ok(f)) => {
            let hooks = f.unwrap_or_default();
            Loaded { saved: hooks.is_empty(), hooks, file: None }
        }
        (None, Err(e)) => Loaded { hooks: Vec::new(), saved: false, file: Some(FileState { hooks: None, error: Some(e) }) },
    }
}

/// What a turn goes by.
pub struct InForce {
    pub hooks: Vec<Hook>,
    pub problems: Vec<Problem>,
    /// Commands wait for the user's OK in Settings; blocks already work.
    pub waiting: bool,
    /// Nothing can be read, so nothing may run; with the reason.
    pub unreadable: Option<String>,
    /// `hooks.json` needs a look in Settings.
    pub unsettled: bool,
}

pub fn in_force(paths: &RuntimePaths) -> InForce {
    let l = load(paths);
    let (mut hooks, mut problems) = (Vec::new(), Vec::new());
    for raw in &l.hooks {
        match check(raw) {
            Ok(mut h) => {
                // Not saved here yet, so its folder is still as written.
                if !l.saved {
                    h.folder = real_folder(&h.folder).unwrap_or(h.folder);
                }
                hooks.push(h);
            }
            Err(p) => problems.push(p),
        }
    }
    let unreadable = l.file.as_ref().and_then(|f| f.error.clone()).filter(|_| !l.saved);
    InForce { hooks, problems, waiting: !l.saved, unreadable, unsettled: !l.saved || l.file.is_some() }
}

impl Loaded {
    /// The entries in force with their `state`, for Settings.
    pub fn with_state(&self) -> Vec<Value> {
        self.hooks
            .iter()
            .cloned()
            .map(|mut h| {
                let state = match h.get("enabled") {
                    Some(Value::Bool(false)) => "off",
                    _ if !self.saved && h.get("command").is_some_and(|c| !c.is_null()) => "waiting",
                    _ => "on",
                };
                if let Some(o) = h.as_object_mut() {
                    o.insert(STATE.into(), json!(state));
                }
                h
            })
            .collect()
    }

    /// What is wrong in the list Settings shows: the file's when it differs.
    pub fn problems(&self) -> Vec<Problem> {
        let shown = self.file.as_ref().and_then(|f| f.hooks.as_ref()).unwrap_or(&self.hooks);
        shown.iter().filter_map(|h| check(h).err()).collect()
    }
}

#[derive(Debug, PartialEq)]
pub enum SaveError {
    /// The list in force is no longer `was`.
    Changed,
    /// Nothing is saved on this PC: only the file's own list, or none.
    Unsaved,
    Rule(Problem),
    Io(String),
}

static SAVING: Mutex<()> = Mutex::new(());

/// Replace the whole list `was` with `now`: the user's OK for all of it.
pub fn save(paths: &RuntimePaths, was: Vec<Value>, now: Vec<Value>) -> Result<(), SaveError> {
    let plain = |list: Vec<Value>| -> Vec<Value> {
        list.into_iter()
            .map(|mut h| {
                if let Some(o) = h.as_object_mut() {
                    o.remove(STATE);
                }
                h
            })
            .collect()
    };
    let (was, mut now) = (plain(was), plain(now));
    let _one = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
    let current = load(paths);
    if !same(&plain(current.hooks.clone()), &was) {
        return Err(SaveError::Changed);
    }
    if !current.saved && !now.is_empty() && !same(&now, &was) {
        return Err(SaveError::Unsaved);
    }
    // A saved one that broke (a tool renamed by an update) goes on stopping
    // its tools, and doesn't keep the others from being fixed.
    let known = |h: &Value| current.saved && was.iter().any(|w| same(std::slice::from_ref(w), std::slice::from_ref(h)));
    if let Some(p) = now.iter().filter(|h| !known(h)).find_map(|h| check(h).err()) {
        return Err(SaveError::Rule(p));
    }
    let changed: Vec<bool> = now.iter().map(|h| !known(h)).collect();
    for (h, _) in now.iter_mut().zip(changed).filter(|(_, changed)| *changed) {
        if let Some(real) = h["folder"].as_str().and_then(real_folder) {
            h["folder"] = json!(real);
        }
    }
    let mut seen = HashSet::new();
    for h in &mut now {
        let id = h["id"].as_str().map(str::trim).unwrap_or("").to_string();
        if id.is_empty() || !seen.insert(id) {
            let id = new_ulid();
            h["id"] = json!(id);
            seen.insert(id);
        }
    }

    let io = |e: std::io::Error| SaveError::Io(e.to_string());
    let file = file_path(paths);
    if file.exists() && (!current.saved || current.file.is_some()) {
        fs::copy(&file, file.with_extension("json.bak")).map_err(io)?;
    }
    // Fields this build doesn't know stay, in both files.
    let doc = |path: &Path| match read_doc(path) {
        Ok(Some(Value::Object(o))) => o,
        _ => Map::from_iter([("format".to_string(), json!(1))]),
    };
    let mut to_file = doc(&file);
    to_file.insert("hooks".into(), json!(now));
    write_json_atomic(&file, &to_file).map_err(io)?;
    // Last: until it is written, the old list stays in force.
    let copy = saved_path(paths);
    if saved_list(paths).is_err() {
        fs::copy(&copy, copy.with_extension("json.bak")).map_err(io)?;
    }
    let mut to_copy = doc(&copy);
    let homes = to_copy.entry("homes").or_insert_with(|| json!({}));
    if !homes.is_object() {
        *homes = json!({});
    }
    homes[home_key(paths)] = json!({ "hooks": now });
    write_json_atomic(&copy, &to_copy).map_err(io)
}

/// Starting points for the form (`defaults/hook-examples.json`), for this
/// system.
pub fn examples() -> Value {
    let doc: Value = serde_json::from_str(&super::defaults::text("hook-examples.json")).unwrap_or(Value::Null);
    doc.get(if cfg!(windows) { "windows" } else { "unix" }).cloned().unwrap_or_else(|| json!([]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(over: Value) -> Value {
        let mut h = json!({ "id": "a", "name": "n", "on": "before_tool", "tools": ["files_read"], "folder": "*", "block": "no" });
        for (k, v) in over.as_object().unwrap() {
            h[k] = v.clone();
        }
        h
    }

    #[test]
    fn rules() {
        assert!(check(&block(json!({}))).is_ok());
        for (over, field) in [
            (json!({ "name": " " }), "name"),
            (json!({ "on": "later" }), "on"),
            (json!({ "tools": [] }), "tools"),
            (json!({ "tools": ["read_flie"] }), "tools"),
            (json!({ "tools": "read_file" }), "tools"),
            (json!({ "paths": ["src/*.rs"] }), "paths"),
            (json!({ "paths": ["C:\\x\\*.rs"] }), "paths"),
            (json!({ "tools": ["run_command", "run_python"], "paths": ["*.rs"] }), "paths"),
            (json!({ "tools": ["shell"], "paths": ["*.rs"] }), "paths"),
            (json!({ "folder": null }), "folder"),
            (json!({ "folder": "src" }), "folder"),
            (json!({ "command": "x" }), "command"),
            (json!({ "block": null }), "command"),
            (json!({ "block": "" }), "block"),
            (json!({ "on": "after_tool" }), "block"),
            (json!({ "block": null, "command": "x", "on": "chat_start", "paths": ["*.rs"] }), "paths"),
            (json!({ "timeout_s": 0 }), "timeout_s"),
            (json!({ "enabled": "no" }), "enabled"),
        ] {
            assert_eq!(check(&block(over.clone())).unwrap_err().field, field, "{over}");
        }
        assert!(check(&block(json!({ "tools": ["shell", "write_file"], "paths": ["*.rs"] }))).is_ok());
        assert!(check(&block(json!({ "tools": ["search_files"], "paths": ["@\\secrets\\**"] }))).is_ok());
    }

    #[test]
    fn what_a_broken_entry_stops() {
        let stops = |over: Value| check(&block(over)).unwrap_err().stops;
        assert_eq!(stops(json!({ "folder": null })), ["files_read"]);
        assert_eq!(stops(json!({ "tools": ["files_read", "nope"] })), ["*"]);
        assert_eq!(stops(json!({ "tools": 3 })), ["*"]);
        assert!(stops(json!({ "enabled": false, "folder": null })).is_empty());
        assert!(stops(json!({ "on": "turn_end", "folder": null })).is_empty());
        assert_eq!(check(&json!(3)).unwrap_err().stops, ["*"]);
        let p = check(&block(json!({ "tools": ["read_file"], "folder": null }))).unwrap_err();
        assert!(p.stops_call("read_file", &json!({})) && p.stops_call("search_files", &json!({})) && p.stops_call("delegate", &json!({ "files": ["a"] })));
        assert!(!p.stops_call("delegate", &json!({ "task": "x" })) && !p.stops_call("write_file", &json!({})));
        assert!(p.stops_call("copy_file", &json!({})) && p.stops_call("edit_file", &json!({})));
    }

    #[test]
    fn matching() {
        let h = |over: Value| check(&block(over)).unwrap();
        let f = |n: &str| vec![vec![n.to_string()]];
        let rs = h(json!({ "tools": ["read_file"], "paths": ["*.rs", "@/secrets/**"] }));
        assert!(rs.is_for_call("read_file", &f("@/a/b.rs")) && rs.is_for_call("read_file", &f("@/secrets/x/y.txt")));
        assert!(!rs.is_for_call("read_file", &f("@/a.txt")) && !rs.is_for_call("read_file", &f("files/secrets/y.txt")));
        assert!(!rs.is_for_call("write_file", &f("@/b.rs")) && !rs.is_for_call("run_command", &[]));
        assert!(rs.is_for_call("delegate", &f("@/b.rs")) && !rs.is_for_call("delegate", &[]));
        assert_eq!(rs.is_for_call("read_file", &f("@/SECRETS/y.txt")), cfg!(windows));
        // The other ways to its text, from the first file they name.
        let two = |a: &str, b: &str| vec![vec![a.to_string()], vec![b.to_string()]];
        assert!(rs.is_for_call("edit_file", &f("@/b.rs")) && rs.is_for_call("copy_file", &two("@/b.rs", "@/b.txt")));
        assert!(!rs.is_for_call("copy_file", &two("@/b.txt", "@/b.rs")));
        assert!(!h(json!({ "tools": ["read_file"] })).is_for_call("edit_file", &f("@/b.rs")));
        assert!(rs.closes("search_files") && !h(json!({})).closes("search_files"));
        assert!(h(json!({ "tools": ["*"] })).is_for_call("run_command", &[]));
        assert!(!h(json!({ "enabled": false })).is_for(Moment::BeforeTool, ""));
        assert!(!h(json!({ "folder": "" })).is_for(Moment::BeforeTool, "C:\\x"));
        assert_eq!(files_in("move_file", &json!({ "from": "a", "to": "b" })), ["a", "b"]);
        assert_eq!(files_in("delegate", &json!({ "files": ["a", 3] })), ["a"]);
    }

    #[test]
    fn file_and_saved_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let file = file_path(&paths);
        let write = |v: &Value| fs::write(&file, format!("\u{feff}{v}")).unwrap();
        let cmd = |name: &str| json!({ "name": name, "on": "turn_end", "folder": "*", "command": "x", "later": 1 });

        let l = load(&paths);
        assert!(l.saved && l.hooks.is_empty() && l.file.is_none());
        save(&paths, vec![], vec![cmd("a")]).unwrap();
        let first = load(&paths);
        assert!(first.saved && first.file.is_none() && first.hooks[0]["id"].is_string() && first.hooks[0]["later"] == 1);
        assert_eq!(first.with_state()[0]["state"], "on");
        assert_eq!(save(&paths, vec![], vec![]), Err(SaveError::Changed));

        // Changed, emptied, broken and removed: what was saved stays in force.
        for text in [json!({ "hooks": [cmd("b")] }).to_string(), json!({ "hooks": [] }).to_string(), "{".into()] {
            fs::write(&file, text).unwrap();
            let l = load(&paths);
            assert!(l.saved && l.file.is_some() && l.hooks == first.hooks);
        }
        fs::remove_file(&file).unwrap();
        assert_eq!(load(&paths).file, Some(FileState { hooks: Some(vec![]), error: None }));

        // Put back the saved ones, over a file kept as .bak.
        write(&json!({ "hooks": [cmd("b")], "mine": true }));
        save(&paths, first.with_state(), first.with_state()).unwrap();
        assert!(load(&paths).file.is_none());
        assert!(fs::read_to_string(file.with_extension("json.bak")).unwrap().contains("\"b\""));
        assert!(fs::read_to_string(&file).unwrap().contains("mine"));

        // Another Runtime: nothing saved for this Home.
        fs::remove_file(saved_path(&paths)).unwrap();
        let l = load(&paths);
        assert!(!l.saved && l.with_state()[0]["state"] == "waiting" && in_force(&paths).waiting);
        assert_eq!(save(&paths, l.hooks.clone(), vec![cmd("c")]), Err(SaveError::Unsaved));
        save(&paths, l.hooks.clone(), l.hooks.clone()).unwrap();
        assert!(load(&paths).saved);
        fs::remove_file(saved_path(&paths)).unwrap();
        fs::write(&file, "{").unwrap();
        assert!(in_force(&paths).unreadable.is_some());
        save(&paths, vec![], vec![]).unwrap();
        assert!(!in_force(&paths).unsettled);
        // Ids: made up when missing or used twice.
        let mut twice = vec![cmd("a"), cmd("b")];
        twice[0]["id"] = json!("x");
        twice[1]["id"] = json!("x");
        save(&paths, vec![], twice).unwrap();
        let l = load(&paths);
        assert!(l.hooks[0]["id"] == "x" && l.hooks[1]["id"] != "x");

        // A browser sends numbers back its own way.
        let with = |n: Value| {
            let mut h = l.hooks[0].clone();
            h["later"] = n;
            h
        };
        write(&json!({ "hooks": [with(json!(1.0))] }));
        assert!(load(&paths).file.is_some());
        save(&paths, l.hooks.clone(), vec![with(json!(2.0))]).unwrap();
        save(&paths, vec![with(json!(2))], vec![with(json!(2))]).unwrap();
        // Something that is no hook: like a file that can't be read.
        fs::write(&file, r#"{"hooks":[null]}"#).unwrap();
        assert!(load(&paths).file.unwrap().error.is_some());

        // Two that broke since they were saved are fixed one at a time.
        let bad = |id: &str| json!({ "id": id, "name": id, "on": "before_tool", "tools": ["gone"], "folder": "*", "block": "no" });
        let mut homes = json!({ "other": { "hooks": [cmd("theirs")] } });
        homes[home_key(&paths)] = json!({ "hooks": [bad("a"), bad("b")] });
        fs::write(saved_path(&paths), json!({ "homes": homes }).to_string()).unwrap();
        save(&paths, vec![bad("a"), bad("b")], vec![bad("b")]).unwrap();
        assert!(matches!(save(&paths, vec![bad("b")], vec![bad("b"), bad("c")]), Err(SaveError::Rule(_))));
        assert_eq!(in_force(&paths).problems.len(), 1);
        assert!(fs::read_to_string(saved_path(&paths)).unwrap().contains("theirs"));

        // A saved copy nobody can read is not "nothing saved".
        for text in ["{", "[]", r#"{"homes":3}"#] {
            fs::write(saved_path(&paths), text).unwrap();
            write(&json!({ "hooks": [] }));
            assert!(in_force(&paths).unreadable.is_some(), "{text}");
        }
        save(&paths, vec![], vec![]).unwrap();
        assert!(!in_force(&paths).unsettled && saved_path(&paths).with_extension("json.bak").is_file());
    }

    #[test]
    fn examples_follow_the_rules() {
        let doc: Value = serde_json::from_str(&crate::profile::defaults::text("hook-examples.json")).unwrap();
        for os in ["windows", "unix"] {
            for e in doc[os].as_array().unwrap() {
                let mut e = e.clone();
                e["folder"] = json!("*");
                assert_eq!(check(&e).err(), None, "{os}: {e}");
            }
        }
    }
}
