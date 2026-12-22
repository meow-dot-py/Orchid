//! Test fixture for the Playwright UI tests (`frontend/tests/e2e`): runs the
//! real Orchid API + embedded UI on a temp Home, with a scripted, slow mock
//! llama-server, so UI flows can be tested without a model or GPU.
//!
//! Usage: `cargo run --example e2e_server -- <port>`
//!
//! `ORCHID_E2E_DEMO=1` turns it into the README screenshot set
//! (`frontend/tests/screens`): realistic model names, and a prompt containing
//! "landing page" plays a whole agent turn (tasks, a written HTML file, a
//! Markdown summary).
//!
//! The same executable doubles as the fake engine child process: when the
//! engine spawns it with llama-server arguments it just stays alive.
//! Never shipped.

use axum::body::Body;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use orchid::api::{build_router, AppState};
use orchid::inference::providers::{save_providers, ProviderConfig, ProvidersFile};
use orchid::platform::credentials::CredentialStore;
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{save_config, save_models, AppConfig, ModelProfile, ModelsRegistry};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;

fn sse(v: Value) -> String {
    format!("data: {v}\n\n")
}

fn demo() -> bool {
    std::env::var("ORCHID_E2E_DEMO").is_ok_and(|v| v == "1")
}

const DEMO_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Fern & Crumb</title>
<style>
  body { margin: 0; font-family: Georgia, serif; background: #fbf7f0; color: #2b2118; }
  header { padding: 72px 8vw 56px; background: linear-gradient(135deg, #f4e3c8, #fbf7f0); }
  h1 { font-size: 56px; margin: 0 0 12px; letter-spacing: -1px; }
  p.lead { font-size: 20px; max-width: 34em; color: #5b4636; }
  a.cta { display: inline-block; margin-top: 18px; padding: 12px 22px; border-radius: 999px; background: #3b6e4f; color: #fff; text-decoration: none; font-family: system-ui, sans-serif; }
  section { display: grid; grid-template-columns: repeat(3, 1fr); gap: 20px; padding: 40px 8vw; }
  .card { background: #fff; border-radius: 16px; padding: 22px; box-shadow: 0 6px 24px rgba(60, 40, 20, .08); }
  .card h3 { margin: 0 0 6px; }
  .card span { color: #8a6d52; font-family: system-ui, sans-serif; font-size: 14px; }
</style>
</head>
<body>
<header>
  <h1>Fern &amp; Crumb</h1>
  <p class="lead">Sourdough, cardamom buns and slow mornings. Baked before sunrise, gone by noon.</p>
  <a class="cta" href="#menu">See today's bakes</a>
</header>
<section id="menu">
  <div class="card"><h3>Country loaf</h3><span>48-hour sourdough · $9</span></div>
  <div class="card"><h3>Cardamom knots</h3><span>brown butter glaze · $4</span></div>
  <div class="card"><h3>Rye &amp; fig</h3><span>dark rye, toasted walnuts · $11</span></div>
</section>
</body>
</html>
"##;

const DEMO_SUMMARY: &str = "Done! I built a one-page site for **Fern & Crumb** in `files/index.html`:\n\n\
- a warm hero with the tagline and a *See today's bakes* button\n\
- a three-card menu that wraps on small screens\n\
- no dependencies: plain HTML and one `<style>` block\n\n\
The palette lives in a few lines, so it's easy to tweak:\n\n\
```css\nbody   { background: #fbf7f0; color: #2b2118; }\na.cta  { background: #3b6e4f; }\n.card  { border-radius: 16px; }\n```\n\n\
Open it in the **Files** panel to preview it, or ask me to add an order form.";

/// The README demo turn: tasks, then the file, then tasks done, then a summary.
fn demo_turn(tools_done: usize) -> Response {
    let thinking = [
        "The user wants a landing page for a small bakery. ",
        "Plan: list the steps, write one self-contained HTML file, ",
        "keep it warm and simple, then summarise.",
    ];
    let call = |id: &str, name: &str, args: Value| json!({ "index": 0, "id": id, "function": { "name": name, "arguments": args.to_string() } });
    let tasks = |s: [&str; 3]| json!({ "items": [
        { "text": "Sketch the sections", "status": s[0] },
        { "text": "Write files/index.html", "status": s[1] },
        { "text": "Check the layout", "status": s[2] } ] });
    let step = match tools_done {
        0 => Some(call("d_tasks", "update_tasks", tasks(["done", "in_progress", "pending"]))),
        1 => Some(call("d_write", "write_file", json!({ "path": "index.html", "content": DEMO_HTML }))),
        2 => Some(call("d_done", "update_tasks", tasks(["done", "done", "done"]))),
        _ => None,
    };
    let stream = async_stream::stream! {
        if tools_done == 0 {
            for piece in thinking {
                tokio::time::sleep(Duration::from_millis(700)).await;
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "reasoning_content": piece } }] })));
            }
        }
        match step {
            Some(tc) => yield Ok(sse(json!({ "choices": [{ "delta": { "tool_calls": [tc] } }] }))),
            None => {
                for word in DEMO_SUMMARY.split_inclusive(' ') {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    yield Ok(sse(json!({ "choices": [{ "delta": { "content": word } }] })));
                }
            }
        }
        yield Ok(sse(json!({ "choices": [], "usage": { "prompt_tokens": 2310, "completion_tokens": 412, "prompt_tokens_details": { "cached_tokens": 1890 } },
            "timings": { "predicted_per_second": 22.6, "prompt_per_second": 228.0 } })));
        yield Ok("data: [DONE]\n\n".to_string());
    };
    Response::builder().header("Content-Type", "text/event-stream").body(Body::from_stream(stream)).unwrap()
}

/// Streams thinking for ~3 s, then an answer that echoes the user's text, so
/// tests can act mid-turn and tell turns apart.
/// The message as typed: without the `[Day YYYY-MM-DD HH:MM ±HH:MM]` line
/// Orchid puts before each one (decision 0041).
fn without_stamps(text: &str) -> String {
    let stamp = regex::Regex::new(r"(?m)^\[\w{3} \d{4}-\d{2}-\d{2} \d{2}:\d{2} [+-]\d{2}:\d{2}\]\n").expect("valid regex");
    stamp.replace_all(text, "").into_owned()
}

async fn mock_chat(Json(body): Json<Value>) -> Response {
    if !body["stream"].as_bool().unwrap_or(false) {
        let title = if demo() { "Bakery landing page" } else { "E2E Title" };
        let resp = json!({ "choices": [{ "message": { "content": title } }] });
        return Response::builder()
            .header("Content-Type", "application/json")
            .body(Body::from(resp.to_string()))
            .unwrap();
    }
    let last_user = body["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .map(without_stamps)
        .unwrap_or_default();
    // The README demo turn (ORCHID_E2E_DEMO=1).
    if demo() && body["messages"].as_array().is_some_and(|m| m.iter().any(|x| x["role"] == "user" && x["content"].as_str().is_some_and(|c| c.contains("landing page")))) {
        let done = body["messages"].as_array().map(|m| m.iter().filter(|x| x["role"] == "tool").count()).unwrap_or(0);
        return demo_turn(done);
    }
    // "TOOBIG": the prompt doesn't fit this model's context, as llama-server
    // reports it, until the chat has been compacted (Phase 7.7).
    let compacted = body["messages"][0]["content"].as_str().is_some_and(|s| s.contains("<earlier_conversation>"));
    if last_user.contains("TOOBIG") && !compacted {
        let err = json!({ "error": { "code": 400, "type": "exceed_context_size_error", "message": "the request exceeds the available context size, try increasing it", "n_prompt_tokens": 30123, "n_ctx": 16384 } });
        return Response::builder().status(400).header("Content-Type", "application/json").body(Body::from(err.to_string())).unwrap();
    }
    // A sub-agent (its own system prompt) answers from its task.
    if body["messages"][0]["content"].as_str().is_some_and(|s| s.starts_with("You are a sub-agent")) {
        let task = without_stamps(body["messages"][1]["content"].as_str().unwrap_or(""));
        let stream = async_stream::stream! {
            tokio::time::sleep(Duration::from_millis(400)).await;
            yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": format!("Sub answer to: {task}") } }] })));
            yield Ok("data: [DONE]\n\n".to_string());
        };
        return Response::builder().header("Content-Type", "text/event-stream").body(Body::from_stream(stream)).unwrap();
    }
    // "WRITE" / "TASKS" in the message: one tool call first (write_file to
    // files/note.txt, or update_tasks), then a short answer once the tool
    // result is in.
    let after_tool = body["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| m["role"] == "tool");
    // "REVIEWME": write a file, then hand the real diff to a sub-agent.
    let tools_since = body["messages"].as_array().map_or(0, |m| m.iter().rev().take_while(|x| x["role"] != "user").filter(|x| x["role"] == "tool").count());
    let tool_call = if last_user.contains("REVIEWME") && tools_since < 2 {
        let (name, args) = match tools_since {
            0 => ("write_file", json!({ "path": "reviewed.txt", "content": "one\ntwo\n" })),
            _ => ("delegate", json!({ "model_id": "e2e", "task": "Find what is wrong.", "changes": "turn" })),
        };
        Some(json!({ "index": 0, "id": format!("c_review_{tools_since}"), "function": { "name": name, "arguments": args.to_string() } }))
    } else if after_tool {
        None
    } else if last_user.contains("WRITE") {
        Some(json!({ "index": 0, "id": "c_write", "function": { "name": "write_file",
            "arguments": json!({ "path": "note.txt", "content": "written by the model\n" }).to_string() } }))
    } else if last_user.contains("DELEGATE") {
        Some(json!({ "index": 0, "id": "c_delegate", "function": { "name": "delegate",
            "arguments": json!({ "model_id": "e2e", "task": "List three orchid colors." }).to_string() } }))
    } else if last_user.contains("INSTALLER") {
        // A command the card flags as an install (05-agent §5); declined in the test.
        Some(json!({ "index": 0, "id": "c_install", "function": { "name": "run_command",
            "arguments": json!({ "command": "winget install Example.Tool" }).to_string() } }))
    } else if last_user.contains("ALLOWME") {
        // A plain command for Always allow (05-agent §5, Phase 8.2).
        Some(json!({ "index": 0, "id": "c_allow", "function": { "name": "run_command",
            "arguments": json!({ "command": "git version" }).to_string() } }))
    } else if last_user.contains("ASKME") {
        // A question card (05-agent §16).
        Some(json!({ "index": 0, "id": "c_ask", "function": { "name": "ask_user",
            "arguments": json!({ "questions": [
                { "question": "Which framework?", "header": "Framework", "options": [{ "label": "Axum", "description": "Rust" }, { "label": "FastAPI" }] },
                { "question": "Which extras?", "header": "Extras", "options": [{ "label": "Auth" }, { "label": "Logs" }], "multi_select": true }
            ] }).to_string() } }))
    } else if last_user.contains("TASKS") {
        Some(json!({ "index": 0, "id": "c_tasks", "function": { "name": "update_tasks",
            "arguments": json!({ "items": [ { "text": "Plan the work", "status": "done" },
                                            { "text": "Do the work", "status": "in_progress" } ] }).to_string() } }))
    } else {
        None
    };
    if tool_call.is_some() || after_tool {
        let stream = async_stream::stream! {
            match tool_call {
                Some(tc) => yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "tool_calls": [tc] } }] }))),
                // The answer to a question card is repeated, so the test sees it.
                None => {
                    let result = body["messages"].as_array().and_then(|m| m.last()).and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
                    let text = if result.starts_with("The user") { format!("Noted. {}", result.replace('\n', " | ")) } else { "Tool step finished.".to_string() };
                    yield Ok(sse(json!({ "choices": [{ "delta": { "content": text } }] })))
                }
            }
            yield Ok("data: [DONE]\n\n".to_string());
        };
        return Response::builder()
            .header("Content-Type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    // "LOOP" in the message makes the model repeat itself, unless the request
    // carries the anti-repetition of a retry (DRY runs only then, decision 0022).
    let retrying = body["dry_multiplier"].as_f64().unwrap_or(0.0) > 0.0;
    if last_user.contains("LOOP") && !retrying {
        let stream = async_stream::stream! {
            for _ in 0..300 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": "Hi is a greeting. " } }] })));
            }
            yield Ok("data: [DONE]\n\n".to_string());
        };
        return Response::builder()
            .header("Content-Type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    let stream = async_stream::stream! {
        for i in 0..10 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "reasoning_content": format!("step {i}. ") } }] })));
        }
        // "SLOWTYPE" stretches the writing phase so tests can watch it.
        let pause = if last_user.contains("SLOWTYPE") { 250 } else { 60 };
        let filler = if last_user.contains("SLOWTYPE") { " and some more words to write slowly" } else { "" };
        for word in format!("Answer to: {last_user}{filler}").split_inclusive(' ') {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            yield Ok(sse(json!({ "choices": [{ "delta": { "content": word } }] })));
        }
        yield Ok(sse(json!({ "choices": [], "usage": { "prompt_tokens": 50, "completion_tokens": 10 },
            "timings": { "predicted_per_second": 22.6, "prompt_per_second": 228.0 } })));
        yield Ok("data: [DONE]\n\n".to_string());
    };
    Response::builder()
        .header("Content-Type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// A mock OpenAI-compatible cloud provider: only the key `good` works.
/// A server on this PC: no key is sent, and none is needed.
async fn pcbox_chat(headers: axum::http::HeaderMap, body: Json<Value>) -> Response {
    if headers.contains_key("authorization") {
        return Response::builder().status(400).body(Body::from("no key expected")).unwrap();
    }
    let mut h = axum::http::HeaderMap::new();
    h.insert("authorization", "Bearer good".parse().unwrap());
    cloud_chat(h, body).await
}

async fn cloud_chat(headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer good") {
        return Response::builder().status(401).body(Body::from("bad key")).unwrap();
    }
    let last_user = body["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .map(without_stamps)
        .unwrap_or_default();
    // "PRIVATE" opens a file named like a secret (05-agent §5.1).
    if last_user.contains("PRIVATE") && body["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| m["role"] != "tool") {
        let call = json!({ "index": 0, "id": "c_private", "function": { "name": "read_file", "arguments": json!({ "path": "files/.env" }).to_string() } });
        let events = [sse(json!({ "choices": [{ "delta": { "tool_calls": [call] } }] })), "data: [DONE]\n\n".to_string()];
        return Response::builder().header("Content-Type", "text/event-stream").body(Body::from(events.concat())).unwrap();
    }
    // "CALLTOOL <name> <JSON>": that very call, for tools of MCP servers.
    if let Some((name, args)) = last_user.split_once("CALLTOOL ").and_then(|(_, c)| c.trim().split_once(' ')) {
        if body["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| m["role"] != "tool") {
            let call = json!({ "index": 0, "id": "c_named", "function": { "name": name, "arguments": args } });
            let events = [sse(json!({ "choices": [{ "delta": { "tool_calls": [call] } }] })), "data: [DONE]\n\n".to_string()];
            return Response::builder().header("Content-Type", "text/event-stream").body(Body::from(events.concat())).unwrap();
        }
    }
    let text = format!("Cloud answer to: {last_user}");
    // "CLOUDWAIT": a slow first token with no reasoning stream, like many APIs.
    let slow = last_user.contains("CLOUDWAIT");
    let stream = async_stream::stream! {
        if slow {
            tokio::time::sleep(Duration::from_millis(2500)).await;
        }
        yield Ok::<_, std::io::Error>(sse(json!({ "choices": [{ "delta": { "content": text } }] })));
        yield Ok(sse(json!({ "choices": [], "usage": { "prompt_tokens": 12, "completion_tokens": 4 } })));
        yield Ok("data: [DONE]\n\n".to_string());
    };
    Response::builder()
        .header("Content-Type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// Copy bytes both ways between the engine's connection and the mock.
fn relay(client: std::net::TcpStream, target: u16) {
    let Ok(upstream) = std::net::TcpStream::connect(("127.0.0.1", target)) else { return };
    let (Ok(mut c_read), Ok(mut u_write)) = (client.try_clone(), upstream.try_clone()) else { return };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(std::net::Shutdown::Write);
    });
    let (mut u_read, mut c_write) = (upstream, client);
    let _ = std::io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(std::net::Shutdown::Write);
    let _ = up.join();
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Probed as an engine (04-inference §2.1): answer like a real build.
    if args.iter().any(|a| a == "--version") {
        println!("version: 0.0.0-e2e (build 4242, commit e2e)");
        return;
    }
    if args.iter().any(|a| a == "--list-devices") {
        println!("Available devices:
  Vulkan0: Mock GPU (8192 MiB, 6144 MiB free)");
        return;
    }
    if args.iter().any(|a| a == "--help") {
        println!("-fit,  --fit [on|off]                   whether to adjust unset arguments to fit in device memory");
        return;
    }
    // A model whose extra_args carry `--e2e-crash-with <text>` fails to load
    // with that log line (04 §2.3, the diagnosis card).
    if let Some(i) = args.iter().position(|a| a == "--e2e-crash-with") {
        eprintln!("{}", args.get(i + 1).cloned().unwrap_or_default());
        std::process::exit(1);
    }
    // Spawned by the engine as "llama-server": listen on the port the engine
    // chose (decision 0030) and relay to the mock, which answers HTTP.
    if let Some(i) = args.iter().position(|a| a == "--fake-forward-to") {
        let target: u16 = args[i + 1].parse().unwrap();
        let own: u16 = args.iter().position(|a| a == "--port").and_then(|j| args.get(j + 1)).and_then(|p| p.parse().ok()).unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", own)).unwrap();
        for client in listener.incoming().flatten() {
            std::thread::spawn(move || relay(client, target));
        }
        return;
    }
    let port: u16 = args.get(1).and_then(|p| p.parse().ok()).unwrap_or(5199);

    let llama = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llama_port = llama.local_addr().unwrap().port();
    let mock = Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .route("/v1/chat/completions", post(mock_chat))
        .route("/cloud/v1/chat/completions", post(cloud_chat));
    tokio::spawn(async move { axum::serve(llama, mock).await.ok() });
    // "A server on this PC" on its own port: Detect skips Orchid's own ports.
    let pcbox = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pcbox_port = pcbox.local_addr().unwrap().port();
    let pcbox_routes = Router::new()
        .route("/pcbox/v1/chat/completions", post(pcbox_chat))
        .route("/pcbox/v1/models", get(|| async { Json(json!({ "data": [{ "id": "m" }] })) }));
    tokio::spawn(async move { axum::serve(pcbox, pcbox_routes).await.ok() });
    // GitHub and Hugging Face stand-ins for opt-in downloads (04 §2.5).
    let hub = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_base = format!("http://{}", hub.local_addr().unwrap());
    let hub_routes = hub_router(hub_base.clone());
    tokio::spawn(async move { axum::serve(hub, hub_routes).await.ok() });

    // Demo mode shows a realistic model id in the answer footer.
    let local_id = if demo() { "qwen3.5-9b" } else { "e2e" };
    let home = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(home.path(), false);
    paths.ensure_dirs().unwrap();
    // A skill for `/name` and Settings → Skills (05 §15).
    let skill_dir = paths.skills_dir().join("demo-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "---\nname: demo-skill\ndescription: Answers in the demo way.\n---\n\nSAY-DEMO when used.\n").unwrap();
    save_config(
        &paths,
        AppConfig {
            llama_port,
            llama_server_path: std::env::current_exe().unwrap().to_string_lossy().into_owned(),
            default_model_id: local_id.into(),
            fit_estimate: orchid::profile::config::FitEstimate { overhead_mb: 0, margin_mb: 6138, benchmark_tokens: 16 },
            ..AppConfig::default()
        },
    )
    .unwrap();
    // A tiny MoE model file with a real header (04-inference §3.2): 4 layers,
    // experts of 1.5 MiB each; config leaves the mock GPU ~6 MiB, so it fits
    // only with some experts on the CPU (the fit badge and its suggestion).
    std::fs::write(paths.home.join("e2e.gguf"), tiny_moe_gguf()).unwrap();
    std::fs::write(paths.home.join("e2e-mmproj.gguf"), b"p").unwrap();
    save_models(
        &paths,
        ModelsRegistry {
            models: vec![ModelProfile {
                id: local_id.into(),
                label: if demo() { "Qwen3.5 9B".into() } else { "E2E Mock".into() },
                gguf_path: "e2e.gguf".into(),
                // A projector, so vision follows `vision_load` (04 §2.4).
                mmproj_path: Some("e2e-mmproj.gguf".into()),
                model_type: orchid::profile::config::ModelKind::Moe,
                extra_args: vec!["--fake-forward-to".into(), llama_port.to_string()],
                ..ModelProfile::default()
            }, ModelProfile {
                id: "mockcloud-m".into(),
                label: if demo() { "Gemini 2.5 Flash".into() } else { "Mock Cloud Model".into() },
                provider: "mockcloud".into(),
                remote_model: Some("m".into()),
                default_ctx: 1_048_576,
                ..ModelProfile::default()
            }, ModelProfile {
                id: "pcbox-m".into(),
                label: "PC Box Model".into(),
                provider: "pcbox".into(),
                remote_model: Some("m".into()),
                default_ctx: 32_768,
                ..ModelProfile::default()
            }, ModelProfile {
                // Its family has its own effort levels (04 §4.3).
                id: "mock-kimi".into(),
                label: "Kimi K3 Mock".into(),
                provider: "pcbox".into(),
                remote_model: Some("kimi-k3".into()),
                supports_thinking: true,
                default_ctx: 32_768,
                ..ModelProfile::default()
            }, ModelProfile {
                // Fails to load like a model too big for the GPU (04 §2.3).
                id: "e2e-big".into(),
                label: "E2E Too Big".into(),
                gguf_path: "e2e.gguf".into(),
                default_ctx: 32_768,
                extra_args: vec!["--e2e-crash-with".into(), "ggml_vulkan: Device memory allocation of size 1 failed. ErrorOutOfDeviceMemory".into()],
                ..ModelProfile::default()
            }],
        },
    )
    .unwrap();

    // Demo mode: one calm greeting at any hour, for the welcome screenshot.
    if demo() {
        let mut flavor: Value = serde_json::from_str(&orchid::profile::defaults::text("flavor.json")).unwrap();
        let calm = json!(["What's on the bench today?"]);
        flavor["greetings"] = json!({ "morning": calm, "afternoon": calm, "evening": calm, "late_night": calm });
        std::fs::create_dir_all(paths.profile_dir()).unwrap();
        std::fs::write(paths.flavor_json_path(), serde_json::to_string_pretty(&flavor).unwrap()).unwrap();
    }

    // A cloud provider with its key in a memory-only store: tests never touch
    // the real Windows Credential Manager.
    save_providers(
        &paths,
        &ProvidersFile {
            providers: vec![ProviderConfig {
                id: "mockcloud".into(),
                kind: "openai".into(),
                label: if demo() { "Gemini".into() } else { "Mock Cloud".into() },
                base_url: format!("http://127.0.0.1:{llama_port}/cloud/v1"),
                default_headers: Default::default(),
                on_this_pc: false,
            }, ProviderConfig {
                // A server on this PC (decision 0032): no key, works offline.
                id: "pcbox".into(),
                kind: "openai".into(),
                label: "PC Box".into(),
                base_url: format!("http://127.0.0.1:{pcbox_port}/pcbox/v1"),
                default_headers: Default::default(),
                on_this_pc: true,
            }],
        },
    )
    .unwrap();
    // Detect local servers asks only this mock (a Profile copy of the list
    // wins over the shipped ports, 04 §1.3).
    std::fs::create_dir_all(paths.profile_dir()).unwrap();
    std::fs::write(
        paths.profile_dir().join("local-servers.json"),
        json!({ "servers": [{ "label": "PC Box server", "port": pcbox_port, "path": "/pcbox/v1" }] }).to_string(),
    )
    .unwrap();
    std::fs::write(
        paths.profile_dir().join("download-sources.json"),
        json!({ "github_api": hub_base, "llama_repo": "ggml-org/llama.cpp", "huggingface": hub_base, "hosts": [hub_base] }).to_string(),
    )
    .unwrap();
    std::fs::write(
        paths.profile_dir().join("catalog.json"),
        json!({ "tiers": [{ "vram_mb": 0, "label": "Any PC", "models": [{ "label": "Tiny Test", "repo": "e2e/tiny", "quant": "Q4_K_M", "note": "A few kilobytes." }] }] }).to_string(),
    )
    .unwrap();
    let creds = CredentialStore::new(true);
    creds.set("mockcloud", "good").unwrap();

    let mut state = AppState::with_credentials(paths, creds);
    state.use_recycle_bin = false;
    let app = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
    let api = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    println!("e2e server on http://127.0.0.1:{port} (home {})", home.path().display());
    axum::serve(api, app).await.unwrap();
}

/// GGUF v3: metadata (no KV heads, so no KV cache) and 4 layers of tensors.
fn tiny_moe_gguf() -> Vec<u8> {
    fn s(out: &mut Vec<u8>, t: &str) {
        out.extend((t.len() as u64).to_le_bytes());
        out.extend(t.as_bytes());
    }
    let kv: [(&str, u32); 4] = [("e2e.block_count", 4), ("e2e.expert_count", 8), ("e2e.expert_used_count", 2), ("e2e.attention.head_count_kv", 0)];
    let mut tensors: Vec<(String, u64)> = Vec::new();
    for l in 0..4 {
        tensors.push((format!("blk.{l}.attn_q.weight"), 256 << 10));
        tensors.push((format!("blk.{l}.ffn_up_exps.weight"), 1536 << 10));
    }
    let mut out = Vec::new();
    out.extend(b"GGUF");
    out.extend(3u32.to_le_bytes());
    out.extend((tensors.len() as u64).to_le_bytes());
    out.extend((kv.len() as u64 + 1).to_le_bytes());
    s(&mut out, "general.architecture");
    out.extend(8u32.to_le_bytes());
    s(&mut out, "e2e");
    for (k, v) in kv {
        s(&mut out, k);
        out.extend(4u32.to_le_bytes());
        out.extend(v.to_le_bytes());
    }
    let mut off = 0u64;
    for (name, size) in &tensors {
        s(&mut out, name);
        out.extend(1u32.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(off.to_le_bytes());
        off += size;
    }
    while out.len() % 32 != 0 {
        out.push(0);
    }
    out.resize(out.len() + off as usize, 0);
    out
}

/// The e2e engine zip: a build holding only a stand-in server binary.
fn engine_zip() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        w.start_file(orchid::inference::engines::exe_name(), opt).unwrap();
        std::io::Write::write_all(&mut w, b"stand-in").unwrap();
        w.finish().unwrap();
    }
    buf.into_inner()
}

/// GitHub releases and a Hugging Face repo (`e2e/tiny`), served locally.
fn hub_router(base: String) -> Router {
    let zip = engine_zip();
    let model = tiny_moe_gguf();
    let (zlen, mlen) = (zip.len(), model.len());
    let b1 = base.clone();
    Router::new()
        .route(
            "/repos/ggml-org/llama.cpp/releases",
            get(move || {
                let base = b1.clone();
                async move {
                    Json(json!([{ "tag_name": "b9000", "draft": false, "assets": [
                        { "name": "llama-b9000-bin-win-vulkan-x64.zip", "size": zlen, "browser_download_url": format!("{base}/dl/engine.zip") },
                        { "name": "llama-b9000-bin-win-cpu-x64.zip", "size": zlen, "browser_download_url": format!("{base}/dl/engine.zip") }
                    ] }]))
                }
            }),
        )
        .route("/dl/engine.zip", get(move || { let z = zip.clone(); async move { z } }))
        .route(
            "/api/models/e2e/tiny",
            get(move || async move {
                Json(json!({ "siblings": [
                    { "rfilename": "tiny-Q4_K_M.gguf", "size": mlen },
                    { "rfilename": "tiny-Q8_0.gguf", "size": mlen },
                    { "rfilename": "README.md", "size": 10 }
                ] }))
            }),
        )
        .route(
            "/e2e/tiny/resolve/main/:file",
            get(move |headers: axum::http::HeaderMap| {
                let m = model.clone();
                async move {
                    // Ranges for the header read: `bytes=0-N`.
                    let end = headers
                        .get("range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|r| r.strip_prefix("bytes=0-"))
                        .and_then(|n| n.parse::<usize>().ok())
                        .map(|n| (n + 1).min(m.len()));
                    match end {
                        Some(e) => Response::builder().status(206).body(Body::from(m[..e].to_vec())).unwrap(),
                        None => Response::builder().status(200).body(Body::from(m)).unwrap(),
                    }
                }
            }),
        )
}
