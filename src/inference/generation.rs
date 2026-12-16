//! Generation settings resolution (spec 04-inference §4, decision 0042):
//! sampler values, dynamic per-model effort levels, `max_tokens: Auto | number`,
//! local thinking budgets, and loop-guard thresholds. Every default comes from
//! data (`families.json`, `models.json`, `config.json`).

use crate::inference::anthropic::{THINKING_ENABLED, THINKING_OFF};
use crate::inference::Effort;
use crate::profile::config::{AppConfig, ModelProfile, SamplerProfile};
use crate::profile::families::{Families, Family};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// DRY anti-repetition sampler (llama.cpp). `penalty_last_n: -1` means the
/// whole context; it is sent as the context size because some builds reject -1.
/// Off in normal turns (`multiplier: 0`, decision 0022): quoting from a tool
/// result is a repeat. `retry_multiplier` is used by the anti-repetition retry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct DrySettings {
    pub multiplier: f64,
    /// Older copies of `families.json` lack it: no DRY on retry then either.
    #[serde(default)]
    pub retry_multiplier: f64,
    pub base: f64,
    pub allowed_length: i64,
    pub penalty_last_n: i64,
}

/// Optional per-effort numeric map keyed by effort level string. Missing key =
/// no limit (decision 0042). Deserializes legacy `{"off":..,"low":..,"med":..,"high":..}`
/// objects transparently.
pub type PerEffortMap = BTreeMap<String, u32>;

/// Look up an effort level in a `PerEffortMap` by exact lowercase key, then
/// known spelling alias (`none` <-> `off`, `medium` <-> `med`, `max` <-> `xhigh`).
pub fn per_effort_get(map: &PerEffortMap, effort: &str) -> Option<u32> {
    let key = effort.trim().to_ascii_lowercase();
    if let Some(&v) = map.get(&key) {
        return Some(v);
    }
    let alias = match key.as_str() {
        "none" => Some("off"),
        "off" => Some("none"),
        "medium" => Some("med"),
        "med" => Some("medium"),
        "max" => Some("xhigh"),
        "xhigh" => Some("max"),
        _ => None,
    };
    alias.and_then(|a| map.get(a).copied())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct LoopGuardCfg {
    /// Minimum length of the repeated span, in chars (≈ 24 tokens).
    pub span_chars: usize,
    /// Back-to-back repetitions that count as a loop.
    pub repeats: usize,
    /// Distinct-word ratio over the last `window_words` below which the
    /// stream counts as a loop.
    pub distinct_ratio: f64,
    pub window_words: usize,
}

/// User-configurable resolution policy pulled from `AppConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationPolicy {
    pub effort_fallback: String,
    pub omit_max_tokens_when_auto: bool,
    pub anthropic_default_max_output: u32,
}

impl Default for GenerationPolicy {
    fn default() -> Self {
        let cfg = AppConfig::default();
        Self::from_config(&cfg)
    }
}

impl GenerationPolicy {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            effort_fallback: cfg.effort_fallback.clone(),
            omit_max_tokens_when_auto: cfg.omit_max_tokens_when_auto,
            anthropic_default_max_output: cfg.anthropic_default_max_output.max(1),
        }
    }
}

/// Everything one request needs from the generation layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub samplers: SamplerProfile,
    /// Resolved output token cap, or `None` to omit `max_tokens` on the wire
    /// (Auto mode on cloud OpenAI-compatible endpoints when `model.max_output`
    /// is unset and `omit_max_tokens_when_auto` is true).
    pub max_tokens: Option<u32>,
    /// Resolved effort level after checking the model's supported list, or
    /// `None` when the model has no effort selector (empty `effort_levels` or
    /// `supports_thinking: false`).
    pub effective_effort: Option<Effort>,
    /// Whether reasoning/thinking is active for this request.
    pub thinks: bool,
    /// Thinking tokens allowed this request (local engine only); `None` when
    /// thinking is off, cloud, or the level has no configured budget.
    pub thinking_budget: Option<u32>,
    pub loop_guard: LoopGuardCfg,
    pub leak_markers: Vec<String>,
    pub leak_replies: Vec<String>,
    /// Settings → Agent can turn the loop guard off (05-agent §14).
    pub loop_guard_on: bool,
    pub think_open: String,
    pub think_close: String,
    pub effort_wire: Map<String, Value>,
    /// True when the family forbids sampling parameters on cloud OpenAI-compat
    /// endpoints (e.g. Moonshot Kimi K3/K2.7, OpenAI o3/o4-mini/GPT-5) and no
    /// explicit user `Custom` sampler override was requested.
    pub omit_cloud_samplers: bool,
    /// What turns thinking off on the Anthropic wire (`Family.thinking_off`).
    pub thinking_off: Option<Map<String, Value>>,
}

/// Field of `fam` (by accessor), else the `generic` family's, else the
/// shipped generic family's.
fn pick<T: Clone>(families: &Families, fam: &Family, get: impl Fn(&Family) -> Option<T>) -> T {
    if let Some(v) = get(fam) {
        return v;
    }
    if let Some(v) = families.generic().and_then(&get) {
        return v;
    }
    let shipped = Families::shipped();
    shipped
        .generic()
        .and_then(&get)
        .expect("defaults/families.json: the generic family defines every generation default")
}

pub struct ResolveInput<'a> {
    pub families: &'a Families,
    pub model: &'a ModelProfile,
    pub effort: Effort,
    /// The session's full custom override, when its mode is `custom`.
    pub custom: Option<&'a SamplerProfile>,
    pub ctx_len: u32,
    /// Rough size of the prompt, to keep `max_tokens` inside the context.
    pub prompt_tokens_estimate: u32,
    pub local: bool,
    pub anthropic: bool,
    pub policy: GenerationPolicy,
}

/// The user's guard settings over the resolved values (05-agent §14): the
/// loop guard's switch and threshold overrides, and output cleanup.
pub fn apply_guards(resolved: &mut Resolved, g: &crate::profile::config::Guards) {
    resolved.loop_guard_on = g.loop_guard;
    if let Some(span) = g.loop_span_chars {
        resolved.loop_guard.span_chars = span;
    }
    if let Some(n) = g.loop_repeats {
        resolved.loop_guard.repeats = n;
    }
    if !g.output_cleanup {
        resolved.leak_markers.clear();
        resolved.leak_replies.clear();
    }
}

pub fn resolve(input: ResolveInput<'_>) -> Resolved {
    let ResolveInput {
        families,
        model,
        effort,
        custom,
        ctx_len,
        prompt_tokens_estimate,
        local,
        anthropic,
        policy,
    } = input;
    let fam = families.for_model(model);
    let supported = families.effort_levels_for(model);
    let effective_effort = effort.resolve_for(&supported, &policy.effort_fallback);
    // A thinking model with explicit empty `effort_levels` still thinks
    // (always-on reasoning, no effort knob); only `supports_thinking: false`
    // or an off/none resolved effort turns thinking off.
    // A Claude family with `thinking: false` doesn't take adaptive thinking.
    let thinks = model.supports_thinking
        && !effective_effort.as_ref().is_some_and(Effort::is_off)
        && !(anthropic && fam.thinking == Some(false));

    let sampler_effort = effective_effort
        .as_ref()
        .map(Effort::as_str)
        .unwrap_or(if thinks { "med" } else { "off" });
    let mut samplers = match custom {
        Some(c) => c.clone(),
        None => crate::profile::config::default_samplers_for_model(Some(model), sampler_effort),
    };
    if samplers.dry.is_none() {
        samplers.dry = Some(pick(families, fam, |f| f.dry));
    }

    let room = ctx_len
        .saturating_sub(prompt_tokens_estimate)
        .saturating_sub(256)
        .max(256);

    // max_tokens is decoupled from effort (decision 0042):
    // 1. Explicit session override (`custom.max_tokens`)
    // 2. Explicit user per-model `model.budgets[effort]` override (if configured)
    // 3. Auto:
    //    - Anthropic: always a positive integer (`min(max_output ?? fallback, room)`)
    //    - Local: `min(max_output ?? room, room)`
    //    - Cloud OpenAI-compat: `min(max_output, room)` if `max_output` is set,
    //      else omitted when `omit_max_tokens_when_auto` is true, else `room`.
    let explicit_budget = model.budgets.as_ref().and_then(|b| {
        effective_effort
            .as_ref()
            .and_then(|e| per_effort_get(b, e.as_str()))
    });
    let max_tokens = if let Some(explicit) = custom.and_then(|c| c.max_tokens) {
        Some(explicit.min(room).max(1))
    } else if let Some(b) = explicit_budget {
        Some(b.min(room).max(1))
    } else if anthropic {
        let cap = model
            .max_output
            .unwrap_or(policy.anthropic_default_max_output.max(1));
        Some(cap.min(room).max(1))
    } else if local {
        let cap = model.max_output.unwrap_or(room);
        Some(cap.min(room).max(1))
    } else if let Some(mo) = model.max_output {
        Some(mo.min(room).max(1))
    } else if policy.omit_max_tokens_when_auto {
        None
    } else {
        Some(room.max(1))
    };

    // Thinking budgets are local-only; missing key = no limit.
    let thinking_budget = if local && thinks {
        let eff_key = effective_effort.as_ref().map(Effort::as_str).unwrap_or("med");
        let tb_map = model
            .thinking_budget
            .as_ref()
            .or(fam.thinking_budget.as_ref())
            .or_else(|| families.generic().and_then(|g| g.thinking_budget.as_ref()));
        tb_map
            .and_then(|m| per_effort_get(m, eff_key))
            .filter(|&b| b > 0)
    } else {
        None
    };

    let effort_wire = match (&effective_effort, model.supports_thinking) {
        (Some(eff), true) => families.effort_wire(fam, eff),
        _ => Map::new(),
    };

    let omit_cloud_samplers = !local && custom.is_none() && fam.omit_cloud_samplers.unwrap_or(false);

    Resolved {
        samplers,
        max_tokens,
        effective_effort,
        thinks,
        thinking_budget,
        loop_guard: model
            .loop_guard
            .unwrap_or_else(|| pick(families, fam, |f| f.loop_guard)),
        leak_markers: pick(families, fam, |f| f.leak_markers.clone()),
        leak_replies: pick(families, fam, |f| f.leak_replies.clone()),
        loop_guard_on: true,
        think_open: pick(families, fam, |f| f.think_open.clone()),
        think_close: pick(families, fam, |f| f.think_close.clone()),
        effort_wire,
        omit_cloud_samplers,
        thinking_off: fam.thinking_off.clone().filter(|_| anthropic),
    }
}

/// Stronger anti-repetition for one retry after a loop-guard stop
/// (spec 04 §4.4): DRY at its retry multiplier (+0.4 if it already runs),
/// presence +0.5, `min_p` at least 0.05.
pub fn anti_repeat(mut s: SamplerProfile) -> SamplerProfile {
    if let Some(d) = s.dry.as_mut() {
        d.multiplier = if d.multiplier > 0.0 {
            d.multiplier + 0.4
        } else {
            d.retry_multiplier
        };
    }
    s.presence_penalty += 0.5;
    s.min_p = s.min_p.max(0.05);
    s
}

/// Effort fields a cloud provider understands: the OpenAI-standard
/// `reasoning_effort`. Template fields such as `chat_template_kwargs` are
/// llama.cpp-only, and strict APIs (Gemini, Anthropic) reject unknown fields.
const CLOUD_EFFORT_FIELDS: [&str; 1] = ["reasoning_effort"];

/// The effort wire for this endpoint: all of it for the local engine, only
/// the standard fields for a cloud provider.
pub fn effort_fields(wire: &Map<String, Value>, local: bool) -> Map<String, Value> {
    wire.iter()
        .filter(|(k, _)| local || CLOUD_EFFORT_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn apply_to_payload(
    r: &Resolved,
    payload: &mut Map<String, Value>,
    local: bool,
    ctx_len: u32,
    thinking_budget_field: &str,
) {
    let s = &r.samplers;
    if local || !r.omit_cloud_samplers {
        payload.insert("temperature".into(), json!(s.temperature));
    }
    if let Some(mt) = r.max_tokens {
        payload.insert("max_tokens".into(), json!(mt));
    }
    // Private marker read only by `anthropic::to_request` and stripped by
    // `anthropic::strip_private` before sending to any other provider.
    payload.insert(THINKING_ENABLED.into(), json!(r.thinks));
    if let Some(off) = &r.thinking_off {
        payload.insert(THINKING_OFF.into(), json!(off));
    }
    // Cloud APIs reject fields they don't know or ranges they don't allow
    // (Gemini answers 400, Kimi K3 / OpenAI o3 reject samplers): send only what
    // changes something and is accepted by this family (Phase 7.7, decision 0042).
    if local || (!r.omit_cloud_samplers && s.top_p < 1.0) {
        payload.insert("top_p".into(), json!(s.top_p));
    }
    if local || (!r.omit_cloud_samplers && s.presence_penalty != 0.0) {
        payload.insert("presence_penalty".into(), json!(s.presence_penalty));
    }
    if local {
        payload.insert("top_k".into(), json!(s.top_k));
        payload.insert("min_p".into(), json!(s.min_p));
        payload.insert("repeat_penalty".into(), json!(s.repeat_penalty));
        if let Some(d) = s.dry.filter(|d| d.multiplier > 0.0) {
            let last_n = if d.penalty_last_n < 0 {
                i64::from(ctx_len)
            } else {
                d.penalty_last_n
            };
            payload.insert("dry_multiplier".into(), json!(d.multiplier));
            payload.insert("dry_base".into(), json!(d.base));
            payload.insert("dry_allowed_length".into(), json!(d.allowed_length));
            payload.insert("dry_penalty_last_n".into(), json!(last_n));
        }
        if let (Some(b), false) = (r.thinking_budget, thinking_budget_field.is_empty()) {
            payload.insert(thinking_budget_field.into(), json!(b));
        }
    }
    for (k, v) in effort_fields(&r.effort_wire, local) {
        payload.insert(k, v);
    }
}
