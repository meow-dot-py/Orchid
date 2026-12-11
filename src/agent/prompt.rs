//! System prompt assembly (spec 05 §2): a cache-stable prefix where
//! rarely-changing parts come first. Plan mode is *not* part of it (toggling
//! it would invalidate the cache); see `history::PLAN_NOTE`.

use crate::library::SessionMeta;
use crate::platform::paths::RuntimePaths;
use crate::profile::presets::{load_instructions, load_preset};

pub fn build_system_prompt(paths: &RuntimePaths, session: &SessionMeta) -> String {
    let mut parts = Vec::new();

    // 1. Instructions
    let instructions = load_instructions(paths).unwrap_or_default();
    if !instructions.trim().is_empty() {
        parts.push(instructions.trim().to_string());
    }
    // 1b. How to install tools, and in Keiki never on the host (05-agent
    // §2.1). Separate files, so a user's own instructions.md keeps them.
    for (file, on) in [("prompts/installs.md", true), ("prompts/portable.md", paths.portable)] {
        if on {
            let text = std::fs::read_to_string(paths.profile_dir().join(file)).unwrap_or_else(|_| crate::profile::defaults::text(file));
            if !text.trim().is_empty() {
                parts.push(text.trim().to_string());
            }
        }
    }
    // 2. Preset body
    if let Ok(preset) = load_preset(paths, &session.preset) {
        if !preset.body.trim().is_empty() {
            parts.push(preset.body.trim().to_string());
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
