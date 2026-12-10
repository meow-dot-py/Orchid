mod models;
mod scanner;

pub use models::{
    default_samplers_for_model, get_model_by_id, load_models, save_models, ModelKind, ModelProfile,
    ModelsRegistry, SamplerProfile,
};
pub use scanner::scan_models_dir;

use super::defaults::{config_value, merge_json};
use crate::permissions::PermissionMap;
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

/// Defaults for a session created without explicit values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDefaults {
    pub title: String,
    pub preset: String,
    pub ctx: u32,
}

/// Every tunable number (timeouts, caps, thresholds). Safety floors that data
/// may not weaken are enforced where each value is used.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Limits {
    pub max_tool_rounds: usize,
    /// A round is not sent when less than this would be left for the answer
    /// (05-agent §1 item 6).
    pub min_answer_tokens: u32,
    /// Nudges per turn when a round ends with text while tasks are open
    /// (05-agent §1 item 8).
    pub open_tasks_nudges: usize,
    /// Nudges per turn when, after using tools, a round ends empty or only
    /// announcing its next step (05-agent §1 item 8).
    pub next_step_nudges: usize,
    pub tool_output_max_chars: usize,
    pub inline_mention_max_lines: usize,
    pub inline_mention_max_chars: usize,
    pub compact_keep_turns: usize,
    pub read_file_max_lines: usize,
    pub run_python_timeout_s: u64,
    pub run_command_timeout_s: u64,
    pub subprocess_stdout_max_bytes: usize,
    pub subprocess_stderr_max_bytes: usize,
    pub calc_timeout_s: u64,
    pub engine_health_timeout_s: u64,
    pub engine_stop_grace_s: u64,
    pub engine_log_lines: usize,
    pub web_timeout_s: u64,
    pub web_search_max_results: usize,
    pub fetch_max_bytes: usize,
    pub fetch_max_hops: usize,
    pub helper_timeout_s: u64,
    /// Checkpoint retention (spec 05 §7 item 5).
    pub checkpoint_max_age_days: u64,
    pub checkpoint_max_mb: u64,
    /// Sub-agents (spec 05 §13).
    pub max_parallel_subagents: usize,
    pub subagent_max_rounds: usize,
    pub subagent_timeout_s: u64,
    /// Messages that can wait in one chat's queue (spec 07-ui §7).
    pub queue_max_per_chat: usize,
}

impl Default for Limits {
    fn default() -> Self {
        AppConfig::default().limits
    }
}

/// `config.json`. Missing fields are filled from `defaults/config.json`
/// (see [`load_config`]); there are no default values in code.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub llama_port: u16,
    /// Manual llama-server path; outside `engine/` it adds the engine
    /// `custom` (04-inference §2.1). Empty = only `engine/<name>/`.
    pub llama_server_path: String,
    /// Engine folder name or `auto`.
    pub engine: String,
    /// Device ID (`Vulkan0`, `CUDA0`, …), `cpu`, or `auto`.
    pub engine_device: String,
    /// Backends in order, for ties in `auto`.
    pub engine_preference: Vec<String>,
    pub models_dir: String,
    /// Optional sessions split; empty = `Home/Sessions` (spec 03 §1).
    pub sessions_dir: String,
    pub default_model_id: String,
    pub auto_load_on_startup: bool,
    pub about_me_default: bool,
    pub think_animation: String,
    /// Request field that carries the thinking budget to the local engine
    /// (llama.cpp: `thinking_budget_tokens`). Empty = Orchid enforces it alone.
    pub thinking_budget_field: String,
    /// Injected by llama.cpp before it closes reasoning at the budget.
    pub reasoning_budget_message: String,
    /// Fields merged into every local chat request (shipped:
    /// `return_progress` for prompt-reading progress, spec 04 §4.4).
    pub local_request_extra: serde_json::Map<String, Value>,
    pub tailscale_host: String,
    pub auth_token: String,
    pub idle_unload_minutes: u32,
    pub python_path: String,
    pub permission_defaults: PermissionMap,
    pub session_defaults: SessionDefaults,
    pub limits: Limits,
    pub auto_title: bool,
    /// Offline switch (spec 04 §1.1): cloud providers, web tools and remote
    /// access off together.
    pub offline: bool,
    /// Windows notifications when the window is not focused (07-ui §6).
    pub notifications: bool,
    /// Ask before a chat's first cloud message (04-inference §1, decision 0027).
    pub confirm_cloud: bool,
    /// Phrases that mark an announced-but-not-taken next step (05-agent §1 item 9).
    pub next_step_cues: Vec<String>,
    /// Tool-call markup that, inside a call's arguments, means the model wrote
    /// several calls into one: the call is refused, not run (05-agent §4).
    pub call_markup_markers: Vec<String>,
    /// A format's closing tag some parsers leave at the end of a value; it is
    /// removed from every string argument (05-agent §1 item 10).
    pub call_arg_trailers: Vec<String>,
    /// Sampling for non-streaming helper calls (compaction, recap, title).
    pub helper: HelperSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HelperSettings {
    pub temperature: f64,
    pub max_tokens: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        serde_json::from_value(config_value().clone())
            .expect("defaults/config.json matches AppConfig")
    }
}

impl AppConfig {
    /// Complete a possibly partial config document from the shipped defaults.
    pub fn from_partial(user: Value) -> Result<Self, serde_json::Error> {
        let mut merged = config_value().clone();
        merge_json(&mut merged, user);
        let mut cfg: AppConfig = serde_json::from_value(merged)?;
        cfg.normalize();
        Ok(cfg)
    }

    fn normalize(&mut self) {
        if self.think_animation != "pulse" && self.think_animation != "spin" {
            self.think_animation = "pulse".to_string();
        }
    }
}

pub fn load_config(paths: &RuntimePaths) -> io::Result<AppConfig> {
    let target = paths.config_path();
    if !target.exists() {
        let cfg = AppConfig::default();
        if !paths.portable {
            let _ = write_json_atomic(&target, &cfg);
        }
        return Ok(cfg);
    }
    let raw: Value = read_json_file(&target)?;
    AppConfig::from_partial(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn save_config(paths: &RuntimePaths, mut cfg: AppConfig) -> io::Result<AppConfig> {
    cfg.normalize();
    write_json_atomic(&paths.config_path(), &cfg)?;
    Ok(cfg)
}
