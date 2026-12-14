//! Effort and generation resolution (spec 04-inference §3.1, §4, decision 0042):
//! per-model dynamic effort levels, decoupled Auto `max_tokens`, local thinking
//! budgets, and cloud payload hygiene — all from data.

use orchid::inference::anthropic::strip_private;
use orchid::inference::generation::{apply_to_payload, resolve, GenerationPolicy, ResolveInput};
use orchid::inference::Effort;
use orchid::profile::config::{ModelProfile, SamplerProfile};
use orchid::profile::families::Families;
use serde_json::{json, Map, Value};

fn payload_for(file: &str, effort: Effort) -> Value {
    let families = Families::shipped();
    let model = ModelProfile { id: "custom".into(), label: "Local model".into(), gguf_path: file.into(), ..Default::default() };
    let r = resolve(ResolveInput {
        families: &families,
        model: &model,
        effort,
        custom: None,
        ctx_len: 65536,
        prompt_tokens_estimate: 1000,
        local: true,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    let mut p = Map::new();
    apply_to_payload(&r, &mut p, true, 65536, "thinking_budget_tokens");
    let mut v = Value::Object(p);
    strip_private(&mut v);
    v
}

#[test]
fn test_effort_matches_model_template() {
    let q4_med = payload_for("Qwen4-35B-A3B-IQ4.gguf", Effort::med());
    assert_eq!(q4_med["reasoning_effort"], "high");
    assert_eq!(q4_med["chat_template_kwargs"], json!({ "enable_thinking": true }));
    assert_eq!(q4_med["thinking_budget_tokens"], 2048);
    assert_eq!(q4_med["max_tokens"], 65536 - 1000 - 256, "local Auto fills remaining context room: {q4_med}");

    let q4_high = payload_for("Qwen4-35B-A3B-IQ4.gguf", Effort::high());
    assert_eq!(q4_high["reasoning_effort"], "xhigh");
    assert_eq!(q4_high["thinking_budget_tokens"], 8192);
    assert_eq!(q4_high["max_tokens"], 65536 - 1000 - 256);

    let ink_off = payload_for("Inkling-2-Mini-Q4.gguf", Effort::off());
    assert_eq!(ink_off["reasoning_effort"], "none");
    assert_eq!(ink_off["chat_template_kwargs"], json!({ "reasoning_effort": "none" }));
    assert!(ink_off.get("thinking_budget_tokens").is_none(), "no thinking budget when thinking is off");
    assert_eq!(ink_off["max_tokens"], 65536 - 1000 - 256);

    let ink_low = payload_for("Inkling-2-Mini-Q4.gguf", Effort::low());
    assert_eq!(ink_low["reasoning_effort"], "low");
    assert_eq!(ink_low["chat_template_kwargs"], json!({ "reasoning_effort": "low" }));
    assert_eq!(ink_low["thinking_budget_tokens"], 512);

    let ink_xhigh = payload_for("Inkling-2-Mini-Q4.gguf", Effort::new("xhigh"));
    assert_eq!(ink_xhigh["reasoning_effort"], "xhigh");
    assert_eq!(ink_xhigh["chat_template_kwargs"], json!({ "reasoning_effort": "xhigh" }));
    assert_eq!(ink_xhigh["thinking_budget_tokens"], 16384);

    let q35_off = payload_for("Qwen3.5-9B-Q4.gguf", Effort::off());
    assert_eq!(q35_off["chat_template_kwargs"], json!({ "enable_thinking": false }));
}

#[test]
fn test_dynamic_cloud_efforts_and_auto_max_tokens() {
    let families = Families::shipped();

    // Cloud Inkling (matches via remote_model): 6 levels, top-level reasoning_effort, no local kwargs or max_tokens.
    let ink_cloud = ModelProfile {
        id: "nvidia-thinkingmachines-inkling-2-mini".into(),
        label: "Inkling 2 Mini".into(),
        provider: "nvidia".into(),
        remote_model: Some("thinkingmachines/inkling-2-mini".into()),
        supports_thinking: true,
        ..Default::default()
    };
    assert_eq!(
        families.effort_levels_for(&ink_cloud),
        vec!["none", "minimal", "low", "medium", "high", "xhigh"]
    );
    let r_xhigh = resolve(ResolveInput {
        families: &families,
        model: &ink_cloud,
        effort: Effort::new("xhigh"),
        custom: None,
        ctx_len: 131072,
        prompt_tokens_estimate: 500,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert_eq!(r_xhigh.effective_effort.as_ref().map(Effort::as_str), Some("xhigh"));
    assert!(r_xhigh.thinks);
    assert_eq!(r_xhigh.max_tokens, None);
    assert_eq!(r_xhigh.thinking_budget, None, "cloud models never get local thinking_budget");
    let mut p = Map::new();
    apply_to_payload(&r_xhigh, &mut p, false, 131072, "thinking_budget_tokens");
    let mut v = Value::Object(p);
    strip_private(&mut v);
    assert_eq!(v["reasoning_effort"], "xhigh");
    assert!(v.get("max_tokens").is_none());
    assert!(v.get("chat_template_kwargs").is_none());
    assert!(v.get("_thinking_enabled").is_none());

    // Cloud Kimi: 3 levels (low, high, max); med -> low (nearest), off -> low (nearest) or high (default).
    let kimi = ModelProfile {
        id: "nvidia-moonshotai-kimi-k3.1-pro".into(),
        label: "Kimi K3.1 Pro".into(),
        provider: "nvidia".into(),
        remote_model: Some("moonshotai/kimi-k3.1-pro".into()),
        supports_thinking: true,
        ..Default::default()
    };
    assert_eq!(families.effort_levels_for(&kimi), vec!["low", "high", "max"]);
    let r_kimi_med = resolve(ResolveInput {
        families: &families,
        model: &kimi,
        effort: Effort::med(),
        custom: None,
        ctx_len: 262144,
        prompt_tokens_estimate: 500,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert_eq!(r_kimi_med.effective_effort.as_ref().map(Effort::as_str), Some("low"));
    let r_kimi_def = resolve(ResolveInput {
        families: &families,
        model: &kimi,
        effort: Effort::off(),
        custom: None,
        ctx_len: 262144,
        prompt_tokens_estimate: 500,
        local: false,
        anthropic: false,
        policy: GenerationPolicy { effort_fallback: "default".into(), ..Default::default() },
    });
    assert_eq!(r_kimi_def.effective_effort.as_ref().map(Effort::as_str), Some("high"));

    // Anthropic: max_tokens is always populated (model.max_output or anthropic_default_max_output).
    let claude = ModelProfile {
        id: "anthropic-claude-opus-5-5".into(),
        label: "Claude Opus".into(),
        provider: "anthropic".into(),
        remote_model: Some("claude-opus-5-5".into()),
        supports_thinking: true,
        max_output: Some(32000),
        ..Default::default()
    };
    assert_eq!(families.effort_levels_for(&claude), vec!["off", "low", "medium", "high", "max"]);
    let r_claude_off = resolve(ResolveInput {
        families: &families,
        model: &claude,
        effort: Effort::off(),
        custom: None,
        ctx_len: 200000,
        prompt_tokens_estimate: 1000,
        local: false,
        anthropic: true,
        policy: GenerationPolicy::default(),
    });
    assert!(!r_claude_off.thinks);
    assert_eq!(r_claude_off.max_tokens, Some(32000));
}

#[test]
fn test_local_models_get_dry_and_a_min_p_floor() {
    // DRY stays off in normal turns (decision 0022); the anti-repetition
    // retry turns it on over the last 2048 tokens.
    for file in ["Qwen4-35B-A3B-IQ4.gguf", "Inkling-2-Mini-Q4.gguf", "unknown-model.gguf"] {
        let p = payload_for(file, Effort::med());
        assert!(p.get("dry_multiplier").is_none(), "{file}");
        assert!(p["min_p"].as_f64().unwrap() >= 0.02, "{file}");
    }
}

#[test]
fn test_max_tokens_stays_inside_the_context() {
    let families = Families::shipped();
    let model = ModelProfile {
        id: "m".into(),
        label: "m".into(),
        gguf_path: "Qwen4-x.gguf".into(),
        max_output: Some(32768),
        ..Default::default()
    };
    let r = resolve(ResolveInput {
        families: &families,
        model: &model,
        effort: Effort::high(),
        custom: None,
        ctx_len: 8192,
        prompt_tokens_estimate: 3000,
        local: true,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert_eq!(r.max_tokens, Some(8192 - 3000 - 256));

    // When omit_max_tokens_when_auto is false, Auto fills remaining context room.
    let model_auto = ModelProfile { id: "m".into(), label: "m".into(), gguf_path: "Qwen4-x.gguf".into(), ..Default::default() };
    let r_fill = resolve(ResolveInput {
        families: &families,
        model: &model_auto,
        effort: Effort::high(),
        custom: None,
        ctx_len: 8192,
        prompt_tokens_estimate: 3000,
        local: true,
        anthropic: false,
        policy: GenerationPolicy { omit_max_tokens_when_auto: false, ..Default::default() },
    });
    assert_eq!(r_fill.max_tokens, Some(8192 - 3000 - 256));
}

/// Phase 7.7 + decision 0042: a cloud request carries no sampling field at its
/// neutral value (Gemini rejects unknown or out-of-range fields), omits
/// `max_tokens` on Auto, and strips Orchid private keys; local ones carry all.
#[test]
fn test_cloud_payload_sends_only_what_changes_something() {
    let families = Families::shipped();
    let model = ModelProfile { id: "g".into(), label: "Cloud".into(), provider: "gemini".into(), ..Default::default() };
    let mut r = resolve(ResolveInput {
        families: &families,
        model: &model,
        effort: Effort::med(),
        custom: None,
        ctx_len: 65536,
        prompt_tokens_estimate: 1000,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    r.samplers.top_p = 1.0;
    r.samplers.presence_penalty = 0.0;
    let mut p = Map::new();
    apply_to_payload(&r, &mut p, false, 65536, "thinking_budget_tokens");
    let mut v = Value::Object(p);
    strip_private(&mut v);
    let obj = v.as_object().unwrap();
    for gone in ["top_p", "presence_penalty", "frequency_penalty", "top_k", "min_p", "repeat_penalty", "chat_template_kwargs", "max_tokens", "_thinking_enabled"] {
        assert!(!obj.contains_key(gone), "{gone} sent to the cloud: {obj:?}");
    }
    assert!(obj.contains_key("temperature"));

    // Explicit user max_tokens & samplers: sent.
    let custom = SamplerProfile { top_p: 0.9, presence_penalty: 0.5, max_tokens: Some(2048), ..Default::default() };
    let r2 = resolve(ResolveInput {
        families: &families,
        model: &model,
        effort: Effort::med(),
        custom: Some(&custom),
        ctx_len: 65536,
        prompt_tokens_estimate: 1000,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    let mut p2 = Map::new();
    apply_to_payload(&r2, &mut p2, false, 65536, "thinking_budget_tokens");
    assert_eq!(p2["top_p"], json!(0.9));
    assert_eq!(p2["presence_penalty"], json!(0.5));
    assert_eq!(p2["max_tokens"], json!(2048));

    // Local: everything, neutral or not.
    let mut p3 = Map::new();
    apply_to_payload(&r, &mut p3, true, 65536, "thinking_budget_tokens");
    assert!(p3.contains_key("top_p") && p3.contains_key("presence_penalty") && p3.contains_key("min_p"));
}
