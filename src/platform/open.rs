//! Open a file, folder or link with the system's default app: ShellExecute
//! on Windows, `open` on macOS, `xdg-open` elsewhere (roadmap Phase 7.5).

use std::ffi::OsStr;

/// `folder` shows a folder in the file manager (Explorer's "explore" verb).
#[cfg(windows)]
pub fn open_target(target: &OsStr, folder: bool) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let t = HSTRING::from(target);
    let verb = if folder { w!("explore") } else { w!("open") };
    // SAFETY: plain ShellExecuteW call with owned wide strings.
    let res = unsafe { ShellExecuteW(None, verb, &t, None, None, SW_SHOWNORMAL) };
    if (res.0 as isize) <= 32 {
        return Err(format!("Windows could not open it (code {})", res.0 as isize));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn open_target(target: &OsStr, _folder: bool) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not run {opener}: {e}"))
}
