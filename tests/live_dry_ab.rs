//! Live A/B for the 2026-12-09 audit (finding 1): does DRY over the whole
//! context break verbatim copying from tool output? Same model, same
//! presence penalty; only DRY differs. Ignored by default:
//!
//! ```powershell
//! $env:ORCHID_HOME = "..\Orchid-Home"; $env:ORCHID_LIVE_MODEL = "<model id>"
//! cargo test --release --test live_dry_ab -- --ignored --nocapture
//! ```

use orchid::api::AppState;
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{save_config, save_models, AppConfig, ModelsRegistry};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn abs(home: &Path, p: &str) -> String {
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { home.join(pb) }.to_string_lossy().into_owned()
}

const CODES: [&str; 5] = ["DOCX-CANARY-7731", "PDF-CANARY-8842", "#F59E0B", "qwen3.5-9b", "ORCHID-AUDIT-4291"];

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn live_dry_ab() {
    let src_home = PathBuf::from(std::env::var("ORCHID_HOME").expect("ORCHID_HOME"));
    let model_id = std::env::var("ORCHID_LIVE_MODEL").expect("ORCHID_LIVE_MODEL");
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    let src_cfg: Value = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/config.json")).unwrap()).unwrap();
    let llama_rel = src_cfg["llama_server_path"].as_str().filter(|s| !s.is_empty()).unwrap_or("engine/llama/llama-server.exe");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    save_config(&paths, AppConfig { llama_port: port, llama_server_path: abs(&src_home, llama_rel), auto_title: false, ..AppConfig::default() }).unwrap();
    let src_models: ModelsRegistry = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/models.json")).unwrap()).unwrap();
    let mut m = src_models.models.iter().find(|m| m.id == model_id).cloned().expect("model id");
    m.gguf_path = abs(&src_home, &m.gguf_path);
    m.mmproj_path = None;
    save_models(&paths, ModelsRegistry { models: vec![m] }).unwrap();
    let state = AppState::new(paths.clone());
    state.engine.ensure_loaded(&paths, &model_id, 8192, false, None).await.expect("load");

    // A tool result with the codes buried in ~2K tokens of other text, as
    // in a real read_file, then a request to quote them exactly.
    let filler: String = (0..60).map(|i| format!("Line {i}: the workshop notes describe brand colours, model names and build numbers in detail.\n")).collect();
    let tool_out = format!("{filler}Brand code: ORCHID-AUDIT-4291\nAccent: #F59E0B\nDOCX canary: DOCX-CANARY-7731\nPDF canary: PDF-CANARY-8842\nDelegate to model: qwen3.5-9b\n{filler}");
    let messages = json!([
        { "role": "system", "content": "You are Orchid, a local-first workbench assistant." },
        { "role": "user", "content": "Read notes.txt and give me the brand code, accent colour, both canaries and the model id, exactly as written, one per line." },
        { "role": "assistant", "content": "", "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"notes.txt\"}" } }] },
        { "role": "tool", "tool_call_id": "c1", "content": tool_out },
    ]);
    let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(300)).build().unwrap();
    let mut results = Vec::new();
    for (label, dry) in [("DRY on (0.8, len 2, whole ctx)", true), ("DRY off", false)] {
        let mut exact = 0;
        let mut misses = Vec::new();
        for seed in 0..8 {
            let mut body = json!({
                "messages": messages, "max_tokens": 200, "seed": seed,
                "temperature": 0.7, "top_p": 0.8, "top_k": 20, "min_p": 0.02, "presence_penalty": 1.5,
                "chat_template_kwargs": { "enable_thinking": false },
            });
            if dry {
                body["dry_multiplier"] = json!(0.8);
                body["dry_base"] = json!(1.75);
                body["dry_allowed_length"] = json!(2);
                body["dry_penalty_last_n"] = json!(8192);
            }
            let v: Value = c.post(format!("http://127.0.0.1:{port}/v1/chat/completions")).json(&body).send().await.unwrap().json().await.unwrap();
            let text = v["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
            for code in CODES {
                if text.contains(code) {
                    exact += 1;
                } else {
                    misses.push(format!("{code} → {}", text.lines().find(|l| l.to_lowercase().contains(&code[..3].to_lowercase())).unwrap_or("(missing)").trim()));
                }
            }
        }
        println!("{label}: {exact}/40 codes exact");
        for m in misses.iter().take(6) {
            println!("   miss: {m}");
        }
        results.push(exact);
    }
    state.engine.unload().await;
    assert!(results[1] >= results[0], "DRY off should copy at least as well");
}
