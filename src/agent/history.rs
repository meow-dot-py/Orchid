//! Replays `messages.jsonl` into provider wire messages (spec 05 §3). Each
//! assistant round becomes `assistant{content, tool_calls}` followed by one
//! `tool` message per call, so multi-round tool turns keep their real order.

use super::think_split::{find_lone_close_tag, find_open_tag};
use super::mentions::resolve_mentions;
use super::prompt::{system_prompt, ForServers};
use crate::library::{MessageRecord, SessionMeta};
use crate::inference::anthropic::SIGNED_THINKING;
use crate::platform::paths::RuntimePaths;
use chrono::{DateTime, Local};
use serde_json::{json, Value};

/// Appended to the last user message while Plan mode is on.
pub(crate) const PLAN_NOTE: &str = "<mode>PLAN: read-only. Write, Python and shell tools are off. Analyze, read files and propose a clear step-by-step plan without modifying anything.</mode>";

/// The same, naming the chat's servers that are locked too.
fn plan_note(locked: &[String]) -> String {
    if locked.is_empty() {
        return PLAN_NOTE.to_string();
    }
    let names = locked.iter().map(|n| n.replace(['<', '>'], "")).collect::<Vec<_>>().join(", ");
    PLAN_NOTE.replace("</mode>", &format!(" So are the tools of these MCP servers: {names}.</mode>"))
}

/// Format a frozen RFC 3339 timestamp (`UserMessage.at`) in the host's local
/// time for the model wire (`[Day YYYY-MM-DD HH:MM ±HH:MM]`). Returns `None`
/// on empty or malformed timestamps instead of failing or emitting junk.
pub(crate) fn format_wire_timestamp(rfc3339: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(rfc3339.trim()).ok()?;
    Some(dt.with_timezone(&Local).format("[%a %Y-%m-%d %H:%M %:z]").to_string())
}

#[cfg(test)]
fn format_wire_timestamp_with_offset(rfc3339: &str, offset: chrono::FixedOffset) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(rfc3339.trim()).ok()?;
    Some(dt.with_timezone(&offset).format("[%a %Y-%m-%d %H:%M %:z]").to_string())
}

/// Options controlling think-history hygiene when rebuilding wire history
/// (05-agent §3, decision 0042).
#[derive(Debug, Clone)]
pub(crate) struct HistoryOpts {
    pub strip_thinking: bool,
    pub think_open: String,
    pub think_close: String,
    pub servers: ForServers,
    /// Servers whose tools Plan mode locks.
    pub locked_in_plan: Vec<String>,
}

impl Default for HistoryOpts {
    fn default() -> Self {
        Self {
            strip_thinking: true,
            think_open: "<think>".to_string(),
            think_close: "</think>".to_string(),
            servers: ForServers::default(),
            locked_in_plan: Vec::new(),
        }
    }
}

/// Remove `<think>...</think>` and family `think_open..think_close` blocks
/// (an unclosed one runs to the end) and lone closing tags from assistant text
/// before replaying it. Tags the answer only mentions stay (`think_split`).
pub(crate) fn sanitize_thinking_text(text: &str, think_open: &str, think_close: &str) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let custom_o = think_open.trim();
    let custom_c = think_close.trim();
    if !custom_o.is_empty() && !custom_c.is_empty() {
        pairs.push((custom_o.to_ascii_lowercase(), custom_c.to_ascii_lowercase()));
    }
    if !pairs.iter().any(|(o, c)| o == "<think>" && c == "</think>") {
        pairs.push(("<think>".to_string(), "</think>".to_string()));
    }
    let mut cur = text.to_string();
    for (open_low, close_low) in &pairs {
        cur = strip_tag_pair(&cur, open_low, close_low);
    }
    cur.trim().to_string()
}

fn strip_tag_pair(input: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(o) = find_open_tag(rest, open) {
        out.push_str(&rest[..o]);
        let body = &rest[o + open.len()..];
        // No closing tag: the block runs to the end.
        rest = body.to_ascii_lowercase().find(close).map_or("", |c| &body[c + close.len()..]);
    }
    out.push_str(rest);
    while let Some(c) = find_lone_close_tag(&out, close) {
        out.replace_range(c..c + close.len(), "");
    }
    out
}

/// Characters one token is taken to be, where the real count isn't known.
pub(crate) const CHARS_PER_TOKEN: usize = 3;

/// Rough prompt size in tokens (about 3 characters per token), used until the
/// server reports real counts. An image counts as `per_image`, never by the
/// length of its base64 data (04-inference §4.3, decision 0043).
pub(crate) fn estimate_tokens(wire: &[Value], per_image: u32) -> u32 {
    let (mut chars, mut images) = (0usize, 0u32);
    for m in wire {
        match m["content"].as_array() {
            Some(parts) => {
                for p in parts {
                    if p["type"] == "image_url" {
                        images += 1;
                    } else {
                        chars += p.to_string().len();
                    }
                }
            }
            None => {
                chars += m.to_string().len();
                // A provider's own fields (Gemini's signature) aren't text the
                // model reads, and other providers never get them (04 §1.2).
                for tc in m["tool_calls"].as_array().into_iter().flatten() {
                    let extras = crate::inference::providers::tool_call_extras_of(tc);
                    chars = chars.saturating_sub(extras.iter().map(|(k, v)| k.len() + v.to_string().len()).sum());
                }
            }
        }
    }
    ((chars / CHARS_PER_TOKEN) as u32).saturating_add(images.saturating_mul(per_image))
}

/// A prompt whose answer failed with no output is left out, with that
/// answer, so it is never answered later by accident (05 §1 item 7).
pub(super) fn left_out(records: &[MessageRecord], i: usize) -> bool {
    let failed = |r: Option<&MessageRecord>| {
        matches!(r, Some(MessageRecord::Assistant(a)) if a.error.is_some()
            && a.rounds.iter().all(|r| r.content.is_empty() && r.thinking.is_empty() && r.tool_calls.is_empty()))
    };
    failed(records.get(i)) || (matches!(records.get(i), Some(MessageRecord::User(_))) && failed(records.get(i + 1)))
}

pub(crate) fn history_to_wire(
    paths: &RuntimePaths,
    session: &SessionMeta,
    records: &[MessageRecord],
    vision: crate::inference::vision::Vision,
    opts: &HistoryOpts,
) -> Vec<Value> {
    let mut wire = vec![json!({
        "role": "system",
        "content": system_prompt(paths, session, &opts.servers),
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
    // What the user's hooks printed when the chat started goes in front of
    // its first message (05 §18).
    let mut hook_context = session.extra.get(super::hooks::CONTEXT_KEY).and_then(Value::as_str);
    for (i, record) in kept.iter().enumerate() {
        if left_out(kept, i) {
            continue;
        }
        match record {
            MessageRecord::User(u) => {
                let (inline, images, _notices) =
                    resolve_mentions(paths, &session.id, &u.mentions, vision);
                let mut text: Vec<String> = hook_context.take().map(str::to_string).into_iter().collect();
                let reminder = crate::profile::skills::mention_reminder(&u.mentions, &inline);
                if !inline.is_empty() {
                    text.push(inline);
                }
                if !u.text.trim().is_empty() {
                    text.push(u.text.trim().to_string());
                }
                text.extend(reminder);
                let note = u.processes_note.as_ref().map(|n| n.text.clone());
                let body = if text.is_empty() {
                    "(referenced files)".to_string()
                } else {
                    text.join("\n\n")
                };
                let body = [Some(body), note].into_iter().flatten().collect::<Vec<_>>().join("\n\n");
                let body = match format_wire_timestamp(&u.at) {
                    Some(stamp) => format!("{stamp}\n{body}"),
                    None => body,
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
                    // `promoted_thinking` rounds too: the user saw that text as
                    // the answer, so the model must remember it (0043).
                    let clean_content = if opts.strip_thinking {
                        sanitize_thinking_text(&round.content, &opts.think_open, &opts.think_close)
                    } else {
                        round.content.clone()
                    };
                    if round.tool_calls.is_empty() {
                        if ri < last {
                            if !clean_content.trim().is_empty() {
                                carry.push_str(clean_content.trim());
                                carry.push_str("\n\n");
                            }
                            continue;
                        }
                        let text = format!("{carry}{clean_content}");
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
                            let args = c.raw_args.clone().unwrap_or_else(|| c.args.to_string());
                            let mut call = json!({
                                "id": c.call_id,
                                "type": "function",
                                "function": { "name": c.called_as.as_ref().unwrap_or(&c.name), "arguments": args }
                            });
                            // Gemini's thought signature and the like; the
                            // send step keeps them only for that provider.
                            for (k, v) in &c.wire_extras {
                                call[k] = v.clone();
                            }
                            call
                        })
                        .collect();
                    let mut m = json!({
                        "role": "assistant",
                        "content": format!("{}{}", std::mem::take(&mut carry), clean_content),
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
        append_to_last_user(&mut wire, &plan_note(&opts.locked_in_plan));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::vision::Vision;
    use crate::library::{create_session, write_file_bytes, write_file_text, NewSession, UserMessage};
    use chrono::FixedOffset;
    use tempfile::TempDir;

    /// A provider's signature isn't text the model reads: it must not eat
    /// the context of the next model in the chat (04 §1.2).
    #[test]
    fn signatures_are_not_counted_as_context() {
        let msg = |extra: Value| {
            let mut c = json!({ "id": "a", "type": "function", "function": { "name": "calc", "arguments": "{}" } });
            if !extra.is_null() {
                c["extra_content"] = extra;
            }
            vec![json!({ "role": "assistant", "content": "", "tool_calls": [c] })]
        };
        let plain = estimate_tokens(&msg(Value::Null), 0);
        let signed = estimate_tokens(&msg(json!({ "google": { "thought_signature": "x".repeat(30_000) } })), 0);
        assert!(signed <= plain + 2, "{signed} vs {plain}");
    }

    #[test]
    fn format_wire_timestamp_handles_offsets_rollover_and_invalid() {
        let clt = FixedOffset::west_opt(3 * 3600).unwrap();
        let utc = FixedOffset::east_opt(0).unwrap();
        let ist = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();

        // Standard conversion + surrounding whitespace trimmed.
        assert_eq!(
            format_wire_timestamp_with_offset("  2026-12-14T17:56:41Z\n", clt).as_deref(),
            Some("[Mon 2026-12-14 14:56 -03:00]")
        );
        // UTC midnight rollover: already Tue in UTC, still Mon in -03:00.
        assert_eq!(
            format_wire_timestamp_with_offset("2026-12-15T01:15:00Z", clt).as_deref(),
            Some("[Mon 2026-12-14 22:15 -03:00]")
        );
        assert_eq!(
            format_wire_timestamp_with_offset("2026-12-15T01:15:00Z", utc).as_deref(),
            Some("[Tue 2026-12-15 01:15 +00:00]")
        );
        // Fractional positive offset (+05:30).
        assert_eq!(
            format_wire_timestamp_with_offset("2026-12-14T20:00:00Z", ist).as_deref(),
            Some("[Tue 2026-12-15 01:30 +05:30]")
        );
        // Empty, whitespace, naive, or malformed timestamps return None cleanly.
        for bad in ["", "   ", "2026-12-14 14:56:00", "2026-12-14", "not-a-date"] {
            assert_eq!(format_wire_timestamp_with_offset(bad, clt), None, "{bad:?}");
            assert_eq!(format_wire_timestamp(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn history_to_wire_prepends_timestamps_across_text_mentions_images_and_merges() {
        let tmp = TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let cfg = crate::profile::config::load_config(&paths).unwrap();
        let mut meta = create_session(
            &paths,
            NewSession {
                title: Some("ts"),
                preset: &cfg.session_defaults.preset,
                model_id: None,
                ctx: None,
            },
        )
        .unwrap();
        write_file_text(&paths, &meta.id, "note.txt", "hello from note").unwrap();
        // Minimal 1x1 PNG bytes for multimodal mention path.
        write_file_bytes(&paths, &meta.id, "pic.png", &[0x89, 0x50, 0x4E, 0x47]).unwrap();

        let at1 = "2026-12-14T17:56:00Z";
        let at2 = "2026-12-14T18:05:00Z";
        let stamp1 = format_wire_timestamp(at1).unwrap();
        let stamp2 = format_wire_timestamp(at2).unwrap();

        // 1. Plain text + inline mention + Plan mode appended at end.
        meta.plan_mode = true;
        let records = vec![MessageRecord::User(UserMessage {
            id: "u1".into(),
            at: at1.into(),
            text: "check the note".into(),
            mentions: vec!["note.txt".into()], ..Default::default()
        })];
        let wire = history_to_wire(&paths, &meta, &records, Vision { can_see: false, on: false }, &HistoryOpts::default());
        let body = wire[1]["content"].as_str().unwrap();
        assert!(body.starts_with(&format!("{stamp1}\n<attached_file")), "{body}");
        assert!(body.contains("check the note"), "{body}");
        assert!(body.ends_with(PLAN_NOTE), "{body}");

        // 2. Multimodal image mention puts stamped text in parts[0]["text"] and keeps PLAN_NOTE at the end.
        let img_records = vec![MessageRecord::User(UserMessage {
            id: "u2".into(),
            at: at1.into(),
            text: "describe this".into(),
            mentions: vec!["pic.png".into()], ..Default::default()
        })];
        let wire_img = history_to_wire(&paths, &meta, &img_records, Vision { can_see: true, on: true }, &HistoryOpts::default());
        let parts = wire_img[1]["content"].as_array().unwrap();
        let first_text = parts[0]["text"].as_str().unwrap();
        assert!(first_text.starts_with(&format!("{stamp1}\ndescribe this")), "{first_text}");
        assert!(first_text.ends_with(PLAN_NOTE), "{first_text}");
        assert_eq!(parts[1]["type"], "image_url");

        // 3. Adjacent user messages merged by alternate() each keep their own timestamp header.
        meta.plan_mode = false;
        let merged_records = vec![
            MessageRecord::User(UserMessage {
                id: "u3".into(),
                at: at1.into(),
                text: "first msg".into(),
                mentions: vec![], ..Default::default()
            }),
            MessageRecord::User(UserMessage {
                id: "u4".into(),
                at: at2.into(),
                text: "second msg".into(),
                mentions: vec![], ..Default::default()
            }),
        ];
        let wire_merged = history_to_wire(&paths, &meta, &merged_records, Vision { can_see: false, on: false }, &HistoryOpts::default());
        assert_eq!(wire_merged.len(), 2);
        assert_eq!(
            wire_merged[1]["content"].as_str().unwrap(),
            format!("{stamp1}\nfirst msg\n\n{stamp2}\nsecond msg")
        );

        // 4. Malformed `at` omits timestamp cleanly without error.
        let bad_records = vec![MessageRecord::User(UserMessage {
            id: "u5".into(),
            at: "bad-ts".into(),
            text: "plain text".into(),
            mentions: vec![], ..Default::default()
        })];
        let wire_bad = history_to_wire(&paths, &meta, &bad_records, Vision { can_see: false, on: false }, &HistoryOpts::default());
        assert_eq!(wire_bad[1]["content"].as_str().unwrap(), "plain text");
    }

    #[test]
    fn sanitize_thinking_and_promoted_rounds_hygiene() {
        use crate::library::schema::ModelRef;
        use crate::library::{AssistantMessage, Round, StopReason};

        // Multi-byte Unicode (Turkish İ U+0130 expands under Unicode to_lowercase), paired, unclosed, stray.
        let tricky = "İstanbul\n<THINK>secret\nmultiline</think> answer\n</think>\n<think>unclosed tail";
        assert_eq!(sanitize_thinking_text(tricky, "<think>\n", "\n</think>\n\n"), "İstanbul\n answer");
        let custom = "before\n[THOUGHT]internal[/THOUGHT] after";
        assert_eq!(sanitize_thinking_text(custom, "[THOUGHT]", "[/THOUGHT]"), "before\n after");
        // Tags an answer only mentions are part of it.
        let mention = "Wrap it in `<think>` and `</think>`, or write <think> bare.\n```\n<think>\nplan\n</think>\n```";
        assert_eq!(sanitize_thinking_text(mention, "<think>", "</think>"), mention);

        let tmp = TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(tmp.path(), false);
        paths.ensure_dirs().unwrap();
        let cfg = crate::profile::config::load_config(&paths).unwrap();
        let meta = create_session(
            &paths,
            NewSession { title: Some("hygiene"), preset: &cfg.session_defaults.preset, model_id: None, ctx: None },
        )
        .unwrap();

        let mk_asst = |id: &str, rounds: Vec<Round>| {
            MessageRecord::Assistant(AssistantMessage {
                id: id.into(),
                at: "2026-12-14T18:00:00Z".into(),
                turn_id: "t1".into(),
                model: ModelRef { provider: "local".into(), model_id: "m".into() },
                rounds,
                stop_reason: StopReason::Done,
                error: None,
                error_code: None,
                telemetry: json!({}),
                migrated: false,
                continues: None,
                hooks: Vec::new(),
            })
        };

        // Round 0 carry + Round 1 promoted_thinking: carry, signed_thinking and the promoted text (the answer the user saw) all survive.
        let records = vec![
            MessageRecord::User(UserMessage { id: "u1".into(), at: "2026-12-14T18:00:00Z".into(), text: "q1".into(), mentions: vec![], ..Default::default() }),
            mk_asst(
                "a1",
                vec![
                    Round {
                        content: "kept carry\n<think>drop me</think>".into(),
                        signed_thinking: vec![json!({"type": "thinking", "thinking": "sig", "signature": "abc"})],
                        ..Round::default()
                    },
                    Round {
                        content: "promoted reasoning text".into(),
                        promoted_thinking: true,
                        ..Round::default()
                    },
                ],
            ),
            MessageRecord::User(UserMessage { id: "u2".into(), at: "2026-12-14T18:01:00Z".into(), text: "q2".into(), mentions: vec![], ..Default::default() }),
        ];

        let wire_on = history_to_wire(&paths, &meta, &records, Vision { can_see: false, on: false }, &HistoryOpts::default());
        assert_eq!(wire_on[2]["role"], "assistant");
        let a_text = wire_on[2]["content"].as_str().unwrap();
        assert!(a_text.contains("kept carry"), "{a_text}");
        assert!(!a_text.contains("drop me") && a_text.contains("promoted reasoning"), "{a_text}");
        assert_eq!(wire_on[2][SIGNED_THINKING].as_array().unwrap().len(), 1);

        // With strip_thinking = false, promoted text and raw <think> tags stay intact.
        let off_opts = HistoryOpts { strip_thinking: false, ..HistoryOpts::default() };
        let wire_off = history_to_wire(&paths, &meta, &records, Vision { can_see: false, on: false }, &off_opts);
        let a_text_off = wire_off[2]["content"].as_str().unwrap();
        assert!(a_text_off.contains("drop me") && a_text_off.contains("promoted reasoning"), "{a_text_off}");
    }
}
