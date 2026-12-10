use futures_util::StreamExt;
use orchid::api::{build_router, AppState};
use orchid::platform::paths::{PathOverrides, RuntimePaths};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;

/// Run explicitly against a real Home (engine/, models/, Profile/models.json):
/// `$env:ORCHID_HOME='C:\path\to\Orchid-Home'; cargo test --test live_vulkan_e2e -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_rx7600_vulkan_e2e() {
    let paths = RuntimePaths::detect(PathOverrides::default()).unwrap();
    let state = AppState::new(paths.clone());
    let engine_ref = state.engine.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let svc = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, svc).await;
    });

    let base_url = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .no_proxy()
        .build()
        .unwrap();

    // 1. Hardware probe
    let hw: Value = client
        .get(format!("{base_url}/api/system/hardware"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    println!("Hardware probe: {}", serde_json::to_string_pretty(&hw).unwrap());
    assert!(hw["cpu_physical_cores"].as_u64().unwrap() >= 4);
    assert!(hw["ram_total_bytes"].as_u64().unwrap() > 8_000_000_000);
    let gpus = hw["gpus"].as_array().unwrap();
    assert!(
        gpus.iter().any(|g| {
            g["device"].as_str().is_some_and(|d| d.starts_with("Vulkan"))
        }),
        "Expected a GPU with a Vulkan device"
    );

    // 2. Bootstrap & edition metadata
    let boot: Value = client
        .get(format!("{base_url}/api/bootstrap"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot["edition"]["mode"], "main");
    assert_eq!(boot["edition"]["portable"], false);
    assert!(!boot["models"].as_array().unwrap().is_empty());

    // 3. Create a session over the API, subscribe to events, run one turn.
    let created: Value = client
        .post(format!("{base_url}/api/sessions"))
        .json(&json!({
            "title": "Live Vulkan E2E",
            "model_id": "qwen3.5-9b",
            "ctx": 4096,
            "patch": { "model": { "effort": "off" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created["session"]["id"].as_str().unwrap().to_string();

    let events = client.get(format!("{base_url}/api/events")).send().await.unwrap();
    let turn: Value = client
        .post(format!("{base_url}/api/sessions/{sid}/turns"))
        .json(&json!({ "text": "Reply with the single word Orchid.", "mentions": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let turn_id = turn["turn_id"].as_str().unwrap().to_string();

    let mut stream = events.bytes_stream();
    let mut buf = Vec::new();
    let mut finished = Value::Null;
    'read: while let Some(Ok(chunk)) = stream.next().await {
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw).to_string();
            if let Some(rest) = line.trim_end().strip_prefix("data:") {
                if let Ok(ev) = serde_json::from_str::<Value>(rest.trim()) {
                    if ev["type"] == "turn.finished" && ev["turn_id"] == turn_id.as_str() {
                        finished = ev;
                        break 'read;
                    }
                }
            }
        }
    }
    let final_content = finished["data"]["message"]["rounds"]
        .as_array()
        .and_then(|r| r.last())
        .and_then(|r| r["content"].as_str())
        .unwrap_or("")
        .to_string();
    println!("Live Vulkan response: {final_content:?}");
    assert_eq!(finished["data"]["stop_reason"], "done", "{finished}");
    assert!(!final_content.trim().is_empty());

    // 4. Unload & verify llama-server process gone
    let unload: Value = client
        .post(format!("{base_url}/api/engine/unload"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unload["state"], "idle");
    assert!(!engine_ref.proc_alive());

    // Cleanup the test session folder
    let _ = orchid::library::delete_session(&paths, &sid);
}
