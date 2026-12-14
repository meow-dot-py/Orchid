//! Model registry (models.json) and per-model sampler profiles.

use crate::inference::generation::{DrySettings, LoopGuardCfg, PerEffortMap};
use crate::inference::Effort;
use crate::profile::defaults::{field_defaults_value, section};
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SamplerProfile {
    pub temperature: f64,
    pub top_p: f64,
    pub top_k: i64,
    pub min_p: f64,
    pub presence_penalty: f64,
    pub repeat_penalty: f64,
    /// Only a session's custom override sets this; otherwise the model's
    /// effort budget decides (spec 04 §4.1). Model profiles ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// DRY anti-repetition (local models). Unset = the family default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry: Option<DrySettings>,
}

/// Same fields as [`SamplerProfile`] without struct-level serde defaults, so
/// the shipped fallback can be parsed without recursing into `Default`.
#[derive(Deserialize)]
struct SamplerProfileData {
    temperature: f64,
    top_p: f64,
    top_k: i64,
    min_p: f64,
    presence_penalty: f64,
    repeat_penalty: f64,
}

/// Fallback values from `defaults/field-defaults.json` -> `fallback_samplers`;
/// also fills fields a partial sampler object in models.json omits.
impl Default for SamplerProfile {
    fn default() -> Self {
        static FALLBACK: OnceLock<SamplerProfile> = OnceLock::new();
        FALLBACK
            .get_or_init(|| {
                let d: SamplerProfileData = section(field_defaults_value(), "fallback_samplers");
                SamplerProfile {
                    temperature: d.temperature,
                    top_p: d.top_p,
                    top_k: d.top_k,
                    min_p: d.min_p,
                    presence_penalty: d.presence_penalty,
                    repeat_penalty: d.repeat_penalty,
                    max_tokens: None,
                    dry: None,
                }
            })
            .clone()
    }
}

/// Weight layout of a local model (wire: `dense|moe`; unknown reads as `dense`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum ModelKind {
    #[default]
    Dense,
    Moe,
}

impl From<&str> for ModelKind {
    fn from(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("moe") {
            Self::Moe
        } else {
            Self::Dense
        }
    }
}

impl From<String> for ModelKind {
    fn from(raw: String) -> Self {
        Self::from(raw.as_str())
    }
}

impl From<ModelKind> for &'static str {
    fn from(k: ModelKind) -> Self {
        match k {
            ModelKind::Dense => "dense",
            ModelKind::Moe => "moe",
        }
    }
}

fn default_provider() -> String {
    crate::inference::providers::LOCAL.to_string()
}

pub(crate) fn default_model_type() -> ModelKind {
    ModelKind::Dense
}

/// Defaults for fields a models.json entry omits
/// (`defaults/field-defaults.json` -> `model_defaults`).
#[derive(Deserialize)]
struct ModelFieldDefaults {
    default_ctx: u32,
    mmproj_cpu_moe_delta: i32,
    kv_quant: Option<String>,
    supports_thinking: bool,
}

fn model_field_defaults() -> &'static ModelFieldDefaults {
    static D: OnceLock<ModelFieldDefaults> = OnceLock::new();
    D.get_or_init(|| section(field_defaults_value(), "model_defaults"))
}

pub(crate) fn default_ctx() -> u32 {
    model_field_defaults().default_ctx
}

pub(crate) fn default_mmproj_delta() -> i32 {
    model_field_defaults().mmproj_cpu_moe_delta
}

pub(crate) fn default_kv_quant() -> Option<String> {
    model_field_defaults().kv_quant.clone()
}

pub(crate) fn default_supports_thinking() -> bool {
    model_field_defaults().supports_thinking
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelProfile {
    pub id: String,
    pub label: String,
    /// `local` (llama-server) or a provider id from providers.json.
    #[serde(default = "default_provider")]
    pub provider: String,
    /// The model name as the provider's API knows it (cloud only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_model: Option<String>,
    #[serde(rename = "type", default = "default_model_type")]
    pub model_type: ModelKind,
    #[serde(default)]
    pub gguf_path: String,
    #[serde(default)]
    pub mmproj_path: Option<String>,
    #[serde(default = "default_ctx")]
    pub default_ctx: u32,
    /// Max output tokens this model supports (detected from catalog when
    /// reported, user-editable; `None` = Auto / omit where supported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u32>,
    /// Ordered reasoning effort levels this model supports (`None` = inherit
    /// family defaults; `Some([])` = hide effort control).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_levels: Option<Vec<String>>,
    #[serde(default)]
    pub default_cpu_moe: Option<i32>,
    /// Pins `-ngl`; without it the engine fits the model to memory when it
    /// can (04-inference §2.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_layers: Option<i32>,
    /// Cloud: the model sees images (04-inference §2.4); `None` = the
    /// provider preset's `model_vision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    /// Local: when the projector loads (`always`, `when_needed`); `None` =
    /// `vision_load_default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_load: Option<String>,
    /// The last quick benchmark (04-inference §3.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<Benchmark>,
    #[serde(default = "default_mmproj_delta")]
    pub mmproj_cpu_moe_delta: i32,
    #[serde(default = "default_kv_quant")]
    pub kv_quant: Option<String>,
    #[serde(default = "default_supports_thinking")]
    pub supports_thinking: bool,
    #[serde(default)]
    pub cache_reuse: i32,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub samplers_thinking: Option<SamplerProfile>,
    #[serde(default)]
    pub samplers_instruct: Option<SamplerProfile>,
    /// Entry id in families.json; set by the scanner. Older entries without
    /// it are matched by file name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Optional per-model overrides keyed by effort level (missing = no limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<PerEffortMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<PerEffortMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_guard: Option<LoopGuardCfg>,
}

impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            provider: default_provider(),
            remote_model: None,
            model_type: default_model_type(),
            gguf_path: String::new(),
            mmproj_path: None,
            default_ctx: default_ctx(),
            max_output: None,
            effort_levels: None,
            default_cpu_moe: None,
            gpu_layers: None,
            vision: None,
            vision_load: None,
            benchmark: None,
            mmproj_cpu_moe_delta: default_mmproj_delta(),
            kv_quant: default_kv_quant(),
            supports_thinking: default_supports_thinking(),
            cache_reuse: 0,
            extra_args: Vec::new(),
            samplers_thinking: None,
            samplers_instruct: None,
            family: None,
            budgets: None,
            thinking_budget: None,
            loop_guard: None,
        }
    }
}

/// A quick benchmark's result (04-inference §3.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Benchmark {
    pub at: String,
    pub prompt_tps: f64,
    pub gen_tps: f64,
    pub placement: Option<String>,
    pub device: Option<String>,
    pub ctx: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelsRegistry {
    #[serde(default)]
    pub models: Vec<ModelProfile>,
}

pub fn load_models(paths: &RuntimePaths) -> io::Result<ModelsRegistry> {
    let target = paths.models_path();
    if !target.exists() {
        let reg = ModelsRegistry::default();
        if !paths.portable {
            let _ = write_json_atomic(&target, &reg);
        }
        return Ok(reg);
    }
    read_json_file(&target)
}

pub fn save_models(paths: &RuntimePaths, reg: ModelsRegistry) -> io::Result<ModelsRegistry> {
    write_json_atomic(&paths.models_path(), &reg)?;
    Ok(reg)
}

pub fn get_model_by_id(paths: &RuntimePaths, model_id: &str) -> io::Result<Option<ModelProfile>> {
    let reg = load_models(paths)?;
    Ok(reg.models.into_iter().find(|m| m.id == model_id))
}

pub fn default_samplers_for_model(model: Option<&ModelProfile>, effort: impl AsRef<str>) -> SamplerProfile {
    let Some(m) = model else {
        return SamplerProfile::default();
    };
    let eff = Effort::new(effort.as_ref());
    let use_instruct = !m.supports_thinking || eff.is_off();
    let chosen = if use_instruct {
        m.samplers_instruct
            .as_ref()
            .or(m.samplers_thinking.as_ref())
    } else {
        m.samplers_thinking
            .as_ref()
            .or(m.samplers_instruct.as_ref())
    };
    let mut s = chosen.cloned().unwrap_or_default();
    // Budgets own max_tokens (spec 04 §4.1); old entries carried 4096 here.
    s.max_tokens = None;
    s
}
