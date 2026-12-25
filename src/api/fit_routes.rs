//! Model file facts and the fit estimate (04-inference §3.2–3.3), and the
//! quick benchmark (§3.5).

use super::{api_code, api_err, ApiResult, AppState};
use crate::inference::engine::{placement, Placement};
use crate::inference::fit::{estimate, Inputs, Mode};
use crate::inference::{engines, gguf};
use crate::inference::providers::is_cloud;
use crate::profile::config::{load_config, load_models, AppConfig, ModelProfile};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

const MB: u64 = 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct FitQuery {
    ctx: Option<u32>,
}

/// A `-ngl` value in `extra_args`, if any.
fn ngl_in_extra(m: &ModelProfile) -> Option<u32> {
    let i = m.extra_args.iter().position(|a| matches!(a.as_str(), "-ngl" | "--n-gpu-layers" | "--gpu-layers"))?;
    m.extra_args.get(i + 1)?.parse().ok()
}

/// The device the next load uses and its free memory; `None` device = CPU.
fn device(paths: &crate::platform::paths::RuntimePaths, cfg: &AppConfig) -> Option<Dev> {
    let list = engines::catalog(paths, cfg);
    let sel = engines::select(&list, cfg).ok()?;
    if sel.cpu {
        return Some((sel, None));
    }
    let devs: Vec<&engines::Device> = list.iter().filter(|e| e.name == sel.engine).flat_map(|e| e.devices.iter()).collect();
    let dev = match &sel.device {
        Some(id) => devs.into_iter().find(|d| &d.id == id),
        None => devs.into_iter().max_by_key(|d| d.free_mb),
    }
    .map(|d| (d.id.clone(), d.free_mb));
    Some((sel, dev))
}

type Dev = (engines::Selection, Option<(String, u64)>);

/// One model's estimate on the device the next load uses.
fn estimate_one(cfg: &AppConfig, dev: Option<&Dev>, ram_mb: u64, m: &ModelProfile, h: &gguf::GgufInfo, ctx: u32, mmproj_bytes: u64) -> Value {
    let Some((sel, d)) = dev else {
        return json!({ "badge": "unknown", "reason": "no working engine to place it on" });
    };
    let mode = match placement(m, cfg, sel, None) {
        Placement::Cpu => Mode::Cpu,
        Placement::Fit => Mode::Fit,
        Placement::Layers => match m.gpu_layers.map(|g| g.max(0) as u32).or_else(|| ngl_in_extra(m)) {
            Some(n) => Mode::Layers(n),
            None if m.extra_args.iter().any(|a| a == "--fit" || a == "-fit") => Mode::Fit,
            None => Mode::Layers(99),
        },
    };
    let inp = Inputs { info: h, model: m, ctx, mmproj_bytes, mode, free_vram_mb: d.as_ref().map(|x| x.1), ram_available_mb: ram_mb, allow: &cfg.fit_estimate };
    json!(estimate(&inp))
}

fn header_json(h: &gguf::GgufInfo) -> Value {
    json!({
        "architecture": h.architecture, "name": h.name, "layers": h.layers, "experts": h.experts,
        "experts_used": h.experts_used, "native_ctx": h.native_ctx, "weights_mb": h.weights_bytes / MB,
        "expert_mb": h.expert_bytes / MB, "thinking_template": h.thinking_template, "shards": h.shards,
    })
}

/// A remote file's facts and estimate (04 §2.5 Models item 2): as a freshly
/// scanned model would load, at the shipped context capped at its own.
pub(crate) fn estimate_remote(paths: &crate::platform::paths::RuntimePaths, h: &gguf::GgufInfo) -> Value {
    let cfg = load_config(paths).unwrap_or_default();
    let dev = device(paths, &cfg);
    let ram_mb = crate::platform::hardware::memory_bytes().1 / MB;
    let default_ctx = ModelProfile::default().default_ctx;
    let ctx = h.native_ctx.filter(|n| *n > 0).map(|n| (n.min(u32::MAX as u64) as u32).min(default_ctx)).unwrap_or(default_ctx);
    let m = ModelProfile {
        model_type: if h.experts > 0 { crate::profile::config::ModelKind::Moe } else { crate::profile::config::ModelKind::Dense },
        default_ctx: ctx,
        ..ModelProfile::default()
    };
    json!({ "header": header_json(h), "ctx": ctx, "estimate": estimate_one(&cfg, dev.as_ref(), ram_mb, &m, h, ctx, 0) })
}

/// Facts and estimate for every local model (04-inference §3.3).
pub(crate) async fn models_fit_ep(State(state): State<AppState>, Query(q): Query<FitQuery>) -> ApiResult<Json<Value>> {
    let paths = state.paths.clone();
    let out = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let cfg = load_config(&paths).map_err(|e| e.to_string())?;
        let models = load_models(&paths).map_err(|e| e.to_string())?.models;
        let bounds = gguf::bounds(&cfg);
        let dev = device(&paths, &cfg);
        let ram_mb = crate::platform::hardware::memory_bytes().1 / MB;
        let mut list = Vec::new();
        for m in models.iter().filter(|m| !is_cloud(m)) {
            let file = paths.resolve_project_path(&m.gguf_path);
            let header = if m.gguf_path.trim().is_empty() { Err("no model file set".to_string()) } else { gguf::read_cached(&file, bounds) };
            let mut entry = json!({ "id": m.id });
            match &header {
                Ok(h) => entry["header"] = header_json(h),
                Err(e) => {
                    entry["header"] = Value::Null;
                    entry["damaged"] = json!(e);
                }
            }
            let ctx = q.ctx.unwrap_or(m.default_ctx).max(1024);
            // The projector counts only when it would load (04 §2.4).
            let mmproj_bytes = if crate::inference::vision::effective(&paths, &cfg, m, None).on {
                m.mmproj_path.as_deref().filter(|p| !p.trim().is_empty()).and_then(|p| std::fs::metadata(paths.resolve_project_path(p)).ok()).map(|md| md.len()).unwrap_or(0)
            } else {
                0
            };
            let est = match &header {
                Ok(h) => estimate_one(&cfg, dev.as_ref(), ram_mb, m, h, ctx, mmproj_bytes),
                Err(_) => json!({ "badge": "unknown", "reason": "the model file can't be read" }),
            };
            entry["estimate"] = est;
            entry["ctx"] = json!(ctx);
            list.push(entry);
        }
        let device = dev.and_then(|(_, d)| d).map(|(id, free)| json!({ "id": id, "free_mb": free }));
        Ok(json!({ "device": device, "ram_available_mb": ram_mb, "models": list }))
    })
    .await
    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| api_code(StatusCode::INTERNAL_SERVER_ERROR, "io", e))?;
    Ok(Json(out))
}

/// Quick benchmark (04-inference §3.5): load the model as a chat would, run
/// the fixed prompt greedily, and keep the engine's own timings.
pub(crate) async fn benchmark_ep(State(state): State<AppState>, axum::extract::Path(id): axum::extract::Path<String>) -> ApiResult<Json<Value>> {
    use crate::profile::config::{save_models, Benchmark};
    use futures_util::StreamExt;
    let io = |e: std::io::Error| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let cfg = load_config(&state.paths).map_err(io)?;
    let model = load_models(&state.paths).map_err(io)?.models.into_iter().find(|m| m.id == id);
    let Some(model) = model else {
        return Err(api_code(StatusCode::NOT_FOUND, "not_found", format!("No model '{id}'")));
    };
    if is_cloud(&model) {
        return Err(api_code(StatusCode::BAD_REQUEST, "invalid", "A cloud model has no local benchmark"));
    }
    // Claimed like a turn, so no chat uses the engine meanwhile.
    const CLAIM: &str = "benchmark";
    state
        .controller
        .start_turn(CLAIM, &id, true)
        .map_err(|_| api_code(StatusCode::CONFLICT, "engine_busy", "A chat turn is using the engine"))?;
    let res = async {
        let ctx = model.default_ctx.max(1024);
        state.publish("engine.status", None, json!({ "state": "loading", "model_id": id }));
        let loaded = state.engine.ensure_loaded(&state.paths, &id, ctx, false, None).await;
        state.publish("engine.status", None, json!(state.engine.status()));
        loaded.map_err(|e| api_code(StatusCode::BAD_GATEWAY, "engine", e))?;
        let body = json!({
            "model": id,
            "messages": [{ "role": "user", "content": crate::profile::defaults::text("prompts/benchmark.md") }],
            "max_tokens": cfg.fit_estimate.benchmark_tokens,
            "temperature": 0, "top_k": 1, "stream": true,
            "chat_template_kwargs": { "enable_thinking": false },
        });
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", state.paths.llama_port(cfg.llama_port));
        let http = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(cfg.limits.helper_timeout_s)).build().map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let resp = http.post(url).json(&body).send().await.map_err(|e| api_code(StatusCode::BAD_GATEWAY, "engine", e.to_string()))?;
        if !resp.status().is_success() {
            return Err(api_code(StatusCode::BAD_GATEWAY, "engine", format!("llama-server HTTP {}", resp.status())));
        }
        // The last chunk carrying `timings` (llama-server sends it at the end).
        let (mut buf, mut timings) = (String::new(), Value::Null);
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk.map_err(|e| api_code(StatusCode::BAD_GATEWAY, "engine", e.to_string()))?));
            while let Some(i) = buf.find('\n') {
                let line: String = buf.drain(..=i).collect();
                if let Some(v) = line.trim().strip_prefix("data:").and_then(|d| serde_json::from_str::<Value>(d.trim()).ok()) {
                    if v.get("timings").is_some() {
                        timings = v["timings"].clone();
                    }
                }
            }
        }
        let gen = timings["predicted_per_second"].as_f64();
        let Some(gen_tps) = gen else {
            return Err(api_code(StatusCode::BAD_GATEWAY, "engine", "llama-server sent no timings"));
        };
        let st = state.engine.status();
        let b = Benchmark {
            at: crate::library::utc_now_iso(),
            prompt_tps: timings["prompt_per_second"].as_f64().unwrap_or(0.0),
            gen_tps,
            placement: st.placement,
            device: st.device,
            ctx,
        };
        let mut reg = load_models(&state.paths).map_err(io)?;
        if let Some(m) = reg.models.iter_mut().find(|m| m.id == id) {
            m.benchmark = Some(b.clone());
        }
        save_models(&state.paths, reg).map_err(io)?;
        Ok(Json(json!(b)))
    }
    .await;
    state.controller.end_turn(CLAIM);
    // The engine is free: a page may have a message that waits for it.
    state.publish("engine.status", None, json!(state.engine.status()));
    res
}
