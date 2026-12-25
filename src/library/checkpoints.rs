//! Checkpoints (spec 05 §7): before a turn changes a file, its prior content
//! is saved, so the Changes panel can show a diff per file and undo a file, a
//! turn, or everything after a message (rewind).
//!
//! Layout in the session folder:
//! - `checkpoints/<turn_id>.json`: the turn's manifest (one entry per changed
//!   file, with the blob before and after the turn);
//! - `checkpoints/blobs/<hash>-<len>`: content-addressed file contents,
//!   shared across turns. A name collision with different bytes is detected
//!   at write time and resolved with a suffix, so a restore is always exact.
//!
//! `write_file`/`edit_file` snapshot the one path they touch. Subprocess
//! tools can change anything, so they snapshot every tracked file of every
//! root once per turn; `finish_turn` then compares and keeps only real
//! changes.

use super::sandbox::{files_dir_for, session_root};
use super::workspace::{GitIgnore, RuleFile};
use crate::platform::paths::{read_json_file, strip_verbatim, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

/// Files larger than this are not snapshotted by the whole-tree pass.
const TREE_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// In place of the blob of what the turn left in a file, when nobody knows: it
/// couldn't be read, or Orchid stopped before the turn's end.
const UNREAD: &str = "unread";
/// Folders never walked by the whole-tree pass.
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".venv", "__pycache__"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// `files` or `linked`.
    pub root: String,
    /// Path inside the root, `/`-separated.
    pub path: String,
    /// Blob of the content before the turn; `None` = the file did not exist.
    pub before: Option<String>,
    /// Blob after the turn; `None` = the turn deleted it. Filled by
    /// `finish_turn`.
    #[serde(default)]
    pub after: Option<String>,
    /// The user undid this file's change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undone: bool,
}

impl Entry {
    pub fn status(&self) -> &'static str {
        match (&self.before, &self.after) {
            (None, Some(_)) => "added",
            (Some(_), None) => "deleted",
            _ => "modified",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub turn_id: String,
    pub at: String,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Whole-tree snapshot taken before the turn's first subprocess tool:
    /// `root:path` → blob. Folded into `entries` by `finish_turn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<BTreeMap<String, String>>,
    /// The linked folder this turn worked in. Entries of root `linked` belong
    /// to it and to no other, whatever the chat is linked to now. Missing in
    /// manifests from before Phase 8.4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked: Option<String>,
    /// Blob with the `.gitignore` rules as they were when the turn started
    /// changing files (`root` → rule files), so a turn that edits them can't
    /// uncover what they kept private (05 §13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore: Option<String>,
    /// With `tree`: blob with the `.gitignore` rules that pass followed, and
    /// the files it saw but didn't save (too big, unreadable). A path it left
    /// out was there before, so it is never taken for a new file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_ignore: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree_left_out: Vec<String>,
}

impl Manifest {
    /// The folder of an entry that belongs to a linked folder other than the
    /// one in `roots`.
    pub fn elsewhere(&self, e: &Entry, roots: &[(String, PathBuf)]) -> Option<&str> {
        let mine = self.linked.as_deref().filter(|_| e.root == "linked")?;
        (root_dir(roots, "linked").is_none_or(|now| now.as_path() != Path::new(mine))).then_some(mine)
    }
}

/// Files an undo, redo or rewind left as they are, because they belong to
/// another linked folder: `(folder, entry)`.
pub type Left = Vec<(String, Entry)>;

/// Workspace roots of a session: `files` always, `linked` when a linked
/// folder is set and exists (spec 05 §6).
pub fn roots_for(paths: &RuntimePaths, session_id: &str) -> Vec<(String, PathBuf)> {
    let mut roots = Vec::new();
    if let Ok(d) = files_dir_for(paths, session_id) {
        roots.push(("files".to_string(), canon(&d)));
    }
    if let Ok(meta) = super::get_meta(paths, session_id) {
        if let Some(lf) = meta.workspace.linked_folder.filter(|p| !p.is_empty()) {
            let p = PathBuf::from(lf);
            if p.is_dir() {
                roots.push(("linked".to_string(), canon(&p)));
            }
        }
    }
    roots
}

/// The roots `turn_id` works in: as `roots_for`, but with the linked folder
/// the turn started with, should the chat have been linked elsewhere since.
/// One that wasn't there then (a drive plugged in later) stays out: all its
/// files would look new.
pub fn turn_roots(paths: &RuntimePaths, session_id: &str, turn_id: &str) -> Vec<(String, PathBuf)> {
    let mut roots = roots_for(paths, session_id);
    if let Some(m) = get(paths, session_id, turn_id) {
        roots.retain(|(n, _)| n != "linked");
        if let Some(linked) = m.linked.map(PathBuf::from).filter(|d| d.is_dir()) {
            roots.push(("linked".to_string(), linked));
        }
    }
    roots
}

/// `.gitignore` exclusions of the linked folder in `roots`; `files/` has none
/// for the whole-tree pass.
pub fn ignored_in(roots: &[(String, PathBuf)]) -> impl Fn(&str, &str, bool) -> bool {
    let linked = root_dir(roots, "linked").map(|d| GitIgnore::load(d));
    move |root: &str, rel: &str, is_dir: bool| root == "linked" && linked.as_ref().is_some_and(|g| g.is_ignored(rel, is_dir))
}

fn canon(p: &Path) -> PathBuf {
    strip_verbatim(&fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

fn cp_dir(paths: &RuntimePaths, session_id: &str) -> io::Result<PathBuf> {
    let root = session_root(paths, session_id).map_err(io::Error::other)?;
    Ok(root.join("checkpoints"))
}

fn manifest_path(dir: &Path, turn_id: &str) -> PathBuf {
    dir.join(format!("{turn_id}.json"))
}

fn load_manifest(dir: &Path, turn_id: &str) -> Option<Manifest> {
    read_json_file(&manifest_path(dir, turn_id)).ok()
}

fn save_manifest(dir: &Path, m: &Manifest) -> io::Result<()> {
    write_json_atomic(&manifest_path(dir, &m.turn_id), m)
}

fn hash_hex(bytes: &[u8]) -> String {
    // Two independently keyed 64-bit hashes: a 128-bit content name. A name
    // clash with different bytes is still caught in `store_blob`.
    let mut a = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut a);
    let mut b = std::collections::hash_map::DefaultHasher::new();
    (bytes.len() as u64 ^ 0x9e37_79b9_7f4a_7c15).hash(&mut b);
    bytes.hash(&mut b);
    format!("{:016x}{:016x}", a.finish(), b.finish())
}

/// Store `bytes` once; returns the blob name.
fn store_blob(dir: &Path, bytes: &[u8]) -> io::Result<String> {
    let blobs = dir.join("blobs");
    fs::create_dir_all(&blobs)?;
    let base = format!("{}-{}", hash_hex(bytes), bytes.len());
    let mut name = base.clone();
    let mut n = 1;
    loop {
        let p = blobs.join(&name);
        match fs::read(&p) {
            Ok(existing) if existing == bytes => return Ok(name),
            Ok(_) => {
                n += 1;
                name = format!("{base}-{n}");
            }
            Err(_) => {
                fs::write(&p, bytes)?;
                return Ok(name);
            }
        }
    }
}

pub fn read_blob(paths: &RuntimePaths, session_id: &str, name: &str) -> io::Result<Vec<u8>> {
    if name.contains(['/', '\\', '.']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad blob name"));
    }
    fs::read(cp_dir(paths, session_id)?.join("blobs").join(name))
}

/// `canon`, also for a file that doesn't exist yet: the folders that do
/// exist keep the names they have on disk, not the spelling they were given.
fn canon_new(p: &Path) -> PathBuf {
    for dir in p.ancestors() {
        if let Ok(real) = fs::canonicalize(dir) {
            return p.strip_prefix(dir).map_or_else(|_| p.to_path_buf(), |rest| strip_verbatim(&real).join(rest));
        }
    }
    p.to_path_buf()
}

fn rel_key(root: &Path, file: &Path) -> Option<String> {
    let rel = canon_new(file).strip_prefix(root).ok()?.to_path_buf();
    let s = rel.to_string_lossy().replace('\\', "/");
    (!s.is_empty()).then_some(s)
}

/// The turn's manifest, made on its first change, before anything is written.
fn open_manifest(paths: &RuntimePaths, session_id: &str, dir: &Path, turn_id: &str) -> io::Result<Manifest> {
    if let Some(m) = load_manifest(dir, turn_id) {
        return Ok(m);
    }
    let roots = roots_for(paths, session_id);
    let ignore = store_rules(dir, roots.iter().map(|(n, d)| (n.clone(), GitIgnore::private_in(n, d))))?;
    Ok(Manifest {
        turn_id: turn_id.to_string(),
        at: super::utc_now_iso(),
        linked: root_dir(&roots, "linked").map(|p| p.to_string_lossy().into_owned()),
        ignore,
        ..Manifest::default()
    })
}

fn store_rules(dir: &Path, rules: impl Iterator<Item = (String, GitIgnore)>) -> io::Result<Option<String>> {
    let files: BTreeMap<String, Vec<RuleFile>> = rules.map(|(root, g)| (root, g.into_files())).filter(|(_, f)| !f.is_empty()).collect();
    if files.is_empty() { Ok(None) } else { store_blob(dir, &serde_json::to_vec(&files)?).map(Some) }
}

fn read_rule_files(dir: &Path, blob: &Option<String>) -> BTreeMap<String, Vec<RuleFile>> {
    blob.as_ref().and_then(|b| fs::read(dir.join("blobs").join(b)).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn read_rules(dir: &Path, blob: &Option<String>) -> BTreeMap<String, GitIgnore> {
    read_rule_files(dir, blob).into_iter().map(|(root, f)| (root, GitIgnore::from_files(f))).collect()
}

/// The `.gitignore` rules a turn started with, per root.
pub fn rules_at_start(paths: &RuntimePaths, session_id: &str, m: &Manifest) -> BTreeMap<String, GitIgnore> {
    cp_dir(paths, session_id).map(|dir| read_rules(&dir, &m.ignore)).unwrap_or_default()
}

/// The same as read, before any pattern is compiled.
pub fn rule_files_at_start(paths: &RuntimePaths, session_id: &str, m: &Manifest) -> BTreeMap<String, Vec<RuleFile>> {
    cp_dir(paths, session_id).map(|dir| read_rule_files(&dir, &m.ignore)).unwrap_or_default()
}

/// Whether the turn's whole-tree pass left `root:path` out although it was
/// there.
fn left_out_by(dir: &Path, m: &Manifest) -> impl Fn(&str, &str) -> bool {
    let rules = read_rules(dir, &m.tree_ignore);
    let seen: HashSet<String> = m.tree_left_out.iter().map(|s| folded(s)).collect();
    move |root: &str, path: &str| {
        let folders = path.match_indices('/').map(|(i, _)| &path[..=i]);
        rules.get(root).is_some_and(|g| g.is_ignored(path, false)) || folders.chain([path]).any(|p| seen.contains(&folded(&format!("{root}:{p}"))))
    }
}

/// Record a file's content before `turn_id` first changes it. `target` is
/// the resolved path inside `root_dir`. No-op if already recorded.
pub fn snapshot_file(paths: &RuntimePaths, session_id: &str, turn_id: &str, root: &str, root_dir: &Path, target: &Path) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let Some(path) = rel_key(root_dir, target) else { return Ok(()) };
    let mut m = open_manifest(paths, session_id, &dir, turn_id)?;
    if root == "linked" {
        match m.linked.as_deref() {
            Some(l) if Path::new(l) == root_dir => {}
            // Not there when the turn started, and no whole-tree pass to
            // mistake its files for new ones.
            None if m.tree.is_none() => m.linked = Some(root_dir.to_string_lossy().into_owned()),
            _ => return Err(io::Error::other("this turn started with another linked folder")),
        }
    }
    if m.entries.iter().any(|e| e.root == root && folded(&e.path) == folded(&path)) {
        return Ok(());
    }
    // A whole-tree snapshot already holds the turn-start state, except for
    // what it left out (ignored, too big, unreadable). Such a file isn't new:
    // taken for one, Undo would delete it.
    let key = format!("{root}:{path}");
    // Under another spelling too, when a command changed the capitals.
    let spelled = |tree: &BTreeMap<String, String>| tree.iter().find(|(k, _)| cfg!(windows) && folded(k) == folded(&key)).map(|(_, b)| b.clone());
    let kept = m.tree.as_ref().map(|tree| tree.get(&key).cloned().or_else(|| spelled(tree)));
    let before = match kept {
        Some(Some(blob)) => Some(blob),
        Some(None) if !left_out_by(&dir, &m)(root, &path) => None,
        _ => match fs::read(target) {
            Ok(bytes) => Some(store_blob(&dir, &bytes)?),
            // There, but it can't be read now: no change without a way back.
            Err(e) if target.exists() => return Err(e),
            Err(_) => None,
        },
    };
    m.entries.push(Entry { root: root.to_string(), path, before, after: Some(UNREAD.to_string()), undone: false });
    save_manifest(&dir, &m)
}

/// What a pass over a root found.
#[derive(Default)]
struct Seen {
    files: Vec<PathBuf>,
    /// There, but not looked at, other than by the ignore rules: `path` of a
    /// file, `path/` of a folder. Nothing in here may ever count as new.
    skipped: Vec<String>,
}

fn walk(root: &Path, dir: &Path, seen: &mut Seen, ignored: &dyn Fn(&str, bool) -> bool) {
    let at = |p: &Path| p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let Ok(rd) = fs::read_dir(dir) else {
        seen.skipped.push(format!("{}/", at(dir)));
        return;
    };
    for e in rd {
        let Ok(e) = e else {
            seen.skipped.push(format!("{}/", at(dir)));
            continue;
        };
        let p = e.path();
        let rel = at(&p);
        let Ok(ft) = e.file_type() else {
            seen.skipped.extend([format!("{rel}/"), rel]);
            continue;
        };
        if ignored(&rel, ft.is_dir()) {
            continue;
        }
        if ft.is_symlink() {
            seen.skipped.extend([format!("{rel}/"), rel]);
        } else if ft.is_dir() {
            if SKIP_DIRS.contains(&&*e.file_name().to_string_lossy()) {
                seen.skipped.push(format!("{rel}/"));
            } else {
                walk(root, &p, seen, ignored);
            }
        } else if e.metadata().is_ok_and(|m| ft.is_file() && m.len() <= TREE_MAX_FILE_BYTES) {
            seen.files.push(p);
        } else {
            seen.skipped.push(rel);
        }
    }
}

/// Content of every tracked file of every root: `root:path` → blob, and the
/// files that could not be saved.
fn tree_state(dir: &Path, roots: &[(String, PathBuf)], ignored: &dyn Fn(&str, &str, bool) -> bool) -> io::Result<(BTreeMap<String, String>, Vec<String>)> {
    let (mut map, mut left_out) = (BTreeMap::new(), Vec::new());
    for (name, root_dir) in roots {
        let mut seen = Seen::default();
        walk(root_dir, root_dir, &mut seen, &|rel, is_dir| ignored(name, rel, is_dir));
        // Not even its own list: every file in it would look new or gone.
        if seen.skipped.iter().any(|s| s == "/") {
            return Err(io::Error::other(format!("{} can't be listed", root_dir.display())));
        }
        left_out.extend(seen.skipped.iter().map(|rel| format!("{name}:{rel}")));
        for f in seen.files {
            let Some(rel) = rel_key(root_dir, &f) else { continue };
            match fs::read(&f) {
                Ok(bytes) => drop(map.insert(format!("{name}:{rel}"), store_blob(dir, &bytes)?)),
                Err(_) => left_out.push(format!("{name}:{rel}")),
            }
        }
    }
    Ok((map, left_out))
}

/// Before a subprocess tool: remember every tracked file once per turn.
pub fn snapshot_tree(
    paths: &RuntimePaths,
    session_id: &str,
    turn_id: &str,
    roots: &[(String, PathBuf)],
    ignored: &dyn Fn(&str, &str, bool) -> bool,
) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = open_manifest(paths, session_id, &dir, turn_id)?;
    if m.tree.is_some() {
        return Ok(());
    }
    let (mut tree, left_out) = tree_state(&dir, roots, ignored)?;
    // Files this turn already changed keep their recorded turn-start state.
    for e in &m.entries {
        let key = format!("{}:{}", e.root, e.path);
        match &e.before {
            Some(b) => {
                tree.insert(key, b.clone());
            }
            None => {
                tree.remove(&key);
            }
        }
    }
    m.tree = Some(tree);
    m.tree_left_out = left_out;
    m.tree_ignore = match root_dir(roots, "linked") {
        Some(d) => store_rules(&dir, std::iter::once(("linked".to_string(), GitIgnore::load(d))))?,
        None => None,
    };
    save_manifest(&dir, &m)
}

fn root_dir<'a>(roots: &'a [(String, PathBuf)], root: &str) -> Option<&'a PathBuf> {
    roots.iter().find(|(n, _)| n == root).map(|(_, p)| p)
}

/// Whether `bytes` are what blob `name` holds, by its content name.
fn is_blob(name: &str, bytes: &[u8]) -> bool {
    name == format!("{}-{}", hash_hex(bytes), bytes.len())
}

/// The file isn't there, as opposed to: it can't be read.
fn gone(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// How a path is compared: Windows takes `README.md` for `readme.md`.
fn folded(s: &str) -> String {
    if cfg!(windows) { s.to_lowercase() } else { s.to_string() }
}

/// Whether a key names one of `keys` in other capitals, where that is the same
/// file: a renamed `readme.md` isn't a new `README.md`.
fn same_name<'a>(keys: impl Iterator<Item = &'a String>) -> impl Fn(&str) -> bool {
    let known: HashSet<String> = if cfg!(windows) { keys.map(|k| k.to_lowercase()).collect() } else { HashSet::new() };
    move |key: &str| known.contains(&key.to_lowercase())
}

/// What the running turn's commands changed so far: `(root, path, blob
/// before)` of every file that no longer matches the turn's `tree`. Only
/// reads, unlike `finish_turn`.
pub fn changed_since_tree(paths: &RuntimePaths, session_id: &str, m: &Manifest, roots: &[(String, PathBuf)], ignored: &dyn Fn(&str, &str, bool) -> bool) -> Vec<(String, String, Option<String>)> {
    let (Some(tree), Ok(dir)) = (&m.tree, cp_dir(paths, session_id)) else { return Vec::new() };
    let was_there = left_out_by(&dir, m);
    let mut out = Vec::new();
    for (key, blob) in tree {
        let (root, path) = key.split_once(':').unwrap_or(("files", key));
        if !matches!(file_now(roots, root, path), Now::Bytes(b) if is_blob(blob, &b)) {
            out.push((root.to_string(), path.to_string(), Some(blob.clone())));
        }
    }
    for (name, dir) in roots {
        let mut seen = Seen::default();
        walk(dir, dir, &mut seen, &|rel, is_dir| ignored(name, rel, is_dir));
        let same = same_name(tree.keys());
        for rel in seen.files.iter().filter_map(|f| rel_key(dir, f)) {
            let key = format!("{name}:{rel}");
            if !tree.contains_key(&key) && !was_there(name, &rel) && !same(&key) {
                out.push((name.clone(), rel, None));
            }
        }
    }
    out
}

/// A workspace file as it is now.
pub enum Now {
    Absent,
    Bytes(Vec<u8>),
    /// There, but not to be read; with the reason.
    Unreadable(&'static str),
}

/// Read `path` of a root for a diff: never through a link (it may lead out
/// of the workspace), and nothing the whole-tree pass would skip for size.
pub fn file_now(roots: &[(String, PathBuf)], root: &str, path: &str) -> Now {
    let Some(target) = root_dir(roots, root).map(|d| d.join(path)) else { return Now::Absent };
    let meta = match fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Now::Absent,
        Err(_) => return Now::Unreadable("could not be read"),
    };
    let plain = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
    if meta.file_type().is_symlink() || plain(&canon(&target)) != plain(&target) {
        return Now::Unreadable("a link");
    }
    if !meta.is_file() {
        return Now::Absent;
    }
    if meta.len() > TREE_MAX_FILE_BYTES {
        return Now::Unreadable("over 20 MB");
    }
    fs::read(&target).map_or(Now::Unreadable("could not be read"), Now::Bytes)
}

/// After a turn: fill in the after-state, fold the whole-tree snapshot into
/// entries, and drop entries that did not change. Returns the changed paths.
pub fn finish_turn(
    paths: &RuntimePaths,
    session_id: &str,
    turn_id: &str,
    roots: &[(String, PathBuf)],
    ignored: &dyn Fn(&str, &str, bool) -> bool,
) -> io::Result<Vec<Entry>> {
    let dir = cp_dir(paths, session_id)?;
    let Some(mut m) = load_manifest(&dir, turn_id) else {
        return Ok(Vec::new());
    };
    if let Some(before) = m.tree.take() {
        // When the folder can't be looked at, nothing is known of what commands
        // did; what the file tools did is still here.
        let (now, unseen) = tree_state(&dir, roots, ignored).unwrap_or_else(|_| (before.clone(), Vec::new()));
        let was_there = left_out_by(&dir, &m);
        let same = same_name(before.keys());
        let keys: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
        for key in keys {
            let (root, path) = key.split_once(':').unwrap_or(("files", key));
            if m.entries.iter().any(|e| e.root == root && folded(&e.path) == folded(path)) {
                continue;
            }
            // Still there, but in use by another program, say: nobody knows
            // whether it changed, and it wasn't deleted.
            if !now.contains_key(key) && unseen.iter().any(|u| u == key || u.ends_with('/') && key.starts_with(u.as_str())) && root_dir(roots, root).is_some_and(|d| fs::File::open(d.join(path)).is_err_and(|e| !gone(&e))) {
                continue;
            }
            if !before.contains_key(key) && same(key) {
                continue;
            }
            if before.get(key) != now.get(key) && (before.contains_key(key) || !was_there(root, path)) {
                m.entries.push(Entry { root: root.into(), path: path.into(), before: before.get(key).cloned(), after: None, undone: false });
            }
        }
    }
    (m.tree_ignore, m.tree_left_out) = (None, Vec::new());
    for e in &mut m.entries {
        e.after = match root_dir(roots, &e.root).map(|d| d.join(&e.path)) {
            Some(p) => match fs::read(&p) {
                Ok(bytes) => Some(store_blob(&dir, &bytes)?),
                // Undo has what was before; Redo would have to guess.
                Err(e) if gone(&e) => None,
                Err(_) => Some(UNREAD.to_string()),
            },
            None => e.before.clone(),
        };
    }
    m.entries.retain(|e| e.before != e.after);
    m.entries.sort_by(|a, b| (&a.root, &a.path).cmp(&(&b.root, &b.path)));
    if m.entries.is_empty() {
        let _ = fs::remove_file(manifest_path(&dir, turn_id));
        return Ok(Vec::new());
    }
    save_manifest(&dir, &m)?;
    Ok(m.entries)
}

/// Every finished manifest of a session, oldest first (turn ids are ULIDs).
pub fn list(paths: &RuntimePaths, session_id: &str) -> Vec<Manifest> {
    let mut all = list_all(paths, session_id);
    all.retain(|m| m.tree.is_none());
    all
}

/// `list`, with the running turn's and those a crash cut short (they still
/// have their `tree`).
pub fn list_all(paths: &RuntimePaths, session_id: &str) -> Vec<Manifest> {
    let Ok(dir) = cp_dir(paths, session_id) else { return Vec::new() };
    let Ok(rd) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<Manifest> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read_json_file::<Manifest>(&e.path()).ok())
        .collect();
    out.sort_by(|a, b| a.turn_id.cmp(&b.turn_id));
    out
}

pub fn get(paths: &RuntimePaths, session_id: &str, turn_id: &str) -> Option<Manifest> {
    load_manifest(&cp_dir(paths, session_id).ok()?, turn_id)
}

fn restore(paths: &RuntimePaths, session_id: &str, roots: &[(String, PathBuf)], e: &Entry) -> io::Result<()> {
    put_state(paths, session_id, roots, e, &e.before)
}

/// How a file is named in errors: `@/x` for the linked folder, `files/x`.
pub fn shown(e: &Entry) -> String {
    if e.root == "linked" { format!("@/{}", e.path) } else { format!("{}/{}", e.root, e.path) }
}

/// Write a file back to one recorded state (`None` = absent).
fn put_state(paths: &RuntimePaths, session_id: &str, roots: &[(String, PathBuf)], e: &Entry, state: &Option<String>) -> io::Result<()> {
    let Some(dir) = root_dir(roots, &e.root) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("root '{}' is not available", e.root)));
    };
    let target = dir.join(&e.path);
    match state {
        Some(blob) if blob == UNREAD => Err(io::Error::other("what the answer left in it couldn't be read, so there is nothing to put back")),
        Some(blob) => {
            let bytes = read_blob(paths, session_id, blob)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, bytes)
        }
        None => match fs::remove_file(&target) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        },
    }
}

/// Undo a turn's changes (all files, or only `only` as `root:path` or
/// `path`). Returns the restored entries, and those left alone.
pub fn undo(paths: &RuntimePaths, session_id: &str, turn_id: &str, only: Option<&[String]>) -> io::Result<(Vec<Entry>, Left)> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = load_manifest(&dir, turn_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No changes recorded for that turn"))?;
    let roots = roots_for(paths, session_id);
    let wanted = |e: &Entry| {
        only.is_none_or(|o| o.iter().any(|x| *x == e.path || *x == format!("{}:{}", e.root, e.path)))
    };
    let (mut done, mut left) = (Vec::new(), Vec::new());
    let todo: Vec<usize> = (0..m.entries.len()).filter(|&i| !m.entries[i].undone && wanted(&m.entries[i])).collect();
    for i in todo {
        if let Some(folder) = m.elsewhere(&m.entries[i], &roots) {
            left.push((folder.to_string(), m.entries[i].clone()));
            continue;
        }
        if let Err(err) = restore(paths, session_id, &roots, &m.entries[i]) {
            // Keep what was put back, so Retry carries on from here.
            save_manifest(&dir, &m)?;
            return Err(crate::platform::in_use::explain(err, &shown(&m.entries[i])));
        }
        m.entries[i].undone = true;
        done.push(m.entries[i].clone());
    }
    save_manifest(&dir, &m)?;
    Ok((done, left))
}

/// Redo an undone turn's changes (all, or only `only`): the files go back
/// to how the turn left them. Returns the reapplied entries, and those left
/// alone.
pub fn redo(paths: &RuntimePaths, session_id: &str, turn_id: &str, only: Option<&[String]>) -> io::Result<(Vec<Entry>, Left)> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = load_manifest(&dir, turn_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No changes recorded for that turn"))?;
    let roots = roots_for(paths, session_id);
    let wanted = |e: &Entry| {
        only.is_none_or(|o| o.iter().any(|x| *x == e.path || *x == format!("{}:{}", e.root, e.path)))
    };
    let (mut done, mut left, mut unknown) = (Vec::new(), Vec::new(), None);
    let todo: Vec<usize> = (0..m.entries.len()).filter(|&i| m.entries[i].undone && wanted(&m.entries[i])).collect();
    for i in todo {
        if let Some(folder) = m.elsewhere(&m.entries[i], &roots) {
            left.push((folder.to_string(), m.entries[i].clone()));
            continue;
        }
        let after = m.entries[i].after.clone();
        if after.as_deref() == Some(UNREAD) {
            unknown.get_or_insert_with(|| shown(&m.entries[i]));
            continue;
        }
        if let Err(err) = put_state(paths, session_id, &roots, &m.entries[i], &after) {
            save_manifest(&dir, &m)?;
            return Err(crate::platform::in_use::explain(err, &shown(&m.entries[i])));
        }
        m.entries[i].undone = false;
        done.push(m.entries[i].clone());
    }
    save_manifest(&dir, &m)?;
    if let (true, Some(file)) = (done.is_empty(), unknown) {
        return Err(io::Error::other(format!("What the answer left in {file} isn't known, so there is nothing to put back")));
    }
    Ok((done, left))
}

/// Rewind files: undo, newest first, every turn not in `keep`, and drop
/// their manifests. Returns the restored entries, and those left alone.
pub fn rewind(paths: &RuntimePaths, session_id: &str, keep: &HashSet<String>) -> io::Result<(Vec<Entry>, Left)> {
    let dir = cp_dir(paths, session_id)?;
    let roots = roots_for(paths, session_id);
    // Only what came after the answers that stay. One that Orchid died in has
    // no message, so it isn't in `keep`, however old it is.
    let newest = keep.iter().max();
    let mut dropped: Vec<Manifest> = list(paths, session_id).into_iter().filter(|m| newest.is_none_or(|n| m.turn_id > *n)).collect();
    dropped.sort_by(|a, b| b.turn_id.cmp(&a.turn_id));
    // An undone change is done with: the file may hold what the user wrote
    // since. Unless a newer answer that goes too changed it again: then the way
    // back leads through it. Written down first, so a retry knows it as well.
    let mut again: HashSet<(String, String)> = HashSet::new();
    for m in &mut dropped {
        let mut reopened = false;
        for e in &mut m.entries {
            let place = (e.root.clone(), folded(&e.path));
            if !e.undone {
                again.insert(place);
            } else if again.contains(&place) {
                e.undone = false;
                reopened = true;
            }
        }
        if reopened {
            save_manifest(&dir, m)?;
        }
    }
    let (mut restored, mut left) = (Vec::new(), Vec::new());
    for mut m in dropped {
        for i in 0..m.entries.len() {
            if m.entries[i].undone {
                continue;
            }
            if let Some(folder) = m.elsewhere(&m.entries[i], &roots) {
                left.push((folder.to_string(), m.entries[i].clone()));
                continue;
            }
            // This record goes, and with it the only copy: a "new" file may be
            // one that a command moved here.
            let e = &m.entries[i];
            let binned = e.root == "linked" && e.before.is_none() && root_dir(&roots, "linked").is_some_and(|d| crate::platform::trash::move_to_trash(&d.join(&e.path)).is_ok());
            if let Err(err) = if binned { Ok(()) } else { restore(paths, session_id, &roots, e) } {
                // This turn keeps its manifest with what's done marked, so
                // a retry restores only the rest.
                save_manifest(&dir, &m)?;
                return Err(crate::platform::in_use::explain(err, &shown(&m.entries[i])));
            }
            m.entries[i].undone = true;
            restored.push(m.entries[i].clone());
        }
        let _ = fs::remove_file(manifest_path(&dir, &m.turn_id));
    }
    gc_blobs(paths, session_id)?;
    Ok((restored, left))
}

/// Delete blobs no manifest refers to.
pub fn gc_blobs(paths: &RuntimePaths, session_id: &str) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let live: HashSet<String> = list(paths, session_id)
        .iter()
        .flat_map(|m| m.entries.iter().flat_map(|e| [e.before.clone(), e.after.clone()]).chain([m.ignore.clone(), m.tree_ignore.clone()]))
        .flatten()
        .collect();
    if let Ok(rd) = fs::read_dir(dir.join("blobs")) {
        for e in rd.flatten() {
            if !live.contains(&e.file_name().to_string_lossy().into_owned()) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(())
}

/// Where `prune` notes that this chat's oldest changes are gone.
const PRUNED_MARK: &str = "pruned";

pub fn was_pruned(paths: &RuntimePaths, session_id: &str) -> bool {
    cp_dir(paths, session_id).is_ok_and(|d| d.join(PRUNED_MARK).exists())
}

/// Retention (spec 05 §7 item 5): drop manifests older than `max_age_days`,
/// then the oldest until blobs fit in `max_bytes`.
pub fn prune(paths: &RuntimePaths, session_id: &str, max_age_days: u64, max_bytes: u64) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(max_age_days as i64);
    let mut manifests = list(paths, session_id);
    for m in &manifests {
        let old = chrono::DateTime::parse_from_rfc3339(&m.at).map(|t| t < cutoff).unwrap_or(false);
        if old && fs::remove_file(manifest_path(&dir, &m.turn_id)).is_ok() {
            let _ = fs::write(dir.join(PRUNED_MARK), "");
        }
    }
    gc_blobs(paths, session_id)?;
    let blob_bytes = |dir: &Path| -> u64 {
        fs::read_dir(dir.join("blobs")).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    };
    manifests = list(paths, session_id);
    let mut i = 0;
    while blob_bytes(&dir) > max_bytes && i < manifests.len() {
        if fs::remove_file(manifest_path(&dir, &manifests[i].turn_id)).is_ok() {
            let _ = fs::write(dir.join(PRUNED_MARK), "");
        }
        gc_blobs(paths, session_id)?;
        i += 1;
    }
    Ok(())
}
