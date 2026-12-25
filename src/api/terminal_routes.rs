//! The user's terminals over HTTP and a WebSocket (spec 05 §21, 06 §2). Only
//! for this PC, also when Orchid answers others.

use super::{api_code, ApiError, ApiResult, AppState};
use crate::terminal::shells::{self, Choice};
use crate::terminal::{Event, OpenError, Page, Terminal};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// The longest message a page may send: a paste.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
/// Close code for a page whose terminal is shown by another one now.
const TAKEN_OVER: u16 = 4001;
/// How long a page may take to close after that.
const LAST_WORDS: Duration = Duration::from_secs(2);

/// A shell has all the user's rights: a token isn't enough for one.
pub(crate) async fn only_here(req: Request, next: Next) -> Response {
    let here = req.extensions().get::<ConnectInfo<SocketAddr>>().is_some_and(|c| c.0.ip().is_loopback());
    if !here {
        return api_code(StatusCode::FORBIDDEN, "this_pc_only", "Terminals can only be used on the PC where Orchid runs.").into_response();
    }
    next.run(req).await
}

fn find(state: &AppState, id: &str) -> ApiResult<Arc<Terminal>> {
    state.terminals.get(id).ok_or_else(|| api_code(StatusCode::NOT_FOUND, "not_found", "This terminal is closed"))
}

pub(crate) async fn shells_ep() -> Json<Value> {
    let found = tokio::task::spawn_blocking(shells::found).await.unwrap_or_default();
    Json(json!({ "shells": found }))
}

pub(crate) async fn list_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Json<Value> {
    let all: Vec<Value> = state.terminals.list(&id).iter().map(|t| t.json()).collect();
    Json(json!({ "terminals": all }))
}

#[derive(Deserialize)]
pub(crate) struct OpenReq {
    shell: Option<Choice>,
    cols: u16,
    rows: u16,
}

pub(crate) async fn open_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(b): Json<OpenReq>) -> ApiResult<Json<Value>> {
    // In a task of its own: a page that goes away doesn't leave it half done.
    let opened = tokio::spawn(async move { state.terminals.open(&id, b.shell, b.cols, b.rows).await }).await;
    let refused = |e: OpenError| -> ApiError {
        match e {
            OpenError::TooMany(n) => api_code(StatusCode::CONFLICT, "too_many", format!("{n} terminals are open, the most Orchid allows (Settings → Terminal). Close one first.")),
            OpenError::NoShell(why) => api_code(StatusCode::BAD_REQUEST, "shell_not_found", why),
            OpenError::Closing => api_code(StatusCode::NOT_FOUND, "not_found", "This chat is closed"),
            OpenError::Failed(why) => api_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", why),
        }
    };
    let t = opened.map_err(|e| refused(OpenError::Failed(e.to_string())))?.map_err(refused)?;
    Ok(Json(json!({ "terminal": t.json() })))
}

pub(crate) async fn close_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Value>> {
    let t = find(&state, &id)?;
    tokio::spawn(async move { state.terminals.close(&t).await }).await.map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    Ok(Json(json!({ "closed": true })))
}

pub(crate) async fn socket_ep(State(state): State<AppState>, AxumPath(id): AxumPath<String>, up: WebSocketUpgrade) -> ApiResult<Response> {
    let t = find(&state, &id)?;
    Ok(up.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).on_upgrade(move |s| async move { serve(s, t.attach()).await }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Told {
    resize: Option<(u16, u16)>,
    seen: Option<u64>,
}

/// What is printed and what is typed go their own ways: a page that is slow to
/// take output in still has its Ctrl+C heard at once.
async fn serve(socket: WebSocket, mut page: Page) {
    let (mut to_page, mut from_page) = socket.split();
    let terminal = page.terminal.clone();
    let shown = page.id();
    // Ends with `true` when another page shows it now.
    let prints = async {
        loop {
            let (message, last) = match page.next().await {
                Event::Output(o) => (Message::Binary(o), false),
                Event::Replayed => (Message::Text(json!({ "replayed": true }).to_string()), false),
                Event::Exit(e) => (Message::Text(json!({ "exit": e.0 }).to_string()), false),
                Event::TakenOver => (Message::Close(Some(CloseFrame { code: TAKEN_OVER, reason: "shown elsewhere".into() })), true),
            };
            if to_page.send(message).await.is_err() || last {
                return last;
            }
        }
    };
    let hears = async {
        // The first size after the replay makes a full-screen program draw.
        let mut fresh = true;
        while let Some(Ok(m)) = from_page.next().await {
            match m {
                Message::Binary(typed) => {
                    terminal.write(typed);
                }
                Message::Text(t) => {
                    let Ok(told) = serde_json::from_str::<Told>(&t) else { continue };
                    if let Some(n) = told.seen {
                        terminal.seen(shown, n);
                    }
                    if let Some((cols, rows)) = told.resize {
                        let t = terminal.clone();
                        let again = std::mem::take(&mut fresh);
                        let _ = tokio::task::spawn_blocking(move || t.resize(cols, rows, again)).await;
                    }
                }
                Message::Close(_) => return,
                _ => {}
            }
        }
    };
    let taken_over = tokio::select! {
        over = prints => over,
        _ = hears => false,
    };
    if taken_over {
        // Until the page closes too: what it still sends would otherwise cut
        // the connection before it reads why.
        let _ = tokio::time::timeout(LAST_WORDS, async { while let Some(Ok(_)) = from_page.next().await {} }).await;
    }
}
