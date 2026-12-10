//! Session ids, session roots, and path sandboxing inside files/.

use super::ids::is_valid_id;
use super::store::locate;
use crate::platform::paths::{strip_verbatim, RuntimePaths};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub fn validate_session_id(session_id: &str) -> Result<(), String> {
    if !is_valid_id(session_id) {
        return Err(format!("Invalid session id: {session_id:?}"));
    }
    Ok(())
}

/// Folder of a session, found by id (folders are named by date + title).
pub fn session_root(paths: &RuntimePaths, session_id: &str) -> Result<PathBuf, String> {
    validate_session_id(session_id)?;
    locate(paths, session_id).map_err(|e| e.to_string())
}

pub fn files_dir_for(paths: &RuntimePaths, session_id: &str) -> Result<PathBuf, String> {
    let root = session_root(paths, session_id)?;
    let d = root.join("files");
    fs::create_dir_all(&d).map_err(|e| format!("Failed creating files dir: {e}"))?;
    Ok(d)
}

pub fn resolve_sandbox_path(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
) -> Result<PathBuf, String> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err("Invalid file path".to_string());
    }
    let clean = rel_path.replace('\\', "/");
    let first_seg = clean.split('/').next().unwrap_or("");
    if clean.starts_with('/') || first_seg.contains(':') {
        return Err("Drive letters and absolute paths are forbidden".to_string());
    }

    let base_raw = files_dir_for(paths, session_id)?;
    let base = strip_verbatim(&fs::canonicalize(&base_raw).unwrap_or(base_raw));

    let mut rel_norm = PathBuf::new();
    for comp in Path::new(&clean).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !rel_norm.pop() {
                    return Err(format!("Path escapes session sandbox: {rel_path:?}"));
                }
            }
            Component::Normal(s) => rel_norm.push(s),
            _ => return Err(format!("Path escapes session sandbox: {rel_path:?}")),
        }
    }

    if rel_norm.as_os_str().is_empty() {
        return Err(format!("Path escapes session sandbox: {rel_path:?}"));
    }

    let target = base.join(&rel_norm);
    // If target or any existing ancestor resolves via symlink/junction, verify it stays inside base
    if target.exists() {
        let canon =
            strip_verbatim(&fs::canonicalize(&target).map_err(|e| format!("Invalid path: {e}"))?);
        if canon == base || !canon.starts_with(&base) {
            return Err(format!("Path escapes session sandbox: {rel_path:?}"));
        }
        return Ok(canon);
    }

    // Check existing parent ancestor
    let mut anc = target.parent();
    while let Some(p) = anc {
        if p.exists() {
            let canon_anc =
                strip_verbatim(&fs::canonicalize(p).map_err(|e| format!("Invalid path: {e}"))?);
            if !canon_anc.starts_with(&base) {
                return Err(format!("Path escapes session sandbox: {rel_path:?}"));
            }
            break;
        }
        anc = p.parent();
    }

    Ok(target)
}
