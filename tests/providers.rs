//! Cloud providers end to end (spec 04-inference §1, roadmap Phase 4 gate):
//! a mock OpenAI-compatible provider covers keys, model listing, adding
//! models, the per-session confirmation, a tool round, 401, 429 and Offline.

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use orchid::api::{build_router, AppState};
use orchid::platform::credentials::CredentialStore;
use orchid::platform::paths::RuntimePaths;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct Cloud {
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    flaky_left: Arc<std::sync::atomic::AtomicUsize>,
}

fn sse(v: Value) -> String {
    format!("data: {v}\n\n")
}

fn auth_of(h: &HeaderMap) -> String {
    h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
}

fn refuse(auth: &str) -> Option<Response> {
    match auth {
        "Bearer good" => None,
        "Bearer broke" => Some((StatusCode::TOO_MANY_REQUESTS, "quota exceeded").into_response()),
        _ => Some((StatusCode::UNAUTHORIZED, "bad key").into_response()),
    }
}

async fn models(headers: HeaderMap) -> Response {
    if let Some(r) = refuse(&auth_of(&headers)) {
        return r;
    }
    Json(json!({ "data": [
        { "id": "models/gemini-x", "context_length": 1048576, "max_output_tokens": 65536, "architecture": { "input_modalities": ["text", "image"] }, "supports_thinking": true, "supported_effort_levels": ["off", "low", "med", "high"] },
        { "id": "gemini-y", "architecture": { "input_modalities": ["text"] } },
        { "id": "nvidia-vlm", "context_window": 262144, "model_type": "vlm", "supports_thinking": true }
    ] })).into_response()
}

async fn chat(AxumState(st): AxumState<Cloud>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let auth = auth_of(&headers);
    st.seen.lock().unwrap().push((auth.clone(), body.clone()));
    if let Some(r) = refuse(&auth) {
        return r;
    }
    if st.flaky_left.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
        return Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header("Retry-After", "0")
            .body(Body::from("rate limit slow down"))
            .unwrap();
    }
    if body["stream"] == false {
        return Json(json!({ "choices": [{ "message": { "content": "Short recap." } }] })).into_response();
    }
    let has_tool = body["messages"].as_array().is_some_and(|m| m.iter().any(|x| x["role"] == "tool"));
    let stream = async_stream::stream! {
        if has_tool {
            yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": "It is 42." } }] })));
        } else {
            yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "c1",
                "function": { "name": "calc", "arguments": "{\"expression\":\"6*7\"}" } }] } }] })));
        }
        yield Ok(sse(json!({ "choices": [], "usage": { "prompt_tokens": 30, "completion_tokens": 5 } })));
        yield Ok("data: [DONE]\n\n".to_string());
    };
    Response::builder().header("Content-Type", "text/event-stream").body(Body::from_stream(stream)).unwrap()
}

/// A server on this PC (decision 0032): answers only when no key is sent.
async fn pc_models(headers: HeaderMap) -> Response {
    if !auth_of(&headers).is_empty() {
        return (StatusCode::BAD_REQUEST, "no key expected").into_response();
    }
    Json(json!({ "data": [{ "id": "pc-model" }] })).into_response()
}

async fn pc_chat(st: AxumState<Cloud>, headers: HeaderMap, body: Json<Value>) -> Response {
    if !auth_of(&headers).is_empty() {
        return (StatusCode::BAD_REQUEST, "no key expected").into_response();
    }
    let mut h = HeaderMap::new();
    h.insert("authorization", "Bearer good".parse().unwrap());
    chat(st, h, body).await
}

struct H {
    _tmp: tempfile::TempDir,
    base: String,
    cloud_base: String,
    paths: RuntimePaths,
    cloud: Cloud,
    c: reqwest::Client,
    events: Arc<Mutex<Vec<Value>>>,
}

impl H {
    async fn new() -> Self {
        let cloud = Cloud::default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cloud_base = format!("http://{}/v1beta/openai", l.local_addr().unwrap());
        let r = Router::new()
            .route("/v1beta/openai/models", get(models))
            .route("/v1beta/openai/chat/completions", post(chat))
            .route("/pc/v1/models", get(pc_models))
            .route("/pc/v1/chat/completions", post(pc_chat))
            .with_state(cloud.clone());
        tokio::spawn(async move { axum::serve(l, r).await.ok() });

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let mut state = AppState::with_credentials(paths.clone(), CredentialStore::new(true));
        state.use_recycle_bin = false;
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", api.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(api, build_router(state).into_make_service_with_connect_info::<SocketAddr>()).await.ok() });

        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let resp = c.get(format!("{base}/api/events?since=0")).send().await.unwrap();
        let sink = events.clone();
        tokio::spawn(async move {
            let mut s = resp.bytes_stream();
            let mut buf = Vec::new();
            while let Some(Ok(chunk)) = s.next().await {
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    if let Some(rest) = String::from_utf8_lossy(&line).trim_end().strip_prefix("data:") {
                        if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
                            sink.lock().unwrap().push(v);
                        }
                    }
                }
            }
        });
        H { _tmp: tmp, base, cloud_base, paths, cloud, c, events }
    }

    fn url(&self, p: &str) -> String {
        format!("{}/api{p}", self.base)
    }
    async fn send(&self, method: reqwest::Method, p: &str, body: Value) -> (u16, Value) {
        let r = self.c.request(method, self.url(p)).json(&body).send().await.unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }
    async fn post(&self, p: &str, body: Value) -> (u16, Value) {
        self.send(reqwest::Method::POST, p, body).await
    }
    async fn put(&self, p: &str, body: Value) -> (u16, Value) {
        self.send(reqwest::Method::PUT, p, body).await
    }
    async fn finished(&self, turn: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(v) = self.events.lock().unwrap().iter().find(|e| e["type"] == "turn.finished" && e["turn_id"] == turn).cloned() {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for turn {turn}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    async fn turn(&self, sid: &str) -> Value {
        let (st, v) = self.post(&format!("/sessions/{sid}/turns"), json!({ "text": "what is 6*7?", "mentions": [] })).await;
        assert_eq!(st, 202, "{v}");
        self.finished(v["turn_id"].as_str().unwrap()).await
    }
}

#[tokio::test]
async fn test_cloud_provider_flow() {
    let h = H::new().await;

    // Providers: config without the key, then the key in the store only.
    let (st, v) = h.put("/providers", json!({ "providers": [{ "id": "gem", "kind": "gemini", "label": "Gem", "base_url": h.cloud_base }] })).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["providers"][0]["has_key"], false);
    assert!(v["presets"].as_array().unwrap().iter().any(|p| p["kind"] == "gemini"), "presets come from defaults");
    let (st, v) = h.post("/providers/gem/models/fetch", json!({})).await;
    assert_eq!(st, 502);
    assert_eq!(v["error"]["code"], "no_key");
    let (st, _) = h.put("/providers/gem/key", json!({ "key": "good" })).await;
    assert_eq!(st, 200);
    let on_disk = std::fs::read_to_string(h.paths.providers_path()).unwrap();
    assert!(!on_disk.contains("good"), "keys never reach providers.json");
    let (_, v) = h.post("/providers/gem/test", json!({})).await;
    assert_eq!(v["ok"], true, "{v}");

    // Models: fetched ids (prefix stripped), then added by hand with dedupe.
    let (_, v) = h.post("/providers/gem/models/fetch", json!({})).await;
    assert_eq!(v["models"], json!(["gemini-x", "gemini-y", "nvidia-vlm"]));
    assert_eq!(v["contexts"], json!({ "gemini-x": 1048576, "nvidia-vlm": 262144 }), "reported context sizes come along");
    assert_eq!(v["max_outputs"], json!({ "gemini-x": 65536 }));
    // Image input, when the provider reports it (04-inference §2.4) or model_type == "vlm".
    assert_eq!(v["vision"], json!({ "gemini-x": true, "gemini-y": false, "nvidia-vlm": true }));
    assert_eq!(v["thinking"], json!({ "gemini-x": true, "nvidia-vlm": true }));
    assert_eq!(v["effort_levels"], json!({ "gemini-x": ["off", "low", "med", "high"] }));
    let (contexts, max_outputs, vision, thinking, effort_levels) = (
        v["contexts"].clone(),
        v["max_outputs"].clone(),
        v["vision"].clone(),
        v["thinking"].clone(),
        v["effort_levels"].clone(),
    );
    let (_, v) = h.post("/providers/gem/models", json!({
        "remote_models": ["gemini-x", "gemini-x", " "],
        "contexts": contexts,
        "max_outputs": max_outputs,
        "vision": vision,
        "thinking": thinking,
        "effort_levels": effort_levels,
    })).await;
    assert_eq!(v["added"], json!(["gem-gemini-x"]));
    let added = v["models"].as_array().unwrap().iter().find(|m| m["id"] == "gem-gemini-x").unwrap().clone();
    assert_eq!(added["default_ctx"], 1048576);
    assert_eq!(added["max_output"], 65536);
    assert_eq!(added["vision"], true);
    assert_eq!(added["effort_levels"], json!(["off", "low", "med", "high"]));

    // A cloud session asks for confirmation first, then never touches the
    // local engine.
    let (_, v) = h.post("/sessions", json!({ "model_id": "gem-gemini-x", "ctx": 1048576 })).await;
    let sid = v["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["session"]["model"]["provider"], "gem");
    let (_, list) = h.send(reqwest::Method::GET, "/sessions", json!(null)).await;
    assert_eq!(list["sessions"][0]["cloud"], true);
    let (st, v) = h.post(&format!("/sessions/{sid}/turns"), json!({ "text": "hi", "mentions": [] })).await;
    assert_eq!(st, 409);
    assert_eq!(v["error"]["code"], "cloud_confirm_required");
    assert_eq!(v["error"]["message"], "Gem");
    h.send(reqwest::Method::PATCH, &format!("/sessions/{sid}"), json!({ "cloud_confirmed": true })).await;

    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["stop_reason"], "done", "{fin}");
    let rounds = fin["data"]["message"]["rounds"].as_array().unwrap();
    assert_eq!(rounds[0]["tool_calls"][0]["name"], "calc");
    assert_eq!(rounds[0]["tool_calls"][0]["output"], "42");
    assert_eq!(rounds[1]["content"], "It is 42.");
    assert_eq!(fin["data"]["message"]["model"]["provider"], "gem");
    let (auth, body) = h.cloud.seen.lock().unwrap()[0].clone();
    assert_eq!(auth, "Bearer good");
    assert_eq!(body["model"], "gemini-x", "the provider's own model name");
    for local_only in ["dry_multiplier", "top_k", "min_p", "thinking_budget_tokens", "return_progress", "chat_template_kwargs", "_thinking_enabled"] {
        assert!(body.get(local_only).is_none(), "{local_only} must not be sent to non-Anthropic cloud: {body}");
    }
    assert_eq!(body["max_tokens"], 65536, "reported max_output applies when present");
    // A thinking model's effort goes as the standard field (med → "medium").
    let added_model = h.send(reqwest::Method::GET, "/models", json!(null)).await.1["models"].as_array().unwrap().iter().find(|m| m["id"] == "gem-gemini-x").cloned().unwrap();
    if added_model["supports_thinking"] == true {
        assert_eq!(body["reasoning_effort"], "medium", "{body}");
    }
    let (_, eng) = h.send(reqwest::Method::GET, "/engine", json!(null)).await;
    assert_eq!(eng["state"], "idle", "a cloud turn never loads the local engine");

    // Settings → General can turn the confirmation off (decision 0027): a
    // fresh cloud chat then sends straight away; back on, it asks again.
    h.put("/config", json!({ "confirm_cloud": false })).await;
    let (_, v) = h.post("/sessions", json!({ "model_id": "gem-gemini-x" })).await;
    let sid2 = v["session"]["id"].as_str().unwrap().to_string();
    let (st, v) = h.post(&format!("/sessions/{sid2}/turns"), json!({ "text": "hi", "mentions": [] })).await;
    assert_eq!(st, 202, "{v}");
    h.finished(v["turn_id"].as_str().unwrap()).await;
    h.put("/config", json!({ "confirm_cloud": true })).await;
    let (_, v) = h.post("/sessions", json!({ "model_id": "gem-gemini-x" })).await;
    let sid3 = v["session"]["id"].as_str().unwrap().to_string();
    let (st, _) = h.post(&format!("/sessions/{sid3}/turns"), json!({ "text": "hi", "mentions": [] })).await;
    assert_eq!(st, 409);

    // Rejected key and used-up quota are coded, recoverable errors.
    h.put("/providers/gem/key", json!({ "key": "bad" })).await;
    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["stop_reason"], "error");
    assert_eq!(fin["data"]["error_code"], "auth");
    h.put("/providers/gem/key", json!({ "key": "broke" })).await;
    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["error_code"], "quota");

    // Offline blocks cloud turns before they start.
    h.put("/config", json!({ "offline": true })).await;
    let (st, v) = h.post(&format!("/sessions/{sid}/turns"), json!({ "text": "hi", "mentions": [] })).await;
    assert_eq!(st, 409);
    assert_eq!(v["error"]["code"], "offline");
    h.put("/config", json!({ "offline": false })).await;

    // Removing a provider removes its key.
    h.put("/providers", json!({ "providers": [] })).await;
    let (_, v) = h.put("/providers", json!({ "providers": [{ "id": "gem", "kind": "gemini", "label": "Gem", "base_url": h.cloud_base }] })).await;
    assert_eq!(v["providers"][0]["has_key"], false);
}

/// Phase 7.8 gate (04-inference §1.3, decision 0032): a provider that runs
/// on this PC needs no key, works with Offline on, asks no confirmation, is
/// refused on a non-loopback URL, and Detect finds it.
#[tokio::test]
async fn test_provider_on_this_pc() {
    let h = H::new().await;
    let pc_base = h.cloud_base.replace("/v1beta/openai", "/pc/v1");

    // Only a loopback address can be "on this PC".
    let (st, v) = h
        .put("/providers", json!({ "providers": [{ "id": "far", "kind": "openai", "label": "Far", "base_url": "https://api.example.com/v1", "on_this_pc": true }] }))
        .await;
    assert_eq!(st, 400, "{v}");
    for url in ["http://localhost:1234/v1", "http://[::1]:1234/v1", "http://127.0.0.2:1/v1"] {
        let (st, v) = h.put("/providers", json!({ "providers": [{ "id": "near", "kind": "openai", "label": "Near", "base_url": url, "on_this_pc": true }] })).await;
        assert_eq!(st, 200, "{url}: {v}");
    }

    let (st, v) = h.put("/providers", json!({ "providers": [{ "id": "pc", "kind": "openai", "label": "PC Box", "base_url": pc_base, "on_this_pc": true }] })).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["providers"][0]["on_this_pc"], true);
    assert_eq!(v["providers"][0]["has_key"], false);

    // No key: test and fetch still work (and send none).
    let (_, v) = h.post("/providers/pc/test", json!({})).await;
    assert_eq!(v["ok"], true, "{v}");
    let (st, v) = h.post("/providers/pc/models", json!({ "remote_models": ["pc-model"] })).await;
    assert_eq!(st, 200, "{v}");
    let model_id = v["added"][0].as_str().unwrap().to_string();

    // Offline on: the provider still answers, with no confirmation asked.
    let (st, v) = h.put("/config", json!({ "offline": true, "confirm_cloud": true })).await;
    assert_eq!(st, 200, "{v}");
    let (_, created) = h.post("/sessions", json!({ "title": "pc chat", "model_id": model_id })).await;
    let sid = created["session"]["id"].as_str().unwrap().to_string();
    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["stop_reason"], "done", "{fin}");
    // (pc_chat answers 400 when a key is sent, so "done" also proves none was.)
    let pc_body = h.cloud.seen.lock().unwrap().first().expect("a request").1.clone();
    assert!(pc_body.get("max_tokens").is_none(), "Auto max_tokens omitted when model has no max_output: {pc_body}");
    assert!(pc_body.get("_thinking_enabled").is_none(), "private marker stripped on non-Anthropic providers: {pc_body}");

    // Unmarked, the same address is treated as a cloud provider again.
    let (st, _) = h.put("/providers", json!({ "providers": [{ "id": "pc", "kind": "openai", "label": "PC Box", "base_url": pc_base }] })).await;
    assert_eq!(st, 200);
    let (st, v) = h.post(&format!("/sessions/{sid}/turns"), json!({ "text": "again", "mentions": [] })).await;
    assert_eq!(st, 409, "{v}");
    assert_eq!(v["error"]["code"], "offline");

    // Detect: a Profile copy of local-servers.json points at the mock; the
    // provider with that URL shows as added.
    let port: u16 = url::Url::parse(&pc_base).unwrap().port().unwrap();
    std::fs::write(
        h.paths.profile_dir().join("local-servers.json"),
        json!({ "servers": [{ "label": "Mock server", "port": port, "path": "/pc/v1" }, { "label": "Nobody", "port": 1, "path": "/v1" }] }).to_string(),
    )
    .unwrap();
    let (st, v) = h.post("/providers/detect", json!({})).await;
    assert_eq!(st, 200, "{v}");
    let servers = v["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1, "{v}");
    assert_eq!(servers[0]["label"], "Mock server");
    assert_eq!(servers[0]["models"], 1);
    assert_eq!(servers[0]["added"], true);
}

#[tokio::test]
async fn test_provider_retry_end_to_end_and_config_ranges() {
    let h = H::new().await;

    // Settings → Agent exposes the new provider retry/timeout ranges and validates them.
    let (st, info) = h.send(reqwest::Method::GET, "/config/agent", json!(null)).await;
    assert_eq!(st, 200);
    let ranges = info["ranges"].as_array().unwrap();
    for field in [
        "limits.provider_retries",
        "limits.provider_retry_max_wait_s",
        "limits.stream_idle_timeout_s",
        "limits.stream_idle_timeout_on_pc_s",
    ] {
        assert!(ranges.iter().any(|r| r["field"] == field), "missing range for {field}");
    }
    let (st, _) = h.put("/config", json!({ "limits": { "provider_retries": 99 } })).await;
    assert_eq!(st, 400);
    let (st, _) = h.put("/config", json!({ "limits": { "stream_idle_timeout_s": 5 } })).await;
    assert_eq!(st, 400);
    let (st, _) = h.put("/config", json!({ "limits": { "provider_retries": 0, "stream_idle_timeout_s": 0 } })).await;
    assert_eq!(st, 200);

    // Re-enable retries with fast base delay and verify a transient 429 recovers end-to-end.
    let (st, _) = h.put("/config", json!({ "confirm_cloud": false, "limits": { "provider_retries": 2, "provider_retry_base_s": 0, "stream_idle_timeout_s": 120 } })).await;
    assert_eq!(st, 200);
    h.put("/providers", json!({ "providers": [{ "id": "gem", "kind": "gemini", "label": "Gem", "base_url": h.cloud_base }] })).await;
    h.put("/providers/gem/key", json!({ "key": "good" })).await;
    let (_, v) = h.post("/providers/gem/models", json!({ "remote_models": ["gemini-x"] })).await;
    let model_id = v["added"][0].as_str().unwrap().to_string();
    let (_, s) = h.post("/sessions", json!({ "model_id": model_id })).await;
    let sid = s["session"]["id"].as_str().unwrap().to_string();

    h.cloud.flaky_left.store(1, std::sync::atomic::Ordering::SeqCst);
    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["stop_reason"], "done", "{fin}");
    let notices: Vec<_> = h.events.lock().unwrap().iter()
        .filter(|e| e["type"] == "turn.notice" && e["data"]["code"] == "provider_retry")
        .cloned()
        .collect();
    assert_eq!(notices.len(), 1, "expected 1 retry notice: {notices:?}");
}

#[tokio::test]
async fn test_strict_cloud_family_omits_samplers_in_turns_and_helpers() {
    let h = H::new().await;
    h.put("/config", json!({ "confirm_cloud": false })).await;
    h.put("/providers", json!({ "providers": [{ "id": "ms", "kind": "openai", "label": "Moonshot", "base_url": h.cloud_base }] })).await;
    h.put("/providers/ms/key", json!({ "key": "good" })).await;
    let (_, v) = h.post("/providers/ms/models", json!({ "remote_models": ["moonshotai/kimi-k3.1-pro"] })).await;
    let model_id = v["added"][0].as_str().unwrap().to_string();
    let (_, s) = h.post("/sessions", json!({ "title": "kimi test", "model_id": model_id })).await;
    let sid = s["session"]["id"].as_str().unwrap().to_string();

    // Main turn omits temperature & top_p.
    let fin = h.turn(&sid).await;
    assert_eq!(fin["data"]["stop_reason"], "done", "{fin}");
    // Non-streaming helper call (recap/refresh) also omits temperature and resolves lowest effort (`low`).
    let (st, recap) = h.post(&format!("/sessions/{sid}/recap/refresh"), json!({})).await;
    assert_eq!(st, 200, "{recap}");

    let seen = h.cloud.seen.lock().unwrap();
    let turn_req = seen.iter().find(|(_, b)| b["stream"] == true).expect("turn request");
    assert!(turn_req.1.get("temperature").is_none(), "kimi-k3 turn must omit temperature: {}", turn_req.1);
    assert!(turn_req.1.get("top_p").is_none(), "kimi-k3 turn must omit top_p: {}", turn_req.1);

    let helper_req = seen.iter().find(|(_, b)| b["stream"] == false).expect("helper request");
    assert!(helper_req.1.get("temperature").is_none(), "kimi-k3 helper must omit temperature: {}", helper_req.1);
    assert_eq!(helper_req.1["reasoning_effort"], "low", "kimi-k3 helper resolves lowest effort: {}", helper_req.1);
}
