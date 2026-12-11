//! Opt-in downloads (04-inference §2.5): the queue, engine builds, Hugging
//! Face models, the starter catalog and the HF token.

use super::{api_code, ApiResult, AppState};
use crate::downloads::{engine_release, hub, view};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

fn offline_check(state: &AppState) -> ApiResult<()> {
    if crate::profile::config::load_config(&state.paths).map(|c| c.offline).unwrap_or(false) {
        return Err(api_code(StatusCode::CONFLICT, "offline", "Offline: downloads are off. Go online to use them."));
    }
    Ok(())
}

/// Errors from GitHub or Hugging Face; a gated repo gets its own code.
fn remote_err(e: String) -> super::ApiError {
    if e == hub::TOKEN_REQUIRED {
        api_code(StatusCode::UNAUTHORIZED, hub::TOKEN_REQUIRED, "This repository needs a Hugging Face token (Settings → Models).")
    } else {
        api_code(StatusCode::BAD_GATEWAY, "download", e)
    }
}

pub(crate) async fn list_ep(State(state): State<AppState>) -> Json<Value> {
    Json(view(&state.downloads.list()))
}

pub(crate) async fn resume_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    if !state.downloads.resume(&state, &id) {
        return Err(api_code(StatusCode::NOT_FOUND, "not_found", "No such download"));
    }
    Ok(Json(view(&state.downloads.list())))
}

pub(crate) async fn pause_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    if !state.downloads.stop(&state, &id, false) {
        return Err(api_code(StatusCode::NOT_FOUND, "not_found", "No such download"));
    }
    Ok(Json(view(&state.downloads.list())))
}

pub(crate) async fn cancel_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    if !state.downloads.stop(&state, &id, true) {
        return Err(api_code(StatusCode::NOT_FOUND, "not_found", "No such download"));
    }
    Ok(Json(view(&state.downloads.list())))
}

pub(crate) async fn releases_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    engine_release::list(&state).await.map(Json).map_err(remote_err)
}

#[derive(Deserialize)]
pub(crate) struct EngineDl {
    row: usize,
}

pub(crate) async fn engine_download_ep(State(state): State<AppState>, Json(b): Json<EngineDl>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    let id = engine_release::download(&state, b.row).await.map_err(remote_err)?;
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize)]
pub(crate) struct RepoQ {
    repo: String,
    file: Option<String>,
}

fn repo_of(q: &str) -> ApiResult<String> {
    hub::parse_repo(q).ok_or_else(|| api_code(StatusCode::BAD_REQUEST, "invalid", "Use org/repo, e.g. unsloth/Qwen3.5-4B-GGUF"))
}

pub(crate) async fn hub_files_ep(State(state): State<AppState>, Query(q): Query<RepoQ>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    let repo = repo_of(&q.repo)?;
    let files = hub::files(&state, &repo).await.map_err(remote_err)?;
    Ok(Json(json!({ "repo": repo, "files": hub::group(&files) })))
}

pub(crate) async fn hub_header_ep(State(state): State<AppState>, Query(q): Query<RepoQ>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    let repo = repo_of(&q.repo)?;
    let file = q.file.ok_or_else(|| api_code(StatusCode::BAD_REQUEST, "invalid", "file is required"))?;
    let info = hub::header(&state, &repo, &file).await.map_err(remote_err)?;
    let paths = state.paths.clone();
    let est = tokio::task::spawn_blocking(move || super::fit_routes::estimate_remote(&paths, &info))
        .await
        .map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()))?;
    Ok(Json(est))
}

#[derive(Deserialize)]
pub(crate) struct ModelDl {
    repo: String,
    file: String,
    #[serde(default)]
    mmproj: Option<String>,
}

pub(crate) async fn model_download_ep(State(state): State<AppState>, Json(b): Json<ModelDl>) -> ApiResult<Json<Value>> {
    offline_check(&state)?;
    let repo = repo_of(&b.repo)?;
    let id = hub::download(&state, &repo, &b.file, b.mmproj.as_deref()).await.map_err(remote_err)?;
    Ok(Json(json!({ "id": id })))
}

pub(crate) async fn catalog_ep(State(state): State<AppState>) -> Json<Value> {
    let paths = state.paths.clone();
    let out = tokio::task::spawn_blocking(move || {
        let cfg = crate::profile::config::load_config(&paths).unwrap_or_default();
        let vram = crate::platform::hardware::probe_hardware(&paths, &cfg).gpus.iter().map(|g| g.vram_bytes / (1024 * 1024)).max().unwrap_or(0);
        hub::catalog(&paths, vram)
    })
    .await
    .unwrap_or(Value::Null);
    Json(out)
}

#[derive(Deserialize)]
pub(crate) struct TokenReq {
    token: String,
}

pub(crate) async fn put_hf_token_ep(State(state): State<AppState>, Json(b): Json<TokenReq>) -> ApiResult<Json<Value>> {
    let t = b.token.trim();
    if t.is_empty() {
        return Err(api_code(StatusCode::BAD_REQUEST, "invalid", "The token is empty"));
    }
    state.creds.set(hub::TOKEN_KEY, t).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "credential_store", e))?;
    Ok(Json(json!({ "has_token": true })))
}

pub(crate) async fn delete_hf_token_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    state.creds.delete(hub::TOKEN_KEY).map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "credential_store", e))?;
    Ok(Json(json!({ "has_token": false })))
}
