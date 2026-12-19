//! Non-streaming helper calls (spec 05 §10, 03 §3.1): compaction, recap
//! generation and auto-title. Prompts live in `defaults/prompts/`.

use super::stream::{build_provider_client, send_with_retry, StreamPolicy};
use super::Llm;
use crate::inference::providers::endpoint_for;
use crate::inference::Effort;
use crate::library::ids::new_ulid;
use crate::library::schema::Marker;
use crate::library::{
    append_message, get_meta, list_files, read_messages, save_meta, utc_now_iso, write_recap,
    MessageRecord, SessionLocks, SessionMeta, ToolStatus,
};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::{get_model_by_id, load_config};
use crate::profile::defaults;
use crate::profile::families::load_families;
use serde_json::{json, Map, Value};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) async fn non_streaming_llm_helper(
    paths: &RuntimePaths,
    llm: Llm<'_>,
    session: &SessionMeta,
    prompt: &str,
) -> Result<String, String> {
    let cfg = load_config(paths).map_err(|e| format!("Config error: {e}"))?;
    let model_id = if session.model.model_id.is_empty() {
        cfg.default_model_id.clone()
    } else {
        session.model.model_id.clone()
    };
    if model_id.is_empty() {
        return Err("No model configured".to_string());
    }
    let model = get_model_by_id(paths, &model_id)
        .map_err(|e| format!("models.json error: {e}"))?
        .ok_or_else(|| format!("Model '{model_id}' not found in models.json."))?;
    let ctx = if session.model.ctx > 0 { session.model.ctx } else { model.default_ctx };
    // The session's own provider: a cloud session never wakes the local
    // engine (spec 04 §1.1).
    let ep = endpoint_for(paths, &cfg, llm.creds, &model).map_err(|e| e.message)?;
    if ep.local {
        // The chat's own vision, so a helper call never reloads the model.
        let vision = crate::inference::vision::effective(paths, &cfg, &model, session.model.vision).on;
        llm.engine.ensure_loaded(paths, &model_id, ctx, vision, None).await?;
    }
    let model = Some(model);

    let mut payload = Map::new();
    payload.insert("model".into(), json!(ep.model_name));
    payload.insert(
        "messages".into(),
        json!([
            { "role": "system", "content": defaults::text("prompts/helper-system.md").trim() },
            { "role": "user", "content": prompt },
        ]),
    );
    let families = load_families(paths);
    let omit_samplers = !ep.local
        && model
            .as_ref()
            .is_some_and(|m| families.for_model(m).omit_cloud_samplers.unwrap_or(false));
    payload.insert("stream".into(), json!(false));
    if !omit_samplers {
        payload.insert("temperature".into(), json!(cfg.helper.temperature));
    }
    payload.insert("max_tokens".into(), json!(cfg.helper.max_tokens));
    if let Some(m) = model.as_ref().filter(|m| m.supports_thinking) {
        let supported = families.effort_levels_for(m);
        if let Some(eff) = Effort::off().resolve_for(&supported, "nearest") {
            let wire = families.effort_wire(families.for_model(m), &eff);
            for (k, v) in crate::inference::generation::effort_fields(&wire, ep.local) {
                payload.insert(k, v);
            }
            // The model can't stop thinking: leave it room (04 §1.2).
            if !ep.local && !eff.is_off() {
                payload.insert("max_tokens".into(), json!(cfg.helper.max_tokens.saturating_add(cfg.helper.thinking_room)));
            }
        }
    }
    if let Some(m) = model.as_ref().filter(|_| ep.anthropic) {
        payload.insert(crate::inference::anthropic::THINKING_ENABLED.into(), json!(false));
        if let Some(off) = &families.for_model(m).thinking_off {
            payload.insert(crate::inference::anthropic::THINKING_OFF.into(), json!(off));
        }
    }

    let total = Duration::from_secs(cfg.limits.helper_timeout_s.max(1));
    let client = build_provider_client(&cfg, ep.local, Some(total))?;
    let mut policy = StreamPolicy::from_config(&cfg, &ep);
    // Helper calls enforce `helper_timeout_s` across retries, backoff and JSON read.
    policy.idle_timeout = None;
    let mut payload = Value::Object(payload);
    let body = if ep.anthropic {
        crate::inference::anthropic::to_request(&payload)
    } else {
        crate::inference::anthropic::strip_private(&mut payload);
        crate::inference::providers::keep_tool_call_extras(&mut payload, &ep.tool_call_extras);
        payload
    };
    let cancel = CancellationToken::new();
    let label = ep.label.clone();
    let data: Value = tokio::time::timeout(total, async {
        let (resp, _) = send_with_retry(&client, &ep, &body, &policy, &cancel, |_, _, _, _| async {})
            .await
            .map_err(|e| e.message)?;
        resp.json()
            .await
            .map_err(|e| format!("Invalid JSON from {label}: {e}"))
    })
    .await
    .map_err(|_| format!("{label} timed out after {}s", total.as_secs()))??;
    if ep.anthropic {
        return Ok(crate::inference::anthropic::response_text(&data).trim().to_string());
    }
    Ok(data["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string())
}

/// Plain transcript for summarizers: `role: text` plus one line per tool
/// outcome. Never raw JSON, never thinking (spec 05 §10).
fn transcript(records: &[MessageRecord], strip_thinking: bool) -> String {
    let mut out = Vec::new();
    for r in records {
        match r {
            MessageRecord::User(u) => out.push(format!("user: {}", u.text)),
            MessageRecord::Assistant(a) => {
                for round in &a.rounds {
                    for c in &round.tool_calls {
                        let status = match c.status {
                            ToolStatus::Done => "ok",
                            _ => "failed",
                        };
                        let first = c.output.lines().next().unwrap_or("").chars().take(160).collect::<String>();
                        out.push(format!("tool {} ({status}): {first}", c.name));
                    }
                    let text = if strip_thinking {
                        super::history::sanitize_thinking_text(&round.content, "<think>", "</think>")
                    } else {
                        round.content.trim().to_string()
                    };
                    if !text.is_empty() {
                        out.push(format!("assistant: {text}"));
                    }
                }
            }
            MessageRecord::Marker(_) => {}
        }
    }
    out.join("\n")
}

async fn summarize_records(
    paths: &RuntimePaths,
    llm: Llm<'_>,
    session: &SessionMeta,
    records: &[MessageRecord],
) -> Result<String, String> {
    let mut recap = session.compaction.summary.clone();
    let strip = load_config(paths).map(|c| c.guards.strip_thinking_history).unwrap_or(true);
    let chars: Vec<char> = transcript(records, strip).chars().collect();
    let chunk_chars = (session.model.ctx.max(4096) as usize).saturating_sub(2048).clamp(512, 8000);
    let template = defaults::text("prompts/compact.md");
    for slice in chars.chunks(chunk_chars) {
        let excerpt: String = slice.iter().collect();
        let prompt = template.replace("{prior}", &recap).replace("{excerpt}", &excerpt);
        recap = non_streaming_llm_helper(paths, llm, session, &prompt).await?;
    }
    Ok(recap)
}

/// Summarize everything except the last N turns into `compaction`. Records
/// stay on disk (the UI still shows them); history replay skips them.
pub async fn compact_session(
    paths: &RuntimePaths,
    llm: Llm<'_>,
    locks: &SessionLocks,
    session_id: &str,
) -> Result<Value, String> {
    let keep_turns = load_config(paths)
        .map_err(|e| format!("Config error: {e}"))?
        .limits
        .compact_keep_turns
        .max(1);
    let session = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let records = read_messages(paths, session_id).map_err(|e| e.to_string())?;
    let already = session
        .compaction
        .through_message_id
        .as_deref()
        .and_then(|cut| records.iter().position(|r| r.id() == cut))
        .map(|i| i + 1)
        .unwrap_or(0);
    let user_idx: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(i, r)| *i >= already && matches!(r, MessageRecord::User(_)))
        .map(|(i, _)| i)
        .collect();
    if user_idx.len() <= keep_turns {
        return Ok(json!({
            "compacted": false,
            "reason": format!("History already fits within the last {keep_turns} turns."),
            "session": session,
        }));
    }
    let cut = user_idx[user_idx.len() - keep_turns]; // first kept user message
    let older = &records[already..cut];
    let through = records[cut - 1].id().to_string();
    let new_summary = summarize_records(paths, llm, &session, older).await?;

    let lock = locks.lock_for(session_id);
    let _g = lock.lock().await;
    let mut current = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    if current.compaction != session.compaction {
        return Err("History changed during compaction. Try again.".to_string());
    }
    // Skills loaded before the cut are named, so the model can load them again (05 §10).
    let skills = crate::profile::skills::loaded_in(older);
    current.compaction.summary = if skills.is_empty() { new_summary } else { format!("{}\n\nSkills in use: {}.", new_summary.trim_end(), skills.join(", ")) };
    current.compaction.through_message_id = Some(through.clone());
    save_meta(paths, &mut current).map_err(|e| e.to_string())?;
    append_message(
        paths,
        session_id,
        &MessageRecord::Marker(Marker {
            id: new_ulid(),
            at: utc_now_iso(),
            kind: "compaction".to_string(),
            through_message_id: Some(through),
        }),
    )
    .map_err(|e| e.to_string())?;
    Ok(json!({ "compacted": true, "session": current }))
}

pub async fn refresh_session_recap(
    paths: &RuntimePaths,
    llm: Llm<'_>,
    session_id: &str,
) -> Result<String, String> {
    let session = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let records = read_messages(paths, session_id).map_err(|e| e.to_string())?;
    let files = list_files(paths, session_id).unwrap_or_default();
    let digest = summarize_records(paths, llm, &session, &records).await?;
    let file_names = if files.is_empty() {
        "(none)".to_string()
    } else {
        files.into_iter().map(|f| f.name).collect::<Vec<_>>().join(", ")
    };
    let prompt = defaults::text("prompts/recap.md")
        .replace("{title}", &session.title)
        .replace("{files}", &file_names)
        .replace("{transcript}", &digest);
    let recap = non_streaming_llm_helper(paths, llm, &session, &prompt).await?;
    write_recap(paths, session_id, &recap)?;
    Ok(recap)
}

/// Generate a short title from the first exchange (spec 03 §3.1). Returns
/// `None` when the session no longer has a provisional title.
pub async fn auto_title(
    paths: &RuntimePaths,
    llm: Llm<'_>,
    session_id: &str,
) -> Result<Option<String>, String> {
    let session = get_meta(paths, session_id).map_err(|e| e.to_string())?;
    if !session.title_is_provisional {
        return Ok(None);
    }
    let records = read_messages(paths, session_id).map_err(|e| e.to_string())?;
    let strip = load_config(paths).map(|c| c.guards.strip_thinking_history).unwrap_or(true);
    let text: String = transcript(&records, strip).chars().take(2000).collect();
    // Nothing to title yet (the first turn failed before saving anything,
    // e.g. its model could not load): don't wake the model for it.
    if text.trim().is_empty() {
        return Ok(None);
    }
    let prompt = defaults::text("prompts/title.md").replace("{transcript}", &text);
    let raw = non_streaming_llm_helper(paths, llm, &session, &prompt).await?;
    let title: String = raw
        .lines()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '#' || c.is_whitespace() || c == '.')
        .split_whitespace()
        .take(6)
        .collect::<Vec<_>>()
        .join(" ");
    Ok((!title.is_empty()).then_some(title))
}
