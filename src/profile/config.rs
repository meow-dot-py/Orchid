mod models;
mod scanner;

pub use models::{
    default_samplers_for_model, get_model_by_id, Benchmark, load_models, save_models, ModelKind, ModelProfile,
    ModelsRegistry, SamplerProfile,
};
pub use scanner::scan_models_dir;

use super::defaults::{config_value, merge_json};
use crate::permissions::PermissionMap;
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use std::sync::OnceLock;

/// Guards of the turn loop the user can turn off or tune (05-agent §14,
/// decision 0029). Each ships on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Guards {
    /// Stop a repeating stream (04-inference §4.4).
    pub loop_guard: bool,
    /// Overrides every model's loop-guard span (chars); `None` = the model's.
    pub loop_span_chars: Option<usize>,
    /// Overrides every model's loop-guard repeats; `None` = the model's.
    pub loop_repeats: Option<usize>,
    /// Block the 4th identical tool call in a turn (04 §4.4 item 3).
    pub repeat_call_block: bool,
    /// Cut template leaks and fake turns; refuse or clean garbled calls.
    pub output_cleanup: bool,
    /// Exclude promoted thinking rounds and strip stray `<think>` blocks from
    /// replayed assistant history (05-agent §3, §14, decision 0042).
    pub strip_thinking_history: bool,
    /// A call flagged as installing or downloading asks even on `auto`
    /// (05-agent §5, decision 0038).
    pub ask_on_installs: bool,
    /// Ask before a cloud model sees a private file (05-agent §5.1,
    /// decision 0049).
    pub ask_on_private_files: bool,
    /// Rewrite github.com `/blob/` and `/raw/` URLs to raw.githubusercontent.com
    /// in `fetch_url` (05-agent §9, §14).
    pub fetch_github_raw: bool,
}

impl Default for Guards {
    fn default() -> Self {
        AppConfig::default().guards
    }
}

/// An agent setting's allowed values (05-agent §14): `min..=max`, plus `0`
/// when `zero` names what 0 means ("no limit", "off"), plus empty when
/// `nullable`. The UI reads these from `GET /config/agent`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Range {
    pub field: &'static str,
    pub min: u64,
    pub max: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zero: Option<&'static str>,
    pub nullable: bool,
}

const fn r(field: &'static str, min: u64, max: u64, zero: Option<&'static str>, nullable: bool) -> Range {
    Range { field, min, max, zero, nullable }
}

pub const AGENT_RANGES: &[Range] = &[
    r("limits.max_tool_rounds", 1, 200, Some("no limit"), false),
    r("limits.open_tasks_nudges", 1, 5, Some("off"), false),
    r("limits.next_step_nudges", 1, 5, Some("off"), false),
    r("guards.loop_span_chars", 24, 2000, None, true),
    r("guards.loop_repeats", 2, 20, None, true),
    r("limits.subagent_max_rounds", 1, 100, Some("no limit"), false),
    r("limits.max_parallel_subagents", 1, 8, None, false),
    r("limits.subagent_timeout_s", 10, 7200, None, false),
    r("limits.delegate_changes_max_chars", 2000, 500000, None, false),
    r("limits.run_python_timeout_s", 1, 3600, None, false),
    r("limits.run_command_timeout_s", 1, 3600, None, false),
    r("limits.background_max", 1, 50, Some("none"), false),
    r("limits.background_max_min", 1, 10080, Some("no limit"), false),
    r("limits.background_max_wait_s", 5, 900, None, false),
    r("limits.background_first_wait_s", 1, 30, Some("don't wait"), false),
    r("limits.background_output_kb", 16, 8192, None, false),
    r("limits.terminal_max", 1, 32, None, false),
    r("limits.terminal_scrollback_kb", 64, 8192, None, false),
    r("limits.hook_timeout_s", 1, 3600, None, false),
    r("limits.hook_output_max_chars", 200, 20000, None, false),
    r("limits.hook_continues", 1, 5, Some("off"), false),
    r("limits.mcp_context_percent", 0, 50, None, false),
    r("limits.mcp_timeout_s", 1, 3600, None, false),
    r("limits.mcp_start_timeout_s", 15, 600, None, false),
    r("limits.mcp_idle_stop_min", 1, 1440, Some("never"), false),
    r("limits.mcp_text_max_chars", 200, 20000, None, false),
    r("limits.web_timeout_s", 1, 120, None, false),
    r("limits.fetch_cache_ttl_s", 5, 3600, Some("off"), false),
    r("limits.provider_retries", 1, 5, Some("off"), false),
    r("limits.provider_retry_max_wait_s", 5, 300, None, false),
    r("limits.stream_idle_timeout_s", 15, 600, Some("off"), false),
    r("limits.stream_idle_timeout_on_pc_s", 15, 3600, Some("off"), false),
    r("limits.calc_timeout_s", 1, 60, None, false),
    r("limits.tool_output_max_chars", 1000, 50000, None, false),
    r("limits.read_file_max_lines", 20, 5000, None, false),
];

/// Check every agent field of a (merged) config against `AGENT_RANGES`.
/// The error names the field and its range.
pub fn check_agent_ranges(cfg: &Value) -> Result<(), String> {
    for rg in AGENT_RANGES {
        let ptr = format!("/{}", rg.field.replace('.', "/"));
        let v = cfg.pointer(&ptr).unwrap_or(&Value::Null);
        if v.is_null() {
            if rg.nullable {
                continue;
            }
            return Err(format!("{} is required", rg.field));
        }
        let Some(n) = v.as_u64() else {
            return Err(format!("{} must be a whole number", rg.field));
        };
        let ok = (rg.min..=rg.max).contains(&n) || (n == 0 && rg.zero.is_some());
        if !ok {
            let zero = rg.zero.map(|z| format!(", or 0 ({z})")).unwrap_or_default();
            return Err(format!("{} must be {}–{}{zero}", rg.field, rg.min, rg.max));
        }
    }
    Ok(())
}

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
    /// Background processes (05 §20): how many at once in all chats, for how
    /// long, the longest wait of one check and of a start, and how much of
    /// each one's output is kept.
    pub background_max: usize,
    pub background_max_min: u64,
    pub background_max_wait_s: u64,
    pub background_first_wait_s: u64,
    pub background_output_kb: usize,
    /// Terminals (05 §21): how many at once, and what each keeps of its
    /// output for a page that comes back.
    pub terminal_max: usize,
    pub terminal_scrollback_kb: usize,
    pub subprocess_stdout_max_bytes: usize,
    pub subprocess_stderr_max_bytes: usize,
    pub calc_timeout_s: u64,
    pub engine_health_timeout_s: u64,
    pub engine_stop_grace_s: u64,
    pub engine_log_lines: usize,
    pub web_timeout_s: u64,
    /// Retries on transient provider errors (429/5xx/connect) before failing a
    /// round; 0 = off (05-agent §14).
    pub provider_retries: usize,
    /// Base delay (seconds) for exponential backoff between provider retries.
    pub provider_retry_base_s: u64,
    /// Maximum delay (seconds) accepted for backoff or `Retry-After` before
    /// failing fast (05-agent §14).
    pub provider_retry_max_wait_s: u64,
    /// TCP/TLS connect timeout (seconds) for provider requests.
    pub provider_connect_timeout_s: u64,
    /// Max seconds waiting for response headers or between SSE chunks from a
    /// non-local provider; 0 = off (05-agent §14).
    pub stream_idle_timeout_s: u64,
    /// The same for servers on this PC (Ollama, LM Studio); 0 = off.
    pub stream_idle_timeout_on_pc_s: u64,
    /// Tokens one image counts for until the server reports real counts
    /// (04-inference §4.3).
    pub image_tokens_estimate: u32,
    pub web_search_max_results: usize,
    /// Most skills a chat can offer (05 §15).
    pub skills_max: usize,
    pub fetch_max_bytes: usize,
    pub fetch_max_hops: usize,
    /// In-memory TTL (seconds) for paginated `fetch_url` reads; 0 = off (05-agent §9, §14).
    pub fetch_cache_ttl_s: u64,
    /// Max pages held in the `fetch_url` in-memory cache.
    pub fetch_cache_max_entries: usize,
    /// Max combined extracted bytes held in the `fetch_url` in-memory cache.
    pub fetch_cache_max_total_bytes: usize,
    pub helper_timeout_s: u64,
    /// Checkpoint retention (spec 05 §7 item 5).
    pub checkpoint_max_age_days: u64,
    pub checkpoint_max_mb: u64,
    /// Sub-agents (spec 05 §13).
    pub max_parallel_subagents: usize,
    pub subagent_max_rounds: usize,
    pub subagent_timeout_s: u64,
    /// Size of the diff `delegate` attaches with `changes` (05 §13), and the
    /// longest one file's diff may take.
    pub delegate_changes_max_chars: usize,
    pub delegate_diff_timeout_s: u64,
    /// Hooks (05 §18): longest run of one without its own limit, what the
    /// model gets of its output, and how often a failing `turn_end` hook
    /// sends the model back to work in one turn.
    pub hook_timeout_s: u64,
    pub hook_output_max_chars: usize,
    pub hook_continues: usize,
    /// MCP servers (05 §19): the part of the context their tools may take,
    /// how long a call, a start and an unused server last, and the longest
    /// description.
    pub mcp_context_percent: u32,
    pub mcp_timeout_s: u64,
    pub mcp_start_timeout_s: u64,
    pub mcp_idle_stop_min: u64,
    pub mcp_text_max_chars: usize,
    /// Messages that can wait in one chat's queue (spec 07-ui §7).
    pub queue_max_per_chat: usize,
    /// How long deleting a chat waits for its running turn to end
    /// (03-storage §3.3).
    pub delete_wait_s: u64,
    /// Reading model file headers (04-inference §3.2): a header past this
    /// size, or more keys and tensors than this, is treated as damaged.
    pub gguf_header_max_mb: u64,
    pub gguf_max_entries: u64,
}

/// Opt-in downloads (04-inference §2.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadsCfg {
    /// Free disk space kept beyond the download's size.
    pub disk_margin_mb: u64,
}

/// The user's terminals (05-agent §21).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TerminalCfg {
    /// `auto`, the id of a shell found on this PC, or `{command, args}`.
    pub shell: crate::terminal::shells::Choice,
}

/// The fit estimate's allowances (04-inference §3.3) and the benchmark length
/// (§3.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FitEstimate {
    /// Compute buffers and the like, on the GPU, beyond weights and KV cache.
    pub overhead_mb: u64,
    /// Free memory kept on the GPU (llama.cpp's `--fit-target`).
    pub margin_mb: u64,
    pub benchmark_tokens: u32,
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
    /// Let llama.cpp fit models to memory (`--fit`) when the engine supports
    /// it and the model pins no layers (04-inference §2.2, decision 0033).
    pub engine_fit: bool,
    /// Fit estimate allowances (04-inference §3.3).
    pub fit_estimate: FitEstimate,
    /// Opt-in downloads (04-inference §2.5).
    pub downloads: DownloadsCfg,
    pub terminal: TerminalCfg,
    /// When a local model's projector loads unless the model says
    /// (`always` or `when_needed`, 04-inference §2.4).
    pub vision_load_default: String,
    /// Backends in order, for ties in `auto`.
    pub engine_preference: Vec<String>,
    pub models_dir: String,
    /// Optional sessions split; empty = `Home/Sessions` (spec 03 §1).
    pub sessions_dir: String,
    pub default_model_id: String,
    /// The model `list_models` marks as the user's preferred reviewer
    /// (05 §14); empty = the model picks one.
    pub reviewer_model_id: String,
    pub auto_load_on_startup: bool,
    pub about_me_default: bool,
    pub think_animation: String,
    /// Fallback when a session's effort level is not in a model's supported
    /// list: `"nearest"` (relative rank) or `"default"` (04-inference §4).
    pub effort_fallback: String,
    /// When `max_tokens` is Auto and `model.max_output` is unset, omit
    /// `max_tokens` on cloud OpenAI-compatible requests (04-inference §4).
    pub omit_max_tokens_when_auto: bool,
    /// Fallback `max_tokens` for Anthropic Messages API when `model.max_output`
    /// is unset (Anthropic requires a positive integer).
    pub anthropic_default_max_output: u32,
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
    pub guards: Guards,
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
    /// HTTP status codes treated as transient and eligible for provider retry.
    pub retry_status_codes: Vec<u16>,
    /// Case-insensitive substrings in a 429 response body that indicate hard
    /// quota/billing exhaustion rather than a transient rate limit (fail fast).
    pub quota_exhausted_cues: Vec<String>,
    /// Substrings that mean a used-up quota only when the answer names no
    /// wait: Gemini words per-minute limits the same way (decision 0043).
    pub quota_unclear_cues: Vec<String>,
    /// Regexes whose first group is the wait in seconds, for a 429 that says
    /// it in the body instead of `Retry-After`.
    pub retry_after_patterns: Vec<String>,
    /// Sampling for non-streaming helper calls (compaction, recap, title).
    pub helper: HelperSettings,
    /// Other skill folders, read-only, each off until switched on (05 §15).
    pub skills_from: Vec<SkillFolder>,
    /// Skills in the linked folder's `.agents/skills` and `.claude/skills`.
    pub skills_in_linked_folder: bool,
    /// Skills the user switched off, by name.
    pub skills_off: Vec<String>,
    /// Command starts `run_command` runs without asking on `ask`, each for a
    /// folder (05 §5, decision 0046).
    #[serde(deserialize_with = "crate::tools::exec_web::allow_list::de_allowed")]
    pub always_allowed_commands: Vec<crate::tools::exec_web::allow_list::AllowedCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillFolder {
    pub path: String,
    pub on: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HelperSettings {
    pub temperature: f64,
    pub max_tokens: u32,
    /// Added to `max_tokens` when the model can't stop thinking, because
    /// thinking counts against it (04-inference §1.2).
    pub thinking_room: u32,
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
        if self.effort_fallback != "nearest" && self.effort_fallback != "default" {
            self.effort_fallback = "nearest".to_string();
        }
        if self.anthropic_default_max_output == 0 {
            self.anthropic_default_max_output = config_value()["anthropic_default_max_output"].as_u64().unwrap_or(1) as u32;
        }
    }
}

/// `config.json` holds only the settings that differ from the shipped ones,
/// marked with this (03-storage §2.1, decision 0044).
const FORMAT_KEY: &str = "format";
const FORMAT: u64 = 2;

/// A file from before decision 0044: it holds every setting, chosen or not.
fn is_complete_file(raw: &Value) -> bool {
    raw.get(FORMAT_KEY).and_then(Value::as_u64) != Some(FORMAT)
}

/// Drop from an old complete file the values an earlier build shipped: nobody
/// chose them, so they follow today's defaults.
pub(crate) fn drop_past_defaults(raw: &mut Value) {
    static PAST: OnceLock<Value> = OnceLock::new();
    let past = PAST.get_or_init(|| serde_json::from_str(&super::defaults::text("config-past.json")).expect("defaults/config-past.json is valid JSON"));
    for (field, values) in past.as_object().into_iter().flatten() {
        let Some(values) = values.as_array() else { continue };
        let (parents, key) = field.rsplit_once('.').unwrap_or(("", field));
        let slot = parents.split('.').filter(|p| !p.is_empty()).try_fold(&mut *raw, |v, p| v.get_mut(p));
        if let Some(o) = slot.and_then(Value::as_object_mut) {
            if o.get(key).is_some_and(|v| values.contains(v)) {
                o.remove(key);
            }
        }
    }
}

/// What `value` has that `base` doesn't, or has differently. Objects compare
/// key by key; anything else, lists included, is whole.
fn differences(value: &Value, base: &Value) -> Option<Value> {
    match (value, base) {
        (Value::Object(v), Value::Object(b)) => {
            let out: serde_json::Map<String, Value> = v
                .iter()
                .filter_map(|(k, x)| match b.get(k) {
                    Some(y) => differences(x, y).map(|d| (k.clone(), d)),
                    None => Some((k.clone(), x.clone())),
                })
                .collect();
            (!out.is_empty()).then_some(Value::Object(out))
        }
        _ => (value != base).then(|| value.clone()),
    }
}

/// Settings in `raw` this build doesn't know (an older or newer Orchid's).
fn unknown_settings(raw: &Value, known: &Value) -> Option<Value> {
    let (Value::Object(r), Value::Object(k)) = (raw, known) else { return None };
    let out: serde_json::Map<String, Value> = r
        .iter()
        .filter_map(|(key, v)| match k.get(key) {
            Some(x) => unknown_settings(v, x).map(|d| (key.clone(), d)),
            None => Some((key.clone(), v.clone())),
        })
        .collect();
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Held by every load → change → save of `config.json`, so two writes at
/// the same moment (two Settings saves, or one and an Always allow from an
/// approval card) can't each drop the other's change. Hold it only in sync
/// code: never across an `.await`.
pub fn config_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn load_config(paths: &RuntimePaths) -> io::Result<AppConfig> {
    let target = paths.config_path();
    if !target.exists() {
        return Ok(AppConfig::default());
    }
    let mut raw: Value = read_json_file(&target)?;
    if is_complete_file(&raw) {
        drop_past_defaults(&mut raw);
    }
    AppConfig::from_partial(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Write the settings that differ from the shipped ones. With none, a file
/// that isn't there stays that way.
pub fn save_config(paths: &RuntimePaths, mut cfg: AppConfig) -> io::Result<AppConfig> {
    cfg.normalize();
    let target = paths.config_path();
    let json = |c: &AppConfig| serde_json::to_value(c).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    let full = json(&cfg)?;
    let mut doc = differences(&full, &json(&AppConfig::default())?).unwrap_or_else(|| Value::Object(Default::default()));
    if let Some(unknown) = read_json_file::<Value>(&target).ok().and_then(|raw| unknown_settings(&raw, &full)) {
        merge_json(&mut doc, unknown);
    }
    let changed = doc.as_object().is_some_and(|o| o.keys().any(|k| k != FORMAT_KEY));
    if changed || target.exists() {
        doc[FORMAT_KEY] = FORMAT.into();
        write_json_atomic(&target, &doc)?;
    }
    Ok(cfg)
}

/// At startup: rewrite an old complete `config.json` in the new form, once,
/// keeping the old one as `config.json.bak`.
pub fn tidy_config(paths: &RuntimePaths) -> io::Result<()> {
    let target = paths.config_path();
    if paths.portable || !target.exists() || !is_complete_file(&read_json_file(&target)?) {
        return Ok(());
    }
    let _write = config_write_lock();
    let cfg = load_config(paths)?;
    std::fs::copy(&target, target.with_extension("json.bak"))?;
    save_config(paths, cfg).map(|_| ())
}
