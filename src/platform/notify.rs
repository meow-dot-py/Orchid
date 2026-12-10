//! Native Windows notifications (07-ui §6). WebView2 doesn't show web
//! notifications, so the page asks the server and this module shows a
//! balloon from a tray icon; Windows 10/11 present it as a toast with the
//! app's name and icon. The icon stays until the window is active again,
//! so a missed notification is still waiting there; clicking the toast
//! brings Orchid to the front.

use std::sync::atomic::{AtomicIsize, Ordering};

/// The main window, set by the desktop shell. 0 = no window (server or
/// browser mode), so nothing can be shown natively.
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Window message the tray icon sends (handled in `shell::win32_frame`).
pub const TRAY_CALLBACK: u32 = 0x8000 + 0x51; // WM_APP + 0x51
#[cfg(windows)]
const TRAY_ID: u32 = 7;

pub fn set_window(hwnd: isize) {
    MAIN_HWND.store(hwnd, Ordering::SeqCst);
}

/// True when the desktop window exists and can show notifications.
pub fn available() -> bool {
    cfg!(windows) && MAIN_HWND.load(Ordering::SeqCst) != 0
}

#[cfg(windows)]
fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

#[cfg(windows)]
pub fn show(title: &str, body: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_LARGE_ICON, NIIF_USER, NIM_ADD, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED};

    let raw = MAIN_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return Err("Notifications need the desktop window".into());
    }
    let hwnd = HWND(raw as *mut _);
    let icon = unsafe {
        GetModuleHandleW(None)
            .ok()
            .and_then(|m| {
                LoadImageW(HINSTANCE::from(m), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED).ok()
            })
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    };
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_TIP | NIF_INFO | NIF_MESSAGE,
        uCallbackMessage: TRAY_CALLBACK,
        hIcon: icon,
        dwInfoFlags: NIIF_USER | NIIF_LARGE_ICON,
        hBalloonIcon: icon,
        ..Default::default()
    };
    copy_wide(&mut nid.szTip, "Orchid");
    copy_wide(&mut nid.szInfoTitle, title);
    copy_wide(&mut nid.szInfo, body);
    // SAFETY: nid is fully initialised and lives across the calls.
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() || Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
    if !ok {
        return Err("Windows did not show the notification".into());
    }
    // Shown while Orchid is in front (the Settings test): there is no
    // "coming back" to clear the icon, so clear it after a while.
    if unsafe { GetForegroundWindow() } == hwnd {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(10));
            clear();
        });
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn show(_title: &str, _body: &str) -> Result<(), String> {
    Err("Native notifications are only on Windows".into())
}

/// Remove the tray icon (window active again, toast clicked, or exit).
#[cfg(windows)]
pub fn clear() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};
    let raw = MAIN_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(raw as *mut _),
        uID: TRAY_ID,
        ..Default::default()
    };
    // SAFETY: deleting an icon that isn't there just returns FALSE.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

#[cfg(not(windows))]
pub fn clear() {}
