//! Desktop UI host: WebView2 window, Win32 frameless chrome, Chromium --app and browser launchers.

mod launchers;
#[cfg(all(windows, feature = "desktop"))]
mod webview;
#[cfg(all(windows, feature = "desktop"))]
mod win32_frame;

pub use launchers::{find_chromium_app_browser, open_default_browser, run_app_browser_mode};
#[cfg(all(windows, feature = "desktop"))]
pub use webview::run_webview_or_fallback;

/// Without Orchid's own window (Linux, macOS, or `--no-default-features`):
/// a Chromium `--app` window when one is installed, else the default browser.
#[cfg(not(all(windows, feature = "desktop")))]
pub fn run_webview_or_fallback(
    paths: &crate::platform::paths::RuntimePaths,
    ui_url: &str,
    shutdown_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _focus: Option<std::sync::mpsc::Receiver<()>>,
) -> Result<(), String> {
    run_app_browser_mode(paths, ui_url, &shutdown_flag)
}

/// Resize zone around the window, in device-independent pixels (07-ui §2):
/// the WebView is inset by this much so the edges reach the window.
#[cfg(all(windows, feature = "desktop"))]
pub(crate) const RESIZE_BORDER_DIP: i32 = 6;
/// Corner zones are a little larger.
#[cfg(all(windows, feature = "desktop"))]
pub(crate) const RESIZE_CORNER_DIP: i32 = 8;
