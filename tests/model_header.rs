//! Phase 7.9 gates (04-inference §3.2–3.4, decision 0034): the model file
//! reader, the scanner using it, the fit estimate and the RAM readouts.

mod common;

use common::gguf_writer::{gguf, model, V};
use orchid::inference::fit::{estimate, Badge, Inputs, Mode};
use orchid::inference::gguf::{read, read_cached, Bounds};
use orchid::profile::config::{AppConfig, FitEstimate, ModelProfile};
use std::path::Path;
use tempfile::TempDir;

const B: Bounds = Bounds { header_max_bytes: 64 << 20, max_entries: 100_000 };

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn test_reader_reads_facts_shards_moe_and_hybrids() {
    let tmp = TempDir::new().unwrap();
    // MoE, 4 layers, with a thinking template.
    let p = write(tmp.path(), "anything.gguf", &model("toymoe", 4, 1000, 5000, vec![
        ("toymoe.expert_count", V::U32(16)),
        ("toymoe.expert_used_count", V::U32(2)),
        ("tokenizer.chat_template", V::Str("{% if enable_thinking %}<think>{% endif %}".into())),
    ]));
    let i = read(&p, B).unwrap();
    assert_eq!(i.architecture, "toymoe");
    assert_eq!((i.layers, i.experts, i.experts_used), (4, 16, 2));
    assert_eq!(i.native_ctx, Some(4096));
    assert!(i.has_template && i.thinking_template);
    assert_eq!(i.head_count_kv, vec![2, 2, 2, 2]);
    assert_eq!(i.kv_width(), 128, "head dim 256/4 = 64, keys + values");
    // Sizes come from the tensor offsets (sizes padded to 32 bytes).
    assert_eq!(i.layer_expert_bytes, vec![5024; 4]);
    assert_eq!(i.layer_bytes, vec![1024; 4]);
    assert_eq!(i.expert_bytes, 4 * 5024);
    assert_eq!(i.embd_bytes, 4096);
    assert_eq!(i.other_bytes, 2048);

    // Hybrid: only every 4th layer has attention; per-layer arrays work too.
    let p = write(tmp.path(), "hybrid.gguf", &model("toyhyb", 8, 100, 0, vec![("toyhyb.full_attention_interval", V::U32(4))]));
    assert_eq!(read(&p, B).unwrap().head_count_kv, vec![0, 0, 0, 2, 0, 0, 0, 2]);
    let p = write(tmp.path(), "perlayer.gguf", &gguf(&[
        ("general.architecture", V::Str("pl".into())),
        ("pl.block_count", V::U32(3)),
        ("pl.attention.head_count_kv", V::U32s(vec![4, 0, 8])),
    ], &[]));
    assert_eq!(read(&p, B).unwrap().head_count_kv, vec![4, 0, 8]);

    // Two shards: both read, totals add up.
    let one = model("toy", 2, 100, 0, vec![("split.count", V::U32(2))]);
    let two = gguf(&[("general.architecture", V::Str("toy".into()))], &[("blk.1.ffn.weight", 640)]);
    let p = write(tmp.path(), "toy-00001-of-00002.gguf", &one);
    write(tmp.path(), "toy-00002-of-00002.gguf", &two);
    let i = read(&p, B).unwrap();
    assert_eq!(i.shards, 2);
    assert_eq!(i.layer_bytes, vec![128, 128 + 640]);

    // Cached: the same answer; a changed file is read again.
    let p = write(tmp.path(), "c.gguf", &model("one", 1, 32, 0, vec![]));
    assert_eq!(read_cached(&p, B).unwrap().architecture, "one");
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(tmp.path(), "c.gguf", &model("two", 1, 32, 0, vec![("pad", V::U32(1))]));
    assert_eq!(read_cached(&p, B).unwrap().architecture, "two");
}

#[test]
fn test_damaged_files_never_panic_or_allocate_much() {
    let tmp = TempDir::new().unwrap();
    let good = model("toy", 4, 100, 0, vec![]);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("magic", { let mut b = good.clone(); b[0] = b'X'; b }),
        ("truncated", good[..good.len() / 3].to_vec()),
        ("empty", vec![]),
        ("version", { let mut b = good.clone(); b[4] = 99; b }),
        ("entries", { let mut b = good.clone(); b[16..24].copy_from_slice(&u64::MAX.to_le_bytes()); b }),
        // A key length of 2^60 bytes.
        ("length", { let mut b = good.clone(); b[24..32].copy_from_slice(&(1u64 << 60).to_le_bytes()); b }),
    ];
    for (name, bytes) in cases {
        let p = write(tmp.path(), &format!("{name}.gguf"), &bytes);
        let e = read(&p, B).expect_err(name);
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{name}: {e}");
    }
    // A header past the limit is refused even when it is well formed.
    let p = write(tmp.path(), "big.gguf", &good);
    assert!(read(&p, Bounds { header_max_bytes: 64, max_entries: 100_000 }).is_err());
}

#[test]
fn test_scanner_uses_the_header_over_the_file_name() {
    let tmp = TempDir::new().unwrap();
    let paths = orchid::platform::paths::RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    let dir = tmp.path().join("models");
    std::fs::create_dir_all(&dir).unwrap();
    // The name says nothing; the header says MoE, the qwen3.5 architecture,
    // a 4096 native context and a thinking template.
    write(&dir, "plain-model.gguf", &model("qwen35", 2, 64, 64, vec![
        ("qwen35.expert_count", V::U32(8)),
        ("tokenizer.chat_template", V::Str("<think>".into())),
    ]));
    // A projector named like weights: the `clip` architecture gives it away.
    write(&dir, "plain-model-vision.gguf", &gguf(&[("general.architecture", V::Str("clip".into()))], &[]));
    // Not a GGUF at all: still listed, from its name.
    write(&dir, "broken.gguf", b"nope");
    let found = orchid::profile::config::scan_models_dir(&paths, &dir.to_string_lossy()).unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    let m = found.iter().find(|m| m.gguf_path.ends_with("plain-model.gguf")).unwrap();
    assert_eq!(m.model_type, orchid::profile::config::ModelKind::Moe);
    assert_eq!(m.default_ctx, 4096);
    assert_eq!(m.family.as_deref(), Some("qwen3.5"));
    assert!(m.supports_thinking);
    assert!(m.mmproj_path.as_deref().is_some_and(|p| p.ends_with("plain-model-vision.gguf")));
    assert!(found.iter().any(|m| m.gguf_path.ends_with("broken.gguf")));
}

const GB: u64 = 1 << 30;

/// 10 layers: 0.1 GB attention + 1 GB experts each; 1 KV head of width 128.
fn toy() -> orchid::inference::gguf::GgufInfo {
    orchid::inference::gguf::GgufInfo {
        architecture: "toy".into(),
        layers: 10,
        embedding: Some(64),
        head_count: Some(1),
        head_count_kv: vec![1; 10],
        experts: 8,
        layer_bytes: vec![GB / 10; 10],
        layer_expert_bytes: vec![GB; 10],
        embd_bytes: GB / 2,
        other_bytes: GB / 4,
        ..Default::default()
    }
}

#[test]
fn test_fit_estimate_badges_splits_and_suggestion() {
    let info = toy();
    let allow = FitEstimate { overhead_mb: 0, margin_mb: 0, benchmark_tokens: 1 };
    // f16 KV cache (the shipped default may quantize it).
    let model = ModelProfile { kv_quant: None, ..ModelProfile::default() };
    let run = |m: &ModelProfile, mode, free: Option<u64>, ram: u64| {
        estimate(&Inputs { info: &info, model: m, ctx: 4096, mmproj_bytes: 0, mode, free_vram_mb: free, ram_available_mb: ram, allow: &allow })
    };
    // KV: 10 layers × 4096 × 1 head × 128 values × 2 bytes = 10 MiB.
    assert_eq!(run(&model, Mode::Fit, Some(64 * 1024), 0).kv_mb, 10);
    // Everything (11.25 GB + KV) fits in 16 GB.
    let e = run(&model, Mode::Fit, Some(16 * 1024), 32 * 1024);
    assert_eq!((e.badge, e.gpu_layers, e.experts_on_cpu), (Badge::Fits, 10, 0));
    // 6 GB: fit moves experts first; the suggestion is the smallest that fits.
    let e = run(&model, Mode::Fit, Some(6 * 1024), 32 * 1024);
    assert_eq!(e.badge, Badge::Partial);
    assert_eq!(e.gpu_layers, 10);
    assert_eq!(e.experts_on_cpu, 6, "the fewest expert layers moved that let the rest fit");
    assert!(e.gpu_mb <= 6 * 1024);
    // The model's own Experts on CPU turns llama.cpp's fit off and adds a
    // compute buffer the file can't predict: Unknown, with the note (0035).
    let pinned = ModelProfile { default_cpu_moe: Some(2), ..model.clone() };
    let e = run(&pinned, Mode::Fit, Some(64 * 1024), 32 * 1024);
    assert_eq!((e.badge, e.experts_on_cpu), (Badge::Unknown, 2));
    assert!(e.reason.contains("compute buffer"), "{}", e.reason);
    // A fixed -ngl 99 past the GPU: partial, with the warning.
    let e = run(&model, Mode::Layers(99), Some(6 * 1024), 32 * 1024);
    assert_eq!(e.badge, Badge::Partial);
    assert!(e.reason.contains("spill"), "{}", e.reason);
    // Fixed layers move the split: the last 4 layers on the GPU.
    let e = run(&model, Mode::Layers(4), Some(64 * 1024), 32 * 1024);
    assert_eq!(e.gpu_layers, 4);
    assert_eq!(e.gpu_mb, (4 * (GB + GB / 10) + 4 * (1 << 20)) >> 20, "4 × (experts + attention) + KV, no output head");
    // CPU, too large, unknown.
    assert_eq!(run(&model, Mode::Cpu, None, 32 * 1024).badge, Badge::Cpu);
    assert_eq!(run(&model, Mode::Cpu, None, 1024).badge, Badge::TooLarge);
    assert_eq!(run(&model, Mode::Fit, Some(1024), 2048).badge, Badge::TooLarge);
    assert_eq!(run(&model, Mode::Fit, None, 0).badge, Badge::Unknown);
    // The shipped allowances exist.
    assert!(AppConfig::default().fit_estimate.margin_mb > 0);
}

#[test]
fn test_ram_readouts_parse() {
    use orchid::platform::hardware::{parse_meminfo, parse_vm_stat};
    let mi = "MemTotal:       32768000 kB\nMemFree:         1000000 kB\nMemAvailable:   20000000 kB\n";
    assert_eq!(parse_meminfo(mi), (32768000 * 1024, 20000000 * 1024));
    let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               10.\nPages active:                            99.\nPages inactive:                           5.\nPages speculative:                        1.\n";
    assert_eq!(parse_vm_stat(vm), 16 * 16384);
    let (total, _) = orchid::platform::hardware::memory_bytes();
    if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        assert!(total > 0, "this OS reports RAM");
    }
}
