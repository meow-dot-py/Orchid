//! The starter catalog against the real Hugging Face API (04-inference §2.5):
//! every repo exists and has a GGUF for its quant. Run when editing
//! `defaults/catalog.json`: `cargo test --test live_catalog -- --ignored`.

use serde_json::Value;

#[test]
#[ignore]
fn live_catalog_entries_exist() {
    let doc: Value = serde_json::from_str(&orchid::profile::defaults::text("catalog.json")).unwrap();
    let http = reqwest::blocking::Client::builder().user_agent("Orchid-catalog-check").build().unwrap();
    let mut seen = std::collections::HashSet::new();
    for tier in doc["tiers"].as_array().unwrap() {
        for m in tier["models"].as_array().unwrap() {
            let (repo, quant) = (m["repo"].as_str().unwrap(), m["quant"].as_str().unwrap());
            if !seen.insert(format!("{repo}/{quant}")) {
                continue;
            }
            let url = format!("https://huggingface.co/api/models/{repo}?blobs=false");
            let v: Value = http.get(&url).send().unwrap().json().unwrap_or(Value::Null);
            let files: Vec<String> = v["siblings"].as_array().map(|a| a.iter().filter_map(|s| s["rfilename"].as_str().map(str::to_string)).collect()).unwrap_or_default();
            let hit = files.iter().any(|f| f.to_lowercase().ends_with(".gguf") && f.to_lowercase().contains(&quant.to_lowercase()));
            println!("{repo} {quant}: {}", if hit { "ok" } else { "MISSING" });
            assert!(hit, "{repo} has no GGUF for {quant} ({} files listed)", files.len());
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
}
