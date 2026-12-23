//! HTTP API v2 (spec 06): router, shared state and the error envelope.
//! Routes live in submodules by resource.

mod auth;
mod checkpoint_routes;
mod engine_routes;
mod download_routes;
mod file_routes;
mod guard;
mod hook_routes;
mod mcp_routes;
pub(crate) mod fit_routes;
mod process_routes;
mod profile_routes;
mod provider_routes;
mod session_routes;
mod skill_routes;
mod spa;
mod terminal_routes;
mod turn_routes;

use auth::verify_auth;
use checkpoint_routes::{checkpoint_diff_ep, checkpoint_redo_ep, checkpoint_undo_ep, list_checkpoints_ep};
use engine_routes::{
    engine_fix_ep, engine_load_ep, engine_logs_ep, engine_memory_ep, engine_requests_ep, engine_status_ep, engine_unload_ep, engines_ep,
    engines_refresh_ep,
};
use file_routes::{
    delete_file_ep, get_file_ep, list_files_ep, post_file_action_ep, put_file_ep, upload_files_ep,
};
use profile_routes::{
    bootstrap_ep, get_about_me_ep, get_cfg_ep, get_flavor_ep, get_instructions_ep, get_models_ep,
    get_agent_cfg_ep, get_always_allowed_ep, get_preset_ep, migrate_ep, put_about_me_ep, put_cfg_ep, put_cfg_list_ep, put_instructions_ep, put_models_ep,
    put_preset_ep, scan_models_ep, system_hardware_ep,
};
use session_routes::{
    compact_ep, create_session_ep, delete_session_ep, get_recap_ep, get_session_ep,
    list_sessions_ep, open_folder_ep, patch_session_ep, put_recap_ep, refresh_recap_ep,
    reload_about_me_ep, rewind_ep, truncate_ep,
};
use provider_routes::{
    add_models_ep, delete_key_ep, detect_local_ep, fetch_models_ep, get_providers_ep, put_key_ep, put_providers_ep,
    test_provider_ep,
};
use spa::serve_spa;
use turn_routes::{answer_question_ep, approve_ep, cancel_ep, events_ep, start_turn_ep};

use crate::events::EventBus;
use crate::inference::diagnostics::RequestLog;
use crate::inference::engine::LlamaEngine;
use crate::library::SessionLocks;
use crate::permissions::ExecutionController;
use crate::platform::credentials::CredentialStore;
use crate::platform::paths::RuntimePaths;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// Bumped on breaking wire changes (spec 06 §4).
pub const API_VERSION: u32 = 2;

#[derive(Clone)]
pub struct AppState {
    pub paths: Arc<RuntimePaths>,
    pub engine: LlamaEngine,
    pub controller: ExecutionController,
    pub session_locks: SessionLocks,
    pub bus: EventBus,
    /// Last requests per session (Settings → Engine → Last requests).
    pub requests: RequestLog,
    /// Provider API keys (Credential Manager; memory only in Keiki).
    pub creds: CredentialStore,
    /// Deletes from the Files panel go to the Recycle Bin; tests turn this
    /// off so they never fill the real one.
    pub use_recycle_bin: bool,
    /// Who this Orchid is (02-architecture §1, decision 0030).
    pub instance: Arc<Instance>,
    /// Opt-in downloads (04-inference §2.5).
    pub downloads: crate::downloads::Manager,
    /// The MCP servers that run (05-agent §19).
    pub mcp: crate::mcp::Manager,
    /// What the model left running (05-agent §20).
    pub processes: crate::processes::Processes,
    /// The user's own shells (05-agent §21).
    pub terminals: crate::terminal::Terminals,
    /// Which chats' folders may be renamed.
    pub holds: crate::processes::holds::FolderHolds,
}

/// This process's identity for the own-server check, and the way to bring
/// its window forward when the same Home is launched again.
pub struct Instance {
    pub nonce: String,
    /// `window`, `app` or `browser`.
    pub mode: std::sync::Mutex<String>,
    pub focus: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Instance {
    fn new() -> Self {
        Self {
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            mode: std::sync::Mutex::new("window".into()),
            focus: std::sync::Mutex::new(None),
        }
    }
}

impl AppState {
    pub fn new(paths: RuntimePaths) -> Self {
        let creds = CredentialStore::new(paths.portable);
        Self::with_credentials(paths, creds)
    }

    pub fn with_credentials(paths: RuntimePaths, creds: CredentialStore) -> Self {
        let paths = Arc::new(paths);
        let bus = EventBus::new();
        let (controller, session_locks) = (ExecutionController::new(), SessionLocks::default());
        let holds = crate::processes::holds::FolderHolds::new(paths.clone(), session_locks.clone(), controller.clone());
        Self {
            engine: LlamaEngine::new(),
            processes: crate::processes::Processes::new(paths.clone(), session_locks.clone(), bus.clone(), holds.clone()),
            terminals: crate::terminal::Terminals::new(paths.clone(), session_locks.clone(), bus.clone(), holds.clone()),
            holds,
            controller,
            session_locks,
            mcp: crate::mcp::Manager::new(paths.clone(), creds.clone(), bus.clone()),
            bus,
            requests: RequestLog::default(),
            creds,
            use_recycle_bin: true,
            instance: Arc::new(Instance::new()),
            downloads: crate::downloads::Manager::load(&paths),
            paths,
        }
    }

    pub fn llm(&self) -> crate::agent::Llm<'_> {
        crate::agent::Llm { engine: &self.engine, creds: &self.creds }
    }

    pub fn publish(&self, kind: &str, session_id: Option<&str>, data: Value) {
        self.bus.publish(kind, session_id, None, data);
    }
}

pub(crate) type ApiError = (StatusCode, Json<Value>);
pub(crate) type ApiResult<T> = Result<T, ApiError>;

/// Error with a stable machine-readable code (spec 06 §1).
pub(crate) fn api_code(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    (status, Json(json!({ "error": { "code": code, "message": msg.into() } })))
}

/// A file operation's error for the UI: a file open in another program is
/// `409 file_in_use` (the UI offers Retry), a missing one `404`.
pub(crate) fn io_api_err(e: &std::io::Error) -> ApiError {
    match e.kind() {
        std::io::ErrorKind::ResourceBusy => api_code(StatusCode::CONFLICT, "file_in_use", e.to_string()),
        std::io::ErrorKind::NotFound => api_code(StatusCode::NOT_FOUND, "not_found", e.to_string()),
        _ => api_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()),
    }
}

/// Error whose code follows from the HTTP status.
pub(crate) fn api_err(status: StatusCode, msg: impl Into<String>) -> ApiError {
    let code = match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "conflict",
        StatusCode::UNAUTHORIZED => "unauthorized",
        _ => "internal",
    };
    api_code(status, code, msg)
}

#[derive(Deserialize)]
pub(crate) struct TextBodyReq {
    content: String,
}

/// No browser keeps an API answer on disk: a deleted chat would still be in
/// its cache (spec 03 §3.3).
async fn never_cached(req: axum::extract::Request, next: middleware::Next) -> axum::response::Response {
    let api = guard::is_api(req.uri().path());
    let mut resp = next.run(req).await;
    if api {
        resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

pub fn build_router(state: AppState) -> Router {
    let terminals = Router::new()
        .route("/terminals/shells", get(terminal_routes::shells_ep))
        .route("/sessions/:id/terminals", get(terminal_routes::list_ep).post(terminal_routes::open_ep))
        .route("/terminals/:id", axum::routing::delete(terminal_routes::close_ep))
        .route("/terminals/:id/ws", get(terminal_routes::socket_ep))
        .route_layer(middleware::from_fn(terminal_routes::only_here));
    let api_router = Router::new()
        .route("/bootstrap", get(bootstrap_ep))
        .route("/system/hardware", get(system_hardware_ep))
        .route("/system/migrate", post(migrate_ep))
        .route("/config", get(get_cfg_ep).put(put_cfg_ep))
        .route("/config/list", axum::routing::put(put_cfg_list_ep))
        .route("/config/agent", get(get_agent_cfg_ep))
        .route("/config/always-allowed", get(get_always_allowed_ep))
        .route("/models", get(get_models_ep).put(put_models_ep))
        .route("/models/scan", post(scan_models_ep))
        .route("/models/fit", get(fit_routes::models_fit_ep))
        .route("/models/:id/benchmark", post(fit_routes::benchmark_ep))
        .route("/profile/instructions", get(get_instructions_ep).put(put_instructions_ep))
        .route("/profile/about-me", get(get_about_me_ep).put(put_about_me_ep))
        .route("/presets/:name", get(get_preset_ep).put(put_preset_ep))
        .route("/flavor", get(get_flavor_ep))
        .route("/engine", get(engine_status_ep))
        .route("/engine/logs", get(engine_logs_ep))
        .route("/engine/requests", get(engine_requests_ep))
        .route("/engine/memory", get(engine_memory_ep))
        .route("/engine/engines", get(engines_ep))
        .route("/engine/engines/refresh", post(engines_refresh_ep))
        .route("/sessions/:id/tree", get(file_routes::tree_ep))
        .route("/sessions/:id/workspace/search", get(file_routes::workspace_search_ep))
        .route("/sessions/:id/tree/rename", post(file_routes::tree_rename_ep))
        .route("/sessions/:id/tree/trash", post(file_routes::tree_trash_ep))
        .route("/sessions/:id/tasks", get(session_routes::get_tasks_ep).put(session_routes::put_tasks_ep))
        .route("/sessions/:id/keep", post(session_routes::keep_ep))
        .route("/sessions/:id/processes", get(process_routes::list_ep))
        .route("/sessions/:id/processes/:pid/output", get(process_routes::output_ep))
        .route("/sessions/:id/processes/:pid/stop", post(process_routes::stop_ep))
        .route("/sessions/:id/fork", post(session_routes::fork_ep))
        .route("/sessions/:id/agents/:agent_id", get(session_routes::agent_transcript_ep))
        .route("/sessions/:id/export", post(session_routes::export_ep))
        .route("/sessions/:id/checkpoints", get(list_checkpoints_ep))
        .route("/sessions/:id/checkpoints/:turn_id/diff", get(checkpoint_diff_ep))
        .route("/sessions/:id/checkpoints/:turn_id/undo", post(checkpoint_undo_ep))
        .route("/sessions/:id/checkpoints/:turn_id/redo", post(checkpoint_redo_ep))
        .route("/system/pick-folder", post(profile_routes::pick_folder_ep))
        .route("/system/open-url", post(profile_routes::open_url_ep))
        .route("/system/notify", post(profile_routes::notify_ep))
        .route("/system/instance", get(profile_routes::instance_ep))
        .route("/system/focus", post(profile_routes::focus_ep))
        .route("/providers", get(get_providers_ep).put(put_providers_ep))
        .route("/providers/detect", post(detect_local_ep))
        .route("/providers/:id/key", axum::routing::put(put_key_ep).delete(delete_key_ep))
        .route("/providers/:id/test", post(test_provider_ep))
        .route("/providers/:id/models/fetch", post(fetch_models_ep))
        .route("/providers/:id/models", post(add_models_ep))
        .route("/engine/load", post(engine_load_ep))
        .route("/engine/unload", post(engine_unload_ep))
        .route("/engine/fix", post(engine_fix_ep))
        .route("/engine/releases", get(download_routes::releases_ep))
        .route("/engine/download", post(download_routes::engine_download_ep))
        .route("/downloads", get(download_routes::list_ep))
        .route("/downloads/:id", axum::routing::delete(download_routes::cancel_ep))
        .route("/downloads/:id/pause", post(download_routes::pause_ep))
        .route("/downloads/:id/resume", post(download_routes::resume_ep))
        .route("/models/hub", get(download_routes::hub_files_ep))
        .route("/models/hub/header", get(download_routes::hub_header_ep))
        .route("/models/download", post(download_routes::model_download_ep))
        .route("/models/catalog", get(download_routes::catalog_ep))
        .route("/credentials/huggingface", axum::routing::put(download_routes::put_hf_token_ep).delete(download_routes::delete_hf_token_ep))
        .route("/events", get(events_ep))
        .route("/sessions", get(list_sessions_ep).post(create_session_ep))
        .route(
            "/sessions/:id",
            get(get_session_ep).patch(patch_session_ep).delete(delete_session_ep),
        )
        .route("/sessions/:id/turns", post(start_turn_ep))
        .route("/sessions/:id/rewind", post(rewind_ep))
        .route("/sessions/:id/truncate", post(truncate_ep))
        .route("/sessions/:id/compact", post(compact_ep))
        .route("/sessions/:id/about-me/reload", post(reload_about_me_ep))
        .route("/sessions/:id/open-folder", post(open_folder_ep))
        .route("/sessions/:id/recap", get(get_recap_ep).put(put_recap_ep))
        .route("/sessions/:id/recap/refresh", post(refresh_recap_ep))
        .route("/sessions/:id/files", get(list_files_ep).post(upload_files_ep))
        .route(
            "/sessions/:id/files/*rel_path",
            get(get_file_ep)
                .put(put_file_ep)
                .delete(delete_file_ep)
                .post(post_file_action_ep),
        )
        .route("/skills", get(skill_routes::list_skills_ep))
        .route("/hooks", get(hook_routes::list_hooks_ep).put(hook_routes::put_hooks_ep))
        .route("/mcp", get(mcp_routes::list_mcp_ep).put(mcp_routes::put_mcp_ep).delete(mcp_routes::delete_mcp_ep))
        .route("/mcp/try", post(mcp_routes::try_mcp_ep))
        .route("/mcp/try/:id", axum::routing::delete(mcp_routes::end_try_ep))
        .route("/mcp/parse", post(mcp_routes::parse_mcp_ep))
        .route("/mcp/:id/start", post(mcp_routes::start_mcp_ep))
        .route("/mcp/:id/stop", post(mcp_routes::stop_mcp_ep))
        .route("/mcp/:id/log", get(mcp_routes::log_mcp_ep))
        .route("/skills/:name", get(skill_routes::get_skill_ep).put(skill_routes::put_skill_ep).delete(skill_routes::delete_skill_ep))
        .route("/skills/:name/open-folder", post(skill_routes::open_skill_folder_ep))
        .route("/turns/:turn_id/cancel", post(cancel_ep))
        .route("/turns/:turn_id/approvals/:approval_id", post(approve_ep))
        .route("/turns/:turn_id/questions/:question_id", post(answer_question_ep))
        .merge(terminals)
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), verify_auth));

    Router::new()
        .nest("/api", api_router)
        .fallback(serve_spa)
        .layer(middleware::from_fn(guard::guard))
        .layer(middleware::from_fn(never_cached))
        .with_state(state)
}
