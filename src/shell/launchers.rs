//! Chromium --app mode and default-browser launchers.

use crate::platform::paths::RuntimePaths;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

pub fn find_chromium_app_browser() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        r"C:\Program Files (x86)\BraveSoftware\Brave-Browser\Application\brave.exe",
    ];
    for p in candidates {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        for rel in [
            r"Microsoft\Edge\Application\msedge.exe",
            r"Google\Chrome\Application\chrome.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
        ] {
            let p = base.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(target_os = "macos")]
    for app in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ] {
        let p = PathBuf::from(app);
        if p.is_file() {
            return Some(p);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["msedge.exe", "chrome.exe", "brave.exe"]
    } else {
        &["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "brave-browser"]
    };
    for name in names {
        if let Some(found) = find_on_path(name) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn find_on_path(exe_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(exe_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn open_default_browser(url: &str) -> Result<(), String> {
    crate::platform::open::open_target(std::ffi::OsStr::new(url), false)
}

pub fn run_app_browser_mode(
    paths: &RuntimePaths,
    ui_url: &str,
    shutdown_rx: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let Some(browser_exe) = find_chromium_app_browser() else {
        println!(
            "No Chromium browser (msedge/chrome/brave) found; falling back to default browser."
        );
        open_default_browser(ui_url)?;
        while !shutdown_rx.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
        return Ok(());
    };

    let profile_dir = paths.browser_profile_dir();
    let _ = std::fs::create_dir_all(&profile_dir);
    // Chromium saves what was typed in the page to reopen it. Orchid's own
    // profile never reopens, so a draft must not stay there (03-storage §3.3).
    let drop_saved_tabs = || {
        for name in ["Sessions", "Sessions_Encrypted"] {
            crate::platform::paths::purge_dir(&profile_dir.join("Default").join(name));
        }
    };
    drop_saved_tabs();

    let mut cmd = Command::new(&browser_exe);
    cmd.arg(format!("--app={ui_url}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-sync");
    if paths.portable {
        cmd.arg("--incognito");
    }
    paths.configure_std_env(&mut cmd, false);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed launching {}: {e}", browser_exe.display()))?;

    while !shutdown_rx.load(std::sync::atomic::Ordering::Relaxed) {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break,
        }
    }

    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop_saved_tabs();
    Ok(())
}
