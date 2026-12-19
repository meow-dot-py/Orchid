//! tao + wry WebView2 window with the pywebview-compatible IPC shim.

use super::launchers::run_app_browser_mode;
#[cfg(windows)]
use super::win32_frame::{install_win32_frameless_and_icon, normal_placement, refresh_win32_frame, set_normal_rect};
use crate::platform::paths::RuntimePaths;
use std::time::Duration;

#[derive(Debug)]
pub(crate) enum UiEvent {
    Reveal,
    Ipc(String),
    /// The same Home was launched again: come to the front (decision 0030).
    Focus,
}

pub fn run_webview_or_fallback(
    paths: &RuntimePaths,
    ui_url: &str,
    shutdown_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    focus: Option<std::sync::mpsc::Receiver<()>>,
) -> Result<(), String> {
    if let Err(err) = run_webview_window(paths, ui_url, &shutdown_flag, focus) {
        eprintln!("[orchid] WebView2 unavailable ({err}); falling back to Chromium --app mode.");
        return run_app_browser_mode(paths, ui_url, &shutdown_flag);
    }
    Ok(())
}

pub(crate) fn run_webview_window(
    paths: &RuntimePaths,
    ui_url: &str,
    shutdown_flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    focus: Option<std::sync::mpsc::Receiver<()>>,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::window::WindowBuilder;
    use wry::{PageLoadEvent, WebContext, WebViewBuilder};

    let webview_dir = paths.webview2_dir();
    let _ = std::fs::create_dir_all(&webview_dir);

    let mut event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    let proxy_load = event_loop.create_proxy();
    let proxy_timer = event_loop.create_proxy();
    let proxy_ipc = event_loop.create_proxy();
    if let Some(rx) = focus {
        let proxy_focus = event_loop.create_proxy();
        // Ends when the API side drops its sender.
        std::thread::spawn(move || {
            for () in rx {
                let _ = proxy_focus.send_event(UiEvent::Focus);
            }
        });
    }

    let state_path = paths.runtime.join("window-state.json");
    let saved = WindowState::load(&state_path);
    let window = WindowBuilder::new()
        .with_title("Orchid")
        .with_inner_size(LogicalSize::new(1360.0, 860.0))
        .with_min_inner_size(LogicalSize::new(900.0, 620.0))
        .with_background_color((13, 15, 18, 255))
        .with_visible(false)
        .with_decorations(true)
        .build(&event_loop)
        .map_err(|e| format!("Failed creating window: {e}"))?;
    #[cfg(windows)]
    install_win32_frameless_and_icon(&window);
    // Incognito chats go with the Windows session (03-storage §3.2).
    #[cfg(windows)]
    {
        let run = paths.incognito.clone();
        super::win32_frame::on_end_session(move || {
            run.close(2);
        });
    }
    // Restore the last size and position, only if still on a connected
    // monitor; then the maximized state (07-ui §2).
    #[cfg(windows)]
    if let Some(st) = &saved {
        let on_screen = window.available_monitors().any(|m| {
            let (p, z) = (m.position(), m.size());
            st.rect[0] >= p.x - 40 && st.rect[1] >= p.y - 10 && st.rect[0] < p.x + z.width as i32 - 80 && st.rect[1] < p.y + z.height as i32 - 80
        });
        if on_screen {
            set_normal_rect(&window, st.rect);
        }
        if st.maximized {
            window.set_maximized(true);
        }
    }

    let mut web_context = WebContext::new(Some(webview_dir));

    let init_script = r#"
        (function() {
            if (!window.pywebview) {
                window.pywebview = {
                    api: {
                        minimize: function() { window.ipc.postMessage('minimize'); },
                        toggle_maximize: function() { window.ipc.postMessage('toggle_maximize'); },
                        start_drag: function() { window.ipc.postMessage('start_drag'); },
                        close: function() { window.ipc.postMessage('close'); }
                    }
                };
                window.dispatchEvent(new Event('pywebviewready'));
            }
        })();
    "#;

    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_url(ui_url)
        .with_background_color((13, 15, 18, 255))
        .with_initialization_script(init_script)
        .with_ipc_handler(move |req| {
            let _ = proxy_ipc.send_event(UiEvent::Ipc(req.body().to_string()));
        })
        .with_on_page_load_handler(move |ev, _| {
            if matches!(ev, PageLoadEvent::Finished) {
                let _ = proxy_load.send_event(UiEvent::Reveal);
            }
        })
        .build_as_child(&window)
        .map_err(|e| format!("WebView2 init failed: {e}"))?;
    layout_webview(&window, &webview);

    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(3500));
        let _ = proxy_timer.send_event(UiEvent::Reveal);
    });

    let mut shown_once = false;
    let flag = shutdown_flag.clone();

    // `run_return` (not `run`) so control comes back to `main` for the
    // ordered shutdown (spec 02-architecture §1). The flag is polled so that
    // Ctrl+C from an attached console closes the window too.
    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(250));
        if flag.load(Ordering::Relaxed) {
            *control_flow = ControlFlow::Exit;
            return;
        }

        match event {
            Event::UserEvent(UiEvent::Reveal) => {
                if !shown_once {
                    shown_once = true;
                    window.set_visible(true);
                    #[cfg(windows)]
                    refresh_win32_frame(&window);
                }
            }
            Event::UserEvent(UiEvent::Focus) => {
                if !shown_once {
                    shown_once = true;
                    window.set_visible(true);
                    #[cfg(windows)]
                    refresh_win32_frame(&window);
                }
                window.set_minimized(false);
                window.set_focus();
            }
            Event::UserEvent(UiEvent::Ipc(cmd)) => match cmd.as_str() {
                "minimize" => window.set_minimized(true),
                "toggle_maximize" => window.set_maximized(!window.is_maximized()),
                "start_drag" => {
                    let _ = window.drag_window();
                }
                "close" => *control_flow = ControlFlow::Exit,
                _ => {}
            },
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. },
                ..
            } => layout_webview(&window, &webview),
            _ => {}
        }
    });

    if let Some(st) = WindowState::capture(&window) {
        st.save(&state_path);
    }
    // Release WebView2 before its profile folder may be wiped (portable mode).
    window.set_visible(false);
    drop(webview);
    drop(web_context);
    drop(window);
    Ok(())
}

/// Inset the WebView so the window's own border takes resize hits (07-ui
/// §2); a maximized window has no border.
fn layout_webview(window: &tao::window::Window, webview: &wry::WebView) {
    let size = window.inner_size();
    let b = if window.is_maximized() {
        0
    } else {
        (super::RESIZE_BORDER_DIP as f64 * window.scale_factor()).round() as u32
    };
    let _ = webview.set_bounds(wry::Rect {
        position: wry::dpi::PhysicalPosition::new(b as i32, b as i32).into(),
        size: wry::dpi::PhysicalSize::new(size.width.saturating_sub(2 * b), size.height.saturating_sub(2 * b)).into(),
    });
}

/// Size, position and maximized state, restored at the next launch (07-ui
/// §2). Kept in Runtime: it describes this PC's screens, not the user's data.
/// The rectangle is the window placement's normal rectangle, so it is exact
/// and survives maximizing.
#[derive(serde::Serialize, serde::Deserialize)]
struct WindowState {
    /// left, top, right, bottom (physical pixels).
    rect: [i32; 4],
    maximized: bool,
}

impl WindowState {
    fn load(path: &std::path::Path) -> Option<Self> {
        let s: Self = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let (w, h) = (s.rect[2] - s.rect[0], s.rect[3] - s.rect[1]);
        (w >= 600 && h >= 400 && w < 20_000 && h < 20_000).then_some(s)
    }

    #[cfg(windows)]
    fn capture(window: &tao::window::Window) -> Option<Self> {
        normal_placement(window).map(|(rect, maximized)| Self { rect, maximized })
    }

    #[cfg(not(windows))]
    fn capture(_window: &tao::window::Window) -> Option<Self> {
        None
    }

    fn save(&self, path: &std::path::Path) {
        let _ = std::fs::write(path, serde_json::to_string(self).unwrap_or_default());
    }
}
