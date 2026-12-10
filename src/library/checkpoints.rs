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
use crate::platform::paths::{read_json_file, strip_verbatim, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

/// Files larger than this are not snapshotted by the whole-tree pass.
const TREE_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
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
}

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

fn rel_key(root: &Path, file: &Path) -> Option<String> {
    let rel = canon(file).strip_prefix(root).ok()?.to_path_buf();
    let s = rel.to_string_lossy().replace('\\', "/");
    (!s.is_empty()).then_some(s)
}

fn new_manifest(turn_id: &str) -> Manifest {
    Manifest { turn_id: turn_id.to_string(), at: super::utc_now_iso(), entries: Vec::new(), tree: None }
}

/// Record a file's content before `turn_id` first changes it. `target` is
/// the resolved path inside `root_dir`. No-op if already recorded.
pub fn snapshot_file(paths: &RuntimePaths, session_id: &str, turn_id: &str, root: &str, root_dir: &Path, target: &Path) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let Some(path) = rel_key(root_dir, target).or_else(|| {
        // A file that does not exist yet: canonicalize its parent.
        let parent = target.parent()?;
        let name = target.file_name()?;
        rel_key(root_dir, parent).map(|p| format!("{p}/{}", name.to_string_lossy())).or_else(|| {
            (canon(parent) == root_dir).then(|| name.to_string_lossy().into_owned())
        })
    }) else {
        return Ok(());
    };
    let mut m = load_manifest(&dir, turn_id).unwrap_or_else(|| new_manifest(turn_id));
    if m.entries.iter().any(|e| e.root == root && e.path == path) {
        return Ok(());
    }
    // A whole-tree snapshot already holds the turn-start state.
    let key = format!("{root}:{path}");
    let before = if let Some(tree) = &m.tree {
        tree.get(&key).cloned()
    } else {
        match fs::read(target) {
            Ok(bytes) => Some(store_blob(&dir, &bytes)?),
            Err(_) => None,
        }
    };
    m.entries.push(Entry { root: root.to_string(), path, before, after: None, undone: false });
    save_manifest(&dir, &m)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>, ignored: &dyn Fn(&str) -> bool) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        if ft.is_symlink() || ignored(&rel) {
            continue;
        }
        if ft.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(root, &p, out, ignored);
            }
        } else if ft.is_file() && e.metadata().map(|m| m.len() <= TREE_MAX_FILE_BYTES).unwrap_or(false) {
            out.push(p);
        }
    }
}

/// Content of every tracked file of every root: `root:path` → blob.
fn tree_state(dir: &Path, roots: &[(String, PathBuf)], ignored: &dyn Fn(&str, &str) -> bool) -> io::Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (name, root_dir) in roots {
        let mut files = Vec::new();
        walk(root_dir, root_dir, &mut files, &|rel| ignored(name, rel));
        for f in files {
            let Some(rel) = rel_key(root_dir, &f) else { continue };
            if let Ok(bytes) = fs::read(&f) {
                map.insert(format!("{name}:{rel}"), store_blob(dir, &bytes)?);
            }
        }
    }
    Ok(map)
}

/// Before a subprocess tool: remember every tracked file once per turn.
pub fn snapshot_tree(
    paths: &RuntimePaths,
    session_id: &str,
    turn_id: &str,
    roots: &[(String, PathBuf)],
    ignored: &dyn Fn(&str, &str) -> bool,
) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = load_manifest(&dir, turn_id).unwrap_or_else(|| new_manifest(turn_id));
    if m.tree.is_some() {
        return Ok(());
    }
    let mut tree = tree_state(&dir, roots, ignored)?;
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
    save_manifest(&dir, &m)
}

fn root_dir<'a>(roots: &'a [(String, PathBuf)], root: &str) -> Option<&'a PathBuf> {
    roots.iter().find(|(n, _)| n == root).map(|(_, p)| p)
}

/// After a turn: fill in the after-state, fold the whole-tree snapshot into
/// entries, and drop entries that did not change. Returns the changed paths.
pub fn finish_turn(
    paths: &RuntimePaths,
    session_id: &str,
    turn_id: &str,
    roots: &[(String, PathBuf)],
    ignored: &dyn Fn(&str, &str) -> bool,
) -> io::Result<Vec<Entry>> {
    let dir = cp_dir(paths, session_id)?;
    let Some(mut m) = load_manifest(&dir, turn_id) else {
        return Ok(Vec::new());
    };
    if let Some(before) = m.tree.take() {
        let now = tree_state(&dir, roots, ignored)?;
        let keys: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
        for key in keys {
            let (root, path) = key.split_once(':').unwrap_or(("files", key));
            if m.entries.iter().any(|e| e.root == root && e.path == path) {
                continue;
            }
            if before.get(key) != now.get(key) {
                m.entries.push(Entry { root: root.into(), path: path.into(), before: before.get(key).cloned(), after: None, undone: false });
            }
        }
    }
    for e in &mut m.entries {
        e.after = match root_dir(roots, &e.root).map(|d| d.join(&e.path)) {
            Some(p) => match fs::read(&p) {
                Ok(bytes) => Some(store_blob(&dir, &bytes)?),
                Err(_) => None,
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

/// Every manifest of a session, oldest first (turn ids are ULIDs).
pub fn list(paths: &RuntimePaths, session_id: &str) -> Vec<Manifest> {
    let Ok(dir) = cp_dir(paths, session_id) else { return Vec::new() };
    let Ok(rd) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<Manifest> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read_json_file::<Manifest>(&e.path()).ok())
        .filter(|m| m.tree.is_none())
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
fn shown(e: &Entry) -> String {
    if e.root == "linked" { format!("@/{}", e.path) } else { format!("{}/{}", e.root, e.path) }
}

/// Write a file back to one recorded state (`None` = absent).
fn put_state(paths: &RuntimePaths, session_id: &str, roots: &[(String, PathBuf)], e: &Entry, state: &Option<String>) -> io::Result<()> {
    let Some(dir) = root_dir(roots, &e.root) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("root '{}' is not available", e.root)));
    };
    let target = dir.join(&e.path);
    match state {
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
/// `path`). Returns the restored entries.
pub fn undo(paths: &RuntimePaths, session_id: &str, turn_id: &str, only: Option<&[String]>) -> io::Result<Vec<Entry>> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = load_manifest(&dir, turn_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No changes recorded for that turn"))?;
    let roots = roots_for(paths, session_id);
    let wanted = |e: &Entry| {
        only.is_none_or(|o| o.iter().any(|x| *x == e.path || *x == format!("{}:{}", e.root, e.path)))
    };
    let mut done = Vec::new();
    let todo: Vec<usize> = (0..m.entries.len()).filter(|&i| !m.entries[i].undone && wanted(&m.entries[i])).collect();
    for i in todo {
        if let Err(err) = restore(paths, session_id, &roots, &m.entries[i]) {
            // Keep what was put back, so Retry carries on from here.
            save_manifest(&dir, &m)?;
            return Err(crate::platform::in_use::explain(err, &shown(&m.entries[i])));
        }
        m.entries[i].undone = true;
        done.push(m.entries[i].clone());
    }
    save_manifest(&dir, &m)?;
    Ok(done)
}

/// Redo an undone turn's changes (all, or only `only`): the files go back
/// to how the turn left them. Returns the reapplied entries.
pub fn redo(paths: &RuntimePaths, session_id: &str, turn_id: &str, only: Option<&[String]>) -> io::Result<Vec<Entry>> {
    let dir = cp_dir(paths, session_id)?;
    let mut m = load_manifest(&dir, turn_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No changes recorded for that turn"))?;
    let roots = roots_for(paths, session_id);
    let wanted = |e: &Entry| {
        only.is_none_or(|o| o.iter().any(|x| *x == e.path || *x == format!("{}:{}", e.root, e.path)))
    };
    let mut done = Vec::new();
    let todo: Vec<usize> = (0..m.entries.len()).filter(|&i| m.entries[i].undone && wanted(&m.entries[i])).collect();
    for i in todo {
        let after = m.entries[i].after.clone();
        if let Err(err) = put_state(paths, session_id, &roots, &m.entries[i], &after) {
            save_manifest(&dir, &m)?;
            return Err(crate::platform::in_use::explain(err, &shown(&m.entries[i])));
        }
        m.entries[i].undone = false;
        done.push(m.entries[i].clone());
    }
    save_manifest(&dir, &m)?;
    Ok(done)
}

/// Rewind files: undo, newest first, every turn not in `keep`, and drop
/// their manifests. Returns the restored entries.
pub fn rewind(paths: &RuntimePaths, session_id: &str, keep: &HashSet<String>) -> io::Result<Vec<Entry>> {
    let dir = cp_dir(paths, session_id)?;
    let roots = roots_for(paths, session_id);
    let mut dropped: Vec<Manifest> = list(paths, session_id).into_iter().filter(|m| !keep.contains(&m.turn_id)).collect();
    dropped.sort_by(|a, b| b.turn_id.cmp(&a.turn_id));
    let mut restored = Vec::new();
    for mut m in dropped {
        for i in 0..m.entries.len() {
            if m.entries[i].undone {
                continue;
            }
            if let Err(err) = restore(paths, session_id, &roots, &m.entries[i]) {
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
    Ok(restored)
}

/// Delete blobs no manifest refers to.
pub fn gc_blobs(paths: &RuntimePaths, session_id: &str) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let live: HashSet<String> = list(paths, session_id)
        .iter()
        .flat_map(|m| m.entries.iter().flat_map(|e| [e.before.clone(), e.after.clone()]))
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

/// Retention (spec 05 §7 item 5): drop manifests older than `max_age_days`,
/// then the oldest until blobs fit in `max_bytes`.
pub fn prune(paths: &RuntimePaths, session_id: &str, max_age_days: u64, max_bytes: u64) -> io::Result<()> {
    let dir = cp_dir(paths, session_id)?;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(max_age_days as i64);
    let mut manifests = list(paths, session_id);
    for m in &manifests {
        let old = chrono::DateTime::parse_from_rfc3339(&m.at).map(|t| t < cutoff).unwrap_or(false);
        if old {
            let _ = fs::remove_file(manifest_path(&dir, &m.turn_id));
        }
    }
    gc_blobs(paths, session_id)?;
    let blob_bytes = |dir: &Path| -> u64 {
        fs::read_dir(dir.join("blobs")).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    };
    manifests = list(paths, session_id);
    let mut i = 0;
    while blob_bytes(&dir) > max_bytes && i < manifests.len() {
        let _ = fs::remove_file(manifest_path(&dir, &manifests[i].turn_id));
        gc_blobs(paths, session_id)?;
        i += 1;
    }
    Ok(())
}
