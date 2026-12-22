//! Settings → Hooks (05-agent §18, 07 §6): the user's hooks, in force and in
//! the file, and saving the whole list.

use super::{api_code, api_err, ApiResult, AppState};
use crate::profile::hooks::{self, SaveError};
use crate::tools::all_tool_defs;
use crate::tools::exec_web::allow_list::known_folders;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) async fn list_hooks_ep(State(state): State<AppState>) -> Json<Value> {
    let l = hooks::load(&state.paths);
    let tools: Vec<_> = all_tool_defs().iter().map(|t| json!({ "name": t.name, "group": t.group, "files": hooks::names_files(&t.name) })).collect();
    let mut out = json!({
        "hooks": l.with_state(),
        "saved": l.saved,
        "problems": l.problems(),
        "examples": hooks::examples(),
        "tools": tools,
        "servers": crate::mcp::servers(&state.paths).iter().map(|s| json!({
            "group": s.entry.group_name(), "label": s.entry.name, "tools": s.tools.iter().map(|t| &t.full_name).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "folders": known_folders(&state.paths),
    });
    if let Some(file) = &l.file {
        out["file"] = json!(file);
    }
    Json(out)
}

#[derive(Deserialize)]
pub(crate) struct HooksBody {
    /// The list the user was looking at.
    was: Vec<Value>,
    now: Vec<Value>,
}

/// Replace the list. This is the user's OK for every hook in it.
pub(crate) async fn put_hooks_ep(State(state): State<AppState>, Json(body): Json<HooksBody>) -> ApiResult<Json<Value>> {
    // It looks up folders, which may be on a slow network drive.
    let paths = state.paths.clone();
    let saved = tokio::task::spawn_blocking(move || hooks::save(&paths, body.was, body.now)).await;
    match saved.unwrap_or_else(|e| Err(SaveError::Io(e.to_string()))) {
        Ok(()) => Ok(list_hooks_ep(State(state)).await),
        Err(SaveError::Changed) => Err(api_code(StatusCode::CONFLICT, "list_changed", "The hooks changed since you opened this list. Look again, then save.")),
        Err(SaveError::Unsaved) => {
            Err(api_code(StatusCode::CONFLICT, "unsaved_file", "First say whether you want the hooks that are in the file, or none of them."))
        }
        Err(SaveError::Rule(p)) => {
            let (status, Json(mut body)) = api_err(StatusCode::BAD_REQUEST, p.reason.clone());
            (body["id"], body["field"], body["reason"]) = (json!(p.id), json!(p.field), json!(p.reason));
            Err((status, Json(body)))
        }
        Err(SaveError::Io(e)) => Err(api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("Could not save the hooks: {e}"))),
    }
}
