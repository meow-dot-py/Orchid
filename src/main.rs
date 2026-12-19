#![cfg_attr(not(test), windows_subsystem = "windows")]

use clap::Parser;
use orchid::api::{build_router, AppState};
use orchid::profile::config::load_config;
use orchid::lifecycle::{shutdown_services, ServerHandle};
use orchid::platform::instance;
use orchid::platform::paths::{PathOverrides, RuntimePaths};
use orchid::profile::presets::{ensure_defaults_seeded, refresh_unedited_copies};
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

    /// Serve the API only: no window, no browser (scripts, tests)
    #[arg(long)]
    no_ui: bool,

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

/// Wait until the server on `base` answers as this process: its
/// `/api/system/instance` nonce must be ours (decision 0030).
async fn wait_for_server(base: &str, nonce: &str, timeout: Duration) -> bool {
    let client = local_client();
    let url = format!("{base}/api/system/instance");
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(r) = client.get(&url).send().await {
            if let Ok(v) = r.json::<serde_json::Value>().await {
                if v["nonce"] == nonce {
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_millis(800)).no_proxy().build().unwrap()
}

/// Tell the user something at startup: the console if there is one, else a
/// message box (and the log).
fn startup_message(paths: &RuntimePaths, has_console: bool, text: &str) {
    if has_console {
        eprintln!("{text}");
    } else {
        log_to_file(paths, text);
        instance::show_message("Orchid", text);
    }
}

/// The same Home is already running (decision 0030): bring its window
/// forward, or open it in the browser when it has none, then exit.
fn hand_off(paths: &RuntimePaths, has_console: bool, open_ui: bool) -> std::process::ExitCode {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return std::process::ExitCode::FAILURE;
    };
    // The running one may still be starting: give it a few seconds.
    let reached = rt.block_on(async {
        let client = local_client();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(info) = instance::read_info(&paths.home) {
                let base = format!("http://127.0.0.1:{}", info.port);
                let ours = match client.get(format!("{base}/api/system/instance")).send().await {
                    Ok(r) => r.json::<serde_json::Value>().await.is_ok_and(|v| v["nonce"] == info.nonce.as_str()),
                    Err(_) => false,
                };
                if ours {
                    instance::allow_foreground(info.pid);
                    let focused = match client.post(format!("{base}/api/system/focus")).send().await {
                        Ok(r) => r.json::<serde_json::Value>().await.is_ok_and(|v| v["focused"] == true),
                        Err(_) => false,
                    };
                    if !focused && open_ui {
                        let _ = open_default_browser(&base);
                    }
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        false
    });
    if reached {
        if has_console {
            println!("Orchid is already running for this Home; brought it to the front.");
        }
        return std::process::ExitCode::SUCCESS;
    }
    startup_message(
        paths,
        has_console,
        &format!(
            "Orchid is already running for this Home ({}), but it isn't answering. If it seems stuck, end orchid.exe in Task Manager and start Orchid again.",
            paths.home.display()
        ),
    );
    std::process::ExitCode::FAILURE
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

    if let Err(e) = paths.ensure_dirs() {
        eprintln!("Failed initializing Home/Runtime folders: {e}");
        return std::process::ExitCode::FAILURE;
    }
    // One Orchid per Home (decision 0030), before anything touches sessions,
    // the engine or other runtimes.
    let instance_lock = match instance::acquire(&paths.home) {
        Ok(instance::Acquired::Owner(lock)) => lock,
        Ok(instance::Acquired::Running(_)) => return hand_off(&paths, has_console, !cli.no_ui),
        Err(e) => {
            eprintln!("Failed locking the Home folder: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    paths.sweep_stale_portable_runtimes();
    // Incognito chats a crash or a power cut left (03-storage §3.2).
    if let Err(e) = orchid::platform::incognito::sweep(&paths.incognito_root()) {
        log_to_file(&paths, &format!("[orchid] Could not delete old incognito chats, trying again next start: {e}"));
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

    // The profile follows the shipped defaults wherever the user changed
    // nothing (03-storage §2.1, decision 0044).
    if let Err(e) = ensure_defaults_seeded(&paths)
        .and_then(|_| refresh_unedited_copies(&paths))
        .and_then(|_| orchid::profile::config::tidy_config(&paths))
    {
        let msg = format!("[orchid] Warning preparing the profile: {e}");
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
    orchid::library::drop_unfinished_keeps(&paths);
    orchid::library::retry_pending_renames(&paths);
    // Chat copies that earlier builds left (03-storage §3.3).
    match orchid::platform::old_copies::clean(&paths) {
        Ok(true) => {}
        Ok(false) => log_to_file(&paths, "[orchid] The browser cache is in use by another Orchid: cleaning it at the next start."),
        Err(e) => log_to_file(&paths, &format!("[orchid] Could not clean the old browser cache: {e}")),
    }

    // The API port: `--port` exactly, else config's or the next free one
    // (another Home's Orchid may hold it). Bound now, so nothing can take it.
    let explicit_port = cli.port > 0;
    let wanted = if explicit_port { cli.port } else { cfg.port };
    let std_listener = match instance::bind_port(wanted, !explicit_port, 20) {
        Ok(l) => l,
        Err(e) => {
            startup_message(&paths, has_console, &format!("Orchid can't use port {wanted} ({e}). Another program is using it; set a different port with --port or in config.json."));
            return std::process::ExitCode::FAILURE;
        }
    };
    let _ = std_listener.set_nonblocking(true);
    let port = std_listener.local_addr().map(|a| a.port()).unwrap_or(wanted);
    let api_base = format!("http://127.0.0.1:{port}");
    let ui_url = if cli.dev {
        "http://127.0.0.1:5173".to_string()
    } else {
        api_base.clone()
    };

    let state = AppState::new(paths.clone());
    let ui_mode = if cli.no_ui { "none" } else if cli.browser { "browser" } else if cli.app { "app" } else { "window" };
    if let Ok(mut m) = state.instance.mode.lock() {
        *m = ui_mode.to_string();
    }
    // A second launch of this Home reaches the window through this channel.
    let focus_rx = if ui_mode == "window" {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        if let Ok(mut f) = state.instance.focus.lock() {
            *f = Some(tx);
        }
        Some(rx)
    } else {
        None
    };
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
        let listener = match tokio::net::TcpListener::from_std(std_listener) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[orchid] Failed serving {addr}: {e}");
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

    if !rt.block_on(wait_for_server(&api_base, &state.instance.nonce, Duration::from_secs(10))) {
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
    // Now a second launch of this Home can find us.
    let info = instance::InstanceInfo { pid: std::process::id(), port, nonce: state.instance.nonce.clone(), mode: ui_mode.to_string() };
    if let Err(e) = instance_lock.publish(&info) {
        log_to_file(&paths, &format!("[orchid] Could not write instance.json: {e}"));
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

    let ui_res = if cli.no_ui {
        println!("Orchid serving {api_base} with no UI (Ctrl+C to quit)");
        while !shutdown_flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    } else if cli.browser {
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
        run_webview_or_fallback(&paths, &ui_url, shutdown_flag.clone(), focus_rx)
    };

    if let Err(e) = ui_res {
        eprintln!("[orchid] UI host error: {e}");
    }

    // Last resort (02-architecture §1): a process that lost its window must
    // not linger holding the Home, its port and its files. The Job Object
    // still kills llama-server and tool processes when we exit.
    let started = Instant::now();
    let watchdog_paths = paths.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        log_to_file(&watchdog_paths, "[orchid] Shutdown took over 15 s after the window closed; exiting anyway (watchdog).");
        std::process::exit(0);
    });
    let step = |name: &str| log_to_file(&paths, &format!("[orchid] shutdown: {name} ({} ms)", started.elapsed().as_millis()));

    // Ordered shutdown (spec 02-architecture §1): cancel turns -> stop HTTP
    // server -> unload engine; the UI host already released the WebView.
    step("window closed");
    rt.block_on(shutdown_services(
        &state,
        Some(ServerHandle { shutdown_tx, join: server_join }),
    ));
    step("services stopped");
    // Bounded: a blocking task still running must not hold the exit.
    rt.shutdown_timeout(Duration::from_secs(3));
    step("runtime stopped");
    // Last resort if the async unload timed out: kill via the Job Object.
    engine_for_cleanup.unload_sync();
    let left = paths.incognito.close(5);
    if left > 0 {
        log_to_file(&paths, &format!("[orchid] {left} file(s) of incognito chats are open in another program: deleting them at the next start."));
    }
    paths.cleanup_portable_runtime();
    drop(instance_lock);
    step("done");

    std::process::ExitCode::SUCCESS
}
