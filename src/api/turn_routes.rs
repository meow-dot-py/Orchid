//! Turns and the event stream (spec 06 §2–§3): `POST /sessions/{id}/turns`
//! answers `202 {turn_id}` and the turn runs detached from any connection;
//! everything it does arrives on `GET /events`. Closing a client never
//! cancels a turn; only `POST /turns/{turn_id}/cancel` does.

use super::{api_code, api_err, ApiError, ApiResult, AppState};
use crate::agent::{auto_title, stream_chat_turn, EmitFn, TurnCtx, TurnMode};
use crate::events::Event as BusEvent;
use crate::library::ids::new_ulid;
use crate::library::{get_meta, update_meta_with};
use crate::inference::providers::{is_cloud, leaves_pc, load_providers};
use crate::permissions::TurnRejected;
use crate::profile::config::{get_model_by_id, load_config};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use tokio::sync::broadcast::error::RecvError;

#[derive(Deserialize)]
pub(crate) struct TurnReq {
    #[serde(default)]
    text: String,
    #[serde(default)]
    mentions: Vec<String>,
    /// `normal` (default), `continue` or `retry_anti_repeat` (spec 06 §2).
    #[serde(default)]
    mode: TurnMode,
}

#[derive(Deserialize)]
pub(crate) struct ApproveReq {
    approved: bool,
    /// Always allow (05 §5): the entry to save before running.
    #[serde(default)]
    always_allow: Option<String>,
    /// On a private-file card (05 §5.1): `file` or `folder`, remembered for
    /// this chat.
    #[serde(default)]
    allow_in_chat: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct EventsQuery {
    since: Option<u64>,
}

pub(crate) async fn start_turn_ep(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TurnReq>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let meta = get_meta(&state.paths, &id).map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    if state.session_locks.is_deleted(&id) {
        return Err(api_err(StatusCode::NOT_FOUND, "This chat is being deleted"));
    }
    let cfg = load_config(&state.paths).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let model_id = if meta.model.model_id.is_empty() { cfg.default_model_id.clone() } else { meta.model.model_id.clone() };
    let model = get_model_by_id(&state.paths, &model_id).ok().flatten();
    let cloud = model.as_ref().is_some_and(is_cloud);
    // A provider on this PC needs no confirmation and works offline (0032).
    if model.as_ref().is_some_and(|m| leaves_pc(&state.paths, m)) {
        if cfg.offline {
            return Err(api_code(StatusCode::CONFLICT, "offline", "Offline: cloud models are off. Switch model or go online."));
        }
        if cfg.confirm_cloud && !meta.cloud_confirmed {
            let provider = model.as_ref().map(|m| m.provider.clone()).unwrap_or_default();
            let label = load_providers(&state.paths)
                .ok()
                .and_then(|f| f.providers.into_iter().find(|p| p.id == provider))
                .map(|p| p.label)
                .unwrap_or(provider);
            return Err(api_code(StatusCode::CONFLICT, "cloud_confirm_required", label));
        }
    }
    let turn_id = new_ulid();
    let stop = {
        if state.controller.session_busy(&id) {
            return Err(api_code(StatusCode::CONFLICT, TurnRejected::TurnActive.code(), TurnRejected::TurnActive.message()));
        }
        // Under the chat's lock: its folder is not being renamed right now,
        // and won't be until the turn ends (03 §3.1).
        let lock = state.session_locks.lock_for(&id);
        let _g = lock.lock().await;
        if state.session_locks.is_deleted(&id) {
            return Err(api_err(StatusCode::NOT_FOUND, "This chat was deleted"));
        }
        state.controller.start_turn(&id, &turn_id, !cloud).map_err(|r| api_code(StatusCode::CONFLICT, r.code(), r.message()))?
    };
    state.bus.publish(
        "turn.started",
        Some(&id),
        Some(&turn_id),
        // `text`: the message is saved only once the model is loaded.
        json!({ "provider": meta.model.provider, "model_id": meta.model.model_id, "local": !cloud, "mode": body.mode, "text": body.text, "mentions": body.mentions }),
    );

    let st = state.clone();
    let sid = id.clone();
    let tid = turn_id.clone();
    tokio::spawn(async move {
        let bus = st.bus.clone();
        let (e_sid, e_tid) = (sid.clone(), tid.clone());
        let emit: EmitFn = std::sync::Arc::new(move |kind: String, data: Value| {
            bus.publish(&kind, Some(&e_sid), Some(&e_tid), data);
            Box::pin(async {})
        });
        let ctx = TurnCtx {
            paths: &st.paths,
            engine: &st.engine,
            ctrl: &st.controller,
            locks: &st.session_locks,
            requests: &st.requests,
            creds: &st.creds,
            mcp: &st.mcp,
            processes: &st.processes,
            session_id: &sid,
            turn_id: tid,
            mode: body.mode,
            stop,
            wrote: Default::default(),
            checkpoint: Default::default(),
            model: Default::default(),
            sub_agent: false,
            groups: None,
            emit,
        };
        stream_chat_turn(ctx, &body.text, &body.mentions).await;
        // Deleted before this turn had ended: whatever it still wrote goes.
        // Under the lock: a delete still at work has not decided yet.
        {
            let lock = st.session_locks.lock_for(&sid);
            let _g = lock.lock().await;
            if let Some(folder) = st.session_locks.deleted_folder(&sid) {
                let (paths, id) = (st.paths.clone(), sid.clone());
                let _ = tokio::task::spawn_blocking(move || crate::library::purge_leftovers(&paths, &id, &folder)).await;
                st.requests.forget(&sid);
                st.bus.forget(&sid);
                return;
            }
        }
        st.holds.settle(&sid).await;
        maybe_auto_title(&st, &sid).await;
    });

    Ok((StatusCode::ACCEPTED, Json(json!({ "turn_id": turn_id }))))
}

/// After the first reply, replace a provisional title (spec 03 §3.1). Skipped
/// while another turn holds the engine; the next finished turn retries.
async fn maybe_auto_title(state: &AppState, id: &str) {
    let enabled = load_config(&state.paths).map(|c| c.auto_title).unwrap_or(false);
    let provisional = get_meta(&state.paths, id).map(|m| m.title_is_provisional).unwrap_or(false);
    if !enabled || !provisional || state.controller.busy() || state.session_locks.is_deleted(id) {
        return;
    }
    let Ok(Some(title)) = auto_title(&state.paths, state.llm(), id).await else {
        return;
    };
    let lock = state.session_locks.lock_for(id);
    let _g = lock.lock().await;
    if state.session_locks.is_deleted(id) {
        return;
    }
    // The user may have named the chat while the model was thinking of a title.
    if !get_meta(&state.paths, id).is_ok_and(|m| m.title_is_provisional) {
        return;
    }
    let idle = state.holds.may_rename(id);
    if let Ok(meta) = update_meta_with(&state.paths, id, &json!({ "title": title }), idle) {
        state.publish("session.updated", Some(id), json!({ "session": meta }));
    }
}

pub(crate) async fn cancel_ep(
    State(state): State<AppState>,
    AxumPath(turn_id): AxumPath<String>,
) -> Json<Value> {
    Json(json!({ "cancelled": state.controller.cancel_turn(&turn_id) }))
}

pub(crate) async fn approve_ep(
    State(state): State<AppState>,
    AxumPath((turn_id, approval_id)): AxumPath<(String, String)>,
    Json(body): Json<ApproveReq>,
) -> ApiResult<Json<Value>> {
    if let Some(entry) = body.always_allow.as_deref().filter(|_| body.approved) {
        let Some((sid, command, background)) = state.controller.pending_approval_command(&turn_id, &approval_id) else {
            return Err(api_code(StatusCode::NOT_FOUND, "approval_not_found", "No pending approval with that id for this turn"));
        };
        let Some(command) = command else {
            return Err(api_code(StatusCode::BAD_REQUEST, "bad_request", "Always allow is only for run_command approvals"));
        };
        save_always_allowed(&state, &sid, &command, entry, background)?;
    }
    if let Some(what) = body.allow_in_chat.as_deref().filter(|_| body.approved) {
        match state.controller.pick_in_chat(&turn_id, &approval_id, what) {
            Some(true) => {}
            Some(false) => return Err(api_code(StatusCode::BAD_REQUEST, "bad_request", "This card doesn't offer that")),
            None => return Err(api_code(StatusCode::NOT_FOUND, "approval_not_found", "No pending approval with that id for this turn")),
        }
    }
    if state
        .controller
        .resolve_turn_approval(&turn_id, &approval_id, body.approved)
    {
        Ok(Json(json!({ "resolved": true })))
    } else {
        Err(api_code(StatusCode::NOT_FOUND, "approval_not_found", "No pending approval with that id for this turn"))
    }
}

/// Check an Always allow entry against this command and save it for the
/// chat's folder (05 §5). A refusal is `400 { error, entry, reason }`.
fn save_always_allowed(state: &AppState, session_id: &str, command: &str, entry: &str, background: bool) -> ApiResult<()> {
    use crate::tools::exec_web::allow_list::{allowed_by, chat_folder, rules, AllowedCommand};
    let entry = entry.split_whitespace().collect::<Vec<_>>().join(" ");
    let refuse = |reason: String| -> ApiError {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": { "code": "always_allow_refused", "message": reason }, "entry": entry, "reason": reason })))
    };
    let paths = &state.paths;
    if let Some(reason) = rules(Some(paths)).entry_problem(Some(paths), &entry) {
        return Err(refuse(reason));
    }
    let folder = chat_folder(paths, session_id);
    let item = AllowedCommand { command: entry.clone(), folder: folder.clone(), background };
    if allowed_by(Some(paths), std::slice::from_ref(&item), &folder, command, background).is_none() {
        return Err(refuse("This command doesn't start with that entry, or holds something that always asks.".to_string()));
    }
    let _write = crate::profile::config::config_write_lock();
    let mut cfg = load_config(paths).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let list = &mut cfg.always_allowed_commands;
    // One that covers less than this is widened, not listed twice.
    let same = list.iter().position(|e| e.command == item.command && e.folder == item.folder);
    if same.is_none_or(|i| background && !list[i].background) {
        match same {
            Some(i) => list[i].background = true,
            None => list.push(item),
        }
        crate::profile::config::save_config(paths, cfg).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    Ok(())
}

/// Answer a question card (05-agent §16): `{answers: [{selected, other?}]}`
/// or `{skipped: true}`.
pub(crate) async fn answer_question_ep(
    State(state): State<AppState>,
    AxumPath((turn_id, question_id)): AxumPath<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let Some(questions) = state.controller.pending_question(&turn_id, &question_id) else {
        return Err(api_code(StatusCode::NOT_FOUND, "question_not_found", "No pending question with that id for this turn"));
    };
    let text = crate::agent::questions::answer_text(&questions, &body).map_err(|e| api_code(StatusCode::BAD_REQUEST, "bad_answer", e))?;
    if state.controller.answer_question(&question_id, text) {
        Ok(Json(json!({ "resolved": true })))
    } else {
        Err(api_code(StatusCode::NOT_FOUND, "question_not_found", "No pending question with that id for this turn"))
    }
}

fn sse_event(bus: &crate::events::EventBus, ev: &BusEvent) -> Event {
    Event::default()
        .id(bus.place(ev.seq))
        .data(serde_json::to_string(ev).unwrap_or_else(|_| "{}".into()))
}

/// With its place: a client that reconnects goes on from here.
fn reset_event(bus: &crate::events::EventBus, seq: u64) -> Event {
    Event::default().id(bus.place(seq)).data(json!({ "seq": seq, "type": "sync.reset", "data": {} }).to_string())
}

/// `GET /api/events?since=<seq>` (or `Last-Event-ID` on EventSource reconnect).
pub(crate) async fn events_ep(
    State(state): State<AppState>,
    Query(q): Query<EventsQuery>,
    headers: HeaderMap,
) -> Response {
    // On reconnect EventSource repeats the original URL but sends the last
    // seq it saw as `Last-Event-ID`, which wins over `?since=`.
    let since = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| state.bus.seq_of(s))
        .or(q.since);
    let sub = state.bus.subscribe(since);
    let bus = state.bus.clone();
    let stream = async_stream::stream! {
        if sub.reset {
            yield Ok::<Event, Infallible>(reset_event(&bus, sub.last));
        }
        let mut last = if sub.reset { sub.last } else { since.unwrap_or(0) };
        for ev in sub.replay {
            last = ev.seq;
            yield Ok(sse_event(&bus, &ev));
        }
        let mut rx = sub.rx;
        loop {
            match rx.recv().await {
                Ok(ev) if ev.seq > last => {
                    last = ev.seq;
                    yield Ok(sse_event(&bus, &ev));
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => yield Ok(reset_event(&bus, last)),
                Err(RecvError::Closed) => break,
            }
        }
    };
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}
