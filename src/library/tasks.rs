//! Task list (spec 05 §8, 03 §6): `tasks.json` in the session folder, edited
//! by the agent (`update_tasks`) and by the user (the Tasks panel).

use super::sandbox::session_root;
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};

pub const STATUSES: &[&str] = &["pending", "in_progress", "done", "dropped"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskItem {
    pub id: String,
    pub text: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Tasks {
    #[serde(default)]
    pub items: Vec<TaskItem>,
    /// `agent` or `user`.
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: String,
}

fn path(paths: &RuntimePaths, session_id: &str) -> Result<std::path::PathBuf, String> {
    Ok(session_root(paths, session_id)?.join("tasks.json"))
}

pub fn read_tasks(paths: &RuntimePaths, session_id: &str) -> Tasks {
    path(paths, session_id).ok().and_then(|p| read_json_file(&p).ok()).unwrap_or_default()
}

/// Validate and save. Ids are kept when given, else assigned `t1`, `t2`, ….
pub fn write_tasks(paths: &RuntimePaths, session_id: &str, mut items: Vec<TaskItem>, by: &str) -> Result<Tasks, String> {
    if items.len() > 100 {
        return Err("At most 100 tasks".into());
    }
    for (i, it) in items.iter_mut().enumerate() {
        it.text = it.text.trim().chars().take(500).collect();
        if it.text.is_empty() {
            return Err(format!("Task {} has no text", i + 1));
        }
        if !STATUSES.contains(&it.status.as_str()) {
            return Err(format!("Task status must be one of {}", STATUSES.join(", ")));
        }
        if it.id.trim().is_empty() {
            it.id = format!("t{}", i + 1);
        }
    }
    let t = Tasks { items, updated_by: by.to_string(), updated_at: super::utc_now_iso() };
    write_json_atomic(&path(paths, session_id)?, &t).map_err(|e| e.to_string())?;
    Ok(t)
}

/// The `<tasks>` note the model sees after the last user message (05 §8).
pub fn tasks_note(t: &Tasks) -> Option<String> {
    if t.items.is_empty() {
        return None;
    }
    let lines: Vec<String> = t.items.iter().map(|i| format!("- [{}] {} ({})", i.status, i.text, i.id)).collect();
    Some(format!("<tasks>\n{}\n</tasks>", lines.join("\n")))
}
