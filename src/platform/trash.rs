//! Move a file or folder to the Recycle Bin (07-ui §5, checklist F3): a
//! delete from the Files panel can be undone from Windows. Drives without a
//! Recycle Bin (some USB sticks) delete for good, as Explorer does.

use std::path::Path;

#[cfg(windows)]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };
    // pFrom is a list of paths ending with an empty one: two NULs.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    // SAFETY: `from` outlives the call and is double-NUL terminated.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(format!("Could not move {} to the Recycle Bin (code {rc:#x})", path.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    remove_now(path)
}

/// Delete for good (tests, and platforms without a trash).
pub fn remove_now(path: &Path) -> Result<(), String> {
    let r = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    r.map_err(|e| format!("Could not delete {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    /// Real Recycle Bin: run by hand (`cargo test --lib trash -- --ignored`);
    /// it leaves orchid-recycle-bin-check.txt in the Recycle Bin.
    #[test]
    #[ignore]
    fn moves_a_file_to_the_recycle_bin() {
        let dir = tempfile::TempDir::new().unwrap();
        let f = dir.path().join("orchid-recycle-bin-check.txt");
        std::fs::write(&f, "Orchid checked that Move to Recycle Bin works. Safe to delete.").unwrap();
        super::move_to_trash(&f).unwrap();
        assert!(!f.exists());
    }
}
