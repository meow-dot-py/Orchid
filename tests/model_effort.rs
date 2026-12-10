//! Effort and generation resolution (spec 04-inference §3.1, §4): the family's
//! effort wire, per-effort budgets and the thinking budget, all from data.

use orchid::inference::generation::{apply_to_payload, resolve, ResolveInput};
use orchid::inference::Effort;
use orchid::profile::config::ModelProfile;
use orchid::profile::families::Families;
use serde_json::{json, Map, Value};

fn payload_for(file: &str, effort: Effort) -> Value {
    let families = Families::shipped();
    let model = ModelProfile { id: "custom".into(), label: "Local model".into(), gguf_path: file.into(), ..Default::default() };
    let r = resolve(ResolveInput { families: &families, model: &model, effort, custom: None, ctx_len: 65536, prompt_tokens_estimate: 1000 });
    let mut p = Map::new();
    apply_to_payload(&r, &mut p, true, 65536, "thinking_budget_tokens");
    Value::Object(p)
}

#[test]
fn test_effort_matches_model_template() {
    let q4_med = payload_for("Qwen4-35B-A3B-IQ4.gguf", Effort::Med);
    assert_eq!(q4_med["reasoning_effort"], "high");
    assert_eq!(q4_med["chat_template_kwargs"], json!({ "enable_thinking": true }));
    assert_eq!(q4_med["thinking_budget_tokens"], 2048);
    assert_eq!(q4_med["max_tokens"], 16384);

    let q4_high = payload_for("Qwen4-35B-A3B-IQ4.gguf", Effort::High);
    assert_eq!(q4_high["reasoning_effort"], "xhigh");
    assert_eq!(q4_high["thinking_budget_tokens"], 8192);
    assert_eq!(q4_high["max_tokens"], 32768);

    let ink_off = payload_for("Inkling-2-Mini-Q4.gguf", Effort::Off);
    assert_eq!(ink_off["chat_template_kwargs"], json!({ "reasoning_effort": "none" }));
    assert!(ink_off.get("thinking_budget_tokens").is_none(), "no thinking budget when thinking is off");
    assert_eq!(ink_off["max_tokens"], 4096);

    let ink_low = payload_for("Inkling-2-Mini-Q4.gguf", Effort::Low);
    assert_eq!(ink_low["chat_template_kwargs"], json!({ "reasoning_effort": "low" }));
    assert_eq!(ink_low["thinking_budget_tokens"], 512);

    let q35_off = payload_for("Qwen3.5-9B-Q4.gguf", Effort::Off);
    assert_eq!(q35_off["chat_template_kwargs"], json!({ "enable_thinking": false }));
}

#[test]
fn test_local_models_get_dry_and_a_min_p_floor() {
    // DRY stays off in normal turns (decision 0022); the anti-repetition
    // retry turns it on over the last 2048 tokens.
    for file in ["Qwen4-35B-A3B-IQ4.gguf", "Inkling-2-Mini-Q4.gguf", "unknown-model.gguf"] {
        let p = payload_for(file, Effort::Med);
        assert!(p.get("dry_multiplier").is_none(), "{file}");
        assert!(p["min_p"].as_f64().unwrap() >= 0.02, "{file}");
    }
}

#[test]
fn test_max_tokens_stays_inside_the_context() {
    let families = Families::shipped();
    let model = ModelProfile { id: "m".into(), label: "m".into(), gguf_path: "Qwen4-x.gguf".into(), ..Default::default() };
    let r = resolve(ResolveInput { families: &families, model: &model, effort: Effort::High, custom: None, ctx_len: 8192, prompt_tokens_estimate: 3000 });
    assert_eq!(r.max_tokens, 8192 - 3000 - 256);
}

/// Phase 7.7: a cloud request carries no sampling field at its neutral value
/// (Gemini rejects unknown or out-of-range fields); local ones carry all.
#[test]
fn test_cloud_payload_sends_only_what_changes_something() {
    let families = Families::shipped();
    let model = ModelProfile { id: "g".into(), label: "Cloud".into(), provider: "gemini".into(), ..Default::default() };
    let mut r = resolve(ResolveInput { families: &families, model: &model, effort: Effort::Med, custom: None, ctx_len: 65536, prompt_tokens_estimate: 1000 });
    r.samplers.top_p = 1.0;
    r.samplers.presence_penalty = 0.0;
    let mut p = Map::new();
    apply_to_payload(&r, &mut p, false, 65536, "thinking_budget_tokens");
    for gone in ["top_p", "presence_penalty", "frequency_penalty", "top_k", "min_p", "repeat_penalty", "chat_template_kwargs"] {
        assert!(!p.contains_key(gone), "{gone} sent to the cloud: {p:?}");
    }
    assert!(p.contains_key("temperature") && p.contains_key("max_tokens"));

    // Set by the user (or the anti-repeat retry): sent.
    let mut r2 = r.clone();
    r2.samplers.top_p = 0.9;
    r2.samplers.presence_penalty = 0.5;
    let mut p2 = Map::new();
    apply_to_payload(&r2, &mut p2, false, 65536, "thinking_budget_tokens");
    assert_eq!(p2["top_p"], json!(0.9));
    assert_eq!(p2["presence_penalty"], json!(0.5));

    // Local: everything, neutral or not.
    let mut p3 = Map::new();
    apply_to_payload(&r, &mut p3, true, 65536, "thinking_budget_tokens");
    assert!(p3.contains_key("top_p") && p3.contains_key("presence_penalty") && p3.contains_key("min_p"));
}
