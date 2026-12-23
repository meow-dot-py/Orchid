//! Fork and export (spec 05 §11).

use super::checkpoints;
use super::sandbox::{files_dir_for, session_root};
use super::schema::Fork;
use super::{create_session_in, get_meta, read_messages, rewrite_messages, save_meta, MessageRecord, NewSession, SessionMeta, ToolStatus};
use crate::platform::paths::{write_text_atomic, RuntimePaths};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)?.flatten() {
        let ft = e.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let to = dst.join(e.file_name());
        if ft.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// Fork at `message_id`: a new session with the messages up to it and the
/// session files as they were then (rebuilt from checkpoints). The linked
/// folder is shared, not copied.
pub fn fork_session(paths: &RuntimePaths, session_id: &str, message_id: &str) -> Result<SessionMeta, String> {
    let src = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let records = read_messages(paths, session_id).map_err(|e| e.to_string())?;
    let pos = records.iter().position(|r| r.id() == message_id).ok_or("Message not found")?;
    let kept = &records[..=pos];
    let dropped: HashSet<String> = records[pos + 1..]
        .iter()
        .filter_map(|r| match r {
            MessageRecord::Assistant(a) => Some(a.turn_id.clone()),
            _ => None,
        })
        .collect();

    // An incognito chat's fork is incognito too (05-agent §17).
    let mut meta = create_session_in(
        paths,
        NewSession {
            title: Some(&format!("{} (fork)", src.title)),
            preset: &src.preset,
            model_id: Some(&src.model.model_id),
            ctx: Some(src.model.ctx),
        },
        src.incognito,
    )?;
    meta.model = src.model.clone();
    meta.generation = src.generation.clone();
    meta.permissions = src.permissions.clone();
    meta.plan_mode = src.plan_mode;
    meta.about_me = src.about_me.clone();
    meta.workspace = src.workspace.clone();
    // Its history names the first chat's processes: no id means two.
    meta.next_process = src.next_process;
    if let Some(text) = src.extra.get(crate::agent::HOOK_CONTEXT_KEY) {
        meta.extra.insert(crate::agent::HOOK_CONTEXT_KEY.to_string(), text.clone());
    }
    meta.fork = Some(Fork { from_session_id: src.id.clone(), from_message_id: message_id.to_string() });
    if src.compaction.through_message_id.as_deref().is_some_and(|c| kept.iter().any(|r| r.id() == c)) {
        meta.compaction = src.compaction.clone();
    }
    save_meta(paths, &mut meta).map_err(|e| e.to_string())?;
    rewrite_messages(paths, &meta.id, kept).map_err(|e| e.to_string())?;

    // Files: today's copy, then every later turn's changes undone, newest
    // first, in the copy only.
    let from = files_dir_for(paths, session_id)?;
    let to = files_dir_for(paths, &meta.id)?;
    copy_dir(&from, &to).map_err(|e| format!("Copying files: {e}"))?;
    let mut later: Vec<checkpoints::Manifest> = checkpoints::list(paths, session_id).into_iter().filter(|m| dropped.contains(&m.turn_id)).collect();
    later.sort_by(|a, b| b.turn_id.cmp(&a.turn_id));
    for m in later {
        for e in m.entries.iter().filter(|e| e.root == "files" && !e.undone) {
            let target = to.join(&e.path);
            match &e.before {
                Some(blob) => {
                    let bytes = checkpoints::read_blob(paths, session_id, blob).map_err(|err| format!("Checkpoint blob: {err}"))?;
                    if let Some(p) = target.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    fs::write(&target, bytes).map_err(|err| err.to_string())?;
                }
                None => {
                    let _ = fs::remove_file(&target);
                }
            }
        }
    }
    let tasks = session_root(paths, session_id)?.join("tasks.json");
    if tasks.exists() {
        let _ = fs::copy(tasks, session_root(paths, &meta.id)?.join("tasks.json"));
    }
    Ok(meta)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    format!("{}\n… ({} more characters)", s.chars().take(n).collect::<String>(), s.chars().count() - n)
}

/// Markdown transcript, tool calls collapsed into `<details>`.
pub fn export_markdown(paths: &RuntimePaths, session_id: &str) -> Result<String, String> {
    let meta = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let mut out = vec![format!("# {}", meta.title), format!("*{} · {}*", meta.created_at, meta.model.model_id), String::new()];
    for r in read_messages(paths, session_id).map_err(|e| e.to_string())? {
        match r {
            MessageRecord::User(u) => {
                out.push("## You".into());
                if !u.mentions.is_empty() {
                    out.push(format!("*Mentions: {}*", u.mentions.join(", ")));
                }
                out.push(u.text.clone());
                out.push(String::new());
            }
            MessageRecord::Assistant(a) => {
                out.push(format!("## {}", a.model.model_id));
                for round in &a.rounds {
                    if !round.content.trim().is_empty() {
                        out.push(round.content.trim().to_string());
                        out.push(String::new());
                    }
                    for c in &round.tool_calls {
                        let status = if c.status == ToolStatus::Done { "done".to_string() } else { format!("{:?}", c.status).to_lowercase() };
                        out.push(format!("<details><summary>{} ({status})</summary>\n", c.name));
                        out.push(format!("```json\n{}\n```\n", serde_json::to_string_pretty(&c.args).unwrap_or_default()));
                        out.push(format!("```text\n{}\n```\n</details>\n", clip(&c.output, 2000)));
                    }
                }
            }
            MessageRecord::Marker(_) => out.push("---\n*Earlier messages were compacted.*\n".into()),
        }
    }
    Ok(out.join("\n"))
}

/// Write the export as `<title>.md` in the session folder; returns its path.
pub fn export_to_session_folder(paths: &RuntimePaths, session_id: &str) -> Result<std::path::PathBuf, String> {
    let md = export_markdown(paths, session_id)?;
    let meta = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let safe: String = meta.title.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let name = format!("{}.md", safe.trim().trim_end_matches('.').chars().take(80).collect::<String>());
    let target = session_root(paths, session_id)?.join(if name == ".md" { "export.md".into() } else { name });
    write_text_atomic(&target, &md).map_err(|e| e.to_string())?;
    Ok(target)
}
