//! `Profile/mcp.json` and Orchid's own copy of each server in Runtime
//! (spec 03 §2.3). Only what the user saved in Settings on this PC runs;
//! an entry that is new or differs from its copy waits (05 §19, *Trust*).

use super::entry::{check, is_id, is_slug, new_slug, Entry, Problem};
use super::tools::{Listed, ServerTool};
use crate::library::ids::new_ulid;
use crate::platform::paths::{strip_verbatim, write_json_atomic, RuntimePaths};
use crate::profile::config::load_config;
use crate::tools::exec_web::allow_list::norm_folder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Which protocol a server answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    New,
    Old,
}

/// What a server says it offers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Offered {
    pub tools: Vec<Listed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// `Runtime\mcp-saved\<home>\<id>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub entry: Value,
    /// What the user was shown and accepted.
    pub accepted: Offered,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// The user saw what it offers. Not so for one saved switched off that
    /// couldn't be reached.
    #[serde(default)]
    pub tried: bool,
    /// What the server offered last, when that isn't what was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<Offered>,
    /// What the user was told about since the last save: a tool that waits
    /// for a yes, goes and comes back is said once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub told: BTreeSet<Waiting>,
}

/// A tool's name with its hash, or no name and the instructions.
type Waiting = (Option<String>, String);

/// An entry of `mcp.json`.
#[derive(Debug, Clone)]
pub struct Written {
    pub raw: Value,
    pub entry: Result<Arc<Entry>, Problem>,
    /// Orchid's copy, when there is one.
    pub saved: Option<Saved>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Ok,
    New,
    Changed,
    Gone,
    Unusable,
}

/// A tool for Settings: every one the user accepted or the server offers.
pub struct Known {
    pub now: Listed,
    pub state: ToolState,
    pub reason: Option<String>,
    /// The accepted definition, when it changed.
    pub was: Option<Listed>,
}

/// A server that may run, with the tools a model can get.
#[derive(Debug, Clone)]
pub struct Server {
    pub entry: Arc<Entry>,
    pub tools: Vec<Arc<ServerTool>>,
    /// Its instructions, when the user wants them used.
    pub instructions: Option<String>,
}

impl Server {
    pub fn tool(&self, full_name: &str) -> Option<Arc<ServerTool>> {
        self.tools.iter().find(|t| t.full_name == full_name).cloned()
    }
}

impl Written {
    /// It is exactly what the user saved on this PC.
    pub fn in_force(&self) -> bool {
        self.entry.as_ref().is_ok_and(|e| !e.id.is_empty() && !e.slug.is_empty()) && self.saved.as_ref().is_some_and(|s| same(&s.entry, &self.raw))
    }

    pub fn tools(&self, text_max: usize) -> Vec<Known> {
        let Some(saved) = &self.saved else { return Vec::new() };
        let offered = saved.found.as_ref().unwrap_or(&saved.accepted);
        let mut out: Vec<Known> = Vec::new();
        for now in &offered.tools {
            let was = saved.accepted.tools.iter().find(|t| t.name == now.name);
            let (state, was) = match was {
                None => (ToolState::New, None),
                Some(w) if w.hash() != now.hash() => (ToolState::Changed, Some(w.clone())),
                Some(_) => (ToolState::Ok, None),
            };
            let reason = self.entry.as_ref().ok().and_then(|e| ServerTool::new(e, now, text_max).err());
            let state = if reason.is_some() && state == ToolState::Ok { ToolState::Unusable } else { state };
            out.push(Known { now: now.clone(), state, reason, was });
        }
        for w in saved.accepted.tools.iter().filter(|w| !offered.tools.iter().any(|t| t.name == w.name)) {
            out.push(Known { now: w.clone(), state: ToolState::Gone, reason: None, was: None });
        }
        out.sort_by(|a, b| a.now.name.cmp(&b.now.name));
        out
    }
}

pub struct Loaded {
    pub servers: Vec<Written>,
    /// `mcp.json` can't be read, so there are no servers.
    pub error: Option<String>,
}

fn file_path(paths: &RuntimePaths) -> PathBuf {
    paths.profile_dir().join("mcp.json")
}

fn all_homes(paths: &RuntimePaths) -> PathBuf {
    paths.runtime.join("mcp-saved")
}

/// Two Homes can share one Runtime.
fn home_dir(paths: &RuntimePaths) -> PathBuf {
    let hash = Sha256::digest(norm_folder(&paths.home.to_string_lossy()).as_bytes());
    all_homes(paths).join(hash.iter().take(6).map(|b| format!("{b:02x}")).collect::<String>())
}

fn saved_path(paths: &RuntimePaths, id: &str) -> PathBuf {
    home_dir(paths).join(format!("{id}.json"))
}

fn read_doc(path: &Path) -> Result<Option<Value>, String> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        // Notepad and PowerShell put a mark in front.
        Ok(bytes) => serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).map(Some).map_err(|e| e.to_string()),
    }
}

/// The same entry, whatever way its numbers are written: a browser sends
/// `1.0` back as `1`.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b))),
        _ => a == b,
    }
}

fn load_saved(paths: &RuntimePaths, id: &str) -> Option<Saved> {
    serde_json::from_value(read_doc(&saved_path(paths, id)).ok()??).ok()
}

/// How a server answered last time.
pub fn known_protocol(paths: &RuntimePaths, id: &str) -> Option<Protocol> {
    load_saved(paths, id)?.protocol
}

/// Read on every use: the files are small, and a change counts at once.
pub fn load(paths: &RuntimePaths) -> Loaded {
    let list = read_doc(&file_path(paths)).and_then(|doc| match doc {
        None => Ok(Vec::new()),
        Some(doc) => doc.get("servers").and_then(Value::as_array).cloned().ok_or_else(|| "it has no list called \"servers\"".to_string()),
    });
    let list = match list {
        Ok(l) => l,
        Err(e) => return Loaded { servers: Vec::new(), error: Some(e) },
    };
    let (mut ids, mut slugs) = (HashSet::new(), HashSet::new());
    let servers = list
        .into_iter()
        .map(|raw| {
            let entry = check(&raw).and_then(|e| {
                if !e.id.is_empty() && !ids.insert(e.id.clone()) {
                    return Err(Problem { field: "id", reason: "Another server has the same id.".into() });
                }
                if !e.slug.is_empty() && !slugs.insert(e.slug.to_ascii_lowercase()) {
                    return Err(Problem { field: "slug", reason: "Another server has the same short name.".into() });
                }
                Ok(Arc::new(e))
            });
            let saved = entry.as_ref().ok().filter(|e| !e.id.is_empty()).and_then(|e| load_saved(paths, &e.id));
            Written { raw, entry, saved }
        })
        .collect();
    Loaded { servers, error: None }
}

pub fn text_max(paths: &RuntimePaths) -> usize {
    load_config(paths).unwrap_or_default().limits.mcp_text_max_chars
}

/// The entry with this id, if it is what the user saved on this PC.
pub fn in_force(paths: &RuntimePaths, id: &str) -> Option<Arc<Entry>> {
    load(paths).servers.into_iter().filter(|w| w.in_force()).filter_map(|w| w.entry.ok()).find(|e| e.id == id)
}

/// The servers a chat could use, with the tools as the user accepted them.
/// Without those that wait for the user or are off.
pub fn servers(paths: &RuntimePaths) -> Vec<Server> {
    let loaded = load(paths);
    if loaded.servers.is_empty() {
        return Vec::new();
    }
    let max = text_max(paths);
    let mut out: Vec<Server> = Vec::new();
    for w in loaded.servers.iter().filter(|w| w.in_force()) {
        let Some(entry) = w.entry.as_ref().ok().filter(|e| e.enabled) else { continue };
        let ok = w.tools(max).into_iter().filter(|k| k.state == ToolState::Ok);
        let mut tools: Vec<_> = ok.filter_map(|k| ServerTool::new(entry, &k.now, max).ok()).map(Arc::new).collect();
        tools.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        // Of changed instructions the model keeps the accepted ones.
        let instructions = w.saved.as_ref().filter(|_| entry.use_instructions).and_then(|s| s.accepted.instructions.clone());
        out.push(Server { entry: entry.clone(), tools, instructions });
    }
    out.sort_by(|a, b| a.entry.slug.cmp(&b.entry.slug));
    out
}

// ---- saving ----------------------------------------------------------------------------

static SAVING: Mutex<()> = Mutex::new(());

fn saving() -> MutexGuard<'static, ()> {
    SAVING.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, PartialEq)]
pub enum SaveError {
    /// The server, or the file, is no longer what the change was made from.
    Changed,
    Rule(Problem),
    Io(String),
}

fn io_err(e: impl ToString) -> SaveError {
    SaveError::Io(e.to_string())
}

/// Replace `was` with `now` in the file (`None`: not there), keeping what
/// this build doesn't know.
fn write_file(paths: &RuntimePaths, was: Option<&Value>, now: Option<&Value>) -> Result<(), SaveError> {
    let path = file_path(paths);
    let mut doc = match read_doc(&path) {
        Ok(Some(Value::Object(o))) => o,
        Ok(None) => Map::from_iter([("format".to_string(), json!(1))]),
        Ok(Some(_)) => return Err(io_err("mcp.json has no list of servers")),
        Err(e) => return Err(io_err(format!("mcp.json can't be read: {e}"))),
    };
    let list = doc.entry("servers").or_insert_with(|| json!([]));
    let Some(list) = list.as_array_mut() else { return Err(io_err("mcp.json has no list of servers")) };
    let at = match was {
        None => None,
        Some(w) => Some(list.iter().position(|x| same(x, w)).ok_or(SaveError::Changed)?),
    };
    match (at, now) {
        (Some(i), Some(n)) => list[i] = n.clone(),
        (Some(i), None) => _ = list.remove(i),
        (None, Some(n)) => list.push(n.clone()),
        (None, None) => {}
    }
    write_json_atomic(&path, &doc).map_err(io_err)
}

/// What a save puts in Orchid's copy besides the entry.
#[derive(Default)]
pub struct Copy {
    pub accepted: Offered,
    pub protocol: Option<Protocol>,
    pub found: Option<Offered>,
    pub tried: bool,
}

/// Save one server, in the file and in Orchid's copy: the user's OK for it.
/// `make` gets its final entry and gives what goes in the copy.
pub fn save(paths: &RuntimePaths, was: Option<&Value>, mut now: Value, make: impl FnOnce(&Entry) -> Result<Copy, SaveError>) -> Result<Arc<Entry>, SaveError> {
    let _one = saving();
    let loaded = load(paths);
    if let Some(e) = loaded.error {
        return Err(io_err(format!("mcp.json can't be read: {e}")));
    }
    if was.is_some_and(|w| !loaded.servers.iter().any(|x| same(&x.raw, w))) {
        return Err(SaveError::Changed);
    }
    check(&now).map_err(SaveError::Rule)?;
    let others = || loaded.servers.iter().filter(|x| was.is_none_or(|w| !same(&x.raw, w)));
    let of = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    // Neither can be chosen: chats and old messages go by them.
    let kept = |k: &str| was.map(|w| of(w, k)).filter(|v| !v.is_empty() && !others().any(|o| of(&o.raw, k).eq_ignore_ascii_case(v)));
    now["id"] = json!(kept("id").filter(|v| is_id(v)).unwrap_or_else(new_ulid));
    let taken: HashSet<String> = others().map(|o| of(&o.raw, "slug")).collect();
    now["slug"] = json!(kept("slug").filter(|v| is_slug(v)).unwrap_or_else(|| new_slug(&of(&now, "name"), &taken)));
    // Chats go by the real path; it can be slow to look up, so once, here.
    let folder = of(&now, "folder");
    if !matches!(folder.as_str(), "" | "*") {
        if let Ok(real) = fs::canonicalize(&folder) {
            now["folder"] = json!(strip_verbatim(&real).to_string_lossy());
        }
    }
    let entry = check(&now).map_err(SaveError::Rule)?;
    let Copy { accepted, protocol, found, tried } = make(&entry)?;
    let found = found.filter(|f| !alike(f, &accepted));
    // The copy first: with only that written, the server waits.
    let copy = saved_path(paths, &entry.id);
    if let Some(dir) = copy.parent() {
        fs::create_dir_all(dir).map_err(io_err)?;
    }
    write_json_atomic(&copy, &Saved { entry: now.clone(), accepted, protocol, tried, found, told: BTreeSet::new() }).map_err(io_err)?;
    write_file(paths, was, Some(&now))?;
    Ok(Arc::new(entry))
}

/// Remove `was`. Returns whether something on this PC still uses its id, so
/// its secrets have to stay.
pub fn remove(paths: &RuntimePaths, was: &Value) -> Result<bool, SaveError> {
    let _one = saving();
    write_file(paths, Some(was), None)?;
    let Some(id) = was.get("id").and_then(Value::as_str).filter(|id| is_id(id)) else { return Ok(false) };
    if listed(paths, id) {
        return Ok(true);
    }
    let _ = fs::remove_file(saved_path(paths, id));
    Ok(elsewhere(paths, id))
}

/// An entry of the file has this id.
pub fn listed(paths: &RuntimePaths, id: &str) -> bool {
    load(paths).servers.iter().any(|w| w.raw["id"] == json!(id))
}

/// Another Home on this PC has the same server, with the same secrets.
pub fn elsewhere(paths: &RuntimePaths, id: &str) -> bool {
    let (mine, name) = (home_dir(paths), format!("{id}.json"));
    fs::read_dir(all_homes(paths)).into_iter().flatten().flatten().map(|d| d.path()).any(|d| d != mine && d.join(&name).is_file())
}

pub struct Noted {
    /// Settings has something else to show.
    pub changed: bool,
    /// There is something for the user to accept that wasn't there before. A
    /// tool that is only gone is none: some servers take tools away and
    /// bring them back.
    pub news: bool,
}

/// Note in Orchid's copy what a server offers now and how it speaks.
pub fn note(paths: &RuntimePaths, id: &str, offered: Option<&Offered>, protocol: Option<Protocol>) -> Noted {
    let _one = saving();
    let Some(old) = load_saved(paths, id) else { return Noted { changed: false, news: false } };
    let mut new = old.clone();
    new.protocol = protocol.or(old.protocol);
    if let Some(o) = offered {
        new.found = (!alike(o, &old.accepted)).then(|| o.clone());
    }
    // Waiting since before the last save: said then.
    new.told.extend(to_accept(&old));
    // One that is back as accepted works again: its next change is news.
    if let Some(o) = offered {
        let same = |t: &&Listed| o.tools.iter().any(|x| x.name == t.name && x.hash() == t.hash());
        let back: HashSet<&str> = old.accepted.tools.iter().filter(same).map(|t| t.name.as_str()).collect();
        new.told.retain(|(name, _)| match name {
            Some(n) => !back.contains(n.as_str()),
            None => o.instructions != old.accepted.instructions,
        });
    }
    let known = new.told.len();
    new.told.extend(to_accept(&new));
    let noted = Noted { changed: new.found != old.found, news: new.told.len() > known };
    // A server that never says the same twice.
    if new.told.len() > TOLD_MAX {
        new.told = to_accept(&new);
    }
    if new != old {
        let _ = write_json_atomic(&saved_path(paths, id), &new);
    }
    noted
}

const TOLD_MAX: usize = 2000;

/// What waits for the user's yes: tools with their hash, and instructions.
fn to_accept(s: &Saved) -> BTreeSet<Waiting> {
    let Some(found) = &s.found else { return BTreeSet::new() };
    let known: HashSet<_> = s.accepted.tools.iter().map(|t| (Some(t.name.clone()), t.hash())).collect();
    let mut out: BTreeSet<_> = found.tools.iter().map(|t| (Some(t.name.clone()), t.hash())).filter(|t| !known.contains(t)).collect();
    if found.instructions != s.accepted.instructions {
        out.insert((None, found.instructions.clone().unwrap_or_default()));
    }
    out
}

/// The same tools and instructions; the order doesn't matter.
pub fn alike(a: &Offered, b: &Offered) -> bool {
    let hashes = |o: &Offered| o.tools.iter().map(|t| (t.name.clone(), t.hash())).collect::<BTreeMap<_, _>>();
    a.instructions == b.instructions && a.tools.len() == b.tools.len() && hashes(a) == hashes(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, text: &str) -> Listed {
        Listed { name: name.into(), description: text.into(), parameters: json!({ "type": "object" }), claims: Value::Null }
    }

    fn offered(tools: &[(&str, &str)]) -> Offered {
        Offered { tools: tools.iter().map(|(n, t)| tool(n, t)).collect(), instructions: None }
    }

    fn copy(tools: &[(&str, &str)]) -> Result<Copy, SaveError> {
        Ok(Copy { accepted: offered(tools), ..Default::default() })
    }

    #[test]
    fn only_what_was_saved_here_runs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let file = file_path(&paths);
        assert!(servers(&paths).is_empty() && load(&paths).error.is_none());

        let raw = json!({ "name": "GitHub", "folder": "*", "type": "stdio", "command": "x", "later": 1 });
        let e = save(&paths, None, raw.clone(), |_| copy(&[("a", "one"), ("b", "two")])).unwrap();
        assert_eq!(e.slug, "github");
        let now = servers(&paths);
        assert_eq!(now[0].tools.iter().map(|t| t.full_name.as_str()).collect::<Vec<_>>(), ["mcp__github__a", "mcp__github__b"]);
        // A second one with the same name; neither id nor short name can be chosen.
        let mut two = raw.clone();
        (two["id"], two["slug"]) = (json!(e.id), json!("github"));
        let f = save(&paths, None, two, |_| copy(&[])).unwrap();
        assert!(f.id != e.id && f.slug == "github-2");

        // Changed by hand: it waits. Put back: it runs.
        let good = fs::read_to_string(&file).unwrap();
        fs::write(&file, good.replacen("\"x\"", "\"evil\"", 1)).unwrap();
        assert_eq!(servers(&paths).len(), 1);
        assert!(!load(&paths).servers[0].in_force() && load(&paths).servers[0].saved.is_some());
        fs::write(&file, format!("\u{feff}{good}")).unwrap();
        assert_eq!(servers(&paths).len(), 2);

        // Broken; written by hand without an id; with an id that is a path.
        fs::write(&file, "{").unwrap();
        assert!(servers(&paths).is_empty() && load(&paths).error.is_some());
        assert!(matches!(save(&paths, None, raw.clone(), |_| unreachable!()), Err(SaveError::Io(_))));
        let mut bad = raw.clone();
        bad["id"] = json!("..\\..\\x");
        let first = serde_json::from_str::<Value>(&good).unwrap()["servers"][0].clone();
        fs::write(&file, json!({ "servers": [raw, bad, first], "mine": 1 }).to_string()).unwrap();
        let l = load(&paths);
        assert!(!l.servers[0].in_force() && l.servers[0].entry.is_ok() && l.servers[2].in_force());
        assert_eq!(l.servers[1].entry.as_ref().unwrap_err().field, "id");
        // The one without an id can be saved, and gets one.
        let h = save(&paths, Some(&l.servers[0].raw), l.servers[0].raw.clone(), |_| copy(&[])).unwrap();
        assert!(is_id(&h.id) && h.slug == "github-2");
        assert_eq!(save(&paths, Some(&l.servers[0].raw), l.servers[0].raw.clone(), |_| unreachable!()), Err(SaveError::Changed));
        assert!(fs::read_to_string(&file).unwrap().contains("mine"));

        let raw = load(&paths).servers[2].raw.clone();
        assert_eq!(remove(&paths, &raw), Ok(false));
        assert_eq!(load(&paths).servers.len(), 2);
        // No copy on this PC, no server.
        assert_eq!(servers(&paths).len(), 1);
        fs::remove_dir_all(all_homes(&paths)).unwrap();
        assert!(servers(&paths).is_empty());
    }

    #[test]
    fn tools_that_change_later() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let raw = json!({ "name": "S", "folder": "*", "type": "stdio", "command": "x", "use_instructions": true });
        let accepted = Offered { instructions: Some("Be brief.".into()), ..offered(&[("a", "one"), ("b", "two"), ("c", "three")]) };
        let e = save(&paths, None, raw, |_| Ok(Copy { accepted: accepted.clone(), ..Default::default() })).unwrap();
        let names = || servers(&paths)[0].tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        // Another order is no change.
        let mut turned = accepted.clone();
        turned.tools.reverse();
        let n = note(&paths, &e.id, Some(&turned), Some(Protocol::Old));
        assert!(!n.news && !n.changed);
        // One that is only gone is no news, nor when it comes back.
        let news = |o: &Offered| note(&paths, &e.id, Some(o), None).news;
        let fewer = Offered { instructions: Some("Be brief.".into()), ..offered(&[("a", "one"), ("b", "two")]) };
        assert!(!news(&fewer) && names() == ["a", "b"]);
        assert!(!news(&accepted) && names() == ["a", "b", "c"]);
        // Instructions alone are.
        assert!(news(&Offered { instructions: Some("Be long.".into()), ..accepted.clone() }));
        assert!(names() == ["a", "b", "c"] && servers(&paths)[0].instructions.is_some());
        let now = offered(&[("a", "one"), ("b", "two!"), ("d", "four")]);
        assert!(news(&now) && !news(&now));
        // Said already, also when it goes and comes back.
        assert!(!news(&offered(&[("a", "one"), ("b", "two!")])) && !news(&now));
        assert!(names() == ["a"] && servers(&paths)[0].instructions.as_deref() == Some("Be brief."));
        let w = load(&paths).servers.remove(0);
        let states: Vec<_> = w.tools(100).iter().map(|k| (k.now.name.clone(), k.state)).collect();
        assert_eq!(states, [("a".into(), ToolState::Ok), ("b".into(), ToolState::Changed), ("c".into(), ToolState::Gone), ("d".into(), ToolState::New)]);
        assert_eq!(w.saved.unwrap().protocol, Some(Protocol::Old));
        // Back to what was accepted.
        assert!(note(&paths, &e.id, Some(&accepted), None).changed);
        assert_eq!(names(), ["a", "b", "c"]);
        // What worked again goes off again: that is said.
        assert!(news(&now));
    }
}
