//! Changes panel (spec 05 §7, 06 §2): what each turn changed, a unified diff
//! per file, and undo by file or by turn.

use super::{api_code, ApiResult, AppState};
use crate::library::checkpoints::{self, Entry};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use similar::TextDiff;

fn entry_json(e: &Entry) -> Value {
    json!({ "root": e.root, "path": e.path, "status": e.status(), "undone": e.undone })
}

/// Files of another linked folder, not touched (05 §7 item 1).
pub(crate) fn left_json(left: &checkpoints::Left) -> Vec<Value> {
    left.iter()
        .map(|(folder, e)| {
            let mut v = entry_json(e);
            v["folder"] = json!(folder);
            v
        })
        .collect()
}

pub(crate) async fn list_checkpoints_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    let roots = checkpoints::roots_for(&state.paths, &id);
    let turns: Vec<Value> = checkpoints::list(&state.paths, &id)
        .iter()
        .rev()
        .map(|m| {
            // `folder`: where its linked files are, when the chat is linked
            // elsewhere now.
            let folder = m.entries.iter().find_map(|e| m.elsewhere(e, &roots));
            let there = folder.map(|f| std::path::Path::new(f).is_dir());
            json!({ "turn_id": m.turn_id, "at": m.at, "folder": folder, "folder_exists": there, "files": m.entries.iter().map(entry_json).collect::<Vec<_>>() })
        })
        .collect();
    Json(json!({ "turns": turns }))
}

fn text_of(state: &AppState, id: &str, blob: &Option<String>) -> Option<String> {
    match blob {
        None => Some(String::new()),
        Some(b) => checkpoints::read_blob(&state.paths, id, b).ok().and_then(|bytes| String::from_utf8(bytes).ok()),
    }
}

pub(crate) async fn checkpoint_diff_ep(State(state): State<AppState>, AxumPath((id, turn_id)): AxumPath<(String, String)>) -> ApiResult<Json<Value>> {
    let m = checkpoints::get(&state.paths, &id, &turn_id)
        .ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", "No changes recorded for that turn"))?;
    let files: Vec<Value> = m
        .entries
        .iter()
        .map(|e| {
            let mut v = entry_json(e);
            v["diff"] = match (text_of(&state, &id, &e.before), text_of(&state, &id, &e.after)) {
                (Some(a), Some(b)) => {
                    let label = format!("{}/{}", e.root, e.path);
                    json!(TextDiff::from_lines(&a, &b).unified_diff().context_radius(3).header(&label, &label).to_string())
                }
                _ => json!(null),
            };
            v["binary"] = json!(v["diff"].is_null());
            v
        })
        .collect();
    Ok(Json(json!({ "turn_id": m.turn_id, "at": m.at, "files": files })))
}

#[derive(Deserialize)]
pub(crate) struct UndoReq {
    #[serde(default)]
    paths: Option<Vec<String>>,
}

pub(crate) async fn checkpoint_undo_ep(
    State(state): State<AppState>,
    AxumPath((id, turn_id)): AxumPath<(String, String)>,
    Json(body): Json<UndoReq>,
) -> ApiResult<Json<Value>> {
    if state.controller.session_busy(&id) {
        return Err(api_code(StatusCode::CONFLICT, "turn_active", "Wait for the turn to finish before undoing"));
    }
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let (restored, left) = checkpoints::undo(&state.paths, &id, &turn_id, body.paths.as_deref()).map_err(|e| super::io_api_err(&e))?;
    let files: Vec<Value> = restored.iter().map(entry_json).collect();
    state.publish("checkpoint.undone", Some(&id), json!({ "turn_id": turn_id, "files": files }));
    Ok(Json(json!({ "restored": files, "left": left_json(&left) })))
}

/// Redo what an Undo put back (checklist F4).
pub(crate) async fn checkpoint_redo_ep(
    State(state): State<AppState>,
    AxumPath((id, turn_id)): AxumPath<(String, String)>,
    Json(body): Json<UndoReq>,
) -> ApiResult<Json<Value>> {
    if state.controller.session_busy(&id) {
        return Err(api_code(StatusCode::CONFLICT, "turn_active", "Wait for the turn to finish before redoing"));
    }
    let lock = state.session_locks.lock_for(&id);
    let _g = lock.lock().await;
    let (reapplied, left) = checkpoints::redo(&state.paths, &id, &turn_id, body.paths.as_deref()).map_err(|e| super::io_api_err(&e))?;
    let files: Vec<Value> = reapplied.iter().map(entry_json).collect();
    state.publish("checkpoint.redone", Some(&id), json!({ "turn_id": turn_id, "files": files }));
    Ok(Json(json!({ "reapplied": files, "left": left_json(&left) })))
}
