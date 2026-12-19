//! Per-session `recap.md`: a short summary other sessions can read.

use super::sandbox::session_root;
use crate::platform::paths::{write_text_atomic, RuntimePaths};
use std::fs;

pub fn read_recap(paths: &RuntimePaths, session_id: &str) -> Result<String, String> {
    let root = session_root(paths, session_id)?;
    let p = root.join("recap.md");
    if p.exists() {
        Ok(fs::read_to_string(&p).unwrap_or_default())
    } else {
        Ok(String::new())
    }
}

/// Another chat's recap, for the model: an incognito chat isn't there
/// (05-agent §17).
pub fn read_shared_recap(paths: &RuntimePaths, session_id: &str) -> Result<String, String> {
    if paths.incognito_chat_dir(session_id).is_some() {
        return Err(format!("Session not found: {session_id}"));
    }
    read_recap(paths, session_id)
}

pub fn write_recap(paths: &RuntimePaths, session_id: &str, text: &str) -> Result<(), String> {
    let root = session_root(paths, session_id)?;
    if !root.exists() {
        return Err(format!("Session not found: {session_id}"));
    }
    write_text_atomic(&root.join("recap.md"), text)
        .map_err(|e| format!("Failed writing recap.md: {e}"))
}
