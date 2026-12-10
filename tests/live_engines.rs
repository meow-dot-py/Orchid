//! Live check for Phase 7.5 (04-inference §2.1): the same model on the
//! automatically chosen GPU and on the CPU, through the real engine.
//! Ignored by default; needs a real Home:
//!
//! ```powershell
//! $env:ORCHID_HOME = "..\Orchid-Home"; $env:ORCHID_LIVE_MODEL = "<model id>"
//! cargo test --release --test live_engines -- --ignored --nocapture
//! ```
//! It works in a temp Home wired to the real engine and weights, so the
//! real Profile is never changed.

use orchid::api::AppState;
use orchid::inference::engines;
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{load_config, save_config, save_models, AppConfig, ModelsRegistry};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn abs(home: &Path, p: &str) -> String {
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { home.join(pb) }.to_string_lossy().into_owned()
}

async fn generate(port: u16) -> (String, f64) {
    let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(300)).build().unwrap();
    let v: Value = c
        .post(format!("http://127.0.0.1:{port}/completion"))
        .json(&json!({ "prompt": "List three colors of the rainbow, one per line.\n", "n_predict": 64, "temperature": 0.0 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (v["content"].as_str().unwrap_or("").to_string(), v["timings"]["predicted_per_second"].as_f64().unwrap_or(0.0))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn live_gpu_then_cpu() {
    let src_home = PathBuf::from(std::env::var("ORCHID_HOME").expect("set ORCHID_HOME to a real Home"));
    let model_id = std::env::var("ORCHID_LIVE_MODEL").expect("set ORCHID_LIVE_MODEL to a model id");
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    let src_cfg: Value = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/config.json")).unwrap()).unwrap();
    let llama_rel = src_cfg["llama_server_path"].as_str().filter(|s| !s.is_empty()).unwrap_or("engine/llama/llama-server.exe");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    save_config(&paths, AppConfig { llama_port: port, llama_server_path: abs(&src_home, llama_rel), auto_title: false, ..AppConfig::default() }).unwrap();
    let src_models: ModelsRegistry = serde_json::from_str(&std::fs::read_to_string(src_home.join("Profile/models.json")).unwrap()).unwrap();
    let mut m = src_models.models.iter().find(|m| m.id == model_id).cloned().expect("model id not in models.json");
    m.gguf_path = abs(&src_home, &m.gguf_path);
    m.mmproj_path = m.mmproj_path.as_deref().map(|p| abs(&src_home, p));
    save_models(&paths, ModelsRegistry { models: vec![m] }).unwrap();

    let cfg = load_config(&paths).unwrap();
    let cat = engines::catalog(&paths, &cfg);
    println!("engines: {}", serde_json::to_string_pretty(&cat).unwrap());
    let state = AppState::new(paths.clone());

    let st = state.engine.ensure_loaded(&paths, &model_id, 4096, false, None).await.expect("GPU load");
    println!("auto → engine {:?} device {:?}", st.engine, st.device);
    assert!(st.device.as_deref().is_some_and(|d| d != engines::CPU), "auto should pick a GPU here");
    let (gpu_text, gpu_tps) = generate(port).await;
    println!("GPU: {gpu_tps:.1} tok/s · {:?}", gpu_text.trim());

    let mut cfg = load_config(&paths).unwrap();
    cfg.engine_device = engines::CPU.into();
    save_config(&paths, cfg).unwrap();
    let st = state.engine.ensure_loaded(&paths, &model_id, 4096, false, None).await.expect("CPU load");
    assert_eq!(st.device.as_deref(), Some(engines::CPU));
    let spawn = state.engine.logs().into_iter().rev().find(|l| l.contains("Spawning")).unwrap();
    assert!(spawn.contains("-ngl 0") && !spawn.contains("--device"), "{spawn}");
    let (cpu_text, cpu_tps) = generate(port).await;
    println!("CPU: {cpu_tps:.1} tok/s · {:?}", cpu_text.trim());
    state.engine.unload().await;

    assert!(!gpu_text.trim().is_empty() && !cpu_text.trim().is_empty());
    assert!(gpu_tps > cpu_tps, "the GPU should be faster ({gpu_tps:.1} vs {cpu_tps:.1})");
}
