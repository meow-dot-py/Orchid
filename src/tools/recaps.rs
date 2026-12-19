//! `list_recaps` / `read_recap`: other sessions' `recap.md` (spec 05 §9).

use crate::library::{list_files, list_sessions, read_recap, read_shared_recap};
use crate::platform::paths::RuntimePaths;
use serde_json::{json, Value};

pub fn run_list_recaps(paths: &RuntimePaths, current_session: &str) -> Value {
    let mut entries = Vec::new();
    for s in list_sessions(paths) {
        if s.id == current_session {
            continue;
        }
        let recap = read_recap(paths, &s.id).unwrap_or_default();
        let recap = recap.trim();
        if recap.is_empty() {
            continue;
        }
        let first = recap.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        let date = s.created_at.get(..10).unwrap_or("");
        entries.push(format!("- {} · {date} · id {}: {first}", s.title, s.id));
    }
    if entries.is_empty() {
        json!({ "output": "No session recaps found." })
    } else {
        json!({ "output": format!("Session recaps:\n{}", entries.join("\n")) })
    }
}

pub fn run_read_recap(paths: &RuntimePaths, session_id: &str) -> Result<Value, String> {
    let recap = read_shared_recap(paths, session_id)?.trim().to_string();
    let files = list_files(paths, session_id)?;
    let mut parts = vec![
        format!("# Recap: {session_id}"),
        if recap.is_empty() { "(empty recap.md)".to_string() } else { recap },
    ];
    if !files.is_empty() {
        let lines: Vec<String> = files.iter().map(|f| format!("  - {} ({} bytes)", f.name, f.size)).collect();
        parts.push(format!("## Files\n{}", lines.join("\n")));
    }
    Ok(json!({ "output": parts.join("\n\n") }))
}
