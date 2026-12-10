#![cfg_attr(not(test), windows_subsystem = "windows")]

use clap::Parser;
use orchid::api::{build_router, AppState};
use orchid::profile::config::load_config;
use orchid::lifecycle::{shutdown_services, ServerHandle};
use orchid::platform::paths::{PathOverrides, RuntimePaths};
use orchid::profile::presets::ensure_defaults_seeded;
use orchid::shell::{open_default_browser, run_app_browser_mode, run_webview_or_fallback};
use orchid::platform::win_job::{
    register_app_id_display_name, set_process_app_id, set_shortcut_app_id,
};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(name = "orchid", version, about = "Orchid Local AI Studio")]
struct Cli {
    /// Point window to Vite dev server (127.0.0.1:5173)
    #[arg(long)]
    dev: bool,

    /// Launch in dedicated Chromium app mode (Edge/Chrome/Brave) instead of WebView2
    #[arg(long)]
    app: bool,

    /// Open in default system browser instead of desktop window
    #[arg(long)]
    browser: bool,

    /// Override HTTP API port
    #[arg(long, default_value_t = 0)]
    port: u16,

    /// Headless remote server mode (Phase 2 v2 roadmap)
    #[arg(long)]
    server: bool,

    /// Portable zero-trace mode (Orchid Keiki runtime boundaries)
    #[arg(long)]
    portable: bool,

    /// Home folder (engine/, models/, Profile/, Sessions/). Default: the exe's folder
    #[arg(long)]
    home: Option<PathBuf>,

    /// Runtime folder for disposable data (browser profile, temp, logs)
    #[arg(long)]
    runtime: Option<PathBuf>,

    /// Import sessions and profile from an old Orchid folder (copy only) and exit
    #[arg(long)]
    migrate_from: Option<PathBuf>,

    /// Assign Orchid AppUserModelID to an existing Windows .lnk shortcut and exit
    #[arg(long)]
    set_shortcut_appid: Option<PathBuf>,
}

#[cfg(windows)]
fn attach_parent_console_if_present() -> bool {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
}

#[cfg(not(windows))]
fn attach_parent_console_if_present() -> bool {
    true
}

fn log_to_file(paths: &RuntimePaths, msg: &str) {
    use std::io::Write;
    if let Ok(mut fh) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log_path())
    {
        let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let _ = writeln!(fh, "[{ts}] {msg}");
    }
}

async fn wait_for_server(url: &str, timeout: Duration) -> bool {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(800))
        .no_proxy()
        .build()
        .unwrap();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(r) = client.get(url).send().await {
            if r.status().is_success() {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn main() -> std::process::ExitCode {
    let has_console = attach_parent_console_if_present();

    set_process_app_id();

    let cli = Cli::parse();

    if let Some(lnk_path) = cli.set_shortcut_appid.as_ref() {
        return match set_shortcut_app_id(lnk_path) {
            Ok(()) => {
                println!("Updated shortcut AppUserModelID: {}", lnk_path.display());
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Failed setting shortcut AppUserModelID: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }

    if cli.server {
        println!("Orchid Headless Server Mode (--server) is scheduled for Phase 2 (v2).");
        println!("Run `orchid.exe` for Desktop Studio mode (or `--app` / `--browser`).");
        return std::process::ExitCode::SUCCESS;
    }

    let mut paths = match RuntimePaths::detect(PathOverrides {
        portable: cli.portable,
        home: cli.home,
        runtime: cli.runtime,
    }) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed initializing runtime paths: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    paths.sweep_stale_portable_runtimes();
    if let Err(e) = paths.ensure_dirs() {
        eprintln!("Failed initializing Home/Runtime folders: {e}");
        return std::process::ExitCode::FAILURE;
    }

    if !paths.portable && cli.migrate_from.is_none() {
        register_app_id_display_name();
    }

    if !has_console {
        let log_paths = paths.clone();
        std::panic::set_hook(Box::new(move |info| {
            log_to_file(&log_paths, &format!("PANIC: {info}"));
        }));
    }

    if let Err(e) = ensure_defaults_seeded(&paths) {
        let msg = format!("[orchid] Warning seeding defaults: {e}");
        if has_console {
            eprintln!("{msg}");
        } else {
            log_to_file(&paths, &msg);
        }
    }

    let cfg = match load_config(&paths) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("Failed loading config.json: {e}");
            if has_console {
                eprintln!("{msg}");
            } else {
                log_to_file(&paths, &msg);
            }
            return std::process::ExitCode::FAILURE;
        }
    };
    paths.apply_sessions_dir(&cfg.sessions_dir);
    let _ = std::fs::create_dir_all(paths.sessions_dir());

    if let Some(old) = cli.migrate_from.as_ref() {
        return match orchid::library::migrate::migrate_from(&paths, old) {
            Ok(report) => {
                println!(
                    "Imported {} session(s), {} skipped. Log: {}",
                    report.sessions_imported.len(),
                    report.sessions_skipped.len(),
                    report.log_path
                );
                for note in &report.notes {
                    println!("  note: {note}");
                }
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Migration failed: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    orchid::library::retry_pending_renames(&paths);

    let port = if cli.port > 0 { cli.port } else { cfg.port };
    let api_base = format!("http://127.0.0.1:{port}");
    let ui_url = if cli.dev {
        "http://127.0.0.1:5173".to_string()
    } else {
        api_base.clone()
    };

    let state = AppState::new(paths.clone());
    let engine_for_cleanup = state.engine.clone();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed starting Tokio runtime: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let (shutdown_tx, rx_shutdown) = tokio::sync::oneshot::channel::<()>();
    let router = build_router(state.clone());
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

    let server_join = rt.spawn(async move {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[orchid] Failed binding {addr}: {e}");
                return;
            }
        };
        let make_svc = router.into_make_service_with_connect_info::<SocketAddr>();
        let _ = axum::serve(listener, make_svc)
            .with_graceful_shutdown(async move {
                let _ = rx_shutdown.await;
            })
            .await;
    });

    let status_url = format!("{api_base}/api/engine");
    if !rt.block_on(wait_for_server(&status_url, Duration::from_secs(10))) {
        let msg = format!("Failed to start Orchid HTTP backend on {api_base}.");
        if has_console {
            eprintln!("{msg}");
        } else {
            log_to_file(&paths, &msg);
        }
        rt.block_on(shutdown_services(
            &state,
            Some(ServerHandle { shutdown_tx, join: server_join }),
        ));
        drop(rt);
        paths.cleanup_portable_runtime();
        return std::process::ExitCode::FAILURE;
    }

    if cfg.auto_load_on_startup && !cfg.default_model_id.is_empty() {
        let model_id = cfg.default_model_id.clone();
        let eng = state.engine.clone();
        let p = state.paths.clone();
        if let Err(err) = rt.block_on(eng.load(&p, &model_id, None, false, None)) {
            let msg = format!("[orchid] Auto-load warning: {err}");
            if has_console {
                eprintln!("{msg}");
            } else {
                log_to_file(&paths, &msg);
            }
        }
    }

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let flag_ctrlc = shutdown_flag.clone();
    rt.spawn(async move {
        // Only raise the flag: every UI mode polls it and returns to the
        // ordered shutdown below.
        if tokio::signal::ctrl_c().await.is_ok() {
            flag_ctrlc.store(true, Ordering::Relaxed);
        }
    });

    let ui_res = if cli.browser {
        println!("Orchid running at {ui_url} (Ctrl+C to quit)");
        let res = open_default_browser(&ui_url);
        while !shutdown_flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
        res
    } else if cli.app {
        println!("Orchid running at {ui_url} (--app mode)");
        run_app_browser_mode(&paths, &ui_url, &shutdown_flag)
    } else {
        run_webview_or_fallback(&paths, &ui_url, shutdown_flag.clone())
    };

    if let Err(e) = ui_res {
        eprintln!("[orchid] UI host error: {e}");
    }

    // Ordered shutdown (spec 02-architecture §1): cancel turns -> stop HTTP
    // server -> unload engine; the UI host already released the WebView.
    rt.block_on(shutdown_services(
        &state,
        Some(ServerHandle { shutdown_tx, join: server_join }),
    ));
    drop(rt);
    // Last resort if the async unload timed out: kill via the Job Object.
    engine_for_cleanup.unload_sync();
    paths.cleanup_portable_runtime();

    std::process::ExitCode::SUCCESS
}
