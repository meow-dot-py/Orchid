//! Settings → MCP servers (05-agent §19, 07 §6): the servers, connecting to
//! one before it is saved, saving, starting and stopping.

use super::{api_code, api_err, ApiError, ApiResult, AppState};
use crate::mcp::client::Fail;
use crate::mcp::entry::{self, check, Entry, Problem};
use crate::mcp::manager::TryError;
use crate::mcp::store::{self, Copy, Offered, SaveError, Written};
use crate::mcp::tools::{full_name, map_texts, show_codes, Listed};
use crate::mcp::{secrets, shipped};
use crate::tools::exec_web::allow_list::{folder_applies, folder_of, known_folders};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn with(e: ApiError, more: Value) -> ApiError {
    let (status, Json(mut body)) = e;
    crate::profile::defaults::merge_json(&mut body, more);
    (status, Json(body))
}

fn rule(p: Problem) -> ApiError {
    with(api_err(StatusCode::BAD_REQUEST, p.reason.clone()), json!({ "field": p.field, "reason": p.reason }))
}

fn changed() -> ApiError {
    api_code(StatusCode::CONFLICT, "changed", "This server changed meanwhile. Look at it again before saving.")
}

/// What a tool says, for a person: what can't be seen shows as codes.
fn said(t: &Listed) -> Value {
    json!({ "description": show_codes(&t.description), "parameters": map_texts(&t.parameters, &show_codes), "claims": t.claims })
}

fn offered(o: &Offered, slug: &str) -> Vec<Value> {
    o.tools
        .iter()
        .map(|t| {
            let mut v = said(t);
            (v["name"], v["full_name"], v["hash"]) = (json!(t.name), json!(full_name(slug, &t.name)), json!(t.hash()));
            v
        })
        .collect()
}

fn server(state: &AppState, w: &Written, text_max: usize) -> Value {
    let mut out = json!({ "entry": w.raw });
    let entry = match &w.entry {
        Ok(e) => e,
        Err(p) => {
            (out["state"], out["problem"]) = (json!("waiting"), json!(p));
            return out;
        }
    };
    let (now, error) = state.mcp.state(&entry.id);
    out["state"] = json!(match () {
        _ if !w.in_force() => "waiting",
        _ if !entry.enabled => "off",
        _ => now,
    });
    if let Some(f) = error.filter(|_| out["state"] == "failed") {
        out["error"] = json!(f.reason);
    }
    out["on_this_pc"] = json!(entry.on_this_pc());
    out["secrets"] = json!(state.mcp.secrets_of(entry));
    let tools = w.tools(text_max).into_iter().map(|k| {
        let mut v = said(&k.now);
        (v["name"], v["full_name"], v["hash"]) = (json!(k.now.name), json!(full_name(&entry.slug, &k.now.name)), json!(k.now.hash()));
        (v["level"], v["state"]) = (json!(entry.mode(&k.now.name)), json!(k.state));
        if let Some(r) = k.reason {
            v["reason"] = json!(r);
        }
        if let Some(was) = k.was {
            v["was"] = said(&was);
        }
        v
    });
    out["tools"] = tools.collect();
    if let Some(s) = &w.saved {
        out["tried"] = json!(s.tried);
        if let Some(i) = &s.accepted.instructions {
            out["instructions"] = json!(show_codes(i));
        }
        // Only when they changed; empty when it has none any more.
        if let Some(f) = s.found.as_ref().filter(|f| f.instructions != s.accepted.instructions) {
            out["new_instructions"] = json!(show_codes(f.instructions.as_deref().unwrap_or("")));
        }
        if !w.in_force() {
            out["differs"] = s.entry.clone();
        }
    }
    out
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    session_id: Option<String>,
}

/// `session_id`: also which servers are for that chat (without one, for a
/// chat without a linked folder), and the tools allowed there.
pub(crate) async fn list_mcp_ep(State(state): State<AppState>, Query(q): Query<ListQuery>) -> Json<Value> {
    let l = store::load(&state.paths);
    let max = store::text_max(&state.paths);
    let meta = q.session_id.and_then(|id| crate::library::get_meta(&state.paths, &id).ok());
    let folder = meta.as_ref().map(folder_of).unwrap_or_default();
    let shown = |w: &Written| {
        let mut v = server(&state, w, max);
        v["here"] = json!(w.entry.as_ref().is_ok_and(|e| folder_applies(&e.folder, &folder)));
        v
    };
    let mut out = json!({
        "servers": l.servers.iter().map(shown).collect::<Vec<_>>(),
        "folders": known_folders(&state.paths),
        "allowed": meta.map(|m| m.mcp_allowed).unwrap_or_default(),
        "secret_names": shipped().secret_names,
        "secret_min_chars": shipped().secret_min_chars,
    });
    if let Some(e) = l.error {
        out["error"] = json!(e);
    }
    Json(out)
}

type Values = BTreeMap<String, String>;

/// The values given for secrets that the entry uses.
fn given(entry: &Entry, values: Option<Values>) -> ApiResult<Values> {
    let used = entry.secrets();
    let values: Values = values.unwrap_or_default().into_iter().filter(|(k, _)| used.contains(k)).collect();
    match values.iter().find_map(|(k, v)| secrets::problem(k, v)) {
        Some(reason) => Err(rule(Problem { field: "secrets", reason })),
        None => Ok(values),
    }
}

fn failed(f: Fail, log: Vec<String>) -> ApiError {
    let status = if f.code == "offline" { StatusCode::CONFLICT } else { StatusCode::BAD_GATEWAY };
    with(api_code(status, f.code, f.reason.clone()), json!({ "reason": f.reason, "log": log }))
}

#[derive(Deserialize)]
pub(crate) struct TryReq {
    entry: Value,
    secrets: Option<Values>,
    /// The saved server it is a change of.
    #[serde(default)]
    id: String,
}

pub(crate) async fn try_mcp_ep(State(state): State<AppState>, Json(body): Json<TryReq>) -> ApiResult<Json<Value>> {
    let entry = std::sync::Arc::new(check(&body.entry).map_err(rule)?);
    let given = given(&entry, body.secrets)?;
    if !body.id.is_empty() && !entry::is_id(&body.id) {
        return Err(api_err(StatusCode::BAD_REQUEST, "This id was not made by Orchid."));
    }
    let (try_id, found, protocol) = state.mcp.try_one(&entry, &body.id, given).await.map_err(|e| match e {
        TryError::Busy => api_code(StatusCode::CONFLICT, "busy", "This server is answering a call. Try again when it is done."),
        TryError::Failed { fail, log } => failed(fail, log),
    })?;
    let max = store::text_max(&state.paths);
    let unusable = found.tools.iter().filter_map(|t| crate::mcp::ServerTool::new(&entry, t, max).err().map(|reason| json!({ "name": t.name, "reason": reason })));
    let mut out = json!({ "try_id": try_id, "protocol": protocol, "unusable": unusable.collect::<Vec<_>>(), "tools": offered(&found, &entry.slug) });
    if let Some(i) = &found.instructions {
        out["instructions"] = json!(show_codes(i));
    }
    Ok(Json(out))
}

pub(crate) async fn end_try_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    state.mcp.end_try(Some(&id)).await;
    Json(json!({ "ok": true }))
}

#[derive(Deserialize)]
pub(crate) struct Accept {
    name: String,
    hash: String,
}

#[derive(Deserialize)]
pub(crate) struct PutReq {
    /// The entry as the page had it; `null` for a new server.
    was: Option<Value>,
    entry: Value,
    secrets: Option<Values>,
    try_id: Option<String>,
    /// New and changed tools the user said yes to, as they were shown.
    #[serde(default)]
    accept: Vec<Accept>,
    #[serde(default)]
    accept_instructions: bool,
    /// Accepted tools that the server no longer has.
    #[serde(default)]
    forget: Vec<String>,
}

pub(crate) async fn put_mcp_ep(State(state): State<AppState>, Json(body): Json<PutReq>) -> ApiResult<Json<Value>> {
    let entry = check(&body.entry).map_err(rule)?;
    let given = given(&entry, body.secrets)?;
    let before = match &body.was {
        None => None,
        Some(was) => Some(store::load(&state.paths).servers.into_iter().find(|w| store::same(&w.raw, was)).ok_or_else(changed)?),
    };
    // Of the file and of Orchid's copy: one of them may have been edited.
    let had = before.as_ref().map(names).unwrap_or_default();
    // What the user already saw this program or address offer.
    let known = before.as_ref().and_then(|w| w.saved.clone()).filter(|s| s.tried && given.is_empty() && check(&s.entry).is_ok_and(|e| e.launch() == entry.launch()));
    let tried = body.try_id.as_deref().and_then(|t| state.mcp.take_try(t, &entry, &given));
    if known.is_none() && tried.is_none() && entry.enabled {
        return Err(api_code(StatusCode::CONFLICT, "not_tried", "Connect to the server first, so you see what it offers before it is saved."));
    }
    let given = tried.as_ref().map_or(given, |t| t.given.clone());
    let copy = match (&tried, known) {
        (Some(t), _) => Copy { accepted: t.offered.clone(), protocol: Some(t.conn.protocol), found: None, tried: true },
        (None, Some(s)) => {
            let mut accepted = s.accepted;
            for a in &body.accept {
                let shown = s.found.as_ref().and_then(|f| f.tools.iter().find(|t| t.name == a.name && t.hash() == a.hash)).ok_or_else(changed)?;
                accepted.tools.retain(|t| t.name != a.name);
                accepted.tools.push(shown.clone());
            }
            for name in &body.forget {
                if s.found.as_ref().is_none_or(|f| f.tools.iter().any(|t| t.name == *name)) {
                    return Err(changed());
                }
                accepted.tools.retain(|t| t.name != *name);
            }
            if let Some(f) = s.found.as_ref().filter(|_| body.accept_instructions) {
                accepted.instructions = f.instructions.clone();
            }
            Copy { accepted, protocol: s.protocol, found: s.found, tried: true }
        }
        (None, None) => Copy::default(),
    };
    // It looks up the folder, which may be on a slow network drive.
    let (paths, creds) = (state.paths.clone(), state.creds.clone());
    let saved = tokio::task::spawn_blocking(move || {
        store::save(&paths, body.was.as_ref(), body.entry, |e| {
            given.iter().try_for_each(|(name, v)| secrets::set(&creds, &e.id, name, v)).map_err(SaveError::Io)?;
            Ok(copy)
        })
    });
    let saved = match saved.await.unwrap_or_else(|e| Err(SaveError::Io(e.to_string()))) {
        Ok(e) => e,
        Err(e) => {
            if let Some(t) = tried {
                state.mcp.give_back(t);
            }
            return Err(match e {
                SaveError::Changed => changed(),
                SaveError::Rule(p) => rule(p),
                SaveError::Io(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e),
            });
        }
    };
    let same_id = before.as_ref().is_some_and(|w| w.raw["id"] == json!(saved.id));
    let old = before.and_then(|w| w.entry.ok());
    if same_id && !store::elsewhere(&state.paths, &saved.id) {
        had.difference(&saved.secrets()).for_each(|name| secrets::delete(&state.creds, &saved.id, name));
    }
    // A card shows the server as it was.
    let group = saved.group();
    state.controller.revoke(|_, g| g == group);
    match tried {
        Some(t) => state.mcp.adopt(&saved, t),
        None if saved.enabled && old.is_some_and(|o| o.launch() == saved.launch()) => state.mcp.saved(&saved),
        None => state.mcp.stop(&saved.id),
    }
    let w = store::load(&state.paths).servers.into_iter().find(|w| w.entry.as_ref().is_ok_and(|e| e.id == saved.id)).ok_or_else(changed)?;
    Ok(Json(json!({ "server": server(&state, &w, store::text_max(&state.paths)) })))
}

/// The secrets a server names, in the file or in Orchid's copy of it.
fn names(w: &Written) -> std::collections::BTreeSet<String> {
    let mut all = entry::secrets_in(&w.raw);
    all.extend(w.saved.iter().flat_map(|s| entry::secrets_in(&s.entry)));
    all
}

#[derive(Deserialize)]
pub(crate) struct DeleteReq {
    was: Value,
}

pub(crate) async fn delete_mcp_ep(State(state): State<AppState>, Json(body): Json<DeleteReq>) -> ApiResult<Json<Value>> {
    let had = store::load(&state.paths).servers.iter().find(|w| store::same(&w.raw, &body.was)).map(names).unwrap_or_default();
    let used = store::remove(&state.paths, &body.was).map_err(|e| match e {
        SaveError::Changed => changed(),
        SaveError::Rule(p) => rule(p),
        SaveError::Io(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    })?;
    if let Some(id) = body.was["id"].as_str().filter(|id| entry::is_id(id) && !store::listed(&state.paths, id)) {
        let group = format!("{}{id}", crate::mcp::GROUP);
        state.controller.revoke(|_, g| g == group);
        state.mcp.forget(id);
        if !used {
            had.iter().for_each(|name| secrets::delete(&state.creds, id, name));
        }
    }
    Ok(Json(json!({ "ok": true })))
}

fn in_force(state: &AppState, id: &str) -> ApiResult<std::sync::Arc<Entry>> {
    let l = store::load(&state.paths);
    let w = l.servers.iter().find(|w| w.raw["id"] == json!(id)).ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", "There is no such server."))?;
    match &w.entry {
        Ok(e) if w.in_force() => Ok(e.clone()),
        _ => Err(api_code(StatusCode::CONFLICT, "waiting", "This server isn't as you saved it. Look at it and save it first.")),
    }
}

pub(crate) async fn start_mcp_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    let entry = in_force(&state, &id)?;
    if !entry.enabled {
        return Err(api_code(StatusCode::CONFLICT, "off", "This server is switched off."));
    }
    let now = uuid::Uuid::new_v4().to_string();
    state.mcp.ready(&entry, &now).await.map_err(|f| failed(f, state.mcp.log(&id)))?;
    Ok(Json(json!({ "state": state.mcp.state(&id).0 })))
}

pub(crate) async fn stop_mcp_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    state.mcp.stop(&id);
    Json(json!({ "state": state.mcp.state(&id).0 }))
}

pub(crate) async fn log_mcp_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    Json(json!({ "lines": state.mcp.log(&id) }))
}

#[derive(Deserialize)]
pub(crate) struct ParseReq {
    text: String,
}

pub(crate) async fn parse_mcp_ep(Json(body): Json<ParseReq>) -> ApiResult<Json<Value>> {
    let p = entry::parse_pasted(&body.text).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let mut out = json!(p);
    out["secret_max_bytes"] = json!(shipped().secret_max_bytes);
    Ok(Json(out))
}
