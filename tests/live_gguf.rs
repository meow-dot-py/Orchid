//! Live check (04-inference §3.2): read the header of every model in a real
//! Home and print it. `ORCHID_LIVE_HOME=<Home> cargo test --test live_gguf -- --ignored --nocapture`

use orchid::inference::gguf;

#[test]
#[ignore]
fn live_headers_of_a_real_home() {
    let home = std::env::var("ORCHID_LIVE_HOME").expect("ORCHID_LIVE_HOME");
    let bounds = gguf::Bounds { header_max_bytes: 64 << 20, max_entries: 100_000 };
    let mut files = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(home).join("models")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "gguf") && !p.to_string_lossy().contains("-0000") || p.to_string_lossy().contains("-00001-of-") {
                files.push(p);
            }
        }
    }
    for p in files {
        let t = std::time::Instant::now();
        match gguf::read(&p, bounds) {
            Ok(i) => println!(
                "{}\n  arch {} name {:?} layers {} ctx {:?} emb {:?} heads {:?} kv layers {} of {} k/v {:?}/{:?} experts {}/{} template {} thinking {} shards {} weights {:.2} GB experts {:.2} GB embd {:.2} GB other {:.2} GB ({} ms)",
                p.display(), i.architecture, i.name, i.layers, i.native_ctx, i.embedding, i.head_count,
                i.head_count_kv.iter().filter(|h| **h > 0).count(), i.head_count_kv.len(), i.key_length, i.value_length, i.experts_used, i.experts,
                i.has_template, i.thinking_template, i.shards, i.weights_bytes as f64 / 1e9, i.expert_bytes as f64 / 1e9,
                i.embd_bytes as f64 / 1e9, i.other_bytes as f64 / 1e9, t.elapsed().as_millis()
            ),
            Err(e) => println!("{}\n  DAMAGED: {e}", p.display()),
        }
    }
}

/// Live gate (04-inference §3.3): print estimates to compare with measured
/// VRAM. `ORCHID_LIVE_MODEL=<gguf> ORCHID_LIVE_FREE_MB=<n>`.
#[test]
#[ignore]
fn live_estimate_for_a_model() {
    use orchid::inference::fit::{estimate, Inputs, Mode};
    let path = std::env::var("ORCHID_LIVE_MODEL").expect("ORCHID_LIVE_MODEL");
    let free: u64 = std::env::var("ORCHID_LIVE_FREE_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(7300);
    let info = gguf::read(std::path::Path::new(&path), gguf::Bounds { header_max_bytes: 64 << 20, max_entries: 100_000 }).unwrap();
    let cfg = orchid::profile::config::AppConfig::default();
    for (label, mode, cpu_moe, ctx) in [("fit", Mode::Fit, None, 8192), ("ngl 99", Mode::Layers(99), None, 8192), ("fit, experts 24", Mode::Fit, Some(24), 16384), ("fit 16K", Mode::Fit, None, 16384)] {
        let model = orchid::profile::config::ModelProfile { default_cpu_moe: cpu_moe, kv_quant: None, ..Default::default() };
        let e = estimate(&Inputs { info: &info, model: &model, ctx, mmproj_bytes: 0, mode, free_vram_mb: Some(free), ram_available_mb: 0, allow: &cfg.fit_estimate });
        println!("{label:16} {:?} gpu {} MB ram {} MB kv {} MB layers {} experts-cpu {} suggest {:?}\n   {}", e.badge, e.gpu_mb, e.ram_mb, e.kv_mb, e.gpu_layers, e.experts_on_cpu, e.suggest_cpu_moe, e.reason);
    }
}
