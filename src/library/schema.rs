//! On-disk session shapes (spec 03 §4–§6): `session.json` schema 2 and the
//! records of `messages.jsonl`.

use crate::inference::Effort;
use crate::permissions::PermissionMap;
use crate::profile::config::SamplerProfile;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 3: `model.vision` is `null` (follow the model, 04-inference §2.4) or the
/// chat's own choice; a stored `false` from schema 2 was the old default.
pub const SESSION_SCHEMA: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelSelection {
    pub provider: String,
    pub model_id: String,
    pub ctx: u32,
    pub effort: Effort,
    /// `None`: the model's own vision setting; `Some`: this chat's `/vision`.
    #[serde(default)]
    pub vision: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GenerationMode {
    #[default]
    ModelDefault,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Generation {
    pub mode: GenerationMode,
    pub custom: Option<SamplerProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AboutMe {
    pub enabled: bool,
    pub snapshot: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Workspace {
    pub linked_folder: Option<String>,
    pub access: String,
    pub rules_file: Option<String>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            linked_folder: None,
            access: "read_write".to_string(),
            rules_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Compaction {
    pub summary: String,
    pub through_message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Fork {
    pub from_session_id: String,
    pub from_message_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Usage {
    pub context_tokens: u64,
}

/// `session.json`. Unknown fields are kept in `extra` and written back, so a
/// newer version's additions survive an older binary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionMeta {
    pub schema: u32,
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub pending_folder_rename: Option<String>,
    pub model: ModelSelection,
    #[serde(default)]
    pub generation: Generation,
    pub preset: String,
    pub permissions: PermissionMap,
    #[serde(default)]
    pub plan_mode: bool,
    /// Set once the user confirms sending this session to a cloud provider.
    #[serde(default)]
    pub cloud_confirmed: bool,
    /// Kept at the top of the sidebar.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub about_me: AboutMe,
    #[serde(default)]
    pub workspace: Workspace,
    #[serde(default)]
    pub compaction: Compaction,
    #[serde(default)]
    pub fork: Option<Fork>,
    #[serde(default)]
    pub usage: Usage,
    /// True until the first auto-title (or a manual rename) replaces the
    /// provisional title.
    #[serde(default)]
    pub title_is_provisional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_allowed: Vec<McpAllowed>,
    /// Ids of the MCP servers outside this PC the user said yes to here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_confirmed: Vec<String>,
    /// An incognito chat (05-agent §17). Set from where the folder is on
    /// every read, whatever the file says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incognito: bool,
    /// Number of the next background process, so an id never comes twice
    /// (05-agent §20.1). 0: there was none yet.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub next_process: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// An MCP tool the user allowed in one chat (05 §19).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpAllowed {
    /// The server's id.
    pub server: String,
    pub tool: String,
    /// The definition it was allowed with: another one asks again.
    pub hash: String,
}

/// Sidebar row (`GET /api/sessions`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub folder: String,
    pub created_at: String,
    pub updated_at: String,
    pub provider: String,
    pub model_id: String,
    pub message_count: usize,
    pub cloud: bool,
    pub pinned: bool,
    /// A folder is linked to this chat.
    pub linked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionFileInfo {
    pub name: String,
    pub size: u64,
    pub ext: String,
    pub is_image: bool,
    pub is_text: bool,
    pub lines: Option<usize>,
    pub tier: String,
}

// ---- messages.jsonl ---------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Done,
    User,
    Error,
    LoopGuard,
    MaxRounds,
    MaxTokens,
    /// Reasoning ran past its budget and could not be closed by Orchid.
    ThinkingBudget,
    PermissionRevoked,
    /// Not enough context left for another round (05-agent §1 item 6).
    ContextFull,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Blocked,
    Declined,
    Cancelled,
    Running,
    Done,
    Error,
    Timeout,
}

/// The MCP server and tool a call went to (05 §19).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpCall {
    pub server_id: String,
    /// The server's name as it was then.
    pub server: String,
    /// The tool's name on the server.
    pub tool: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolCallRecord {
    pub call_id: String,
    /// The tool that ran, whatever way it was called.
    pub name: String,
    pub args: Value,
    /// The tool the model called to reach `name` (`mcp_call`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called_as: Option<String>,
    /// The arguments' text as the model wrote it, when it isn't `args`
    /// written out: replayed as it was, so the prompt cache holds (05 §19).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpCall>,
    /// Images an MCP tool returned, as `files/…` paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    pub status: ToolStatus,
    pub output: String,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub artifacts_changed: bool,
    /// Set on `delegate` calls: the sub-agent run in `agents/<id>.jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Set on `delegate` calls: how many rounds the sub-agent executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_rounds: Option<usize>,
    /// The always-allowed entry that let this run without asking (05 §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_by: Option<String>,
    /// The user said yes to a card for it.
    #[serde(skip)]
    pub carded: bool,
    /// Provider fields of the call beyond id, type and function (Gemini's
    /// thought signature), replayed to providers that want them (04 §1.2).
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub wire_extras: serde_json::Map<String, Value>,
    /// The user's hooks that ran on it (05 §18); what they printed for the
    /// model is part of `output`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookRun>,
    /// What hooks add to `output` once the tool is done.
    #[serde(skip)]
    pub hook_text: String,
    /// The background process it started, read or stopped, as the model was
    /// told (05 §20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessSeen>,
    /// `check_process` brought something new.
    #[serde(skip)]
    pub fresh: bool,
}

/// A background process as the model knows it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessSeen {
    pub id: String,
    pub command: String,
    pub state: crate::processes::State,
}

/// The `<processes>` note sent with a message (05 §20.5).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProcessesNote {
    pub text: String,
    pub processes: Vec<ProcessSeen>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HookState {
    Done,
    Blocked,
    Failed,
}

/// One run of a hook (05 §18).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HookRun {
    pub name: String,
    /// `before_tool`, `after_tool`, `turn_end` or `chat_start`.
    pub event: String,
    pub state: HookState,
    pub ms: u64,
    /// What it printed, when no tool result has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// One model call inside a turn: optional thinking and text, then the tool
/// calls it made (spec 03 §5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Round {
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub think_ms: u64,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallRecord>,
    /// Set when the loop guard stopped this round (spec 04 §4.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_guard: Option<LoopInfo>,
    /// Anthropic only: the round's thinking blocks with their signatures,
    /// replayed unchanged on later requests (04-inference §1.2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signed_thinking: Vec<serde_json::Value>,
    /// True when the server filed the whole answer as reasoning and it was
    /// promoted into `content`. Replayed like any answer: the user saw it
    /// (05-agent §3, decision 0043).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub promoted_thinking: bool,
}

/// What the loop guard saw, so the UI can collapse the repeated tail.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoopInfo {
    /// `thinking` or `content`.
    pub channel: String,
    /// One copy of the repeated text.
    pub sample: String,
    /// Back-to-back copies seen (0 = low word variety rather than a cycle).
    pub repeats: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelRef {
    pub provider: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct UserMessage {
    pub id: String,
    pub at: String,
    pub text: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Kept with the message, so the model reads the same later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes_note: Option<ProcessesNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssistantMessage {
    pub id: String,
    pub at: String,
    pub turn_id: String,
    pub model: ModelRef,
    pub rounds: Vec<Round>,
    pub stop_reason: StopReason,
    #[serde(default)]
    pub error: Option<String>,
    /// Stable code of `error` (`auth`, `quota`, `provider`, …), so the UI can
    /// offer the right next action after a reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default)]
    pub telemetry: Value,
    /// Set on records converted from the old flat `steps` format, whose
    /// original round boundaries are unknown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub migrated: bool,
    /// Id of the assistant message this one continues (Continue action).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    /// `chat_start` and `turn_end` hooks that ran in this turn (05 §18).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookRun>,
}

impl AssistantMessage {
    /// Final answer text: the last round's content.
    pub fn final_text(&self) -> &str {
        self.rounds.last().map(|r| r.content.as_str()).unwrap_or("")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Marker {
    pub id: String,
    pub at: String,
    pub kind: String,
    #[serde(default)]
    pub through_message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageRecord {
    User(UserMessage),
    Assistant(AssistantMessage),
    Marker(Marker),
}

impl MessageRecord {
    pub fn id(&self) -> &str {
        match self {
            Self::User(m) => &m.id,
            Self::Assistant(m) => &m.id,
            Self::Marker(m) => &m.id,
        }
    }
}
