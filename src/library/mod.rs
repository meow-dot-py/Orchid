//! Session library (spec 03): one folder per session (`session.json`,
//! `messages.jsonl`, `recap.md`, `files/`), sandboxed file access,
//! per-session locks and migration from the old `data/` layout.

pub mod checkpoints;
mod files;
pub mod ids;
mod keep;
mod locks;
pub mod messages;
pub mod migrate;
pub mod private;
mod recap;
mod sandbox;
pub mod schema;
pub mod search;
pub mod session_ops;
pub mod tasks;
pub mod workspace;
mod store;

pub use files::{
    delete_file, list_files, open_file_in_windows, read_file_bytes, write_file_bytes,
    write_file_text,
};
pub use keep::{keep_session, KeepError};
pub use locks::SessionLocks;
pub use messages::{append_message, read_messages, rewrite_messages, truncate_messages};
pub use recap::{read_recap, read_shared_recap, write_recap};
pub use sandbox::{files_dir_for, resolve_sandbox_path, session_root, validate_session_id};
pub use schema::{
    AssistantMessage, HookRun, LoopInfo, MessageRecord, Round, SessionFileInfo, SessionMeta, SessionSummary,
    StopReason, ToolCallRecord, ToolStatus, UserMessage,
};
pub use store::{
    create_session, create_session_in, damaged_folders, delete_session, drop_unfinished, finish_pending_rename, get_meta, list_incognito,
    list_sessions, locate,
    reload_about_me, rename_folder_for_title, retry_pending_renames, purge_leftovers, save_meta, scan, update_meta,
    update_meta_with,
    NewSession,
};

use chrono::Utc;

pub const IMAGE_EXTS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif"];
pub const TEXT_EXTS: &[&str] = &[
    ".txt", ".md", ".py", ".ts", ".tsx", ".js", ".jsx", ".json", ".yaml", ".yml", ".toml", ".html",
    ".htm", ".svg", ".css", ".sql", ".sh", ".ps1", ".csv", ".xml", ".c", ".cpp", ".h", ".hpp",
    ".rs", ".go", ".java", ".cs", ".ini", ".log",
];

pub fn utc_now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
