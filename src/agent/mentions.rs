//! `@` mention resolution: inline, pointer and image tiers.

use crate::library::{list_files, read_file_bytes, read_shared_recap, resolve_sandbox_path};
use crate::platform::paths::RuntimePaths;
use crate::profile::config::load_config;
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) fn image_mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".webp" => Some("image/webp"),
        ".gif" => Some("image/gif"),
        _ => None,
    }
}

pub(crate) fn encode_image_mentions(
    paths: &RuntimePaths,
    session_id: &str,
    mentions: &[String],
) -> Vec<Value> {
    let mut parts = Vec::new();
    for raw in mentions {
        let label = raw.trim_start_matches('@').trim();
        if label.is_empty() || label.starts_with("mem:") {
            continue;
        }
        let Ok(target) = resolve_sandbox_path(paths, session_id, label) else {
            continue;
        };
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        if let Some(mime) = image_mime_for_ext(&ext) {
            if target.is_file() {
                if let Ok(bytes) = std::fs::read(&target) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{b64}") }
                    }));
                }
            }
        }
    }
    parts
}

pub fn resolve_mentions(
    paths: &RuntimePaths,
    session_id: &str,
    mentions: &[String],
    vision: crate::inference::vision::Vision,
) -> (String, Vec<Value>, Vec<String>) {
    let vision_on = vision.on;
    // Why an image goes as a pointer (04-inference §2.4).
    let off_notice = |what: &str| {
        if vision.can_see {
            format!("Image {what} requires Vision (/vision) to attach pixels.")
        } else {
            format!("This model can't see images; {what} goes as a file reference only.")
        }
    };
    let off_block = |what: &str| {
        if vision.can_see {
            format!("[User attached image: {what} — Vision is OFF for this chat; suggest running /vision to inspect]")
        } else {
            format!("[User attached image: {what} — this model can't see images]")
        }
    };
    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let mut inline_blocks = Vec::new();
    let mut image_parts = Vec::new();
    let mut notices = Vec::new();

    let files = list_files(paths, session_id).unwrap_or_default();
    let file_index: BTreeMap<String, _> = files.into_iter().map(|f| (f.name.clone(), f)).collect();
    let meta_for_linked = crate::library::get_meta(paths, session_id).ok();

    for raw in mentions {
        // `@/path`: a file in the linked folder (spec 05 §6).
        let linked_rel = raw.trim().trim_start_matches('@');
        if linked_rel.starts_with('/') {
            let Some(m) = meta_for_linked.as_ref() else { continue };
            match crate::library::workspace::resolve(paths, m, &format!("@{linked_rel}"), false) {
                Ok(w) if w.abs.is_file() && image_mime_for_ext(&w.abs.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_lowercase())).unwrap_or_default()).is_some() => {
                    let ext = w.abs.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_lowercase())).unwrap_or_default();
                    match (vision_on, image_mime_for_ext(&ext), std::fs::read(&w.abs)) {
                        (true, Some(mime), Ok(bytes)) => {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            image_parts.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{b64}") } }));
                        }
                        _ => {
                            notices.push(off_notice(&w.display()));
                            inline_blocks.push(off_block(&w.display()));
                        }
                    }
                }
                Ok(w) if w.abs.is_file() => {
                    let bytes = std::fs::read(&w.abs).unwrap_or_default();
                    let text = (!bytes.iter().take(8192).any(|b| *b == 0)).then(|| String::from_utf8_lossy(&bytes).into_owned());
                    match text {
                        Some(content)
                            if content.lines().count() < limits.inline_mention_max_lines
                                && content.chars().count() < limits.inline_mention_max_chars =>
                        {
                            inline_blocks.push(format!("<attached_file path=\"{}\">\n{content}\n</attached_file>", w.display()));
                        }
                        _ => {
                            let size_kb = ((bytes.len() as f64) / 1024.0).round().max(1.0) as u64;
                            inline_blocks.push(format!("[User referenced: {} ({size_kb} KB) — use read_file to inspect]", w.display()));
                        }
                    }
                }
                Ok(w) => notices.push(format!("Referenced file not found: {}", w.display())),
                Err(e) => notices.push(format!("Could not use @{linked_rel}: {e}")),
            }
            continue;
        }
        let label = raw.trim_start_matches('@').trim();
        if label.is_empty() {
            continue;
        }
        // `skill:<name>`: `/name` in the composer loads that skill (05 §15).
        if let Some(name) = label.strip_prefix("skill:") {
            match crate::profile::skills::mention_block(paths, session_id, name) {
                Ok(block) => inline_blocks.push(block),
                Err(e) => notices.push(e),
            }
            continue;
        }
        // `@recap:<session_id>` (the old `@mem:` prefix is still accepted).
        if let Some(target_sid) = label
            .strip_prefix("recap:")
            .or_else(|| label.strip_prefix("mem:"))
        {
            let sid = target_sid.trim();
            match read_shared_recap(paths, sid) {
                Ok(recap) => {
                    let r = recap.trim();
                    let body = if r.is_empty() { "(empty recap)" } else { r };
                    inline_blocks.push(format!("<recap session=\"{sid}\">
{body}
</recap>"));
                }
                Err(exc) => notices.push(format!("Could not read recap @{label}: {exc}")),
            }
            continue;
        }

        let Some(meta) = file_index.get(label) else {
            notices.push(format!("Referenced file not found in files/: {label}"));
            continue;
        };

        if meta.is_image {
            if vision_on {
                image_parts.extend(encode_image_mentions(
                    paths,
                    session_id,
                    &[label.to_string()],
                ));
            } else {
                notices.push(off_notice(&format!("@{label}")));
                inline_blocks.push(off_block(&format!("files/{label}")));
            }
            continue;
        }

        if meta.is_text {
            if let Ok(bytes) = read_file_bytes(paths, session_id, label) {
                let content = String::from_utf8_lossy(&bytes).into_owned();
                let line_count = content.lines().count();
                if line_count < limits.inline_mention_max_lines
                    && content.chars().count() < limits.inline_mention_max_chars
                {
                    inline_blocks.push(format!(
                        "<attached_file path=\"{label}\">\n{content}\n</attached_file>"
                    ));
                    continue;
                }
            }
        }

        let size_kb = ((meta.size as f64) / 1024.0).round().max(1.0) as u64;
        inline_blocks.push(format!(
            "[User referenced: files/{label} ({size_kb} KB) — use read_file to inspect]"
        ));
    }

    (inline_blocks.join("\n\n"), image_parts, notices)
}
