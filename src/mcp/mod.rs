//! MCP servers (spec 05 §19, decision 0050): programs and services outside
//! Orchid that offer tools. Orchid is a client for tools only.

pub mod client;
pub mod entry;
pub mod forms;
pub mod manager;
pub mod results;
pub mod secrets;
pub mod store;
pub mod tools;

pub use entry::{Entry, Mode};
pub use manager::Manager;
pub use store::{servers, Server};
pub use tools::ServerTool;

use serde::Deserialize;
use std::sync::OnceLock;

/// Every full tool name starts with this.
pub const PREFIX: &str = "mcp__";
/// Every server's permission group starts with this.
pub const GROUP: &str = "mcp:";
/// Stands for all servers: in a chat's permissions, a preset and a hook.
pub const ALL: &str = "mcp";

/// The two fixed tools for what isn't sent in full.
pub const DESCRIBE: &str = "mcp_describe";
pub const CALL: &str = "mcp_call";

/// `defaults/mcp.json`: values that aren't settings.
#[derive(Debug, Clone, Deserialize)]
pub struct Shipped {
    pub list_chars: usize,
    pub full_max_tools: usize,
    pub message_max_mb: usize,
    pub try_minutes: u64,
    pub log_lines: usize,
    pub image_max_mb: usize,
    pub images_max: usize,
    pub stop_grace_s: u64,
    pub secret_min_chars: usize,
    pub secret_max_bytes: usize,
    pub secret_names: Vec<String>,
}

/// Is a server's tool, or all of them, meant by `wanted` in a hook's or a
/// sub-agent's list? `mcp`, `mcp:<short name>` or the full name.
pub fn covers(wanted: &str, full_name: &str) -> bool {
    let Some(slug) = tools::slug_of(full_name) else { return false };
    wanted == ALL || wanted == full_name || wanted.strip_prefix(GROUP).is_some_and(|s| s.eq_ignore_ascii_case(slug))
}

/// Something a hook's list may hold for MCP: a server that is gone too, so
/// removing one doesn't break the hook (05 §19).
pub fn is_hook_target(wanted: &str) -> bool {
    wanted == ALL || wanted.strip_prefix(GROUP).is_some_and(entry::is_slug) || tools::slug_of(wanted).is_some_and(entry::is_slug)
}

pub fn shipped() -> &'static Shipped {
    static S: OnceLock<Shipped> = OnceLock::new();
    S.get_or_init(|| serde_json::from_str(&crate::profile::defaults::text("mcp.json")).expect("defaults/mcp.json is valid JSON"))
}
