//! System prompt assembly (spec 05 §2): a cache-stable prefix where
//! rarely-changing parts come first. Plan mode is *not* part of it (toggling
//! it would invalidate the cache); see `history::PLAN_NOTE`.

use crate::library::SessionMeta;
use crate::platform::paths::RuntimePaths;
use crate::profile::presets::{load_instructions, load_preset};

/// Read a prompt snippet from `Profile/<rel>` if present, otherwise from the
/// embedded `defaults/<rel>`. Returns `None` when the file is empty/whitespace
/// so a user can blank out a shipped snippet in `Profile/` to disable it.
pub(crate) fn load_prompt_file(paths: &RuntimePaths, rel: &str) -> Option<String> {
    let text = std::fs::read_to_string(paths.profile_dir().join(rel))
        .unwrap_or_else(|_| crate::profile::defaults::text(rel));
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn build_system_prompt(paths: &RuntimePaths, session: &SessionMeta) -> String {
    let mut parts = Vec::new();

    // 1. Instructions
    let instructions = load_instructions(paths).unwrap_or_default();
    if !instructions.trim().is_empty() {
        parts.push(instructions.trim().to_string());
    }
    // 1b. Tool install guidance, time/freshness rules, and Keiki host guard
    // (05-agent §2.1–2.2). Separate files so a user's own instructions.md
    // inherits them automatically, while a Profile copy still wins.
    for (file, on) in [
        ("prompts/installs.md", true),
        ("prompts/freshness.md", true),
        ("prompts/candor.md", true),
        ("prompts/portable.md", paths.portable),
    ] {
        if on {
            if let Some(text) = load_prompt_file(paths, file) {
                parts.push(text);
            }
        }
    }
    // 2. Preset body
    if let Ok(preset) = load_preset(paths, &session.preset) {
        if !preset.body.trim().is_empty() {
            parts.push(preset.body.trim().to_string());
        }
    }
    // 2b. Skills catalog (05 §15): only when the chat has skills and may load them.
    if crate::permissions::effective_permission("skills", &session.permissions, session.plan_mode) != crate::permissions::PermissionLevel::Off {
        if let Ok(cfg) = crate::profile::config::load_config(paths) {
            if let Some(text) = crate::profile::skills::catalog(&crate::profile::skills::for_chat(paths, &cfg, session)) {
                parts.push(text);
            }
        }
    }
    // 3. Rules file of the linked folder (ORCHID.md, AGENTS.md or CLAUDE.md)
    if let Some((name, text)) = crate::library::workspace::rules_file(session) {
        if !text.trim().is_empty() {
            parts.push(format!("<rules_file name=\"{name}\">
{}
</rules_file>", text.trim()));
        }
    }
    // 3b. Workspace note: the model learns @/ exists even without a rules
    // file (05-agent §2 item 6). The folder name only, never the full path.
    if let Some(dir) = crate::library::workspace::linked_dir(session) {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let access = if crate::library::workspace::linked_read_only(session) { "read-only" } else { "read-write" };
        parts.push(format!(
            "<workspace>\nA folder is linked as @/ (\"{name}\"), {access}. Its paths start at @/, e.g. @/README.md (the folder's name is not part of the path). Session files are files/… (no @).\n</workspace>"
        ));
    }
    // 4. About me snapshot
    if session.about_me.enabled {
        if let Some(snap) = session.about_me.snapshot.as_deref().map(str::trim) {
            if !snap.is_empty() {
                parts.push(format!("<about_me>\n{snap}\n</about_me>"));
            }
        }
    }
    // 5. Compaction summary
    let summary = session.compaction.summary.trim();
    if !summary.is_empty() {
        parts.push(format!("<earlier_conversation>\n{summary}\n</earlier_conversation>"));
    }

    parts.join("\n\n")
}
