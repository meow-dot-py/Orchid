//! Win32 frameless window chrome: hit-testing, maximize padding, icon.

#[cfg(windows)]
pub(crate) fn window_hwnd(
    window: &tao::window::Window,
) -> Option<windows::Win32::Foundation::HWND> {
    use tao::platform::windows::WindowExtWindows;
    let raw = window.hwnd();
    if raw == 0 {
        None
    } else {
        Some(windows::Win32::Foundation::HWND(raw as *mut _))
    }
}

#[cfg(windows)]
pub(crate) fn refresh_win32_frame(window: &tao::window::Window) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    };
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
}

/// What to do when Windows shuts down or the user signs out: the process ends
/// without the ordered shutdown.
#[cfg(windows)]
static ON_END_SESSION: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

#[cfg(windows)]
pub(crate) fn on_end_session(f: impl Fn() + Send + Sync + 'static) {
    let _ = ON_END_SESSION.set(Box::new(f));
}

#[cfg(windows)]
pub(crate) fn install_win32_frameless_and_icon(window: &tao::window::Window) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::MARGINS;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, GetWindowLongW, GetWindowRect, IsZoomed, LoadImageW, SendMessageW,
        SetWindowLongW, SetWindowPos, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, ICON_BIG,
        ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, NCCALCSIZE_PARAMS, SM_CXFRAME,
        SM_CXPADDEDBORDER, SM_CXSMICON, SM_CYSMICON, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, WM_NCCALCSIZE,
        WM_NCHITTEST, WM_SETICON, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
        WS_THICKFRAME,
    };

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uid: usize,
        _ref_data: usize,
    ) -> LRESULT {
        if msg == WM_NCCALCSIZE && wparam.0 == 1 {
            if IsZoomed(hwnd).as_bool() {
                let pad = GetSystemMetrics(SM_CXFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                params.rgrc[0].left += pad;
                params.rgrc[0].top += pad;
                params.rgrc[0].right -= pad;
                params.rgrc[0].bottom -= pad;
            }
            return LRESULT(0);
        }
        // Native notifications (platform::notify): back at the window, or a
        // click on the toast or tray icon, clears the waiting icon.
        if msg == crate::platform::notify::TRAY_CALLBACK {
            let ev = (lparam.0 & 0xFFFF) as u32;
            // NIN_BALLOONUSERCLICK = 0x405, WM_LBUTTONUP = 0x202
            if ev == 0x405 || ev == 0x202 {
                use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                crate::platform::notify::clear();
            }
            return LRESULT(0);
        }
        // WM_ACTIVATE (0x0006) with anything but WA_INACTIVE; WM_DESTROY (0x0002).
        if (msg == 0x0006 && (wparam.0 & 0xFFFF) != 0) || msg == 0x0002 {
            crate::platform::notify::clear();
        }
        // WM_ENDSESSION (0x0016): the session is really ending.
        if msg == 0x0016 && wparam.0 != 0 {
            if let Some(f) = ON_END_SESSION.get() {
                f();
            }
        }
        if msg == WM_NCHITTEST {
            // Resize from all 4 edges and 4 corners (07-ui §2): the WebView is
            // inset by RESIZE_BORDER_DIP, so this border reaches the window.
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            if !IsZoomed(hwnd).as_bool() {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                    let b = super::RESIZE_BORDER_DIP * dpi / 96;
                    let c = super::RESIZE_CORNER_DIP * dpi / 96;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let (l, r) = (x < rect.left + b, x >= rect.right - b);
                    let (t, bo) = (y < rect.top + b, y >= rect.bottom - b);
                    let (lc, rc) = (x < rect.left + c, x >= rect.right - c);
                    let (tc, bc) = (y < rect.top + c, y >= rect.bottom - c);
                    let hit = if (t && lc) || (l && tc) {
                        HTTOPLEFT
                    } else if (t && rc) || (r && tc) {
                        HTTOPRIGHT
                    } else if (bo && lc) || (l && bc) {
                        HTBOTTOMLEFT
                    } else if (bo && rc) || (r && bc) {
                        HTBOTTOMRIGHT
                    } else if t {
                        HTTOP
                    } else if bo {
                        HTBOTTOM
                    } else if l {
                        HTLEFT
                    } else if r {
                        HTRIGHT
                    } else {
                        return res;
                    };
                    return LRESULT(hit as isize);
                }
            }
            return res;
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    let Some(hwnd) = window_hwnd(window) else {
        return;
    };

    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let new_style = style
            | (WS_THICKFRAME.0 | WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0)
                as i32;
        SetWindowLongW(hwnd, GWL_STYLE, new_style);

        let _ = SetWindowSubclass(hwnd, Some(subclass_proc), 1, 0);
        crate::platform::notify::set_window(hwnd.0 as isize);

        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        if let Ok(hmod) = GetModuleHandleW(None) {
            let icon_res = PCWSTR(std::ptr::without_provenance(1)); // MAKEINTRESOURCEW(1): icon resource id
            let big = LoadImageW(
                HINSTANCE::from(hmod),
                icon_res,
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
            .ok();
            let small = LoadImageW(
                HINSTANCE::from(hmod),
                icon_res,
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_SHARED,
            )
            .ok()
            .or(big);
            if let Some(hicon) = big {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(hicon.0 as isize),
                );
            }
            if let Some(hicon) = small {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(hicon.0 as isize),
                );
            }
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

/// The window's restored ("normal") rectangle and whether it is maximized,
/// from the window placement (exact, and valid even while maximized).
pub(crate) fn normal_placement(window: &tao::window::Window) -> Option<([i32; 4], bool)> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    let hwnd = window_hwnd(window)?;
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: wp is a properly sized WINDOWPLACEMENT owned by this frame.
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    let r = wp.rcNormalPosition;
    Some(([r.left, r.top, r.right, r.bottom], wp.showCmd == SW_SHOWMAXIMIZED.0 as u32))
}

/// Restore the normal rectangle without showing the window.
pub(crate) fn set_normal_rect(window: &tao::window::Window, rect: [i32; 4]) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SetWindowPlacement, SW_HIDE, WINDOWPLACEMENT};
    let Some(hwnd) = window_hwnd(window) else { return };
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: as above; the window stays hidden (SW_HIDE) until revealed.
    unsafe {
        if GetWindowPlacement(hwnd, &mut wp).is_err() {
            return;
        }
        wp.showCmd = SW_HIDE.0 as u32;
        wp.rcNormalPosition = RECT { left: rect[0], top: rect[1], right: rect[2], bottom: rect[3] };
        let _ = SetWindowPlacement(hwnd, &wp);
    }
}
