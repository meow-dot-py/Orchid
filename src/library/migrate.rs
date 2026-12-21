//! One-time import of the pre-v2 layout (spec 03 §8): `<old>/data/sessions/*`
//! with `chat.json`, plus `config.json`, `models.json` and the profile files.
//! Copies, never moves: the old folder is left untouched.

use super::ids::{folder_base_name, new_ulid, unique_folder_name};
use super::messages::{rewrite_messages, MESSAGES_FILE};
use super::schema::{
    AboutMe, AssistantMessage, Compaction, Generation, GenerationMode, MessageRecord,
    ModelRef, ModelSelection, Round, SessionMeta, StopReason, ToolCallRecord, ToolStatus, Usage,
    UserMessage, Workspace, SESSION_SCHEMA,
};
use super::store::{scan, RECAP_FILE, SESSION_FILE};
use crate::inference::Effort;
use crate::permissions::{PermissionLevel, PermissionMap};
use crate::platform::paths::{read_json_file, write_json_atomic, write_text_atomic, RuntimePaths};
use crate::profile::config::{save_config, AppConfig, SamplerProfile};
use crate::profile::defaults::{self, merge_json};
use serde::Serialize;
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Serialize)]
pub struct MigrationReport {
    pub sessions_imported: Vec<String>,
    pub sessions_skipped: Vec<String>,
    pub profile_files: Vec<String>,
    pub notes: Vec<String>,
    pub log_path: String,
}

/// `old` may be the old app folder (containing `data/`) or `data/` itself.
fn locate_old_data(old: &Path) -> Option<(PathBuf, PathBuf)> {
    if old.join("data").join("sessions").is_dir() || old.join("data").join("global.md").is_file() {
        Some((old.to_path_buf(), old.join("data")))
    } else if old.join("sessions").is_dir() {
        let app = old.parent().map(Path::to_path_buf).unwrap_or_else(|| old.to_path_buf());
        Some((app, old.to_path_buf()))
    } else {
        None
    }
}

pub fn migrate_from(paths: &RuntimePaths, old: &Path) -> io::Result<MigrationReport> {
    let (old_app, old_data) = locate_old_data(old).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("No old Orchid data found under {}", old.display()))
    })?;
    let mut report = MigrationReport::default();
    fs::create_dir_all(paths.sessions_dir())?;
    fs::create_dir_all(paths.profile_dir())?;

    import_config(paths, &old_app, &mut report)?;
    import_profile(paths, &old_data, &mut report)?;

    let already: Vec<String> = scan(paths)
        .into_iter()
        .filter_map(|(_, m)| m.extra.get("legacy_id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    if let Ok(rd) = fs::read_dir(old_data.join("sessions")) {
        let mut folders: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        folders.sort();
        for folder in folders {
            let slug = folder.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if already.contains(&slug) {
                report.sessions_skipped.push(format!("{slug}: already imported"));
                continue;
            }
            match import_session(paths, &folder, &slug) {
                Ok(name) => report.sessions_imported.push(format!("{slug} -> {name}")),
                Err(e) => report.sessions_skipped.push(format!("{slug}: {e}")),
            }
        }
    }

    let log = paths.logs_dir().join(format!(
        "migration-{}.log",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(paths.logs_dir())?;
    report.log_path = log.to_string_lossy().to_string();
    let text = serde_json::to_string_pretty(&report).map_err(io::Error::other)?;
    write_text_atomic(&log, &text)?;
    Ok(report)
}

fn import_config(paths: &RuntimePaths, old_app: &Path, report: &mut MigrationReport) -> io::Result<()> {
    if let Ok(mut old_cfg) = read_json_file::<Value>(&old_app.join("config.json")) {
        if let Some(obj) = old_cfg.as_object_mut() {
            if let Some(v) = obj.remove("global_memory_default") {
                obj.insert("about_me_default".into(), v);
            }
            if let Some(Value::String(p)) = obj.get_mut("llama_server_path") {
                if p.replace('\\', "/").starts_with("bin/llama/") {
                    *p = p.replace('\\', "/").replacen("bin/llama/", "engine/llama/", 1);
                }
            }
        }
        let target = paths.config_path();
        crate::profile::config::drop_past_defaults(&mut old_cfg);
        let _write = crate::profile::config::config_write_lock();
        let mut merged = read_json_file::<Value>(&target).unwrap_or_else(|_| serde_json::json!({}));
        merge_json(&mut merged, old_cfg);
        let cfg = AppConfig::from_partial(merged).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        save_config(paths, cfg)?;
        report.profile_files.push("config.json (merged; bin/llama -> engine/llama)".into());
    }
    let old_models = old_app.join("models.json");
    if old_models.is_file() {
        let target = paths.models_path();
        let target_empty = read_json_file::<Value>(&target)
            .map(|v| v["models"].as_array().map(|a| a.is_empty()).unwrap_or(true))
            .unwrap_or(true);
        if target_empty {
            fs::copy(&old_models, &target)?;
            report.profile_files.push("models.json".into());
            report.notes.push(
                "Model paths were kept as-is; relative paths now resolve against Home, so move models/ into Home (or set models_dir)."
                    .into(),
            );
        } else {
            report.notes.push("models.json not imported: Home already has models registered".into());
        }
    }
    Ok(())
}

/// Copy a profile file unless the target was edited away from the shipped
/// default (then the user's newer copy wins and the old one is skipped).
fn copy_profile_file(src: &Path, dst: &Path, shipped: Option<&str>, report: &mut MigrationReport) -> io::Result<()> {
    if !src.is_file() {
        return Ok(());
    }
    let current = fs::read_to_string(dst).ok();
    let untouched = match (&current, shipped) {
        (None, _) => true,
        (Some(c), Some(s)) => c.trim() == s.trim(),
        (Some(_), None) => false,
    };
    let rel = dst.strip_prefix(dst.ancestors().nth(2).unwrap_or(dst)).unwrap_or(dst).display().to_string();
    if untouched {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
        report.profile_files.push(rel);
    } else {
        report.notes.push(format!("{rel}: kept the existing (edited) copy"));
    }
    Ok(())
}

fn import_profile(paths: &RuntimePaths, old_data: &Path, report: &mut MigrationReport) -> io::Result<()> {
    let shipped = |rel: &str| defaults::file(rel).map(|b| String::from_utf8_lossy(&b).into_owned());
    copy_profile_file(&old_data.join("global.md"), &paths.instructions_md_path(), shipped("instructions.md").as_deref(), report)?;
    copy_profile_file(&old_data.join("memory.md"), &paths.about_me_md_path(), shipped("about-me.md").as_deref(), report)?;
    copy_profile_file(&old_data.join("flavor.json"), &paths.flavor_json_path(), shipped("flavor.json").as_deref(), report)?;
    for dir in ["presets", "commands"] {
        if let Ok(rd) = fs::read_dir(old_data.join(dir)) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let rel = format!("{dir}/{name}");
                copy_profile_file(&e.path(), &paths.profile_dir().join(&rel), shipped(&rel).as_deref(), report)?;
            }
        }
    }
    Ok(())
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn convert_permissions(v: &Value) -> PermissionMap {
    let mut out = PermissionMap::new();
    if let Some(obj) = v.as_object() {
        for (k, level) in obj {
            let key = if k == "memory" { "recaps".to_string() } else { k.clone() };
            out.insert(key, PermissionLevel::parse_lenient(level.as_str().unwrap_or("off")));
        }
    }
    out
}

fn tool_status(raw: &str) -> ToolStatus {
    match raw {
        "blocked" => ToolStatus::Blocked,
        "declined" => ToolStatus::Declined,
        "cancelled" => ToolStatus::Cancelled,
        "error" => ToolStatus::Error,
        "timeout" => ToolStatus::Timeout,
        _ => ToolStatus::Done,
    }
}

/// Old assistant message -> rounds. The old format flattened every tool call
/// of a turn into `steps` and concatenated the text, so the original round
/// boundaries are lost: tools become one round and the text a final round,
/// which is exactly how the old build replayed them.
fn convert_assistant(m: &Value, at: &str, model_id: &str) -> AssistantMessage {
    let calls: Vec<ToolCallRecord> = m["steps"]
        .as_array()
        .map(|steps| {
            steps
                .iter()
                .filter(|st| st["type"] == "tool")
                .enumerate()
                .map(|(i, st)| ToolCallRecord {
                    call_id: st["call_id"].as_str().map(str::to_string).unwrap_or_else(|| format!("call_{i}")),
                    name: s(st, "name"),
                    args: st.get("args").cloned().unwrap_or_else(|| Value::Object(Map::new())),
                    status: tool_status(st["status"].as_str().unwrap_or("done")),
                    output: s(st, "output"),
                    exit_code: st["exit_code"].as_i64(),
                    checkpoint: None,
                    artifacts_changed: st["artifacts_changed"].as_bool().unwrap_or(false),
                    agent_id: None,
                    agent_rounds: None,
                    allowed_by: None,
                    hooks: Vec::new(),
                    hook_text: String::new(),
                    wire_extras: Default::default(),
            })
                .collect()
        })
        .unwrap_or_default();
    let thinking = s(m, "thinking");
    let think_ms = (m["think_duration_s"].as_f64().unwrap_or(0.0) * 1000.0) as u64;
    let content = s(m, "content");
    let rounds = if calls.is_empty() {
        vec![Round { thinking, think_ms, content, ..Round::default() }]
    } else {
        vec![
            Round { thinking, think_ms, tool_calls: calls, ..Round::default() },
            Round { content, ..Round::default() },
        ]
    };
    let error = m["error"].as_str().map(str::to_string);
    let stop_reason = if error.is_some() {
        StopReason::Error
    } else if m["stopped"].as_bool().unwrap_or(false) {
        StopReason::User
    } else {
        StopReason::Done
    };
    AssistantMessage {
        id: new_ulid(),
        at: at.to_string(),
        turn_id: new_ulid(),
        model: ModelRef { provider: "local".into(), model_id: model_id.to_string() },
        rounds,
        stop_reason,
        error,
        error_code: None,
        telemetry: m.get("telemetry").cloned().unwrap_or(Value::Null),
        migrated: true,
        continues: None,
        hooks: Vec::new(),
    }
}

fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)?.flatten() {
        let p = e.path();
        let target = dst.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &target)?;
        } else {
            fs::copy(&p, &target)?;
        }
    }
    Ok(())
}

fn import_session(paths: &RuntimePaths, old_folder: &Path, slug: &str) -> Result<String, String> {
    let chat: Value = read_json_file(&old_folder.join("chat.json")).map_err(|e| format!("chat.json: {e}"))?;
    let created = Some(s(&chat, "created_at")).filter(|v| !v.is_empty()).unwrap_or_else(super::utc_now_iso);
    let updated = Some(s(&chat, "updated_at")).filter(|v| !v.is_empty()).unwrap_or_else(|| created.clone());
    let title = Some(s(&chat, "title")).filter(|v| !v.is_empty()).unwrap_or_else(|| slug.to_string());
    let model_id = s(&chat, "model_id");

    let custom = chat["custom_samplers"].as_bool().unwrap_or(false);
    let generation = Generation {
        mode: if custom { GenerationMode::Custom } else { GenerationMode::ModelDefault },
        custom: if custom { serde_json::from_value::<SamplerProfile>(chat["samplers"].clone()).ok() } else { None },
    };
    let mut extra = Map::new();
    extra.insert("legacy_id".into(), Value::String(slug.to_string()));

    let meta = SessionMeta {
        schema: SESSION_SCHEMA,
        id: new_ulid(),
        title: title.clone(),
        created_at: created.clone(),
        updated_at: updated,
        pending_folder_rename: None,
        model: ModelSelection {
            provider: "local".into(),
            model_id: model_id.clone(),
            ctx: chat["ctx"].as_u64().unwrap_or(0) as u32,
            effort: Effort::parse_lenient(chat["effort"].as_str().unwrap_or("med")),
            vision: chat["vision"].as_bool().filter(|v| *v).map(|_| true),
        },
        generation,
        preset: Some(s(&chat, "preset")).filter(|v| !v.is_empty()).unwrap_or_else(|| "code".into()),
        permissions: convert_permissions(&chat["permissions"]),
        plan_mode: chat["plan_mode"].as_bool().unwrap_or(false),
        cloud_confirmed: false,
        incognito: false,
        pinned: false,
        about_me: AboutMe {
            enabled: chat["memory_enabled"].as_bool().unwrap_or(false),
            snapshot: chat["memory_snapshot"].as_str().map(str::to_string),
        },
        workspace: Workspace::default(),
        compaction: Compaction { summary: s(&chat, "compacted_summary"), through_message_id: None },
        fork: None,
        usage: Usage { context_tokens: chat["used_tokens"].as_u64().unwrap_or(0) },
        title_is_provisional: false,
        extra,
    };

    let records: Vec<MessageRecord> = chat["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter()
                .filter_map(|m| match m["role"].as_str() {
                    Some("user") => Some(MessageRecord::User(UserMessage {
                        id: new_ulid(),
                        at: created.clone(),
                        text: s(m, "content"),
                        mentions: m["mentions"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                    })),
                    Some("assistant") => Some(MessageRecord::Assistant(convert_assistant(m, &created, &model_id))),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let sessions = paths.sessions_dir();
    let name = unique_folder_name(&sessions, &folder_base_name(&created, &title, "Session"));
    let folder = sessions.join(&name);
    fs::create_dir_all(folder.join("files")).map_err(|e| e.to_string())?;
    if old_folder.join("files").is_dir() {
        copy_dir(&old_folder.join("files"), &folder.join("files")).map_err(|e| format!("files/: {e}"))?;
    }
    let recap = fs::read_to_string(old_folder.join("summary.md")).unwrap_or_default();
    write_text_atomic(&folder.join(RECAP_FILE), &recap).map_err(|e| e.to_string())?;
    write_json_atomic(&folder.join(SESSION_FILE), &meta).map_err(|e| e.to_string())?;
    write_text_atomic(&folder.join(MESSAGES_FILE), "").map_err(|e| e.to_string())?;
    rewrite_messages(paths, &meta.id, &records).map_err(|e| e.to_string())?;
    Ok(name)
}
