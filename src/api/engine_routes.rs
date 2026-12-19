//! Engine status, logs, load and unload.

use super::{api_code, api_err, ApiResult, AppState};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub(crate) struct EngineLoadReq {
    model_id: String,
    ctx: Option<u32>,
    #[serde(default)]
    vision: bool,
}

pub(crate) async fn engine_status_ep(State(state): State<AppState>) -> Json<Value> {
    Json(json!(state.engine.status()))
}

#[derive(Deserialize)]
pub(crate) struct RequestsQuery {
    session_id: String,
}

/// Last requests of a session, newest first (spec 04 §4.4 items 4–5).
pub(crate) async fn engine_requests_ep(State(state): State<AppState>, Query(q): Query<RequestsQuery>) -> Json<Value> {
    Json(json!({ "requests": state.requests.list(&q.session_id) }))
}

pub(crate) async fn engine_logs_ep(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "logs": state.engine.logs() }))
}

pub(crate) async fn engine_load_ep(
    State(state): State<AppState>,
    Json(body): Json<EngineLoadReq>,
) -> ApiResult<Json<Value>> {
    if state.controller.busy() {
        return Err(api_code(
            StatusCode::CONFLICT,
            "engine_busy",
            "A chat turn is using the engine",
        ));
    }
    state.publish("engine.status", None, json!({ "state": "loading", "model_id": body.model_id }));
    let res = state
        .engine
        .load(&state.paths, &body.model_id, body.ctx, body.vision, None)
        .await;
    state.publish("engine.status", None, json!(state.engine.status()));
    let st = res.map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!(st)))
}

pub(crate) async fn engine_unload_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    if state.controller.busy() {
        return Err(api_code(
            StatusCode::CONFLICT,
            "engine_busy",
            "A chat turn is using the engine",
        ));
    }
    let st = state.engine.unload().await;
    state.publish("engine.status", None, json!(st));
    Ok(Json(json!(st)))
}

/// GPU memory of the loaded llama-server (Settings → Engine, checklist G4).
/// `spill` is a heuristic from measurements: shared (system RAM read over
/// PCIe) above the VRAM in use means the model does not fit and every token
/// pays for it; raising `--n-cpu-moe` or lowering the context helps.
pub(crate) async fn engine_memory_ep(State(state): State<AppState>) -> Json<Value> {
    let Some(pid) = state.engine.pid() else {
        return Json(json!({ "loaded": false }));
    };
    let mem = tokio::task::spawn_blocking(move || crate::platform::gpu_memory::process_gpu_memory(pid)).await.ok().flatten();
    match mem {
        Some(m) => {
            let mb = |b: u64| b / (1024 * 1024);
            Json(json!({
                "loaded": true,
                "dedicated_mb": mb(m.dedicated_bytes),
                "shared_mb": mb(m.shared_bytes),
                "spill": m.shared_bytes > m.dedicated_bytes,
            }))
        }
        None => Json(json!({ "loaded": true, "unavailable": true })),
    }
}

/// Engines, their devices, the current choice and the download guide
/// (04-inference §2.1, Settings → Engine).
async fn engines_json(state: &AppState, refresh: bool) -> ApiResult<Json<Value>> {
    use crate::inference::engines;
    let cfg = crate::profile::config::load_config(&state.paths).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let paths = state.paths.clone();
    let c2 = cfg.clone();
    let list = tokio::task::spawn_blocking(move || if refresh { engines::refresh(&paths, &c2) } else { engines::catalog(&paths, &c2) })
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let selected = match engines::select(&list, &cfg) {
        Ok(s) => json!({ "engine": s.engine, "device": if s.cpu { Some(engines::CPU.to_string()) } else { s.device }, "error": null }),
        Err(e) => json!({ "engine": null, "device": null, "error": e }),
    };
    let guide: Value = serde_json::from_str(&crate::profile::defaults::text("engine-guide.json")).unwrap_or(Value::Null);
    Ok(Json(json!({
        "engines": list,
        "config": { "engine": cfg.engine, "device": cfg.engine_device, "fit": cfg.engine_fit },
        "selected": selected,
        "guide": guide,
    })))
}

pub(crate) async fn engines_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    engines_json(&state, false).await
}

pub(crate) async fn engines_refresh_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    engines_json(&state, true).await
}

#[derive(Deserialize)]
pub(crate) struct FixReq {
    action: String,
    model_id: String,
    session_id: Option<String>,
}

/// One-click fixes for a failed load (04-inference §2.3, decision 0033).
/// Each one is a lasting setting change the button names; the next load
/// (Retry, Load) uses it.
pub(crate) async fn engine_fix_ep(State(state): State<AppState>, Json(body): Json<FixReq>) -> ApiResult<Json<Value>> {
    use crate::profile::config::{load_models, save_config, save_models};
    if state.controller.busy() {
        return Err(api_code(StatusCode::CONFLICT, "engine_busy", "A chat turn is using the engine"));
    }
    let io = |e: std::io::Error| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    // Settings changes reload the config under the write lock, which can't
    // be held across the session lock's `.await` below.
    let update_config = |change: &dyn Fn(&mut crate::profile::config::AppConfig)| -> ApiResult<()> {
        let _write = crate::profile::config::config_write_lock();
        let mut cfg = crate::profile::config::load_config(&state.paths).map_err(io)?;
        change(&mut cfg);
        save_config(&state.paths, cfg).map_err(io).map(|_| ())
    };
    let mut reg = load_models(&state.paths).map_err(io)?;
    let Some(model) = reg.models.iter_mut().find(|m| m.id == body.model_id) else {
        return Err(api_code(StatusCode::NOT_FOUND, "not_found", format!("No model '{}'", body.model_id)));
    };
    let changed = match body.action.as_str() {
        "fit" => {
            model.gpu_layers = None;
            model.default_cpu_moe = None;
            let label = model.label.clone();
            // Config first: an unreadable one fails before anything changes.
            update_config(&|cfg| cfg.engine_fit = true)?;
            save_models(&state.paths, reg).map_err(io)?;
            format!("{label} now loads with llama.cpp's fit: its own layer settings were cleared.")
        }
        "lower_context" => {
            let st = state.engine.status();
            let failed = if st.model_id.as_deref() == Some(model.id.as_str()) { st.ctx } else { model.default_ctx };
            let ctx = crate::inference::engine_diagnosis::lowered_context(failed);
            model.default_ctx = model.default_ctx.min(ctx);
            let label = model.label.clone();
            save_models(&state.paths, reg).map_err(io)?;
            if let Some(sid) = body.session_id.as_deref() {
                let lock = state.session_locks.lock_for(sid);
                let _g = lock.lock().await;
                if let Ok(mut meta) = crate::library::get_meta(&state.paths, sid) {
                    if meta.model.ctx > ctx {
                        meta.model.ctx = ctx;
                        crate::library::save_meta(&state.paths, &mut meta).map_err(io)?;
                    }
                }
            }
            format!("{label} now uses a {}K context.", ctx / 1024)
        }
        "cpu" => {
            update_config(&|cfg| cfg.engine_device = crate::inference::engines::CPU.to_string())?;
            "Models now run on the CPU (Settings → Engine changes it back).".to_string()
        }
        other => return Err(api_code(StatusCode::BAD_REQUEST, "invalid", format!("Unknown fix '{other}'"))),
    };
    Ok(Json(json!({ "ok": true, "changed": changed })))
}
