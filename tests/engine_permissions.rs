use orchid::profile::config::{
    default_samplers_for_model, AppConfig, ModelProfile, ModelsRegistry, SamplerProfile,
};
use orchid::inference::engine::{build_llama_args, HardwareTierOverrides, LoadPlan};
use orchid::inference::engines::Selection;

/// A GPU chosen on a Vulkan engine, KV quantization on.
fn sel(device: Option<&str>, cpu: bool) -> Selection {
    Selection { engine: "vulkan".into(), exe: "engine/vulkan/llama-server.exe".into(), device: device.map(String::from), cpu }
}
use orchid::platform::paths::RuntimePaths;
use orchid::permissions::{default_permissions, effective_permission, ExecutionController, PermissionLevel};
use orchid::tools::get_active_schemas;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

#[test]
fn test_build_llama_args_moe_and_vision() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let cfg = AppConfig::default();

    let moe = ModelProfile {
        id: "qwen4-35b-a3b".into(),
        label: "Qwen4 35B-A3B".into(),
        model_type: "moe".into(),
        gguf_path: "models/Qwen4-35B-A3B/qwen4.gguf".into(),
        mmproj_path: Some("models/Qwen4-35B-A3B/qwen4-mmproj.gguf".into()),
        default_ctx: 16384,
        default_cpu_moe: Some(34),
        mmproj_cpu_moe_delta: 2,
        kv_quant: None,
        supports_thinking: true,
        cache_reuse: 0,
        extra_args: vec![
            "--lazy-mode".into(),
            "on".into(),
            "-ot".into(),
            "per_layer_token_embd=CPU".into(),
        ],
        samplers_thinking: None,
        samplers_instruct: None,
        family: None,
        ..ModelProfile::default()
    };

    let args_text = build_llama_args(&moe, 24576, false, &cfg, &paths, None, &LoadPlan { sel: &sel(Some("Vulkan0"), false), kv_quant: true });
    let idx_c = args_text.iter().position(|x| x == "-c").unwrap();
    assert_eq!(args_text[idx_c + 1], "24576");
    let idx_moe = args_text.iter().position(|x| x == "--n-cpu-moe").unwrap();
    assert_eq!(args_text[idx_moe + 1], "34");
    assert!(!args_text.contains(&"--mmproj".to_string()));
    assert!(args_text.contains(&"--reasoning-budget-message".to_string()));
    let idx_m = args_text.iter().position(|x| x == "-m").unwrap();
    assert_eq!(
        Path::new(&args_text[idx_m + 1]),
        paths.home.join("models/Qwen4-35B-A3B/qwen4.gguf")
    );
    assert!(args_text.contains(&"--lazy-mode".to_string()));
    assert!(args_text.contains(&"per_layer_token_embd=CPU".to_string()));
    assert!(!args_text.contains(&"--cache-reuse".to_string()));

    let args_vis = build_llama_args(&moe, 16384, true, &cfg, &paths, None, &LoadPlan { sel: &sel(Some("Vulkan0"), false), kv_quant: true });
    let idx_moe_v = args_vis.iter().position(|x| x == "--n-cpu-moe").unwrap();
    assert_eq!(args_vis[idx_moe_v + 1], "36");
    let idx_mm = args_vis.iter().position(|x| x == "--mmproj").unwrap();
    assert!(Path::new(&args_vis[idx_mm + 1]).is_absolute());
    #[cfg(windows)]
    assert_eq!(
        paths.resolve_project_path("D:/Models/test.gguf"),
        Path::new("D:/Models/test.gguf")
    );

    // HardwareTierOverrides hook check
    let ov = HardwareTierOverrides {
        ngl: Some(20),
        cpu_moe: Some(40),
        ctx: Some(8192),
        threads: Some(4),
        load_mode: None,
    };
    let args_ov = build_llama_args(&moe, 16384, false, &cfg, &paths, Some(&ov), &LoadPlan { sel: &sel(Some("Vulkan0"), false), kv_quant: true });
    assert_eq!(args_ov[args_ov.iter().position(|x| x == "-ngl").unwrap() + 1], "20");
    assert_eq!(args_ov[args_ov.iter().position(|x| x == "--n-cpu-moe").unwrap() + 1], "40");
    assert_eq!(args_ov[args_ov.iter().position(|x| x == "-c").unwrap() + 1], "8192");
    assert_eq!(args_ov[args_ov.iter().position(|x| x == "-t").unwrap() + 1], "4");
}

#[test]
fn test_build_llama_args_dense_non_thinking_and_kv_quant_serde() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let cfg = AppConfig::default();

    let llama = ModelProfile {
        id: "llama31".into(),
        label: "Llama 3.1 8B".into(),
        model_type: "dense".into(),
        gguf_path: "D:/Models/llama31.gguf".into(),
        mmproj_path: None,
        default_ctx: 16384,
        default_cpu_moe: None,
        mmproj_cpu_moe_delta: 2,
        kv_quant: Some("q8_0".into()),
        supports_thinking: false,
        cache_reuse: 256,
        extra_args: vec![],
        samplers_thinking: Some(SamplerProfile {
            temperature: 1.0,
            presence_penalty: 0.0,
            ..Default::default()
        }),
        samplers_instruct: Some(SamplerProfile {
            temperature: 0.7,
            top_p: 0.8,
            presence_penalty: 1.5,
            ..Default::default()
        }),
        family: None,
        ..ModelProfile::default()
    };

    let args = build_llama_args(&llama, 8192, false, &cfg, &paths, None, &LoadPlan { sel: &sel(Some("Vulkan0"), false), kv_quant: true });
    assert!(args.contains(&"-ctk".to_string()) && args.contains(&"q8_0".to_string()));
    // --device from the selection; the KV retry drops -ctk/-ctv; cpu means -ngl 0.
    assert_eq!(args[args.iter().position(|x| x == "--device").unwrap() + 1], "Vulkan0");
    let retry = build_llama_args(&llama, 8192, false, &cfg, &paths, None, &LoadPlan { sel: &sel(Some("Vulkan0"), false), kv_quant: false });
    assert!(!retry.contains(&"-ctk".to_string()) && !retry.contains(&"-ctv".to_string()));
    let cpu = build_llama_args(&llama, 8192, false, &cfg, &paths, None, &LoadPlan { sel: &sel(None, true), kv_quant: true });
    assert_eq!(cpu[cpu.iter().position(|x| x == "-ngl").unwrap() + 1], "0");
    assert!(!cpu.contains(&"--device".to_string()));
    assert_eq!(cpu[0], "engine/vulkan/llama-server.exe");
    let idx_cr = args.iter().position(|x| x == "--cache-reuse").unwrap();
    assert_eq!(args[idx_cr + 1], "256");
    assert!(!args.contains(&"--n-cpu-moe".to_string()));
    assert!(!args.contains(&"--reasoning-budget-message".to_string()));
    assert!((default_samplers_for_model(Some(&llama), "med".into()).presence_penalty - 1.5).abs() < 1e-6);

    let q4 = ModelProfile {
        id: "q4".into(),
        label: "Q4".into(),
        gguf_path: "D:/Models/q4.gguf".into(),
        supports_thinking: true,
        samplers_thinking: Some(SamplerProfile {
            temperature: 1.0,
            presence_penalty: 0.0,
            ..Default::default()
        }),
        samplers_instruct: Some(SamplerProfile {
            temperature: 0.7,
            presence_penalty: 1.5,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!((default_samplers_for_model(Some(&q4), "med".into()).presence_penalty - 0.0).abs() < 1e-6);
    assert!((default_samplers_for_model(Some(&q4), "off".into()).presence_penalty - 1.5).abs() < 1e-6);

    // Explicit null vs omitted kv_quant deserialization
    let reg: ModelsRegistry = serde_json::from_str(
        r#"{"models":[
            {"id":"a","label":"A","gguf_path":"a.gguf","kv_quant":null},
            {"id":"b","label":"B","gguf_path":"b.gguf"}
        ]}"#,
    )
    .unwrap();
    assert_eq!(reg.models[0].kv_quant, None);
    assert_eq!(reg.models[1].kv_quant.as_deref(), Some("q8_0"));
}

#[cfg(windows)]
#[test]
fn test_windows_job_object_creation_and_kill_on_close() {
    use orchid::platform::win_job::WindowsJobObject;
    use std::process::{Command, Stdio};
    let mut job = WindowsJobObject::new(0).unwrap();
    assert!(job.is_valid());

    // Spawn a harmless long-running child process and assign to Job Object.
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    job.assign_pid(pid).unwrap();

    // Closing the Job Object handle must immediately terminate the child process via KILL_ON_JOB_CLOSE.
    job.close();
    assert!(!job.is_valid());

    let start = std::time::Instant::now();
    loop {
        if let Some(_status) = child.try_wait().unwrap() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "Child process was not terminated by Job Object close"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn test_plan_mode_non_destructive_overlay_and_sorted_schemas() {
    let mut perms = default_permissions();
    perms.insert("shell".into(), "auto".into());
    perms.insert("web_search".into(), "auto".into());

    assert_eq!(effective_permission("shell", &perms, false), "auto");
    assert_eq!(effective_permission("shell", &perms, true), "off");
    assert_eq!(effective_permission("files_write", &perms, true), "off");
    assert_eq!(effective_permission("calc", &perms, true), "auto");
    assert_eq!(perms.get("shell").copied(), Some(PermissionLevel::Auto));

    let schemas = get_active_schemas(&perms, true);
    let names: Vec<String> = schemas
        .iter()
        .map(|s| s["function"]["name"].as_str().unwrap().to_string())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(!names.contains(&"run_command".to_string()));
    assert!(!names.contains(&"edit_file".to_string()));
    assert!(names.contains(&"web_search".to_string()));
}

#[tokio::test]
async fn test_approval_queue_and_cancel() {
    let ctrl = ExecutionController::new();
    ctrl.start_turn("s1", "t1", true).unwrap();
    let handle = ctrl.create_approval("s1", "files_write");
    let aid = handle.approval_id.clone();

    let ctrl_clone = ctrl.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(ctrl_clone.resolve_approval(&aid, true));
    });

    let approved = tokio::time::timeout(Duration::from_secs(1), handle.rx)
        .await
        .unwrap()
        .unwrap();
    assert!(approved);

    let handle2 = ctrl.create_approval("s1", "shell");
    assert!(ctrl.cancel_session("s1"));
    let approved2 = tokio::time::timeout(Duration::from_secs(1), handle2.rx)
        .await
        .unwrap()
        .unwrap();
    assert!(!approved2);
    ctrl.end_turn("s1");
}
