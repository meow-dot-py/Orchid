//! Embedded frontend (rust-embed) with SPA fallback.

use super::api_err;
use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "frontend/dist/"]
pub(crate) struct SpaAssets;

pub(crate) async fn serve_spa(uri: axum::http::Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    if raw_path == "api" || raw_path.starts_with("api/") {
        return api_err(StatusCode::NOT_FOUND, "Not Found").into_response();
    }

    let asset_path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(content) = SpaAssets::get(asset_path) {
        let mime = mime_guess::from_path(asset_path)
            .first_or_octet_stream()
            .to_string();
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .body(Body::from(content.data.into_owned()))
            .unwrap();
    }

    if let Some(index) = SpaAssets::get("index.html") {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .body(Body::from(index.data.into_owned()))
            .unwrap();
    }

    (
        StatusCode::NOT_FOUND,
        "frontend/dist/index.html not embedded",
    )
        .into_response()
}
