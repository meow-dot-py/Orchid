//! Who may call: Orchid's own page and programs on this PC (spec 06 §1,
//! decision 0051).

use super::api_code;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

pub(crate) fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// A header's value; `Err` if it is there twice or isn't text.
fn one(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, ()> {
    let mut all = headers.get_all(name).iter();
    match (all.next(), all.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => v.to_str().map(Some).map_err(|_| ()),
        _ => Err(()),
    }
}

enum Host {
    /// `127.0.0.1`, with its port: where Orchid's page lives.
    Own,
    /// `localhost`, with what follows it.
    Localhost(String),
}

fn host_of(host: &str) -> Option<Host> {
    let (name, port) = host.split_once(':').map_or((host, None), |(n, p)| (n, Some(p)));
    if port.is_some_and(|p| !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err()) {
        return None;
    }
    if name == "127.0.0.1" {
        Some(Host::Own)
    } else if name.eq_ignore_ascii_case("localhost") {
        Some(Host::Localhost(port.map(|p| format!(":{p}")).unwrap_or_default()))
    } else {
        None
    }
}

fn refuse(code: &str, message: &str) -> Response {
    api_code(StatusCode::FORBIDDEN, code, message).into_response()
}

/// Around every route. Also says how what Orchid serves may be used.
pub(crate) async fn guard(req: Request, next: Next) -> Response {
    let mut resp = match check(&req) {
        Ok(()) => next.run(req).await,
        Err(r) => *r,
    };
    let h = resp.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Orchid is shown in its own window or tab only.
    h.entry(header::CONTENT_SECURITY_POLICY).or_insert(HeaderValue::from_static("frame-ancestors 'none'"));
    resp
}

fn check(req: &Request) -> Result<(), Box<Response>> {
    let headers = req.headers();
    let foreign_origin = || Box::new(refuse("foreign_origin", "This request comes from another page. Only Orchid's own page can use its API."));
    let host = one(headers, header::HOST).ok().flatten();
    let Some((host, kind)) = host.and_then(|h| Some((h, host_of(h)?))) else {
        return Err(Box::new(refuse("foreign_host", "Orchid only answers at 127.0.0.1.")));
    };
    let api = is_api(req.uri().path());
    match one(headers, header::ORIGIN) {
        // Orchid's page lives at 127.0.0.1; `localhost` can be another one.
        Ok(Some(o)) if matches!(kind, Host::Own) && o.strip_prefix("http://") == Some(host) => {}
        Ok(None) => {
            let socket = headers.get(header::UPGRADE).is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
            // Here a browser says where a request without an origin is from.
            let fine = match one(headers, SEC_FETCH_SITE) {
                Ok(None | Some("none")) => true,
                Ok(Some("same-origin")) => matches!(kind, Host::Own),
                _ => false,
            };
            if socket || (api && !fine) {
                return Err(foreign_origin());
            }
        }
        _ => return Err(foreign_origin()),
    }
    if let Host::Localhost(port) = kind {
        if !api && matches!(*req.method(), Method::GET | Method::HEAD) {
            let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
            return Err(Box::new(Redirect::temporary(&format!("http://127.0.0.1{port}{path}")).into_response()));
        }
    }
    Ok(())
}
