//! Replays `messages.jsonl` into provider wire messages (spec 05 §3). Each
//! assistant round becomes `assistant{content, tool_calls}` followed by one
//! `tool` message per call, so multi-round tool turns keep their real order.

use super::mentions::resolve_mentions;
use super::prompt::build_system_prompt;
use crate::library::{MessageRecord, SessionMeta};
use crate::platform::paths::RuntimePaths;
use serde_json::{json, Value};

/// Appended to the last user message while Plan mode is on.
pub(crate) const PLAN_NOTE: &str = "<mode>PLAN: read-only. Write, Python and shell tools are off. Analyze, read files and propose a clear step-by-step plan without modifying anything.</mode>";

pub(crate) fn history_to_wire(
    paths: &RuntimePaths,
    session: &SessionMeta,
    records: &[MessageRecord],
    vision_on: bool,
) -> Vec<Value> {
    let mut wire = vec![json!({
        "role": "system",
        "content": build_system_prompt(paths, session),
    })];

    // Records up to the compaction point are replaced by its summary.
    let start = session
        .compaction
        .through_message_id
        .as_deref()
        .and_then(|cut| records.iter().position(|r| r.id() == cut))
        .map(|i| i + 1)
        .unwrap_or(0);

    let kept = &records[start..];
    for (i, record) in kept.iter().enumerate() {
        // A prompt whose answer failed with no output is left out, with that
        // answer, so it is never answered later by accident (05 §1 item 7).
        let failed = |r: Option<&MessageRecord>| {
            matches!(r, Some(MessageRecord::Assistant(a)) if a.error.is_some()
                && a.rounds.iter().all(|r| r.content.is_empty() && r.thinking.is_empty() && r.tool_calls.is_empty()))
        };
        if failed(Some(record)) || (matches!(record, MessageRecord::User(_)) && failed(kept.get(i + 1))) {
            continue;
        }
        match record {
            MessageRecord::User(u) => {
                let (inline, images, _notices) =
                    resolve_mentions(paths, &session.id, &u.mentions, vision_on);
                let mut text = Vec::new();
                if !inline.is_empty() {
                    text.push(inline);
                }
                if !u.text.trim().is_empty() {
                    text.push(u.text.trim().to_string());
                }
                let body = if text.is_empty() {
                    "(referenced files)".to_string()
                } else {
                    text.join("\n\n")
                };
                if images.is_empty() {
                    wire.push(json!({ "role": "user", "content": body }));
                } else {
                    let mut parts = vec![json!({ "type": "text", "text": body })];
                    parts.extend(images);
                    wire.push(json!({ "role": "user", "content": parts }));
                }
            }
            MessageRecord::Assistant(a) => {
                // Text-only rounds before the last (an open-tasks nudge) join
                // the next round, so assistant messages never come twice in a row.
                let mut carry = String::new();
                let last = a.rounds.len().saturating_sub(1);
                for (ri, round) in a.rounds.iter().enumerate() {
                    if round.tool_calls.is_empty() {
                        if ri < last {
                            if !round.content.trim().is_empty() {
                                carry.push_str(round.content.trim());
                                carry.push_str("\n\n");
                            }
                            continue;
                        }
                        let text = format!("{carry}{}", round.content);
                        carry.clear();
                        if !text.trim().is_empty() {
                            wire.push(json!({ "role": "assistant", "content": text }));
                        }
                        continue;
                    }
                    let calls: Vec<Value> = round
                        .tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.call_id,
                                "type": "function",
                                "function": {
                                    "name": c.name,
                                    "arguments": serde_json::to_string(&c.args).unwrap_or_else(|_| "{}".into()),
                                }
                            })
                        })
                        .collect();
                    wire.push(json!({
                        "role": "assistant",
                        "content": format!("{}{}", std::mem::take(&mut carry), round.content),
                        "tool_calls": calls,
                    }));
                    for c in &round.tool_calls {
                        wire.push(json!({
                            "role": "tool",
                            "tool_call_id": c.call_id,
                            "content": c.output,
                        }));
                    }
                }
            }
            MessageRecord::Marker(_) => {}
        }
    }

    // The current task list, after the last user message (spec 05 §8).
    if let Some(note) = crate::library::tasks::tasks_note(&crate::library::tasks::read_tasks(paths, &session.id)) {
        append_to_last_user(&mut wire, &note);
    }
    if session.plan_mode {
        append_to_last_user(&mut wire, PLAN_NOTE);
    }
    wire
}

fn append_to_last_user(wire: &mut [Value], note: &str) {
    let Some(last) = wire.iter_mut().rev().find(|m| m["role"] == "user") else {
        return;
    };
    match &mut last["content"] {
        Value::String(s) => {
            s.push_str("\n\n");
            s.push_str(note);
        }
        Value::Array(parts) => {
            if let Some(Value::String(s)) = parts.first_mut().and_then(|p| p.get_mut("text")) {
                s.push_str("\n\n");
                s.push_str(note);
            }
        }
        _ => {}
    }
}
