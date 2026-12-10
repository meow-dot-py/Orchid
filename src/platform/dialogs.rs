//! Native dialogs for the local UI (the WebView has no folder picker).

/// Windows' own "Select folder" dialog. Blocks until the user picks or
/// cancels; returns the folder's path. Runs on its own COM (STA) thread.
#[cfg(windows)]
pub fn pick_folder(title: &str) -> Option<String> {
    let title = title.to_string();
    std::thread::spawn(move || {
        use windows::core::HSTRING;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        };
        // SAFETY: COM is initialized on this thread for its whole use, every
        // interface is released before CoUninitialize, and the returned
        // string is freed with CoTaskMemFree.
        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return None;
            }
            let picked = (|| -> windows::core::Result<String> {
                let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                dlg.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
                dlg.SetTitle(&HSTRING::from(title.as_str()))?;
                dlg.Show(HWND::default())?;
                let item = dlg.GetResult()?;
                let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                let s = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.0 as *const _));
                Ok(s)
            })();
            CoUninitialize();
            picked.ok().filter(|s| !s.is_empty())
        }
    })
    .join()
    .ok()
    .flatten()
}

#[cfg(not(windows))]
pub fn pick_folder(_title: &str) -> Option<String> {
    None
}
