//! Bootstrap, hardware, config, models, profile texts (instructions, about me),
//! presets, flavor, and the one-time migration of old data.

use crate::profile::defaults::merge_json;

use super::{api_code, api_err, ApiResult, AppState, TextBodyReq};
use crate::library::migrate::migrate_from;
use crate::library::{damaged_folders, list_incognito, list_sessions};
use crate::platform::hardware::probe_hardware;
use crate::platform::paths::{strip_verbatim, to_slash_string};
use crate::profile::config::{
    SamplerProfile,
    load_config, load_models, save_config, save_models, scan_models_dir, AppConfig, ModelsRegistry,
};
use crate::profile::presets::{
    list_commands, list_presets, load_about_me, load_flavor, load_instructions, load_preset,
    save_about_me, save_instructions, save_preset_raw,
};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Deserialize)]
pub(crate) struct ScanDirReq {
    directory: String,
}

pub(crate) async fn bootstrap_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    // First: what changes while the rest is read comes again as an event.
    let event_seq = state.bus.last_seq();
    let cfg = load_config(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let reg = load_models(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut preset_errors = Vec::new();
    let presets = list_presets(&state.paths, &mut preset_errors);
    let commands = list_commands(&state.paths);
    let flavor = load_flavor(&state.paths);
    let engine_st = state.engine.status();
    let sessions = list_sessions(&state.paths);
    let edition = state.paths.edition_info();
    let families = crate::profile::families::load_families(&state.paths);
    let generic_levels = families
        .generic()
        .and_then(|g| g.effort_levels.clone())
        .unwrap_or_default();
    let family_efforts: Vec<Value> = families
        .families
        .iter()
        .map(|f| {
            let levels = f.effort_levels.clone().unwrap_or_else(|| generic_levels.clone());
            json!({ "id": f.id, "match": f.match_any, "effort_levels": levels })
        })
        .collect();

    Ok(Json(json!({
        "config": cfg,
        "models": reg.models,
        "family_efforts": family_efforts,
        "presets": presets,
        "preset_errors": preset_errors,
        "commands": commands,
        "flavor": flavor,
        "engine": engine_st,
        "sessions": sessions,
        "incognito_sessions": list_incognito(&state.paths),
        "processes": state.processes.all_running().iter().map(|p| json!({ "session_id": p.session_id, "process": p.json() })).collect::<Vec<_>>(),
        "ui_mode": state.instance.mode.lock().map(|m| m.clone()).unwrap_or_default(),
        "edition": edition,
        "fallback_samplers": SamplerProfile::default(),
        "providers": super::provider_routes::providers_view(&state)["providers"],
        "provider_presets": crate::inference::providers::presets()["presets"],
        "offline": cfg.offline,
        "api_version": super::API_VERSION,
        "event_seq": event_seq,
        "damaged_sessions": damaged_folders(&state.paths)
            .iter()
            .map(|p| to_slash_string(p))
            .collect::<Vec<_>>(),
    })))
}

pub(crate) async fn system_hardware_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let paths = state.paths.clone();
    let cfg = load_config(&paths).unwrap_or_default();
    let hw = tokio::task::spawn_blocking(move || probe_hardware(&paths, &cfg))
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!(hw)))
}

pub(crate) async fn get_cfg_ep(State(state): State<AppState>) -> ApiResult<Json<AppConfig>> {
    load_config(&state.paths)
        .map(Json)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Partial updates are allowed: fields the client omits keep their current
/// value (the UI does not know every tunable in `limits`).
pub(crate) async fn put_cfg_ep(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Json<AppConfig>> {
    change_config(&state, |saved| {
        merge_json(saved, body);
        Ok(())
    })
}

#[derive(Deserialize)]
pub(crate) struct ListReq {
    key: String,
    was: Value,
    now: Value,
}

/// Replace one list setting, only if it is still the list the change was
/// made from: else `409 list_changed`, and the client applies its change to
/// the new list. An *Always allow* on a card can't be lost in between.
pub(crate) async fn put_cfg_list_ep(State(state): State<AppState>, Json(body): Json<ListReq>) -> ApiResult<Json<AppConfig>> {
    change_config(&state, |saved| {
        let Some(list) = saved.get_mut(&body.key).filter(|v| v.is_array() && body.now.is_array()) else {
            return Err(api_err(StatusCode::BAD_REQUEST, format!("{} is not a list setting", body.key)));
        };
        if *list != body.was {
            return Err(api_code(StatusCode::CONFLICT, "list_changed", format!("{} changed meanwhile", body.key)));
        }
        *list = body.now;
        Ok(())
    })
}

/// Read, change, check and save the config under the write lock.
fn change_config(state: &AppState, change: impl FnOnce(&mut Value) -> ApiResult<()>) -> ApiResult<Json<AppConfig>> {
    let _write = crate::profile::config::config_write_lock();
    let current = load_config(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let saved_list = current.always_allowed_commands.clone();
    let was_offline = current.offline;
    let mut merged = serde_json::to_value(current)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    change(&mut merged)?;
    crate::profile::config::check_agent_ranges(&merged).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    check_new_allowed(state, &saved_list, &merged)?;
    let cfg = AppConfig::from_partial(merged)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Invalid config: {e}")))?;
    let cfg = save_config(&state.paths, cfg).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if cfg.offline && !was_offline {
        // Calls that run end, and cards that wait close (05 §19).
        state.mcp.went_offline();
        let closed: Vec<String> = crate::mcp::servers(&state.paths).iter().filter(|s| s.entry.blocked_offline()).map(|s| s.entry.group()).collect();
        state.controller.revoke(|_, g| closed.iter().any(|c| c == g));
    }
    Ok(Json(cfg))
}

/// New always-allowed entries must pass 05 §5's rules; ones already saved
/// are left alone (a bad one is skipped when matching), so it can't block
/// every later save.
fn check_new_allowed(state: &AppState, saved: &[crate::tools::exec_web::allow_list::AllowedCommand], merged: &Value) -> ApiResult<()> {
    use crate::tools::exec_web::allow_list::{de_allowed, rules};
    let Some(list) = merged.get("always_allowed_commands") else { return Ok(()) };
    let list = de_allowed(list.clone()).map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("always_allowed_commands: {e}")))?;
    let new: Vec<_> = list.iter().filter(|i| !saved.contains(i)).collect();
    if new.is_empty() {
        return Ok(());
    }
    let r = rules(Some(&state.paths));
    for item in new {
        if let Some(reason) = r.entry_problem(Some(&state.paths), &item.command) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": { "code": "always_allow_refused", "message": format!("{}: {reason}", item.command) }, "field": "always_allowed_commands", "entry": item.command, "reason": reason })),
            ));
        }
    }
    Ok(())
}

/// Suggestions and known linked folders for the always-allowed list.
pub(crate) async fn get_always_allowed_ep(State(state): State<AppState>) -> Json<Value> {
    use crate::tools::exec_web::allow_list::{known_folders, rules};
    Json(json!({ "suggestions": rules(Some(&state.paths)).suggestions, "folders": known_folders(&state.paths) }))
}

/// Shipped agent limits and guards, and each field's range (05-agent §14).
pub(crate) async fn get_agent_cfg_ep() -> Json<Value> {
    let shipped = AppConfig::default();
    Json(serde_json::json!({
        "defaults": { "limits": shipped.limits, "guards": shipped.guards },
        "ranges": crate::profile::config::AGENT_RANGES,
    }))
}

pub(crate) async fn get_models_ep(
    State(state): State<AppState>,
) -> ApiResult<Json<ModelsRegistry>> {
    load_models(&state.paths)
        .map(Json)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn put_models_ep(
    State(state): State<AppState>,
    Json(body): Json<ModelsRegistry>,
) -> ApiResult<Json<ModelsRegistry>> {
    save_models(&state.paths, body)
        .map(Json)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn scan_models_ep(
    State(state): State<AppState>,
    Json(body): Json<ScanDirReq>,
) -> ApiResult<Json<Value>> {
    let mut found = scan_models_dir(&state.paths, &body.directory).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            api_err(StatusCode::NOT_FOUND, e.to_string())
        } else {
            api_err(StatusCode::BAD_REQUEST, e.to_string())
        }
    })?;

    if let Ok(reg) = load_models(&state.paths) {
        let existing: HashMap<String, String> = reg
            .models
            .into_iter()
            .map(|m| {
                let resolved = to_slash_string(&strip_verbatim(
                    &state.paths.resolve_project_path(&m.gguf_path),
                ))
                .to_lowercase();
                (resolved, m.gguf_path)
            })
            .collect();

        for model in &mut found {
            let resolved = to_slash_string(&strip_verbatim(
                &state.paths.resolve_project_path(&model.gguf_path),
            ))
            .to_lowercase();
            if let Some(orig) = existing.get(&resolved) {
                model.gguf_path = orig.clone();
            }
        }
    }

    Ok(Json(json!({ "models": found })))
}

pub(crate) async fn get_instructions_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let content = load_instructions(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "content": content })))
}

pub(crate) async fn put_instructions_ep(
    State(state): State<AppState>,
    Json(body): Json<TextBodyReq>,
) -> ApiResult<Json<Value>> {
    let content = save_instructions(&state.paths, &body.content)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "content": content })))
}

pub(crate) async fn get_about_me_ep(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let content = load_about_me(&state.paths)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "content": content })))
}

pub(crate) async fn put_about_me_ep(
    State(state): State<AppState>,
    Json(body): Json<TextBodyReq>,
) -> ApiResult<Json<Value>> {
    let content = save_about_me(&state.paths, &body.content)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "content": content })))
}

pub(crate) async fn get_preset_ep(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let preset =
        load_preset(&state.paths, &name).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!(preset)))
}

pub(crate) async fn put_preset_ep(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<TextBodyReq>,
) -> ApiResult<Json<Value>> {
    let preset = save_preset_raw(&state.paths, &name, &body.content)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!(preset)))
}

pub(crate) async fn get_flavor_ep(State(state): State<AppState>) -> Json<Value> {
    Json(load_flavor(&state.paths))
}

#[derive(Deserialize)]
pub(crate) struct MigrateReq {
    from: String,
}

/// `POST /api/system/migrate {from}`: import an old Orchid folder (copy only).
pub(crate) async fn migrate_ep(
    State(state): State<AppState>,
    Json(body): Json<MigrateReq>,
) -> ApiResult<Json<Value>> {
    let paths = state.paths.clone();
    let from = state.paths.resolve_project_path(&body.from);
    let report = tokio::task::spawn_blocking(move || migrate_from(&paths, &from))
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
    state.publish("sync.reset", None, json!({}));
    Ok(Json(json!(report)))
}

/// Native "Select folder" dialog for linking a folder (local UI only).
pub(crate) async fn pick_folder_ep() -> Json<Value> {
    let picked = tokio::task::spawn_blocking(|| crate::platform::dialogs::pick_folder("Link a folder to this chat")).await.ok().flatten();
    Json(json!({ "path": picked }))
}

#[derive(serde::Deserialize)]
pub(crate) struct OpenUrlReq {
    url: String,
}

/// Open an http(s) link in the default browser, never inside the app window
/// (checklist E8). Other schemes are refused.
pub(crate) async fn open_url_ep(Json(body): Json<OpenUrlReq>) -> ApiResult<Json<Value>> {
    let parsed = url::Url::parse(body.url.trim()).map_err(|_| api_err(StatusCode::BAD_REQUEST, "Not a URL"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(api_err(StatusCode::BAD_REQUEST, "Only http and https links open from here"));
    }
    crate::platform::open::open_target(std::ffi::OsStr::new(parsed.as_str()), false)
        .map_err(|_| api_err(StatusCode::INTERNAL_SERVER_ERROR, "Could not open the browser"))?;
    Ok(Json(json!({ "opened": parsed.as_str() })))
}

#[derive(Deserialize)]
pub(crate) struct NotifyReq {
    title: String,
    #[serde(default)]
    body: String,
}

/// Who answers here (02-architecture §1): startup compares the nonce with its
/// own before trusting the server on its port.
pub(crate) async fn instance_ep(State(state): State<AppState>) -> Json<Value> {
    let mode = state.instance.mode.lock().map(|m| m.clone()).unwrap_or_default();
    Json(json!({ "pid": std::process::id(), "nonce": state.instance.nonce, "mode": mode }))
}

/// Bring this Orchid's window to the front: a second launch of the same Home
/// asks for it (decision 0030). Loopback only.
pub(crate) async fn focus_ep(
    State(state): State<AppState>,
    ci: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
) -> ApiResult<Json<Value>> {
    if ci.is_some_and(|c| !c.0.ip().is_loopback()) {
        return Err(api_err(StatusCode::FORBIDDEN, "Only the PC itself can focus the window"));
    }
    let sent = state.instance.focus.lock().ok().and_then(|g| g.as_ref().map(|tx| tx.send(()).is_ok())).unwrap_or(false);
    Ok(Json(json!({ "focused": sent })))
}

/// Show a native Windows notification from the desktop window (07-ui §6).
/// Only the PC itself may ask: a phone or another browser gets 403.
pub(crate) async fn notify_ep(
    ci: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Json(body): Json<NotifyReq>,
) -> ApiResult<Json<Value>> {
    if ci.is_some_and(|c| !c.0.ip().is_loopback()) {
        return Err(api_err(StatusCode::FORBIDDEN, "Notifications show on the PC only"));
    }
    if !crate::platform::notify::available() {
        return Ok(Json(json!({ "shown": false, "reason": "no_window" })));
    }
    crate::platform::notify::show(body.title.trim(), body.body.trim()).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "shown": true })))
}
