//! Sessions (spec 06 §2): CRUD, rewind/truncate, compaction, recap, About me
//! reload, open folder. Every change is also published on the event bus.

use super::{api_code, api_err, ApiResult, AppState, TextBodyReq};
use crate::agent::{compact_session, refresh_session_recap};
use crate::library::{
    create_session_in, delete_session, get_meta, keep_session, list_files, list_incognito, list_sessions,
    locate, read_messages, KeepError,
    read_recap, reload_about_me, truncate_messages, update_meta, update_meta_with, write_recap, MessageRecord,
    NewSession,
};
use crate::permissions::PermissionLevel;
use crate::profile::config::load_config;
use crate::tools::level_of;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub(crate) struct CreateSessionReq {
    title: Option<String>,
    preset: Option<String>,
    model_id: Option<String>,
    ctx: Option<u32>,
    /// Not saved: deleted when it closes (05 §17).
    #[serde(default)]
    incognito: bool,
    /// Optional initial settings, applied like a PATCH (all composer state
    /// in one call, spec 06 §2).
    #[serde(default)]
    patch: Option<Value>,
}

#[derive(Deserialize)]
pub(crate) struct TruncateReq {
    keep_count: usize,
}

#[derive(Deserialize)]
pub(crate) struct RewindReq {
    message_id: String,
}

/// A linked folder must be an existing folder given as an absolute path, and
/// `access` is `read` or `read_write` (spec 03 §4).
fn validate_workspace_patch(body: &Value) -> ApiResult<()> {
    let Some(ws) = body.get("workspace").filter(|w| w.is_object()) else { return Ok(()) };
    if let Some(lf) = ws.get("linked_folder").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        let p = std::path::Path::new(lf);
        if !p.is_absolute() || !p.is_dir() {
            return Err(api_code(StatusCode::BAD_REQUEST, "invalid", format!("Not a folder: {lf}")));
        }
    }
    if let Some(a) = ws.get("access").and_then(|v| v.as_str()) {
        if a != "read" && a != "read_write" {
            return Err(api_code(StatusCode::BAD_REQUEST, "invalid", "access must be read or read_write"));
        }
    }
    Ok(())
}

fn not_found(e: impl ToString) -> super::ApiError {
    api_err(StatusCode::NOT_FOUND, e.to_string())
}

fn session_payload(state: &AppState, id: &str) -> ApiResult<Value> {
    // Before the messages: an answer that is saved meanwhile is in both, and
    // counts as saved.
    let turn = state.bus.turn_so_far(id);
    let session = get_meta(&state.paths, id).map_err(not_found)?;
    let messages = read_messages(&state.paths, id).map_err(not_found)?;
    let turn = turn.filter(|t| !matches!(messages.last(), Some(MessageRecord::Assistant(a)) if a.turn_id == t.turn_id));
    let files = list_files(&state.paths, id).unwrap_or_default();
    let recap = read_recap(&state.paths, id).unwrap_or_default();
    // Which rules file the linked folder contributes to the prompt (05 §6).
    let rules_file = crate::library::workspace::rules_file(&session).map(|(name, _)| name);
    let tasks = crate::library::tasks::read_tasks(&state.paths, id);
    Ok(json!({ "session": session, "messages": messages, "files": files, "recap": recap, "rules_file": rules_file, "tasks": tasks, "turn": turn }))
}

/// Reject changes while a turn of this session (or, for summarizers that
/// may reload the engine, any turn) is running.
fn ensure_idle(state: &AppState, any: bool, id: &str) -> ApiResult<()> {
    let busy = if any {
        state.controller.busy()
    } else {
        state.controller.get_cancel_token(id).is_some()
    };
    if busy {
        Err(api_code(StatusCode::CONFLICT, "engine_busy", "A chat turn is using the engine"))
    } else {
        Ok(())
    }
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Sidebar list, or full-text search with hit snippets when `query` is set
/// (spec 05 §11).
pub(crate) async fn list_sessions_ep(State(state): State<AppState>, axum::extract::Query(q): axum::extract::Query<ListQuery>) -> Json<Value> {
    match q.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => {
            let paths = state.paths.clone();
            let text = text.to_string();
            let limit = q.limit.unwrap_or(50).clamp(1, 500);
            let hits = tokio::task::spawn_blocking(move || crate::library::search::search(&paths, &text, limit)).await.unwrap_or_default();
            Json(json!({ "sessions": hits }))
        }
        None => Json(json!({ "sessions": list_sessions(&state.paths), "incognito": list_incognito(&state.paths) })),
    }
}

pub(crate) async fn get_tasks_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    Json(json!(crate::library::tasks::read_tasks(&state.paths, &id)))
}

#[derive(Deserialize)]
pub(crate) struct TasksReq {
    items: Vec<crate::library::tasks::TaskItem>,
}

/// The user edits the task list (Tasks panel).
pub(crate) async fn put_tasks_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(body): Json<TasksReq>) -> ApiResult<Json<Value>> {
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let t = crate::library::tasks::write_tasks(&state.paths, &id, body.items, "user").map_err(|e| api_code(StatusCode::BAD_REQUEST, "invalid", e))?;
    state.publish("tasks.updated", Some(&id), json!({ "tasks": t }));
    Ok(Json(json!(t)))
}

#[derive(Deserialize)]
pub(crate) struct ForkReq {
    message_id: String,
}

pub(crate) async fn fork_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(body): Json<ForkReq>) -> ApiResult<Json<Value>> {
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let meta = crate::library::session_ops::fork_session(&state.paths, &id, &body.message_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    state.publish("session.created", Some(&meta.id), json!({ "session": meta }));
    Ok(Json(json!({ "session": meta })))
}

/// A recap or an export would go with an incognito chat (05 §17).
fn refuse_incognito(state: &AppState, id: &str, what: &str) -> ApiResult<()> {
    if state.paths.incognito_chat_dir(id).is_some() {
        return Err(api_code(StatusCode::CONFLICT, "incognito", format!("An incognito chat has no {what}. Keep this chat first.")));
    }
    Ok(())
}

/// Keep this chat (05 §17): an incognito chat becomes a normal one. In its own
/// task: a page that goes away must not leave it half done.
pub(crate) async fn keep_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    tokio::spawn(keep(state, id)).await.map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

async fn keep(state: AppState, id: String) -> ApiResult<Json<Value>> {
    get_meta(&state.paths, &id).map_err(not_found)?;
    let saved = || api_err(StatusCode::BAD_REQUEST, "This chat is already saved");
    // Before anything of it is ended.
    if state.paths.incognito_chat_dir(&id).is_none() {
        return Err(saved());
    }
    // The turn slot keeps turns out, the lock keeps file writes out.
    state.controller.start_turn(&id, &format!("keep-{id}"), false).map_err(|r| api_code(StatusCode::CONFLICT, r.code(), r.message()))?;
    state.processes.stop_chat(&id, "the chat was kept, which moves its folder", false).await;
    let kept = {
        let lock = state.session_locks.lock_for(&id);
        let _g = lock.lock().await;
        state.terminals.close_chat(&id).await;
        let (paths, sid) = (state.paths.clone(), id.clone());
        tokio::task::spawn_blocking(move || keep_session(&paths, &sid)).await
    };
    state.controller.end_turn(&id);
    // Also when it failed: what was refused meanwhile can go on.
    if !matches!(kept, Ok(Ok(_))) {
        if let Ok(meta) = get_meta(&state.paths, &id) {
            state.publish("session.updated", Some(&id), json!({ "session": meta }));
        }
    }
    let meta = kept.map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?.map_err(|e| match e {
        KeepError::NotIncognito => saved(),
        KeepError::NotFound(e) => not_found(e),
        KeepError::Copy(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("Could not keep this chat, so it is still incognito: {e}")),
    })?;
    state.publish("session.updated", Some(&id), json!({ "session": meta }));
    Ok(Json(json!({ "session": meta })))
}

pub(crate) async fn export_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    refuse_incognito(&state, &id, "export")?;
    let path = crate::library::session_ops::export_to_session_folder(&state.paths, &id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "path": crate::platform::paths::to_slash_string(&path) })))
}

pub(crate) async fn create_session_ep(
    State(state): State<AppState>,
    Json(body): Json<CreateSessionReq>,
) -> ApiResult<Json<Value>> {
    let defaults = load_config(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .session_defaults;
    let mut meta = create_session_in(
        &state.paths,
        NewSession {
            title: body.title.as_deref(),
            preset: body.preset.as_deref().unwrap_or(&defaults.preset),
            model_id: body.model_id.as_deref(),
            ctx: body.ctx,
        },
        body.incognito,
    )
    .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    if let Some(patch) = body.patch.as_ref().filter(|p| p.is_object()) {
        meta = update_meta(&state.paths, &meta.id, patch)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    state.session_locks.unmark_deleted(&meta.id);
    state.publish("session.created", Some(&meta.id), json!({ "session": meta }));
    Ok(Json(json!({ "session": meta, "messages": [], "files": [], "recap": "" })))
}

pub(crate) async fn get_session_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    session_payload(&state, &id).map(Json)
}

pub(crate) async fn patch_session_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    validate_workspace_patch(&body)?;
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let idle = !state.controller.session_busy(&id);
    // Its checkpoints, Undo and tools belong to the folder the turn started in.
    if let Some(folder) = body.pointer("/workspace/linked_folder").filter(|_| !idle) {
        let now = get_meta(&state.paths, &id).map_err(not_found)?.workspace.linked_folder.unwrap_or_default();
        if folder.as_str().unwrap_or_default() != now {
            return Err(api_code(StatusCode::CONFLICT, "turn_active", "Wait for the answer to finish, or stop it, before changing the linked folder"));
        }
    }
    let meta = update_meta_with(&state.paths, &id, &body, state.holds.may_rename(&id)).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => not_found(e),
        _ => api_err(StatusCode::BAD_REQUEST, e.to_string()),
    })?;
    state.controller.revoke(|s, group| s == id && level_of(&state.paths, &meta, group, meta.plan_mode) == PermissionLevel::Off);
    state.publish("session.updated", Some(&id), json!({ "session": meta }));
    Ok(Json(json!({ "session": meta })))
}

/// In its own task: a page that goes away must not leave it half done.
pub(crate) async fn delete_session_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    tokio::spawn(delete(state, id)).await.map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

async fn delete(state: AppState, id: String) -> ApiResult<Json<Value>> {
    locate(&state.paths, &id).map_err(not_found)?;
    state.session_locks.mark_deleted(&id);
    // A turn that is still ending could write its files back (03 §3.3).
    let wait = load_config(&state.paths).map(|c| c.limits.delete_wait_s).unwrap_or(0);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    // Cancelled each time round: one may have started just now.
    while state.controller.session_busy(&id) {
        state.controller.cancel_session(&id);
        if std::time::Instant::now() >= until {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // Before the folder they run in goes (05 §20.4).
    state.processes.stop_chat(&id, "the chat was closed", false).await;
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    state.terminals.close_chat(&id).await;
    let left = match locate(&state.paths, &id) {
        Ok(folder) => {
            state.session_locks.set_deleted_folder(&id, folder);
            let (paths, sid) = (state.paths.clone(), id.clone());
            tokio::task::spawn_blocking(move || delete_session(&paths, &sid)).await.unwrap_or_else(|e| Err(std::io::Error::other(e)))
        }
        Err(e) => Err(e),
    }
    .map_err(|e| {
        // Still there: it must go on working as a chat. (Not found: another
        // request deleted it meanwhile, and that stays so.)
        if e.kind() != std::io::ErrorKind::NotFound {
            state.session_locks.unmark_deleted(&id);
        }
        super::io_api_err(&e)
    })?;
    state.requests.forget(&id);
    state.processes.stop_chat(&id, "the chat was closed", true).await;
    state.bus.forget(&id);
    state.publish("session.deleted", Some(&id), json!({}));
    Ok(Json(json!({ "deleted": true, "files_in_use": left })))
}

pub(crate) async fn reload_about_me_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let meta = reload_about_me(&state.paths, &id).map_err(not_found)?;
    state.publish("session.updated", Some(&id), json!({ "session": meta }));
    Ok(Json(json!({ "session": meta })))
}

/// Keep the first `keep_count` records (edit & resend, regenerate).
pub(crate) async fn truncate_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TruncateReq>,
) -> ApiResult<Json<Value>> {
    ensure_idle(&state, false, &id)?;
    let (restored, left) = {
        let lock = state.session_locks.lock_for(&id);
        let _g = lock.lock().await;
        let kept = truncate_messages(&state.paths, &id, body.keep_count).map_err(not_found)?;
        rewind_files(&state, &id, &kept)?
    };
    let mut payload = session_payload(&state, &id)?;
    payload["restored_files"] = json!(restored);
    payload["left_files"] = json!(left);
    state.publish("session.updated", Some(&id), json!({ "session": payload["session"] }));
    Ok(Json(payload))
}

/// Files back to their state before the first dropped turn (spec 05 §7
/// item 3): every turn not in `kept` is undone, newest first. Returns the
/// restored files, and those left alone in another linked folder.
fn rewind_files(state: &AppState, id: &str, kept: &[MessageRecord]) -> ApiResult<(Vec<Value>, Vec<Value>)> {
    let keep: std::collections::HashSet<String> = kept
        .iter()
        .filter_map(|r| match r {
            MessageRecord::Assistant(a) => Some(a.turn_id.clone()),
            _ => None,
        })
        .collect();
    let (restored, left) = crate::library::checkpoints::rewind(&state.paths, id, &keep).map_err(|e| super::io_api_err(&e))?;
    let restored = restored.iter().map(|e| json!({ "root": e.root, "path": e.path, "status": e.status() })).collect();
    Ok((restored, super::checkpoint_routes::left_json(&left)))
}

/// Rewind to just after `message_id` (spec 05 §7): the conversation and the
/// files the dropped turns changed.
pub(crate) async fn rewind_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<RewindReq>,
) -> ApiResult<Json<Value>> {
    ensure_idle(&state, false, &id)?;
    let (restored, left) = {
        let lock = state.session_locks.lock_for(&id);
        let _g = lock.lock().await;
        let records = read_messages(&state.paths, &id).map_err(not_found)?;
        let pos = records
            .iter()
            .position(|r: &MessageRecord| r.id() == body.message_id)
            .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Message not found"))?;
        let kept = truncate_messages(&state.paths, &id, pos + 1).map_err(not_found)?;
        rewind_files(&state, &id, &kept)?
    };
    let mut payload = session_payload(&state, &id)?;
    payload["restored_files"] = json!(restored);
    payload["left_files"] = json!(left);
    state.publish("session.updated", Some(&id), json!({ "session": payload["session"] }));
    Ok(Json(payload))
}

pub(crate) async fn compact_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    ensure_idle(&state, true, &id)?;
    let res = compact_session(&state.paths, state.llm(), &state.session_locks, &id)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    state.publish("session.updated", Some(&id), json!({ "session": res["session"] }));
    Ok(Json(res))
}

pub(crate) async fn get_recap_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let content = read_recap(&state.paths, &id).map_err(not_found)?;
    Ok(Json(json!({ "content": content })))
}

pub(crate) async fn put_recap_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TextBodyReq>,
) -> ApiResult<Json<Value>> {
    refuse_incognito(&state, &id, "recap")?;
    write_recap(&state.paths, &id, &body.content).map_err(not_found)?;
    Ok(Json(json!({ "content": body.content })))
}

pub(crate) async fn refresh_recap_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    refuse_incognito(&state, &id, "recap")?;
    ensure_idle(&state, true, &id)?;
    let content = refresh_session_recap(&state.paths, state.llm(), &id)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "content": content })))
}

/// Open the session folder in Explorer.
pub(crate) async fn open_folder_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let folder = locate(&state.paths, &id).map_err(not_found)?;
    crate::platform::open::open_target(folder.as_os_str(), true).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "opened": folder.to_string_lossy() })))
}

/// A sub-agent's transcript (`agents/<agent_id>.jsonl`): `{ header, messages }`.
pub(crate) async fn agent_transcript_ep(State(state): State<AppState>, AxumPath((id, agent_id)): AxumPath<(String, String)>) -> ApiResult<Json<Value>> {
    if !crate::library::ids::is_valid_id(&agent_id) {
        return Err(api_err(StatusCode::BAD_REQUEST, "Invalid agent id"));
    }
    let root = crate::library::session_root(&state.paths, &id).map_err(not_found)?;
    let text = std::fs::read_to_string(root.join("agents").join(format!("{agent_id}.jsonl"))).map_err(not_found)?;
    let mut lines = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let header = lines.next().unwrap_or(Value::Null);
    Ok(Json(json!({ "header": header, "messages": lines.collect::<Vec<_>>() })))
}
