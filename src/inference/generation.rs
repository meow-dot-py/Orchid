//! Generation settings resolution (spec 04-inference §4): which sampler
//! values, token budgets, thinking budget and loop-guard thresholds a request
//! uses. Every number comes from data: the model entry, then its family in
//! `families.json`, then the `generic` family, then the shipped families.

use crate::inference::Effort;
use crate::profile::config::{ModelProfile, SamplerProfile};
use crate::profile::families::{Families, Family};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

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

/// A value per effort level (`off|low|med|high`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PerEffort {
    pub off: u32,
    pub low: u32,
    pub med: u32,
    pub high: u32,
}

impl PerEffort {
    pub fn get(&self, effort: Effort) -> u32 {
        match effort {
            Effort::Off => self.off,
            Effort::Low => self.low,
            Effort::Med => self.med,
            Effort::High => self.high,
        }
    }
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

/// Everything one request needs from the generation layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub samplers: SamplerProfile,
    pub max_tokens: u32,
    /// Thinking tokens allowed this request; `None` when thinking is off or
    /// the model does not think.
    pub thinking_budget: Option<u32>,
    pub loop_guard: LoopGuardCfg,
    pub leak_markers: Vec<String>,
    pub leak_replies: Vec<String>,
    /// Settings → Agent can turn the loop guard off (05-agent §14).
    pub loop_guard_on: bool,
    pub think_open: String,
    pub think_close: String,
    pub effort_wire: Map<String, Value>,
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
    let ResolveInput { families, model, effort, custom, ctx_len, prompt_tokens_estimate } = input;
    let fam = families.for_model(model);
    let thinks = model.supports_thinking && effort != Effort::Off;

    let mut samplers = match custom {
        Some(c) => c.clone(),
        None => crate::profile::config::default_samplers_for_model(Some(model), effort),
    };
    if samplers.dry.is_none() {
        samplers.dry = Some(pick(families, fam, |f| f.dry));
    }

    let budgets = model.budgets.unwrap_or_else(|| pick(families, fam, |f| f.budgets));
    let wanted = custom.and_then(|c| c.max_tokens).unwrap_or_else(|| budgets.get(effort));
    let room = ctx_len.saturating_sub(prompt_tokens_estimate).saturating_sub(256).max(256);
    let max_tokens = wanted.min(room).max(1);

    let thinking_budget = if thinks {
        let tb = model.thinking_budget.unwrap_or_else(|| pick(families, fam, |f| f.thinking_budget));
        Some(tb.get(effort)).filter(|b| *b > 0)
    } else {
        None
    };

    let effort_wire = if model.supports_thinking {
        families.effort_wire(fam, effort)
    } else {
        Map::new()
    };

    Resolved {
        samplers,
        max_tokens,
        thinking_budget,
        loop_guard: model.loop_guard.unwrap_or_else(|| pick(families, fam, |f| f.loop_guard)),
        leak_markers: pick(families, fam, |f| f.leak_markers.clone()),
        leak_replies: pick(families, fam, |f| f.leak_replies.clone()),
        loop_guard_on: true,
        think_open: pick(families, fam, |f| f.think_open.clone()),
        think_close: pick(families, fam, |f| f.think_close.clone()),
        effort_wire,
    }
}

/// Stronger anti-repetition for one retry after a loop-guard stop
/// (spec 04 §4.4): DRY at its retry multiplier (+0.4 if it already runs),
/// presence +0.5, `min_p` at least 0.05.
pub fn anti_repeat(mut s: SamplerProfile) -> SamplerProfile {
    if let Some(d) = s.dry.as_mut() {
        d.multiplier = if d.multiplier > 0.0 { d.multiplier + 0.4 } else { d.retry_multiplier };
    }
    s.presence_penalty += 0.5;
    s.min_p = s.min_p.max(0.05);
    s
}

/// Sampler fields, budgets and the effort wire, written into a chat request.
/// `local` adds llama.cpp-only fields (DRY, top_k, min_p, repeat_penalty,
/// the thinking budget under `thinking_budget_field`).
/// Effort fields a cloud provider understands: the OpenAI-standard
/// `reasoning_effort`. Template fields such as `chat_template_kwargs` are
/// llama.cpp-only, and strict APIs (Gemini) reject unknown fields.
const CLOUD_EFFORT_FIELDS: [&str; 1] = ["reasoning_effort"];

/// The effort wire for this endpoint: all of it for the local engine, only
/// the standard fields for a cloud provider.
pub fn effort_fields(wire: &Map<String, Value>, local: bool) -> Map<String, Value> {
    wire.iter()
        .filter(|(k, _)| local || CLOUD_EFFORT_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn apply_to_payload(r: &Resolved, payload: &mut Map<String, Value>, local: bool, ctx_len: u32, thinking_budget_field: &str) {
    let s = &r.samplers;
    payload.insert("temperature".into(), json!(s.temperature));
    payload.insert("max_tokens".into(), json!(r.max_tokens));
    // Cloud APIs reject fields they don't know or ranges they don't allow
    // (Gemini answers 400): send only what changes something (Phase 7.7).
    if local || s.top_p < 1.0 {
        payload.insert("top_p".into(), json!(s.top_p));
    }
    if local || s.presence_penalty != 0.0 {
        payload.insert("presence_penalty".into(), json!(s.presence_penalty));
    }
    if local {
        payload.insert("top_k".into(), json!(s.top_k));
        payload.insert("min_p".into(), json!(s.min_p));
        payload.insert("repeat_penalty".into(), json!(s.repeat_penalty));
        if let Some(d) = s.dry.filter(|d| d.multiplier > 0.0) {
            let last_n = if d.penalty_last_n < 0 { i64::from(ctx_len) } else { d.penalty_last_n };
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
