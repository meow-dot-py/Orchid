//! Session store (spec 03 §3–§4): one folder per session, named
//! `YYYY-MM-DD Title`, discovered by scanning `Sessions/*/session.json`.
//! The API addresses sessions by their stable id.

use super::ids::{folder_base_name, new_ulid, unique_folder_name};
use super::messages::{count_messages, MESSAGES_FILE};
use super::schema::{
    AboutMe, Compaction, Generation, ModelSelection, SessionMeta, SessionSummary, Usage,
    Workspace, SESSION_SCHEMA,
};
use super::utc_now_iso;
use crate::inference::Effort;
use crate::platform::paths::{
    purge_dir, read_json_file, to_slash_string, write_json_atomic, write_text_atomic,
    RuntimePaths,
};
use crate::profile::config::load_config;
use crate::profile::presets::{load_about_me, load_preset};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const SESSION_FILE: &str = "session.json";
pub const RECAP_FILE: &str = "recap.md";
/// Fallback folder title when a title sanitizes to nothing.
pub(super) const UNTITLED: &str = "Session";

fn not_found(id: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("Session not found: {id}"))
}

// ---- id -> folder index (a cache; the folders are the truth) ------------------

type Index = HashMap<PathBuf, HashMap<String, PathBuf>>;

fn index() -> &'static Mutex<Index> {
    static INDEX: OnceLock<Mutex<Index>> = OnceLock::new();
    INDEX.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A chat being kept, until its copy is complete (03-storage §3.2).
pub(super) const KEEPING: &str = ".keeping-";
/// A chat being deleted, out of the way of every list.
const DELETING: &str = ".deleting-";

/// The chat of a `.keeping-<id>` or `.deleting-<id>` folder: ours, and not a
/// chat. Only a whole ULID counts (or, for a chat imported from the old
/// layout, the id in the `session.json` inside), never a user's own folder.
fn staged_id(folder: &Path) -> Option<String> {
    let name = folder.file_name()?.to_string_lossy().into_owned();
    let id = [KEEPING, DELETING].iter().find_map(|p| name.strip_prefix(p))?;
    let ulid = id.len() == 26 && id.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase());
    (ulid || read_meta(&folder.join(SESSION_FILE)).is_ok_and(|m| m.id == id)).then(|| id.to_string())
}

fn is_staging(folder: &Path) -> bool {
    staged_id(folder).is_some()
}

/// Startup pass: copies and deletions a crash left half done.
pub fn drop_unfinished(paths: &RuntimePaths) {
    let Ok(rd) = fs::read_dir(paths.sessions_dir()) else { return };
    for folder in rd.flatten().map(|e| e.path()) {
        let Some(id) = staged_id(&folder) else { continue };
        let deleting = folder.file_name().is_some_and(|n| n.to_string_lossy().starts_with(DELETING));
        purge_dir(&folder);
        if deleting {
            purge_dir(&paths.scratch_tmp_dir().join(&id));
            super::search::forget(paths, &id);
        }
    }
}

/// Held while a folder is being made into a chat or given a name, so that
/// cleaning up after another chat that had the same name can't take it for
/// leftovers.
pub(super) static MAKING: Mutex<()> = Mutex::new(());

/// Delete what a turn wrote back after its chat `id` was deleted. The name
/// may belong to a new chat by now: that one is left alone.
pub fn purge_leftovers(paths: &RuntimePaths, id: &str, folder: &Path) {
    let _making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if !folder.join(SESSION_FILE).exists() {
        purge_dir(folder);
    }
    purge_dir(&paths.scratch_tmp_dir().join(id));
}

/// Every readable session folder with its metadata. Incognito chats are
/// elsewhere (03-storage §3.2), so nothing built on this can show them.
pub fn scan(paths: &RuntimePaths) -> Vec<(PathBuf, SessionMeta)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(paths.sessions_dir()) else {
        return out;
    };
    for entry in rd.flatten() {
        let folder = entry.path();
        if !folder.is_dir() || is_staging(&folder) {
            continue;
        }
        if let Ok(meta) = read_meta(&folder.join(SESSION_FILE)) {
            out.push((folder, meta));
        }
    }
    let map: HashMap<String, PathBuf> = out.iter().map(|(f, m)| (m.id.clone(), f.clone())).collect();
    index().lock().unwrap().insert(paths.sessions_dir(), map);
    out
}

/// Folders under Sessions/ without a readable session.json (shown as Damaged).
pub fn damaged_folders(paths: &RuntimePaths) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(paths.sessions_dir()) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !is_staging(p) && read_meta(&p.join(SESSION_FILE)).is_err())
        .collect()
}

/// Folder of session `id`; rescans when the cache is cold or stale.
/// The one lookup that also finds this run's incognito chats.
pub fn locate(paths: &RuntimePaths, id: &str) -> io::Result<PathBuf> {
    if let Some(dir) = paths.incognito_chat_dir(id).filter(|d| d.join(SESSION_FILE).is_file()) {
        return Ok(dir);
    }
    let root = paths.sessions_dir();
    let cached = index()
        .lock()
        .unwrap()
        .get(&root)
        .and_then(|m| m.get(id).cloned());
    if let Some(folder) = cached {
        if folder.join(SESSION_FILE).is_file() {
            return Ok(folder);
        }
    }
    scan(paths)
        .into_iter()
        .find(|(_, m)| m.id == id)
        .map(|(f, _)| f)
        .ok_or_else(|| not_found(id))
}

pub(super) fn remember(paths: &RuntimePaths, id: &str, folder: &Path) {
    index()
        .lock()
        .unwrap()
        .entry(paths.sessions_dir())
        .or_default()
        .insert(id.to_string(), folder.to_path_buf());
}

fn forget(paths: &RuntimePaths, id: &str) {
    if let Some(m) = index().lock().unwrap().get_mut(&paths.sessions_dir()) {
        m.remove(id);
    }
}

// ---- CRUD -----------------------------------------------------------------------

pub struct NewSession<'a> {
    /// `None` = provisional title from config (replaced by auto-title).
    pub title: Option<&'a str>,
    pub preset: &'a str,
    pub model_id: Option<&'a str>,
    pub ctx: Option<u32>,
}

/// The provider serving `model_id` (spec 04 §1): kept in `session.json` so
/// the sidebar can mark cloud sessions without reading models.json.
fn provider_of(paths: &RuntimePaths, model_id: &str) -> String {
    crate::profile::config::get_model_by_id(paths, model_id)
        .ok()
        .flatten()
        .map(|m| m.provider)
        .unwrap_or_else(|| crate::inference::providers::LOCAL.to_string())
}

pub fn create_session(paths: &RuntimePaths, req: NewSession<'_>) -> Result<SessionMeta, String> {
    create_session_in(paths, req, false)
}

/// `incognito`: in this run's Runtime folder, deleted when the chat closes
/// (05-agent §17). It never falls back to a saved chat.
pub fn create_session_in(paths: &RuntimePaths, req: NewSession<'_>, incognito: bool) -> Result<SessionMeta, String> {
    let cfg = load_config(paths).map_err(|e| format!("Config error: {e}"))?;
    let preset = load_preset(paths, req.preset)?;

    let mut permissions = cfg.permission_defaults.clone();
    for (k, v) in &preset.permissions {
        permissions.insert(k.clone(), *v);
    }
    let provisional = req.title.map(|t| t.trim().is_empty()).unwrap_or(true);
    let title = if provisional {
        cfg.session_defaults.title.clone()
    } else {
        req.title.unwrap_or_default().trim().to_string()
    };
    let about_me = AboutMe {
        enabled: cfg.about_me_default,
        snapshot: cfg
            .about_me_default
            .then(|| load_about_me(paths).unwrap_or_default()),
    };

    let now = utc_now_iso();
    let id = new_ulid();
    let _making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    let folder = if incognito {
        paths.incognito.open(&paths.incognito_root()).map_err(|e| format!("Can't open an incognito chat: {e}"))?.join(&id)
    } else {
        let sessions_dir = paths.sessions_dir();
        fs::create_dir_all(&sessions_dir).map_err(|e| format!("Failed creating Sessions/: {e}"))?;
        sessions_dir.join(unique_folder_name(&sessions_dir, &folder_base_name(&now, &title, UNTITLED)))
    };
    fs::create_dir_all(folder.join("files")).map_err(|e| format!("Failed creating session folder: {e}"))?;

    let mut meta = SessionMeta {
        schema: SESSION_SCHEMA,
        id,
        title,
        created_at: now.clone(),
        updated_at: now,
        pending_folder_rename: None,
        model: ModelSelection {
            provider: String::new(),
            model_id: req
                .model_id
                .filter(|m| !m.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| cfg.default_model_id.clone()),
            ctx: req.ctx.unwrap_or(cfg.session_defaults.ctx),
            effort: Effort::default(),
            vision: None,
        },
        generation: Generation::default(),
        preset: preset.name,
        permissions,
        plan_mode: false,
        cloud_confirmed: false,
        pinned: false,
        about_me,
        workspace: Workspace::default(),
        compaction: Compaction::default(),
        fork: None,
        usage: Usage::default(),
        title_is_provisional: provisional,
        incognito,
        mcp_allowed: Vec::new(),
        mcp_confirmed: Vec::new(),
        next_process: 0,
        extra: Map::new(),
    };
    meta.model.provider = provider_of(paths, &meta.model.model_id);
    write_json_atomic(&folder.join(SESSION_FILE), &meta)
        .map_err(|e| format!("Failed saving session.json: {e}"))?;
    write_text_atomic(&folder.join(MESSAGES_FILE), "").map_err(|e| e.to_string())?;
    write_text_atomic(&folder.join(RECAP_FILE), "").map_err(|e| e.to_string())?;
    if !incognito {
        remember(paths, &meta.id, &folder);
    }
    Ok(meta)
}

pub fn get_meta(paths: &RuntimePaths, id: &str) -> io::Result<SessionMeta> {
    let folder = locate(paths, id)?;
    let mut meta = read_meta(&folder.join(SESSION_FILE))?;
    meta.incognito = paths.incognito.dir().is_some_and(|run| folder.starts_with(run));
    Ok(meta)
}

/// Read a `session.json`, bringing older schemas up to date in memory (the
/// next save writes them): schema 2's `vision: false` was the default, not a
/// choice, so it becomes "follow the model" (04-inference §2.4).
pub(crate) fn read_meta(path: &Path) -> io::Result<SessionMeta> {
    let mut meta: SessionMeta = read_json_file(path)?;
    meta.incognito = false;
    if meta.schema < 3 {
        if meta.model.vision == Some(false) {
            meta.model.vision = None;
        }
        meta.schema = SESSION_SCHEMA;
    }
    Ok(meta)
}

pub fn save_meta(paths: &RuntimePaths, meta: &mut SessionMeta) -> io::Result<()> {
    let folder = locate(paths, &meta.id)?;
    meta.updated_at = utc_now_iso();
    write_json_atomic(&folder.join(SESSION_FILE), meta)
}

/// Top-level fields a client may patch (`PATCH /api/sessions/{id}`); objects
/// merge key by key.
const PATCHABLE: &[&str] = &[
    "title",
    "preset",
    "model",
    "generation",
    "permissions",
    "plan_mode",
    "cloud_confirmed",
    "pinned",
    "about_me",
    "workspace",
];

pub fn update_meta(paths: &RuntimePaths, id: &str, patch: &Value) -> io::Result<SessionMeta> {
    update_meta_with(paths, id, patch, true)
}

/// `rename_now: false` while a turn of this chat runs: its tools and its
/// checkpoint hold paths inside the folder, so a new title renames it when
/// the turn ends (`finish_pending_rename`).
pub fn update_meta_with(paths: &RuntimePaths, id: &str, patch: &Value, rename_now: bool) -> io::Result<SessionMeta> {
    let current = get_meta(paths, id)?;
    let Some(obj) = patch.as_object() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Patch body must be a JSON object"));
    };
    let mut doc = serde_json::to_value(&current).map_err(io::Error::other)?;
    for (k, v) in obj {
        if PATCHABLE.contains(&k.as_str()) {
            crate::profile::defaults::merge_json(&mut doc[k.as_str()], v.clone());
        }
    }
    // `null` takes a group out: a preset's level for all MCP servers counts
    // only where the chat has none for the server itself (05 §19).
    if let Some(groups) = doc["permissions"].as_object_mut() {
        groups.retain(|_, level| !level.is_null());
    }
    // What the chat allows can only be taken back here, never given.
    if let Some(keep) = obj.get("mcp_allowed").and_then(Value::as_array) {
        if let Some(allowed) = doc["mcp_allowed"].as_array_mut() {
            allowed.retain(|a| keep.contains(a));
        }
    }
    let mut next: SessionMeta = serde_json::from_value(doc)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("Invalid patch: {e}")))?;

    if next.about_me.enabled && (!current.about_me.enabled || next.about_me.snapshot.is_none()) {
        next.about_me.snapshot = Some(load_about_me(paths).unwrap_or_default());
    }
    let title_changed = next.title != current.title;
    if title_changed {
        next.title_is_provisional = false;
    }
    if next.model.model_id != current.model.model_id {
        next.model.provider = provider_of(paths, &next.model.model_id);
    }
    save_meta(paths, &mut next)?;
    if title_changed && rename_now {
        rename_folder_for_title(paths, &mut next)?;
    } else if title_changed && !next.incognito {
        next.pending_folder_rename = Some(folder_base_name(&next.created_at, &next.title, UNTITLED));
        save_meta(paths, &mut next)?;
    }
    Ok(next)
}

/// A rename that waited for a turn to end, or that Windows refused.
pub fn finish_pending_rename(paths: &RuntimePaths, id: &str) -> io::Result<()> {
    let mut meta = get_meta(paths, id)?;
    if meta.pending_folder_rename.is_some() {
        rename_folder_for_title(paths, &mut meta)?;
    }
    Ok(())
}

/// Rename the session folder to follow its title. If Windows refuses (a file
/// inside is open elsewhere), keep the old name and retry at next startup.
pub fn rename_folder_for_title(paths: &RuntimePaths, meta: &mut SessionMeta) -> io::Result<()> {
    // An incognito chat's folder keeps its id as name.
    if meta.incognito {
        return Ok(());
    }
    let folder = locate(paths, &meta.id)?;
    let parent = folder.parent().map(Path::to_path_buf).unwrap_or_else(|| paths.sessions_dir());
    let base = folder_base_name(&meta.created_at, &meta.title, UNTITLED);
    let current_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if current_name == base || current_name.starts_with(&format!("{base} (")) {
        if meta.pending_folder_rename.take().is_some() {
            save_meta(paths, meta)?;
        }
        return Ok(());
    }
    let making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    let target = parent.join(unique_folder_name(&parent, &base));
    let renamed = fs::rename(&folder, &target);
    drop(making);
    match renamed {
        Ok(()) => {
            remember(paths, &meta.id, &target);
            if meta.pending_folder_rename.take().is_some() {
                save_meta(paths, meta)?;
            }
        }
        Err(_) => {
            meta.pending_folder_rename = Some(base);
            save_meta(paths, meta)?;
        }
    }
    Ok(())
}

/// Startup pass: retry folder renames that Windows refused earlier.
pub fn retry_pending_renames(paths: &RuntimePaths) -> usize {
    let mut done = 0;
    for (_, mut meta) in scan(paths) {
        if meta.pending_folder_rename.is_some()
            && rename_folder_for_title(paths, &mut meta).is_ok()
            && meta.pending_folder_rename.is_none()
        {
            done += 1;
        }
    }
    done
}

/// Delete a chat with its copies elsewhere (03-storage §3.3). An incognito
/// chat goes as far as it can: returns how many of its files another program
/// holds open (they go at exit or at the next start). A normal one goes whole
/// or not at all: its folder is first renamed, which Windows refuses while
/// anything in it is open.
pub fn delete_session(paths: &RuntimePaths, id: &str) -> io::Result<usize> {
    let folder = locate(paths, id)?;
    let tmp = paths.chat_tmp_dir(id);
    let left = if paths.incognito_chat_dir(id).as_ref() == Some(&folder) {
        // Gone for Orchid at once, whatever else is still open.
        fs::remove_file(folder.join(SESSION_FILE))?;
        purge_dir(&folder)
    } else {
        let aside = folder.with_file_name(format!("{DELETING}{id}"));
        super::keep::patiently(|| fs::rename(&folder, &aside)).map_err(|e| match e.kind() {
            // What Windows answers for a folder with an open file in it.
            io::ErrorKind::PermissionDenied => io::Error::new(io::ErrorKind::ResourceBusy, crate::platform::in_use::message("A file or folder of this chat")),
            _ => e,
        })?;
        // Its name is free from here on: the id must not lead to it.
        forget(paths, id);
        purge_dir(&aside)
    };
    purge_dir(&tmp);
    forget(paths, id);
    super::search::forget(paths, id);
    Ok(left)
}

pub fn list_sessions(paths: &RuntimePaths) -> Vec<SessionSummary> {
    summaries(scan(paths))
}

/// This run's open incognito chats.
pub fn list_incognito(paths: &RuntimePaths) -> Vec<SessionSummary> {
    let Some(rd) = paths.incognito.dir().and_then(|d| fs::read_dir(d).ok()) else { return Vec::new() };
    summaries(rd.flatten().filter_map(|e| Some((e.path(), read_meta(&e.path().join(SESSION_FILE)).ok()?))).collect())
}

fn summaries(found: Vec<(PathBuf, SessionMeta)>) -> Vec<SessionSummary> {
    let mut items: Vec<SessionSummary> = found
        .into_iter()
        .map(|(folder, m)| SessionSummary {
            folder: to_slash_string(&folder),
            message_count: count_messages(&folder),
            cloud: !m.model.provider.is_empty() && m.model.provider != crate::inference::providers::LOCAL,
            pinned: m.pinned,
            linked: m.workspace.linked_folder.as_deref().is_some_and(|p| !p.is_empty()),
            provider: m.model.provider,
            model_id: m.model.model_id,
            id: m.id,
            title: m.title,
            created_at: m.created_at,
            updated_at: m.updated_at,
        })
        .collect();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

/// Re-snapshot About me into the session (Settings "Reload").
pub fn reload_about_me(paths: &RuntimePaths, id: &str) -> io::Result<SessionMeta> {
    let mut meta = get_meta(paths, id)?;
    meta.about_me = AboutMe {
        enabled: true,
        snapshot: Some(load_about_me(paths).unwrap_or_default()),
    };
    save_meta(paths, &mut meta)?;
    Ok(meta)
}
