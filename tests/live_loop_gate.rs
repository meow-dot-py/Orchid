//! Phase 4 live loop gate (spec 08-roadmap): runs `tests/fixtures/loop-prompts.json`
//! against real models through the real API, and writes a JSON report.
//!
//! It uses a temporary Home that points at a real Home's engine and weights,
//! so no real sessions are touched. Shipped profiles' `min_p` floor (0.02) is
//! applied to the copied model entries, as a rescan would.
//!
//! ```powershell
//! $env:ORCHID_HOME = 'C:\path\to\Orchid-Home'
//! $env:ORCHID_GATE_MODELS = 'qwen4-35b-a3b,inkling-2-mini'   # optional
//! $env:ORCHID_GATE_REPORT = 'C:\path\to\gate-report.json'      # optional
//! cargo test --release --test live_loop_gate -- --ignored --nocapture
//! ```

use futures_util::StreamExt;
use orchid::api::{build_router, AppState};
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{save_config, save_models, AppConfig, ModelProfile, ModelsRegistry};
use serde_json::{json, Value};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TURN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

fn abs(home: &Path, p: &str) -> String {
    let path = PathBuf::from(p);
    if path.is_absolute() { p.to_string() } else { home.join(path).to_string_lossy().into_owned() }
}

struct Api {
    base: String,
    c: reqwest::Client,
    events: Arc<Mutex<Vec<Value>>>,
}

impl Api {
    async fn post(&self, p: &str, body: Value) -> Value {
        let r = self.c.post(format!("{}/api{p}", self.base)).json(&body).send().await.unwrap();
        r.json().await.unwrap_or(Value::Null)
    }
    async fn get(&self, p: &str) -> Value {
        self.c.get(format!("{}/api{p}", self.base)).send().await.unwrap().json().await.unwrap()
    }
    /// Wait for the turn to finish. Nobody is at the keyboard, so every
    /// approval request is declined: models must cope with a "no".
    async fn finished(&self, turn_id: &str) -> Option<Value> {
        let deadline = Instant::now() + TURN_TIMEOUT;
        let mut answered = std::collections::HashSet::new();
        loop {
            let pending: Vec<String> = self.events.lock().unwrap().iter()
                .filter(|e| e["type"] == "turn.approval_required" && e["turn_id"] == turn_id)
                .filter_map(|e| e["data"]["approval_id"].as_str().map(str::to_string))
                .collect();
            for aid in pending {
                if answered.insert(aid.clone()) {
                    self.post(&format!("/turns/{turn_id}/approvals/{aid}"), json!({ "approved": false })).await;
                }
            }
            if let Some(v) = self.events.lock().unwrap().iter().find(|e| e["type"] == "turn.finished" && e["turn_id"] == turn_id).cloned() {
                return Some(v);
            }
            if Instant::now() > deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    async fn run_turn(&self, sid: &str, body: Value) -> (Value, f64) {
        let t0 = Instant::now();
        let r = self.post(&format!("/sessions/{sid}/turns"), body).await;
        let Some(tid) = r["turn_id"].as_str() else {
            return (json!({ "data": { "stop_reason": "error", "error": r.to_string() } }), 0.0);
        };
        match self.finished(tid).await {
            Some(fin) => (fin, t0.elapsed().as_secs_f64()),
            None => {
                self.post(&format!("/turns/{tid}/cancel"), json!({})).await;
                (json!({ "data": { "stop_reason": "timeout" } }), t0.elapsed().as_secs_f64())
            }
        }
    }
}

fn summarize_turn(fin: &Value, secs: f64, requests: &Value, turn_id_filter: Option<&str>) -> Value {
    let d = &fin["data"];
    let msg = &d["message"];
    let rounds = msg["rounds"].as_array().cloned().unwrap_or_default();
    let think_chars: usize = rounds.iter().map(|r| r["thinking"].as_str().unwrap_or("").len()).sum();
    let answer = rounds.last().and_then(|r| r["content"].as_str()).unwrap_or("").to_string();
    let tools: Vec<Value> = rounds.iter().flat_map(|r| r["tool_calls"].as_array().cloned().unwrap_or_default()).map(|c| json!({ "name": c["name"], "status": c["status"] })).collect();
    let loop_info: Vec<Value> = rounds.iter().filter_map(|r| r.get("loop_guard").cloned()).collect();
    let reqs: Vec<Value> = requests["requests"].as_array().cloned().unwrap_or_default().into_iter()
        .filter(|r| turn_id_filter.is_none_or(|t| r["turn_id"] == t))
        .map(|r| json!({ "round": r["round"], "outcome": r["outcome"], "latency": r["latency"], "max_tokens": r["resolved"]["max_tokens"], "thinking_budget": r["resolved"]["thinking_budget"] }))
        .collect();
    json!({
        "stop_reason": d["stop_reason"],
        "error": d["error"],
        "seconds": (secs * 10.0).round() / 10.0,
        "rounds": rounds.len(),
        "think_chars": think_chars,
        "answer_chars": answer.len(),
        "answer_head": answer.chars().take(160).collect::<String>(),
        "tools": tools,
        "loop_guard": loop_info,
        "requests": reqs,
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn live_loop_gate() {
    let src_home = PathBuf::from(std::env::var("ORCHID_HOME").expect("set ORCHID_HOME to a real Home"));
    let wanted: Vec<String> = std::env::var("ORCHID_GATE_MODELS")
        .unwrap_or_else(|_| "qwen4-35b-a3b,inkling-2-mini".into())
        .split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let only: Option<Vec<String>> = std::env::var("ORCHID_GATE_PROMPTS").ok().map(|s| s.split(',').map(|x| x.trim().to_string()).collect());
    let report_path = std::env::var("ORCHID_GATE_REPORT").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("orchid-loop-gate.json"));

    // Temp Home wired to the real engine and weights.
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    let src_cfg: Value = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/config.json")).unwrap()).unwrap();
    let llama_rel = src_cfg["llama_server_path"].as_str().unwrap_or("engine/llama/llama-server.exe");
    let free_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    save_config(&paths, AppConfig {
        llama_port: free_port,
        llama_server_path: abs(&src_home, llama_rel),
        auto_title: false,
        ..AppConfig::default()
    }).unwrap();
    let src_models: ModelsRegistry = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/models.json")).unwrap()).unwrap();
    let mut models: Vec<ModelProfile> = Vec::new();
    for id in &wanted {
        let mut m = src_models.models.iter().find(|m| &m.id == id).cloned().unwrap_or_else(|| panic!("model {id} not in models.json"));
        m.gguf_path = abs(&src_home, &m.gguf_path);
        m.mmproj_path = m.mmproj_path.as_deref().map(|p| abs(&src_home, p));
        for s in [m.samplers_thinking.as_mut(), m.samplers_instruct.as_mut()].into_iter().flatten() {
            s.min_p = s.min_p.max(0.02);
        }
        models.push(m);
    }
    save_models(&paths, ModelsRegistry { models: models.clone() }).unwrap();
    let prompts: Value = serde_json::from_str(&std::fs::read_to_string("tests/fixtures/loop-prompts.json").unwrap()).unwrap();
    let runs = prompts["runs_per_prompt"].as_u64().unwrap_or(2) as usize;

    let state = AppState::new(paths.clone());
    let engine = state.engine.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, build_router(state).into_make_service_with_connect_info::<SocketAddr>()).await.ok() });
    let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(60)).build().unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let resp = reqwest::Client::builder().no_proxy().build().unwrap().get(format!("{base}/api/events?since=0")).send().await.unwrap();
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
    let api = Api { base, c, events };

    let mut report = json!({ "models": {} });
    for m in &models {
        let mut results = Vec::new();
        let (mut unrecovered, mut loops, mut done) = (0, 0, 0);
        for p in prompts["prompts"].as_array().unwrap() {
            let pid = p["id"].as_str().unwrap();
            if only.as_ref().is_some_and(|o| !o.iter().any(|x| x == pid)) {
                continue;
            }
            for run in 0..runs {
                let created = api.post("/sessions", json!({
                    "title": format!("gate {} {pid} {run}", m.id),
                    "model_id": m.id,
                    "patch": { "permissions": { "calc": "auto", "files_read": "auto" } }
                })).await;
                let sid = created["session"]["id"].as_str().unwrap().to_string();
                if let Some(files) = p["files"].as_object() {
                    let dir = orchid::library::locate(&paths, &sid).unwrap().join("files");
                    for (name, body) in files {
                        std::fs::write(dir.join(name), body.as_str().unwrap()).unwrap();
                    }
                }
                let (fin, secs) = api.run_turn(&sid, json!({ "text": p["text"], "mentions": [] })).await;
                let reqs = api.get(&format!("/engine/requests?session_id={sid}")).await;
                let mut entry = json!({ "prompt": pid, "run": run, "turn": summarize_turn(&fin, secs, &reqs, fin["turn_id"].as_str()) });
                let stop = fin["data"]["stop_reason"].as_str().unwrap_or("?").to_string();
                if stop == "loop_guard" {
                    loops += 1;
                    let (fin2, secs2) = api.run_turn(&sid, json!({ "mode": "retry_anti_repeat" })).await;
                    let reqs2 = api.get(&format!("/engine/requests?session_id={sid}")).await;
                    let stop2 = fin2["data"]["stop_reason"].as_str().unwrap_or("?").to_string();
                    if stop2 != "done" {
                        unrecovered += 1;
                    }
                    entry["retry"] = summarize_turn(&fin2, secs2, &reqs2, fin2["turn_id"].as_str());
                } else if stop == "done" {
                    done += 1;
                }
                let t = &entry["turn"];
                println!(
                    "[{}] {pid} #{run}: {stop} in {}s, think {} chars, answer {} chars{}",
                    m.id, t["seconds"], t["think_chars"], t["answer_chars"],
                    entry.get("retry").map(|r| format!(" -> retry {} in {}s", r["stop_reason"], r["seconds"])).unwrap_or_default()
                );
                std::io::stdout().flush().ok();
                results.push(entry);
                report["models"][&m.id] = json!({ "summary": { "runs": results.len(), "done_first_try": done, "loop_guard": loops, "unrecovered_loops": unrecovered }, "results": results });
                std::fs::write(&report_path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
            }
        }
        println!("[{}] summary: {}", m.id, report["models"][&m.id]["summary"]);
        let _ = engine.unload().await;
    }
    let _ = engine.unload().await;
    println!("report: {}", report_path.display());
}
