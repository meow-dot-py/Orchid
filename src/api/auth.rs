//! Bearer-token check for non-loopback clients.

use super::{api_err, AppState};
use crate::profile::config::load_config;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::net::SocketAddr;

pub(crate) async fn verify_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let cfg = load_config(&state.paths).unwrap_or_default();
    if cfg.auth_token.is_empty() {
        return next.run(req).await;
    }

    let is_loopback = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().is_loopback())
        .unwrap_or(true);
    if is_loopback {
        return next.run(req).await;
    }

    let auth_hdr = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let bearer_ok = auth_hdr == format!("Bearer {}", cfg.auth_token);

    let query_tok = req
        .uri()
        .query()
        .and_then(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .find(|(k, _)| k == "token")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_default();
    let query_ok = query_tok == cfg.auth_token;

    if bearer_ok || query_ok {
        next.run(req).await
    } else {
        api_err(StatusCode::UNAUTHORIZED, "Invalid or missing Bearer token").into_response()
    }
}
