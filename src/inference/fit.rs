//! Will it fit? (spec 04-inference §3.3, decision 0034): an estimate, before
//! loading, of where a local model's weights and KV cache would go, following
//! the same rules as the load itself (§2.2). Advisory only: it never blocks a
//! load, and the real numbers replace it once the model is loaded.

use crate::inference::gguf::GgufInfo;
use crate::profile::config::{FitEstimate, ModelProfile};
use serde::Serialize;

const MB: u64 = 1024 * 1024;

/// How the next load would place layers (mirrors `engine::Placement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// llama.cpp's `--fit` decides.
    Fit,
    /// A fixed `-ngl`.
    Layers(u32),
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Badge {
    Fits,
    Partial,
    Cpu,
    TooLarge,
    Unknown,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Estimate {
    pub badge: Badge,
    pub gpu_mb: u64,
    pub ram_mb: u64,
    pub kv_mb: u64,
    /// Layers on the GPU, and layers whose experts stay on the CPU.
    pub gpu_layers: u32,
    pub experts_on_cpu: u32,
    pub reason: String,
}

/// What the estimate needs besides the header.
pub struct Inputs<'a> {
    pub info: &'a GgufInfo,
    pub model: &'a ModelProfile,
    pub ctx: u32,
    /// Bytes of the vision projector when vision is on.
    pub mmproj_bytes: u64,
    pub mode: Mode,
    /// Free memory of the device the load would use; None = unknown.
    pub free_vram_mb: Option<u64>,
    /// 0 = unknown.
    pub ram_available_mb: u64,
    pub allow: &'a FitEstimate,
}

/// Bytes per stored value of a KV cache type (llama.cpp block sizes).
fn kv_bytes_per_value(kv: Option<&str>) -> f64 {
    match kv.unwrap_or("").to_ascii_lowercase().as_str() {
        "f32" => 4.0,
        "q8_0" => 34.0 / 32.0,
        "q4_0" | "iq4_nl" => 18.0 / 32.0,
        "q4_1" => 20.0 / 32.0,
        "q5_0" => 22.0 / 32.0,
        "q5_1" => 24.0 / 32.0,
        _ => 2.0,
    }
}

/// KV cache bytes per layer at `ctx`.
pub fn kv_per_layer(info: &GgufInfo, ctx: u32, kv_quant: Option<&str>) -> Vec<u64> {
    let bpv = kv_bytes_per_value(kv_quant);
    let width = info.kv_width();
    info.head_count_kv.iter().map(|h| (ctx as f64 * *h as f64 * width as f64 * bpv) as u64).collect()
}

/// Where everything goes for `gpu_layers` (the last ones, as llama.cpp
/// offloads) with the experts of the first `cpu_moe` layers on the CPU.
struct Split {
    gpu: u64,
    ram: u64,
}

fn split(inp: &Inputs, kv: &[u64], gpu_layers: u32, cpu_moe: u32) -> Split {
    let info = inp.info;
    let n = info.layers;
    let first_gpu = n.saturating_sub(gpu_layers);
    let (mut gpu, mut ram) = (0u64, info.embd_bytes);
    for l in 0..n as usize {
        let base = info.layer_bytes.get(l).copied().unwrap_or(0) + kv.get(l).copied().unwrap_or(0);
        let experts = info.layer_expert_bytes.get(l).copied().unwrap_or(0);
        if (l as u32) < first_gpu {
            ram += base + experts;
        } else {
            gpu += base;
            if (l as u32) < cpu_moe {
                ram += experts;
            } else {
                gpu += experts;
            }
        }
    }
    // The output head goes to the GPU only with every layer there.
    if gpu_layers >= n && n > 0 {
        gpu += info.other_bytes;
    } else {
        ram += info.other_bytes;
    }
    let mmproj_on_cpu = inp.model.extra_args.iter().any(|a| a == "--no-mmproj-offload");
    if gpu_layers > 0 {
        gpu += inp.allow.overhead_mb * MB;
        if mmproj_on_cpu {
            ram += inp.mmproj_bytes;
        } else {
            gpu += inp.mmproj_bytes;
        }
    } else {
        ram += inp.mmproj_bytes;
    }
    Split { gpu, ram }
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
}

pub fn estimate(inp: &Inputs) -> Estimate {
    let info = inp.info;
    let n = info.layers;
    let moe = info.experts > 0;
    let kv = kv_per_layer(info, inp.ctx, inp.model.kv_quant.as_deref());
    let kv_mb = kv.iter().sum::<u64>() / MB;
    let explicit_moe = if moe { inp.model.default_cpu_moe.map(|v| v.max(0) as u32) } else { None };
    let done = |badge, s: &Split, gl, ecpu, reason: String| Estimate {
        badge,
        gpu_mb: s.gpu / MB,
        ram_mb: s.ram / MB,
        kv_mb,
        gpu_layers: gl,
        experts_on_cpu: ecpu,
        reason,
    };

    let ram_ok = |s: &Split| inp.ram_available_mb == 0 || s.ram / MB <= inp.ram_available_mb;
    if inp.mode == Mode::Cpu {
        let s = split(inp, &kv, 0, 0);
        return if ram_ok(&s) {
            done(Badge::Cpu, &s, 0, 0, format!("about {} in RAM, on the CPU", gb(s.ram)))
        } else {
            done(Badge::TooLarge, &s, 0, 0, format!("needs about {} of RAM; {} MB are free", gb(s.ram), inp.ram_available_mb))
        };
    }
    let Some(free) = inp.free_vram_mb else {
        let s = split(inp, &kv, n, explicit_moe.unwrap_or(0));
        return done(Badge::Unknown, &s, n, explicit_moe.unwrap_or(0), "the GPU's free memory is unknown".into());
    };
    let budget = free.saturating_sub(inp.allow.margin_mb) * MB;
    let fits = |s: &Split| s.gpu <= budget;

    // Experts on CPU set by the model: llama.cpp turns its fit off and sizes
    // a compute buffer the file can't predict (decision 0035).
    if let Some(ecpu) = explicit_moe {
        let gl = match inp.mode {
            Mode::Layers(ngl) => ngl.min(n),
            _ => n,
        };
        let s = split(inp, &kv, gl, ecpu);
        return done(
            Badge::Unknown,
            &s,
            gl,
            ecpu,
            format!(
                "about {} of weights and context memory on the GPU, plus a compute buffer llama.cpp sizes itself when Experts on CPU is set (it can be several GB). Benchmark to compare settings",
                gb(s.gpu.saturating_sub(inp.allow.overhead_mb * MB))
            ),
        );
    }

    let (gl, ecpu, s) = match inp.mode {
        Mode::Layers(ngl) => {
            let gl = ngl.min(n);
            (gl, 0, split(inp, &kv, gl, 0))
        }
        _ => {
            // llama.cpp's fit: everything if it fits; on MoE models experts
            // move to the CPU first (unless the model sets its own), then
            // whole layers.
            let ecpu = if moe { (0..=n).find(|c| fits(&split(inp, &kv, n, *c))).unwrap_or(n) } else { 0 };
            let gl = (0..=n).rev().find(|g| fits(&split(inp, &kv, *g, ecpu))).unwrap_or(0);
            (gl, ecpu, split(inp, &kv, gl, ecpu))
        }
    };

    if !ram_ok(&s) {
        return done(
            Badge::TooLarge,
            &s,
            gl,
            ecpu,
            format!("needs about {} on the GPU and {} of RAM; {} MB of RAM are free", gb(s.gpu), gb(s.ram), inp.ram_available_mb),
        );
    }
    if !fits(&s) {
        // A fixed -ngl past the GPU's memory: a crash, or a slow spill into
        // shared memory on drivers that allow it.
        return done(
            Badge::Partial,
            &s,
            gl,
            ecpu,
            format!(
                "as set, about {} would go on a GPU with {} free: expect a slow spill into shared memory or a failed load. Let llama.cpp fit it{}",
                gb(s.gpu),
                gb(free * MB),
                if moe { " (clear GPU layers)" } else { ", or lower GPU layers" }
            ),
        );
    }
    if gl >= n && ecpu == 0 {
        return done(Badge::Fits, &s, gl, ecpu, format!("about {} on the GPU, with room to spare", gb(s.gpu)));
    }
    let what = if gl < n { format!("{gl} of {n} layers on the GPU") } else { format!("experts of {ecpu} layers on the CPU") };
    done(Badge::Partial, &s, gl, ecpu, format!("about {} on the GPU, {} in RAM ({what})", gb(s.gpu), gb(s.ram)))
}
