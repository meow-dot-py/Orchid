//! Engine lifecycle against a real child process (`examples/fake_llama_server.rs`).

mod common;

use common::fake_llama_exe;

use orchid::api::AppState;
use orchid::inference::engine::EngineState;
use orchid::lifecycle::shutdown_services;
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{save_config, save_models, AppConfig, ModelProfile, ModelsRegistry};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok()
}

struct Fixture {
    _tmp: TempDir,
    paths: RuntimePaths,
    port: u16,
}

fn setup(portable: bool, extra_args: &[&str]) -> Fixture {
    setup_kv(portable, extra_args, None)
}

fn setup_kv(portable: bool, extra_args: &[&str], kv_quant: Option<&str>) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let mut paths = RuntimePaths::for_test(tmp.path(), portable);
    if portable {
        paths.owns_ephemeral_runtime = true;
    }
    paths.ensure_dirs().unwrap();
    std::fs::create_dir_all(paths.profile_dir()).unwrap();

    let port = free_port();
    let gguf = tmp.path().join("model.gguf");
    std::fs::write(&gguf, b"not a real model").unwrap();

    let cfg = AppConfig {
        llama_port: port,
        llama_server_path: fake_llama_exe().to_string_lossy().into_owned(),
        ..AppConfig::default()
    };
    save_config(&paths, cfg).unwrap();
    let model = ModelProfile {
        id: "fake".into(),
        label: "Fake".into(),
        gguf_path: gguf.to_string_lossy().into_owned(),
        kv_quant: kv_quant.map(String::from),
        supports_thinking: false,
        extra_args: extra_args.iter().map(|s| s.to_string()).collect(),
        ..ModelProfile::default()
    };
    save_models(
        &paths,
        ModelsRegistry {
            models: vec![model],
        },
    )
    .unwrap();
    Fixture {
        _tmp: tmp,
        paths,
        port,
    }
}

#[tokio::test]
async fn test_engine_reports_crash_after_ready() {
    let fx = setup(false, &["--fake-exit-after-ms", "700"]);
    let state = AppState::new(fx.paths.clone());

    let st = state
        .engine
        .load(&fx.paths, "fake", Some(4096), false, None)
        .await
        .expect("fake engine loads");
    assert_eq!(st.state, EngineState::Ready);

    // The child exits on its own; status() must notice without a new turn.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last = state.engine.status();
    while last.state == EngineState::Ready && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        last = state.engine.status();
    }
    assert_eq!(
        last.state,
        EngineState::Error,
        "crashed engine still reported {last:?}"
    );
    let err = last.error.unwrap_or_default();
    assert!(err.contains("exited unexpectedly (3)"), "{err}");
    assert!(!state.engine.proc_alive());

    // A new load after the crash works normally.
    let fx2 = setup(false, &[]);
    let st2 = state
        .engine
        .load(&fx2.paths, "fake", Some(4096), false, None)
        .await;
    assert_eq!(st2.unwrap().state, EngineState::Ready);
    state.engine.unload().await;
}

/// Engines (04-inference §2.1): the manual path is the engine `custom`,
/// its probed device goes to `--device`; a backend that rejects the
/// quantized KV cache gets one retry without it, with a notice.
#[tokio::test]
async fn test_engine_choice_and_kv_retry() {
    let fx = setup_kv(false, &["--fake-reject-ctk"], Some("q8_0"));
    let state = AppState::new(fx.paths.clone());
    let st = state.engine.load(&fx.paths, "fake", Some(4096), false, None).await.expect("loads on the retry");
    assert_eq!(st.state, EngineState::Ready);
    assert_eq!(st.engine.as_deref(), Some("custom"));
    assert_eq!(st.device.as_deref(), Some("Vulkan0"));
    assert!(st.notice.as_deref().unwrap_or("").contains("without KV quantization"), "{st:?}");
    let logs = state.engine.logs().join("
");
    assert!(logs.contains("--device Vulkan0") && logs.contains("retrying without KV cache quantization"), "{logs}");

    // Choosing the CPU reloads on the next ensure_loaded, with -ngl 0.
    let mut cfg = orchid::profile::config::load_config(&fx.paths).unwrap();
    cfg.engine_device = "cpu".into();
    save_config(&fx.paths, cfg).unwrap();
    let st = state.engine.ensure_loaded(&fx.paths, "fake", 4096, false, None).await.unwrap();
    assert_eq!(st.device.as_deref(), Some("cpu"));
    assert!(state.engine.logs().iter().rev().find(|l| l.contains("Spawning")).unwrap().contains("-ngl 0"));
    state.engine.unload().await;
}

#[tokio::test]
async fn test_ordered_shutdown_kills_engine_and_wipes_portable_runtime() {
    let fx = setup(true, &[]);
    let work_dir = fx.paths.runtime.clone();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(work_dir.join("orchid.log"), "trace").unwrap();
    let state = AppState::new(fx.paths.clone());

    state
        .engine
        .load(&fx.paths, "fake", Some(4096), false, None)
        .await
        .expect("fake engine loads");
    assert!(port_open(fx.port), "fake llama-server should be listening");

    shutdown_services(&state, None).await;
    assert_eq!(state.engine.status().state, EngineState::Idle);
    assert!(!state.engine.proc_alive());

    let deadline = Instant::now() + Duration::from_secs(5);
    while port_open(fx.port) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!port_open(fx.port), "engine process survived shutdown");

    fx.paths.cleanup_portable_runtime();
    assert!(
        !work_dir.exists(),
        "portable runtime left a trace at {}",
        work_dir.display()
    );
}

/// A cloud model never reaches llama-server, and an empty GGUF path (which
/// resolves to the Home folder) is refused instead of handed over.
#[tokio::test]
async fn test_engine_refuses_cloud_models_and_empty_paths() {
    let fx = setup(false, &[]);
    let mut reg = orchid::profile::config::load_models(&fx.paths).unwrap();
    reg.models.push(ModelProfile { id: "cloudy".into(), label: "Cloudy".into(), provider: "gem".into(), remote_model: Some("g".into()), ..ModelProfile::default() });
    reg.models.push(ModelProfile { id: "nopath".into(), label: "No path".into(), gguf_path: String::new(), ..ModelProfile::default() });
    save_models(&fx.paths, reg).unwrap();
    let state = AppState::new(fx.paths.clone());

    let err = state.engine.load(&fx.paths, "cloudy", Some(4096), false, None).await.unwrap_err();
    assert!(err.contains("cloud model"), "{err}");
    assert_eq!(state.engine.status().state, EngineState::Idle, "a refused cloud load leaves the engine alone");
    let err = state.engine.load(&fx.paths, "nopath", Some(4096), false, None).await.unwrap_err();
    assert!(err.contains("GGUF file not found"), "{err}");
    assert!(!state.engine.logs().iter().any(|l| l.contains("Spawning")), "llama-server was never started");
}

/// Decision 0030: another Home's llama-server holds the configured port. The
/// engine starts on a port of its own and local requests follow it.
#[tokio::test]
async fn test_engine_moves_off_a_taken_port_and_requests_follow() {
    let fx = setup(false, &[]);
    let squatter = TcpListener::bind(("127.0.0.1", fx.port)).unwrap();
    let state = AppState::new(fx.paths.clone());
    let st = state.engine.load(&fx.paths, "fake", Some(4096), false, None).await.expect("loads on another port");
    assert_eq!(st.state, EngineState::Ready);
    let got = fx.paths.llama_port(fx.port);
    assert_ne!(got, fx.port, "it moved off the taken port");
    assert!(port_open(got));

    // A local endpoint resolved now points at the port the engine got.
    let cfg = orchid::profile::config::load_config(&fx.paths).unwrap();
    let model = orchid::profile::config::get_model_by_id(&fx.paths, "fake").unwrap().unwrap();
    let ep = orchid::inference::providers::endpoint_for(&fx.paths, &cfg, &state.creds, &model).unwrap();
    assert_eq!(ep.url(), format!("http://127.0.0.1:{got}/v1/chat/completions"));

    // A reload keeps that port.
    state.engine.ensure_loaded(&fx.paths, "fake", 2048, false, None).await.unwrap();
    assert_eq!(fx.paths.llama_port(fx.port), got);
    state.engine.unload().await;
    drop(squatter);
}
