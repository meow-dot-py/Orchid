//! Listing, reading, writing and opening session files.

use super::sandbox::{files_dir_for, resolve_sandbox_path};
use super::schema::SessionFileInfo;
use super::{IMAGE_EXTS, TEXT_EXTS};
use crate::platform::paths::{strip_verbatim, to_slash_string, write_bytes_atomic, RuntimePaths};
use crate::profile::config::load_config;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn collect_files_rec(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_files_rec(&p, out);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
}

pub fn list_files(paths: &RuntimePaths, session_id: &str) -> Result<Vec<SessionFileInfo>, String> {
    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let base_raw = files_dir_for(paths, session_id)?;
    let base = strip_verbatim(&fs::canonicalize(&base_raw).unwrap_or(base_raw));
    let mut all = Vec::new();
    collect_files_rec(&base, &mut all);
    all.sort();

    let mut out = Vec::new();
    for p in all {
        let canon = strip_verbatim(&fs::canonicalize(&p).unwrap_or(p.clone()));
        let Ok(rel_path) = canon.strip_prefix(&base) else {
            continue;
        };
        let rel = to_slash_string(rel_path);
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let is_image = IMAGE_EXTS.contains(&ext.as_str());
        let is_text = TEXT_EXTS.contains(&ext.as_str());
        let mut lines: Option<usize> = None;
        if is_text && size <= 2_000_000 {
            if let Ok(bytes) = fs::read(&p) {
                let text = String::from_utf8_lossy(&bytes);
                lines = Some(text.lines().count());
            }
        }
        let tier = if is_image {
            "image"
        } else if is_text
            && lines.unwrap_or(0) < limits.inline_mention_max_lines
            && size < limits.inline_mention_max_chars as u64
        {
            "inline"
        } else {
            "pointer"
        };
        out.push(SessionFileInfo {
            name: rel,
            size,
            ext,
            is_image,
            is_text,
            lines,
            tier: tier.to_string(),
        });
    }
    Ok(out)
}

pub fn read_file_bytes(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
) -> Result<Vec<u8>, String> {
    let target = resolve_sandbox_path(paths, session_id, rel_path)?;
    if !target.is_file() {
        return Err(format!("File not found: {rel_path}"));
    }
    fs::read(&target).map_err(|e| format!("Failed reading {rel_path}: {e}"))
}

pub fn write_file_bytes(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    content: &[u8],
) -> Result<PathBuf, String> {
    let target = resolve_sandbox_path(paths, session_id, rel_path)?;
    write_bytes_atomic(&target, content).map_err(|e| format!("Failed writing {rel_path}: {e}"))?;
    Ok(target)
}

pub fn write_file_text(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    content: &str,
) -> Result<PathBuf, String> {
    write_file_bytes(paths, session_id, rel_path, content.as_bytes())
}

pub fn delete_file(paths: &RuntimePaths, session_id: &str, rel_path: &str) -> Result<(), String> {
    let target = resolve_sandbox_path(paths, session_id, rel_path)?;
    if !target.exists() {
        return Err(format!("File not found: {rel_path}"));
    }
    fs::remove_file(&target).map_err(|e| format!("Failed deleting {rel_path}: {e}"))
}

pub fn open_file_in_windows(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
) -> Result<(), String> {
    let target = resolve_sandbox_path(paths, session_id, rel_path)?;
    if !target.exists() {
        return Err(format!("File not found: {rel_path}"));
    }
    crate::platform::open::open_target(target.as_os_str(), false)?;
    Ok(())
}
