//! Replays `messages.jsonl` into provider wire messages (spec 05 §3). Each
//! assistant round becomes `assistant{content, tool_calls}` followed by one
//! `tool` message per call, so multi-round tool turns keep their real order.

use super::mentions::resolve_mentions;
use super::prompt::build_system_prompt;
use crate::library::{MessageRecord, SessionMeta};
use crate::inference::anthropic::SIGNED_THINKING;
use crate::platform::paths::RuntimePaths;
use serde_json::{json, Value};

/// Appended to the last user message while Plan mode is on.
pub(crate) const PLAN_NOTE: &str = "<mode>PLAN: read-only. Write, Python and shell tools are off. Analyze, read files and propose a clear step-by-step plan without modifying anything.</mode>";

pub(crate) fn history_to_wire(
    paths: &RuntimePaths,
    session: &SessionMeta,
    records: &[MessageRecord],
    vision: crate::inference::vision::Vision,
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
                    resolve_mentions(paths, &session.id, &u.mentions, vision);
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
                // Anthropic thinking blocks (with signatures) ride along with
                // the round's text into the same assistant message.
                let mut signed: Vec<Value> = Vec::new();
                let last = a.rounds.len().saturating_sub(1);
                for (ri, round) in a.rounds.iter().enumerate() {
                    signed.extend(round.signed_thinking.iter().cloned());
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
                            let mut m = json!({ "role": "assistant", "content": text });
                            if !signed.is_empty() {
                                m[SIGNED_THINKING] = Value::Array(std::mem::take(&mut signed));
                            }
                            wire.push(m);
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
                    let mut m = json!({
                        "role": "assistant",
                        "content": format!("{}{}", std::mem::take(&mut carry), round.content),
                        "tool_calls": calls,
                    });
                    if !signed.is_empty() {
                        m[SIGNED_THINKING] = Value::Array(std::mem::take(&mut signed));
                    }
                    wire.push(m);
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

    alternate(&mut wire);

    // The current task list, after the last user message (spec 05 §8).
    if let Some(note) = crate::library::tasks::tasks_note(&crate::library::tasks::read_tasks(paths, &session.id)) {
        append_to_last_user(&mut wire, &note);
    }
    if session.plan_mode {
        append_to_last_user(&mut wire, PLAN_NOTE);
    }
    wire
}

/// Never two user messages, or two plain assistant messages, in a row
/// (Phase 7.7): Gemini rejects it, and it happens after a turn stopped
/// before any output or one that never got an answer saved. Neighbours are
/// merged, so nothing anyone wrote is lost.
pub(crate) fn alternate(wire: &mut Vec<Value>) {
    let mut out: Vec<Value> = Vec::with_capacity(wire.len());
    for m in wire.drain(..) {
        let mergeable = |x: &Value| {
            (x["role"] == "user") || (x["role"] == "assistant" && x.get("tool_calls").is_none())
        };
        match out.last_mut() {
            Some(prev) if prev["role"] == m["role"] && mergeable(prev) && mergeable(&m) => merge_into(prev, m),
            _ => out.push(m),
        }
    }
    *wire = out;
}

/// Join `m`'s content onto `prev`'s: text with a blank line between, parts
/// (text + images) concatenated.
fn merge_into(prev: &mut Value, m: Value) {
    if let Some(more) = m.get(SIGNED_THINKING).and_then(Value::as_array) {
        let mut all = prev[SIGNED_THINKING].as_array().cloned().unwrap_or_default();
        all.extend(more.iter().cloned());
        prev[SIGNED_THINKING] = Value::Array(all);
    }
    let as_parts = |c: &Value| -> Vec<Value> {
        match c {
            Value::Array(a) => a.clone(),
            Value::String(t) => vec![json!({ "type": "text", "text": t })],
            _ => Vec::new(),
        }
    };
    match (&prev["content"], &m["content"]) {
        (Value::String(a), Value::String(b)) => {
            let joined = format!("{}\n\n{}", a.trim_end(), b.trim_start());
            prev["content"] = Value::String(joined);
        }
        (a, b) => {
            let mut parts = as_parts(a);
            parts.extend(as_parts(b));
            prev["content"] = Value::Array(parts);
        }
    }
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
