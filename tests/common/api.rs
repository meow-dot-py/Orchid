//! The API with a mock provider: the engine's real load path against
//! `examples/fake_llama_server.rs`, while an in-process mock answers the
//! llama HTTP API.

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use orchid::api::{build_router, AppState};
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{save_config, save_models, AppConfig, ModelProfile, ModelsRegistry};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

// ---- mock llama-server ---------------------------------------------------------

/// One scripted streaming response: either text or a single tool call.
#[derive(Clone)]
pub enum Script {
    ToolCall { name: &'static str, args: Value },
    Text(&'static str),
    /// Answer sent only as reasoning, never closing the think block.
    ReasoningOnly(&'static str),
    DropMidStream,
    Hang,
    /// The same text streamed over and over (a looping model).
    Repeat(&'static str),
    /// This many reasoning tokens, never closing the think block.
    Think(usize),
    /// Text that stops at `max_tokens` (`finish_reason: length`).
    Length(&'static str),
    /// Several tool calls in one round.
    ToolCalls(Vec<(&'static str, Value)>),
    /// The server answers with this HTTP status and body instead of a stream.
    HttpError(u16, &'static str),
    /// Raw `tool_calls` deltas, one chunk each (a provider's own shape).
    RawDeltas(Vec<Value>),
    /// A tool call whose arguments are this raw string (maybe not JSON).
    RawToolCall { name: &'static str, raw: &'static str },
}

#[derive(Clone, Default)]
pub struct Mock {
    pub seen: Arc<Mutex<Vec<Value>>>,
    pub script: Arc<Mutex<VecDeque<Script>>>,
    /// `usage.prompt_tokens` to report (default 100).
    pub prompt_tokens: Arc<Mutex<Option<u64>>>,
}

pub fn sse(v: Value) -> String {
    format!("data: {v}\n\n")
}

pub async fn mock_health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// A stand-in for the Anthropic Messages API (04-inference §1.2): records
/// each request with its auth headers, then streams real-shaped events. With
/// no tool result yet: a signed thinking block and a `calc` call; after it:
/// a text answer. A non-streaming request (title, compaction) gets text.
pub async fn mock_anthropic(AxumState(st): AxumState<Mock>, headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Response {
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    st.seen.lock().unwrap().push(json!({ "anthropic": body.clone(), "x-api-key": h("x-api-key"), "authorization": h("authorization"), "anthropic-version": h("anthropic-version"), "anthropic-beta": h("anthropic-beta") }));
    if body["stream"] != true {
        let resp = json!({ "content": [{ "type": "text", "text": "Anthropic title" }], "stop_reason": "end_turn" });
        return Response::builder().header("Content-Type", "application/json").body(Body::from(resp.to_string())).unwrap();
    }
    let after_tool = body["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| {
        m["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"))
    });
    let ev = |t: &str, v: Value| format!("event: {t}\ndata: {v}\n\n");
    let mut out = vec![ev("message_start", json!({ "type": "message_start", "message": { "id": "msg_1", "usage": { "input_tokens": 50, "cache_read_input_tokens": 40, "cache_creation_input_tokens": 10, "output_tokens": 1 } } }))];
    if after_tool {
        out.push(ev("content_block_start", json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } })));
        out.push(ev("content_block_delta", json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "It is 4." } })));
        out.push(ev("content_block_stop", json!({ "type": "content_block_stop", "index": 0 })));
        out.push(ev("message_delta", json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } })));
    } else {
        out.push(ev("content_block_start", json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "" } })));
        out.push(ev("content_block_delta", json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Add them with calc." } })));
        out.push(ev("content_block_delta", json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "SIG-abc" } })));
        out.push(ev("content_block_stop", json!({ "type": "content_block_stop", "index": 0 })));
        out.push(ev("ping", json!({ "type": "ping" })));
        out.push(ev("content_block_start", json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "toolu_01", "name": "calc", "input": {} } })));
        out.push(ev("content_block_delta", json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{\"expression\": " } })));
        out.push(ev("content_block_delta", json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "\"2+2\"}" } })));
        out.push(ev("content_block_stop", json!({ "type": "content_block_stop", "index": 1 })));
        out.push(ev("message_delta", json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": { "output_tokens": 20 } })));
    }
    out.push(ev("message_stop", json!({ "type": "message_stop" })));
    Response::builder().header("Content-Type", "text/event-stream").body(Body::from(out.concat())).unwrap()
}

pub async fn mock_chat(AxumState(st): AxumState<Mock>, Json(body): Json<Value>) -> Response {
    st.seen.lock().unwrap().push(body.clone());
    // Like Gemini 3: the first call of each step since the last user message
    // needs a signature.
    if body["model"] == "gem" {
        let msgs = body["messages"].as_array().unwrap();
        let start = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
        if msgs[start..].iter().any(|m| m["tool_calls"].is_array() && !m["tool_calls"][0]["extra_content"]["google"]["thought_signature"].is_string()) {
            return Response::builder().status(400).body(Body::from("Function call is missing a thought_signature")).unwrap();
        }
    }
    // Sub-agents (fresh context, own system prompt) answer from their task,
    // independent of the main script: "SLOW" waits 800 ms, "HANG" 30 s,
    // "WRITE" first tries write_file.
    let is_sub = body["messages"][0]["content"].as_str().is_some_and(|s| s.starts_with("You are a sub-agent"));
    if is_sub && body["stream"].as_bool().unwrap_or(false) {
        let raw_task = body["messages"][1]["content"].as_str().unwrap_or("");
        // Strip the prepended `[Day YYYY-MM-DD HH:MM ±HH:MM]\n` wire timestamp
        // when present so scripted echoes stay deterministic.
        let task = raw_task
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("]\n"))
            .map(|(_, body)| body)
            .unwrap_or(raw_task)
            .to_string();
        let after_tool = body["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| m["role"] == "tool");
        let used_tool = body["messages"].as_array().is_some_and(|m| m.iter().any(|x| x["role"] == "tool"));
        let stream = async_stream::stream! {
            if task.contains("HANG") {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            if task.contains("SLOW") {
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            if task.contains("LOOP_READ") {
                let tools_present = body.get("tools").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty());
                if tools_present {
                    yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_r",
                        "function": { "name": "read_file", "arguments": json!({ "path": "files/info.txt", "start_line": 1, "end_line": 5 }).to_string() } }] } }] })));
                } else {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "content": "partial summary after limit" } }] })));
                }
            } else if task.contains("LOOK_AT_IMAGE") && !used_tool {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_v",
                    "function": { "name": "view_image", "arguments": json!({ "path": "files/shot.png" }).to_string() } }] } }] })));
            } else if task.contains("READ_THEN_STALL") {
                if used_tool {
                    yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": "Half of the summary." } }] })));
                    tokio::time::sleep(Duration::from_secs(30)).await;
                } else {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_s",
                        "function": { "name": "read_file", "arguments": json!({ "path": "files/info.txt" }).to_string() } }] } }] })));
                }
            } else if task.contains("COPY_AND_READ") && !after_tool {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [
                    { "index": 0, "id": "sub_r1", "function": { "name": "read_file", "arguments": json!({ "path": "files/info.txt" }).to_string() } },
                    { "index": 1, "id": "sub_c1", "function": { "name": "copy_file", "arguments": json!({ "from": "files/info.txt", "to": "files/info_copy.txt" }).to_string() } }
                ] } }] })));
            } else if let Some(call) = task.strip_prefix("CALL ").filter(|_| !used_tool).and_then(|t| serde_json::from_str::<Value>(t).ok()) {
                // One tool call, given in the task as `{"name", "args"}`.
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_any",
                    "function": { "name": call["name"], "arguments": call["args"].to_string() } }] } }] })));
            } else if let Some(name) = task.strip_prefix("PAR_WRITE ").filter(|_| !after_tool) {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_p",
                    "function": { "name": "write_file", "arguments": json!({ "path": name, "content": "after" }).to_string() } }] } }] })));
            } else if task.contains("RUN_ECHO") && !after_tool {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_e",
                    "function": { "name": "run_command", "arguments": json!({ "command": "echo sub" }).to_string() } }] } }] })));
            } else if task.contains("WRITE") && !after_tool {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "sub_w",
                    "function": { "name": "write_file", "arguments": json!({ "path": "sub.txt", "content": "x" }).to_string() } }] } }] })));
            } else {
                yield Ok(sse(json!({ "choices": [{ "delta": { "content": format!("SUB: {task}") } }] })));
            }
            yield Ok("data: [DONE]\n\n".to_string());
        };
        return Response::builder().header("Content-Type", "text/event-stream").body(Body::from_stream(stream)).unwrap();
    }
    if !body["stream"].as_bool().unwrap_or(false) {
        let resp = json!({ "choices": [{ "message": { "content": "# Mock Summary\n- Verified flow." } }] });
        return Response::builder()
            .header("Content-Type", "application/json")
            .body(Body::from(resp.to_string()))
            .unwrap();
    }
    // Default behaviour: write_file once, then a final answer.
    let has_tool = body["messages"]
        .as_array()
        .map(|m| m.iter().any(|x| x["role"] == "tool"))
        .unwrap_or(false);
    let step = st.script.lock().unwrap().pop_front().unwrap_or(if has_tool {
        Script::Text("All done! **42**")
    } else {
        Script::ToolCall { name: "write_file", args: json!({ "path": "out.txt", "content": "hello orchid" }) }
    });
    if let Script::HttpError(status, body) = step {
        return Response::builder().status(status).header("Content-Type", "application/json").body(Body::from(body)).unwrap();
    }
    let prompt_tokens = st.prompt_tokens.lock().unwrap().unwrap_or(100);
    let stream = async_stream::stream! {
        match step {
            Script::Hang => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                return;
            }
            Script::DropMidStream => {
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": "Partial before drop" } }] })));
                return;
            }
            Script::ToolCall { name, args } => {
                for piece in ["<thi", "nk>Checking ", "files.</thi", "nk>"] {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "content": piece } }] })));
                }
                yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": [{
                    "index": 0, "id": format!("call_{name}"),
                    "function": { "name": name, "arguments": args.to_string() } }] } }] })));
            }
            Script::ReasoningOnly(t) => {
                yield Ok(sse(json!({ "choices": [{ "delta": { "reasoning_content": t } }] })));
            }
            Script::Text(t) => {
                if body["return_progress"] == true {
                    yield Ok(sse(json!({ "choices": [], "prompt_progress": { "total": 120, "cache": 20, "processed": 60, "time_ms": 40 } })));
                }
                yield Ok(sse(json!({ "choices": [{ "delta": { "reasoning_content": "Final check. " } }] })));
                yield Ok(sse(json!({ "choices": [{ "delta": { "content": t } }] })));
            }
            Script::Repeat(t) => {
                for _ in 0..400 {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "content": t } }] })));
                }
            }
            Script::Think(n) => {
                for i in 0..n {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "reasoning_content": format!("idea {i}. ") } }] })));
                }
            }
            Script::ToolCalls(calls) => {
                let tcs: Vec<Value> = calls.iter().enumerate().map(|(i, (name, args))| json!({
                    "index": i, "id": format!("call_{name}_{i}"), "function": { "name": name, "arguments": args.to_string() } })).collect();
                yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": tcs } }] })));
            }
            Script::Length(t) => {
                yield Ok(sse(json!({ "choices": [{ "delta": { "content": t } }] })));
                yield Ok(sse(json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] })));
            }
            Script::RawToolCall { name, raw } => {
                yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": [{
                    "index": 0, "id": format!("call_{name}"), "function": { "name": name, "arguments": raw } }] } }] })));
            }
            Script::RawDeltas(deltas) => {
                for d in deltas {
                    yield Ok(sse(json!({ "choices": [{ "delta": { "role": "assistant", "tool_calls": [d] } }] })));
                }
            }
            Script::HttpError(..) => {}
        }
        yield Ok(sse(json!({ "choices": [], "usage": { "prompt_tokens": prompt_tokens, "completion_tokens": 20,
            "prompt_tokens_details": { "cached_tokens": 80 } }, "timings": { "predicted_per_second": 24.5 } })));
        yield Ok("data: [DONE]\n\n".to_string());
    };
    Response::builder()
        .header("Content-Type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

// ---- harness -------------------------------------------------------------------

pub struct H {
    pub _tmp: TempDir,
    pub base: String,
    pub paths: RuntimePaths,
    pub state: AppState,
    pub mock: Mock,
    pub c: reqwest::Client,
    pub events: Arc<Mutex<Vec<Value>>>,
}

impl H {
    pub async fn new() -> Self {
        Self::with_model(|_| {}).await
    }

    pub async fn with_model(tweak: impl FnOnce(&mut ModelProfile)) -> Self {
        let tmp = TempDir::new().unwrap();
        let mock = Mock::default();
        let llama = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llama_port = llama.local_addr().unwrap().port();
        let router = Router::new()
            .route("/health", get(mock_health))
            .route("/v1/chat/completions", post(mock_chat))
            .route("/v1/messages", post(mock_anthropic))
            .with_state(mock.clone());
        tokio::spawn(async move { axum::serve(llama, router).await.ok() });

        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        save_config(
            &paths,
            AppConfig {
                llama_port,
                llama_server_path: super::fake_llama_exe().to_string_lossy().into_owned(),
                default_model_id: "m".into(),
                ..AppConfig::default()
            },
        )
        .unwrap();
        std::fs::write(paths.home.join("m.gguf"), b"w").unwrap();
        std::fs::write(paths.home.join("mm.gguf"), b"p").unwrap();
        let mut model = ModelProfile {
            id: "m".into(),
            label: "Mock".into(),
            gguf_path: "m.gguf".into(),
            mmproj_path: Some("mm.gguf".into()),
            supports_thinking: true,
            extra_args: super::fake_engine_forward_args(llama_port),
            ..ModelProfile::default()
        };
        tweak(&mut model);
        save_models(&paths, ModelsRegistry { models: vec![model] }).unwrap();

        let mut state = AppState::with_credentials(paths.clone(), orchid::platform::credentials::CredentialStore::new(true));
        state.use_recycle_bin = false;
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", api.local_addr().unwrap());
        let app = build_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(api, app).await.ok() });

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
                    let line = String::from_utf8_lossy(&line);
                    if let Some(rest) = line.trim_end().strip_prefix("data:") {
                        if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
                            sink.lock().unwrap().push(v);
                        }
                    }
                }
            }
        });
        H { _tmp: tmp, base, paths, state, mock, c, events }
    }

    pub fn url(&self, p: &str) -> String {
        format!("{}/api{p}", self.base)
    }

    pub async fn get(&self, p: &str) -> Value {
        self.c.get(self.url(p)).send().await.unwrap().json().await.unwrap()
    }

    pub async fn post(&self, p: &str, body: Value) -> reqwest::Response {
        self.c.post(self.url(p)).json(&body).send().await.unwrap()
    }

    pub async fn new_session(&self, patch: Value) -> String {
        let v: Value = self.post("/sessions", json!({ "patch": patch })).await.json().await.unwrap();
        v["session"]["id"].as_str().unwrap().to_string()
    }

    pub async fn send(&self, sid: &str, text: &str, mentions: Value) -> String {
        let r = self.post(&format!("/sessions/{sid}/turns"), json!({ "text": text, "mentions": mentions })).await;
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap_or_default());
        let v: Value = r.json().await.unwrap();
        v["turn_id"].as_str().unwrap().to_string()
    }

    /// Wait for the first event matching `pred` (seen since `from`).
    pub async fn wait(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        // Generous for slow CI runners; tests that care about speed assert it.
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(v) = self.events.lock().unwrap().iter().find(|e| pred(e)).cloned() {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn finished(&self, turn: &str) -> Value {
        let t = turn.to_string();
        self.wait("turn.finished", move |e| e["type"] == "turn.finished" && e["turn_id"] == t.as_str()).await
    }

    pub async fn approval(&self, turn: &str) -> Value {
        let t = turn.to_string();
        self.wait("approval", move |e| e["type"] == "turn.approval_required" && e["turn_id"] == t.as_str()).await
    }

    pub fn messages_file(&self, sid: &str) -> String {
        let folder = orchid::library::locate(&self.paths, sid).unwrap();
        std::fs::read_to_string(folder.join("messages.jsonl")).unwrap()
    }
}

// ---- chats, cards, hooks ------------------------------------------------------

/// Models `m` (local), `cl` and `cl2` (cloud, two providers) and `pc` (a
/// server on this PC), all answered by the same mock.
pub async fn with_clouds(h: &H) {
    let port = orchid::profile::config::load_config(&h.paths).unwrap().llama_port;
    let mut reg = orchid::profile::config::load_models(&h.paths).unwrap();
    for id in ["cl", "cl2", "pc"] {
        reg.models.push(ModelProfile { id: id.into(), label: id.into(), provider: format!("p-{id}"), remote_model: Some(id.into()), ..ModelProfile::default() });
    }
    save_models(&h.paths, reg).unwrap();
    let provider = |id: &str| json!({ "id": format!("p-{id}"), "kind": "openai", "label": format!("Provider {id}"), "base_url": format!("http://127.0.0.1:{port}/v1"), "on_this_pc": id == "pc" });
    let r = h.c.put(h.url("/providers")).json(&json!({ "providers": [provider("cl"), provider("cl2"), provider("pc")] })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    for id in ["cl", "cl2"] {
        h.c.put(h.url(&format!("/providers/p-{id}/key"))).json(&json!({ "key": "k" })).send().await.unwrap();
    }
    h.c.put(h.url("/config")).json(&json!({ "confirm_cloud": false })).send().await.unwrap();
}

pub const ALL_AUTO: [&str; 7] = ["files_read", "files_write", "shell", "run_python", "agents", "skills", "calc"];

pub async fn chat_with(h: &H, model: &str, project: Option<&std::path::Path>) -> String {
    let perms: serde_json::Map<String, Value> = ALL_AUTO.iter().map(|g| (g.to_string(), json!("auto"))).collect();
    let mut patch = json!({ "permissions": perms, "model": { "model_id": model } });
    if let Some(p) = project {
        patch["workspace"] = json!({ "linked_folder": p.to_string_lossy(), "access": "read_write" });
    }
    h.new_session(patch).await
}

pub fn call(name: &'static str, args: Value) -> Script {
    Script::ToolCall { name, args }
}

/// Run one turn; every approval card gets `answer`. Returns the cards and
/// the finished event.
pub async fn turn_with(h: &H, sid: &str, mentions: Value, script: Vec<Script>, answer: Value) -> (Vec<Value>, Value) {
    h.mock.script.lock().unwrap().extend(script);
    h.mock.script.lock().unwrap().push_back(Script::Text("ok"));
    let t = h.send(sid, "go", mentions).await;
    let mut answered: Vec<Value> = Vec::new();
    let fin = loop {
        let next = h
            .wait("a card or the end", |e| {
                e["turn_id"] == t.as_str() && (e["type"] == "turn.finished" || (e["type"] == "turn.approval_required" && !answered.iter().any(|a: &Value| a["approval_id"] == e["data"]["approval_id"])))
            })
            .await;
        if next["type"] == "turn.finished" {
            break next;
        }
        let r = h.post(&format!("/turns/{t}/approvals/{}", next["data"]["approval_id"].as_str().unwrap()), answer.clone()).await;
        assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
        answered.push(next["data"].clone());
    };
    (answered, fin)
}

pub fn yes() -> Value {
    json!({ "approved": true })
}

pub fn no() -> Value {
    json!({ "approved": false })
}

pub fn hook(name: &str, on: &str, more: Value) -> Value {
    let mut h = json!({ "name": name, "on": on, "folder": "*" });
    for (k, v) in more.as_object().unwrap() {
        h[k] = v.clone();
    }
    h
}

pub async fn put_hooks(h: &H, now: Value) -> (u16, Value) {
    let was = h.get("/hooks").await["hooks"].clone();
    let r = h.c.put(h.url("/hooks")).json(&json!({ "was": was, "now": now })).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

pub async fn set_hooks(h: &H, now: Value) {
    let (status, body) = put_hooks(h, now).await;
    assert_eq!(status, 200, "{body}");
}

/// The requests to the model, without titles and recaps.
pub fn streamed(h: &H) -> Vec<Value> {
    h.mock.seen.lock().unwrap().iter().filter(|b| b["stream"] == true).cloned().collect()
}
