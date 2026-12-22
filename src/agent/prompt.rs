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

/// What a turn adds to the system prompt for MCP servers (05 §19).
#[derive(Debug, Clone, Default)]
pub(crate) struct ForServers {
    /// `<mcp_servers>`.
    pub block: Option<String>,
    /// A server of the chat works with files on this PC: it needs full paths.
    pub full_paths: bool,
}

pub fn build_system_prompt(paths: &RuntimePaths, session: &SessionMeta) -> String {
    system_prompt(paths, session, &ForServers::default())
}

/// The workspace note: the model learns `@/` exists even without a rules file
/// (05-agent §2 item 6). The folder name only, unless a server on this PC
/// needs the full path.
pub(crate) fn workspace_note(paths: &RuntimePaths, session: &SessionMeta, full_paths: bool) -> Option<String> {
    let linked = crate::library::workspace::linked_dir(session);
    let mut lines = Vec::new();
    if let Some(dir) = &linked {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let access = if crate::library::workspace::linked_read_only(session) { "read-only" } else { "read-write" };
        lines.push(format!("A folder is linked as @/ (\"{name}\"), {access}. Its paths start at @/, e.g. @/README.md (the folder's name is not part of the path). Session files are files/… (no @)."));
    }
    if full_paths {
        let files = crate::library::session_root(paths, &session.id).map(|r| r.join("files")).ok();
        let shown = |p: &std::path::Path| crate::platform::paths::strip_verbatim(p).to_string_lossy().into_owned();
        let at: Vec<String> = [linked.as_deref().map(|d| format!("@/ is {}", shown(d))), files.as_deref().map(|d| format!("files/ is {}", shown(d)))].into_iter().flatten().collect();
        lines.push(format!("MCP servers don't know @/ or files/: give them full paths. {}.", at.join(", and ")));
    }
    (!lines.is_empty()).then(|| format!("<workspace>\n{}\n</workspace>", lines.join("\n")))
}

pub(crate) fn system_prompt(paths: &RuntimePaths, session: &SessionMeta, servers: &ForServers) -> String {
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
    // 2c. MCP servers whose tools aren't all sent in full (05 §19).
    parts.extend(servers.block.clone());
    // 3. Rules file of the linked folder (ORCHID.md, AGENTS.md or CLAUDE.md)
    if let Some((name, text)) = crate::library::workspace::rules_file(session) {
        if !text.trim().is_empty() {
            parts.push(format!("<rules_file name=\"{name}\">
{}
</rules_file>", text.trim()));
        }
    }
    // 3b. Workspace note.
    parts.extend(workspace_note(paths, session, servers.full_paths));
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
