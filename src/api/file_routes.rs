//! Session files: list, upload, read, write, delete, open.

use super::{api_code, api_err, ApiResult, AppState, TextBodyReq};
use crate::library::{
    delete_file, get_meta, list_files, open_file_in_windows, read_file_bytes,
    resolve_sandbox_path, write_file_bytes, write_file_text,
};
use axum::body::Body;
use axum::extract::{Multipart, Path as AxumPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub(crate) struct RawQuery {
    #[serde(default)]
    raw: bool,
}

pub(crate) async fn list_files_ep(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    get_meta(&state.paths, &session_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let files =
        list_files(&state.paths, &session_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "files": files })))
}

pub(crate) async fn upload_files_ep(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    get_meta(&state.paths, &session_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    let mut uploaded = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Multipart error: {e}")))?
    {
        let name = field
            .file_name()
            .filter(|s| !s.is_empty())
            .unwrap_or("upload.bin")
            .to_string();
        let data = field
            .bytes()
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Upload read error: {e}")))?;
        let lock = state.session_locks.lock_for(&session_id);
        let _g = lock.lock().await;
        write_file_bytes(&state.paths, &session_id, &name, &data)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        uploaded.push(name);
    }

    let files =
        list_files(&state.paths, &session_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    state.publish("files.changed", Some(&session_id), json!({ "root": "files", "paths": uploaded }));
    Ok(Json(json!({ "uploaded": uploaded, "files": files })))
}

pub(crate) async fn get_file_ep(
    State(state): State<AppState>,
    AxumPath((session_id, rel_path)): AxumPath<(String, String)>,
    Query(q): Query<RawQuery>,
) -> ApiResult<Response> {
    let target = resolve_sandbox_path(&state.paths, &session_id, &rel_path)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    if !target.is_file() {
        return Err(api_err(StatusCode::NOT_FOUND, "File not found"));
    }
    let data = read_file_bytes(&state.paths, &session_id, &rel_path)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let mime = if q.raw {
        mime_guess::from_path(&target)
            .first_or_octet_stream()
            .to_string()
    } else {
        "text/plain; charset=utf-8".to_string()
    };

    // Opened by its address, a saved file isn't Orchid's page: no scripts, no
    // origin. A picture has none of its own, and in its tab the browser's
    // "Save image as" asks for it once more.
    let picture = mime.starts_with("image/") && !mime.starts_with("image/svg");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_SECURITY_POLICY, if picture { "frame-ancestors 'none'" } else { "sandbox; frame-ancestors 'none'" })
        .body(Body::from(data))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn put_file_ep(
    State(state): State<AppState>,
    AxumPath((session_id, rel_path)): AxumPath<(String, String)>,
    Json(body): Json<TextBodyReq>,
) -> ApiResult<Json<Value>> {
    {
        let lock = state.session_locks.lock_for(&session_id);
        let _g = lock.lock().await;
        write_file_text(&state.paths, &session_id, &rel_path, &body.content).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    }
    let files =
        list_files(&state.paths, &session_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    state.publish("files.changed", Some(&session_id), json!({ "root": "files", "paths": [rel_path] }));
    Ok(Json(json!({ "saved": rel_path, "files": files })))
}

pub(crate) async fn delete_file_ep(
    State(state): State<AppState>,
    AxumPath((session_id, rel_path)): AxumPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    {
        let lock = state.session_locks.lock_for(&session_id);
        let _g = lock.lock().await;
        delete_file(&state.paths, &session_id, &rel_path).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    }
    let files =
        list_files(&state.paths, &session_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    state.publish("files.changed", Some(&session_id), json!({ "root": "files", "paths": [rel_path] }));
    Ok(Json(json!({ "deleted": rel_path, "files": files })))
}

pub(crate) async fn post_file_action_ep(
    State(state): State<AppState>,
    AxumPath((session_id, rel_path)): AxumPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    let Some(stripped) = rel_path.strip_suffix("/open") else {
        return Err(api_err(StatusCode::NOT_FOUND, "Unknown file action"));
    };
    open_file_in_windows(&state.paths, &session_id, stripped)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "opened": true })))
}

#[derive(Deserialize)]
pub(crate) struct TreeQuery {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

/// One directory level of `files` or `linked` for the Files panel (06 §2),
/// `.gitignore` applied, with change badges from the session's checkpoints.
pub(crate) async fn tree_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TreeQuery>,
) -> ApiResult<Json<Value>> {
    use crate::library::{checkpoints, workspace};
    let meta = get_meta(&state.paths, &id).map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let prefix = if q.root.as_deref() == Some("linked") { "@/" } else { "files/" };
    let raw = format!("{prefix}{}", q.path.unwrap_or_default().trim_start_matches('/'));
    let w = workspace::resolve(&state.paths, &meta, &raw, true).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let ignore = if w.root == "linked" { workspace::GitIgnore::load(&w.root_dir) } else { workspace::GitIgnore::default() };
    let roots = checkpoints::roots_for(&state.paths, &id);
    let changed: std::collections::HashSet<String> = checkpoints::list(&state.paths, &id)
        .iter()
        .flat_map(|m| m.entries.iter().filter(|e| !e.undone && m.elsewhere(e, &roots).is_none()).map(|e| format!("{}:{}", e.root, e.path)))
        .collect();
    let entries = workspace::list_dir(&w, &ignore).map_err(|e| api_err(StatusCode::NOT_FOUND, e))?;
    let out: Vec<Value> = entries
        .into_iter()
        .map(|(name, is_dir, size)| {
            let rel = if w.rel.is_empty() { name.clone() } else { format!("{}/{name}", w.rel) };
            let key = format!("{}:{rel}", w.root);
            let changed = if is_dir { changed.iter().any(|c| c.starts_with(&format!("{key}/"))) } else { changed.contains(&key) };
            json!({ "name": name, "kind": if is_dir { "dir" } else { "file" }, "size": size, "changed": changed })
        })
        .collect();
    Ok(Json(json!({ "root": w.root, "path": w.rel, "entries": out })))
}

#[derive(Deserialize)]
pub(crate) struct WorkspaceSearchQuery {
    #[serde(default)]
    q: String,
}

/// Linked-folder files for the `@` picker (checklist D4): fuzzy-ranked paths
/// written `@/…`, `.gitignore` applied, at most 30.
pub(crate) async fn workspace_search_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<WorkspaceSearchQuery>,
) -> ApiResult<Json<Value>> {
    use crate::library::workspace;
    let meta = get_meta(&state.paths, &id).map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let Some(dir) = workspace::linked_dir(&meta) else {
        return Ok(Json(json!({ "files": [] })));
    };
    let query = q.q.trim().to_string();
    let files = tokio::task::spawn_blocking(move || {
        let gi = workspace::GitIgnore::load(&dir);
        let mut ranked: Vec<(u32, String)> = workspace::walk_files(&dir, &gi, 20_000)
            .into_iter()
            .filter_map(|p| workspace::fuzzy_score(&p, &query).map(|s| (s, p)))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        ranked.into_iter().take(30).map(|(_, p)| format!("@/{p}")).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    Ok(Json(json!({ "files": files })))
}

#[derive(Deserialize)]
pub(crate) struct TreeRenameReq {
    root: String,
    from: String,
    to: String,
}

#[derive(Deserialize)]
pub(crate) struct TreeTrashReq {
    root: String,
    path: String,
}

/// Resolve a Files-panel path in `files` or `linked`, refusing the root
/// itself and a read-only linked folder.
fn panel_path(
    state: &AppState,
    meta: &crate::library::schema::SessionMeta,
    root: &str,
    rel: &str,
) -> ApiResult<crate::library::workspace::WsPath> {
    use crate::library::workspace;
    let rel = rel.trim().trim_start_matches('/');
    if rel.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Pick a file or folder"));
    }
    let raw = match root {
        "linked" => format!("@/{rel}"),
        "files" => format!("files/{rel}"),
        _ => return Err(api_err(StatusCode::BAD_REQUEST, "root is files or linked")),
    };
    let w = workspace::resolve(&state.paths, meta, &raw, false).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    if w.root == "linked" && workspace::linked_read_only(meta) {
        return Err(api_code(StatusCode::FORBIDDEN, "read_only", "The linked folder is read-only for this chat."));
    }
    Ok(w)
}

/// Files panel: rename a file or folder within its root (checklist F3).
pub(crate) async fn tree_rename_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TreeRenameReq>,
) -> ApiResult<Json<Value>> {
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let meta = get_meta(&state.paths, &id).map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let from = panel_path(&state, &meta, &body.root, &body.from)?;
    let to = panel_path(&state, &meta, &body.root, &body.to)?;
    if !from.abs.exists() {
        return Err(api_err(StatusCode::NOT_FOUND, format!("Not found: {}", from.display())));
    }
    // A case-only rename on Windows points at the same file: allow it.
    let same = from.abs.to_string_lossy().to_lowercase() == to.abs.to_string_lossy().to_lowercase();
    if to.abs.exists() && !same {
        return Err(api_code(StatusCode::CONFLICT, "exists", format!("{} already exists", to.display())));
    }
    if let Some(parent) = to.abs.parent() {
        std::fs::create_dir_all(parent).map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    std::fs::rename(&from.abs, &to.abs).map_err(|e| {
        if crate::platform::in_use::is_in_use(&e) {
            super::io_api_err(&crate::platform::in_use::explain(e, &from.display()))
        } else {
            api_err(StatusCode::BAD_REQUEST, format!("Could not rename: {e}"))
        }
    })?;
    state.publish("files.changed", Some(&id), json!({ "root": from.root, "paths": [from.rel, to.rel] }));
    Ok(Json(json!({ "root": from.root, "from": from.rel, "to": to.rel })))
}

/// What an incognito chat made itself is deleted for good; the linked folder
/// is the user's, as in any chat (05 §17).
fn recyclable(incognito: bool, root: &str) -> bool {
    !(incognito && root == "files")
}

/// Files panel: move a file or folder to the Recycle Bin (checklist F3).
pub(crate) async fn tree_trash_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TreeTrashReq>,
) -> ApiResult<Json<Value>> {
    use crate::platform::trash;
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let meta = get_meta(&state.paths, &id).map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let w = panel_path(&state, &meta, &body.root, &body.path)?;
    if !w.abs.exists() {
        return Err(api_err(StatusCode::NOT_FOUND, format!("Not found: {}", w.display())));
    }
    let abs = w.abs.clone();
    let recycle = state.use_recycle_bin && recyclable(meta.incognito, w.root);
    tokio::task::spawn_blocking(move || if recycle { trash::move_to_trash(&abs) } else { trash::remove_now(&abs) })
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| super::io_api_err(&crate::platform::in_use::explain(e, &w.display())))?;
    state.publish("files.changed", Some(&id), json!({ "root": w.root, "paths": [w.rel] }));
    Ok(Json(json!({ "root": w.root, "trashed": w.rel, "recycle_bin": recycle })))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_an_incognito_chats_own_files_skip_the_recycle_bin() {
        use super::recyclable;
        assert!(!recyclable(true, "files"));
        assert!(recyclable(true, "linked") && recyclable(false, "files") && recyclable(false, "linked"));
    }
}
