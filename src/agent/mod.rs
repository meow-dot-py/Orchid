//! Agent: turn loop, prompt assembly, mentions, history rebuild, compaction.

mod changes;
mod history;
mod hooks;
pub mod loop_guard;
mod mcp;
mod mentions;
mod private;
pub(crate) mod processes;
mod prompt;
pub mod questions;
mod stream;
mod subagent;
mod summarize;
mod think_split;
mod turn;

pub use mentions::resolve_mentions;
pub use prompt::build_system_prompt;
pub use summarize::{auto_title, compact_session, refresh_session_recap};
pub use think_split::ThinkStreamSplitter;
pub use turn::{stream_chat_turn, TurnCtx, TurnMode, TurnModel};

use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};


pub(crate) use hooks::CONTEXT_KEY as HOOK_CONTEXT_KEY;
pub(crate) use subagent::target_of as delegate_target;

/// Whether a `delegate` call asks for the diff of the changes (05 §13).
pub(crate) fn sends_changes(args: &Value) -> bool {
    matches!(changes::Scope::from_args(args), Ok(Some(_)))
}

/// What a model call needs: the local engine and the provider keys.
#[derive(Clone, Copy)]
pub struct Llm<'a> {
    pub engine: &'a crate::inference::engine::LlamaEngine,
    pub creds: &'a crate::platform::credentials::CredentialStore,
}

pub type EmitFn =
    std::sync::Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub(crate) fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
