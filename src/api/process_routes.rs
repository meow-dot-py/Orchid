//! The user's side of background processes (spec 05 §20.7, 06 §2).

use super::{api_code, ApiResult, AppState};
use crate::processes::Process;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn find(state: &AppState, session_id: &str, id: &str) -> ApiResult<Arc<Process>> {
    state.processes.get(session_id, id).ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", "No process with this id is known in this chat"))
}

pub(crate) async fn list_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    let all: Vec<Value> = state.processes.list(&id).iter().map(|p| p.json()).collect();
    Json(json!({ "processes": all }))
}

#[derive(Deserialize)]
pub(crate) struct OutputQuery {
    #[serde(default)]
    since: u64,
}

pub(crate) async fn output_ep(State(state): State<AppState>, AxumPath((id, pid)): AxumPath<(String, String)>, Query(q): Query<OutputQuery>) -> ApiResult<Json<Value>> {
    Ok(Json(find(&state, &id, &pid)?.output(q.since)))
}

pub(crate) async fn stop_ep(State(state): State<AppState>, AxumPath((id, pid)): AxumPath<(String, String)>) -> ApiResult<Json<Value>> {
    let p = find(&state, &id, &pid)?;
    state.processes.stop(&p, "by the user").await;
    Ok(Json(json!({ "process": p.json() })))
}
