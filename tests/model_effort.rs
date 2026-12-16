//! Effort and generation resolution (spec 04-inference §3.1, §4, decision 0042):
//! per-model dynamic effort levels, decoupled Auto `max_tokens`, local thinking
//! budgets, and cloud payload hygiene — all from data.

use orchid::inference::anthropic::strip_private;
use orchid::inference::generation::{anti_repeat, apply_to_payload, resolve, GenerationPolicy, ResolveInput};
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
    assert_eq!(
        families.effort_levels_for(&claude),
        vec!["low", "medium", "high", "xhigh", "max"]
    );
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
    // Opus 5.5 can't stop thinking: a saved "off" becomes its lowest level.
    assert!(r_claude_off.thinks);
    assert_eq!(r_claude_off.effective_effort.as_ref().map(Effort::as_str), Some("low"));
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

#[test]
fn test_families_catalog_routing_matrix_and_omit_cloud_samplers() {
    let families = Families::shipped();

    let model_of = |id: &str, remote: Option<&str>, thinking: bool| ModelProfile {
        id: id.into(),
        label: id.into(),
        provider: "cloud".into(),
        remote_model: remote.map(String::from),
        supports_thinking: thinking,
        ..Default::default()
    };

    // (id, remote model, thinks, family, effort levels)
    type Case = (&'static str, Option<&'static str>, bool, &'static str, &'static [&'static str]);
    let cases: &[Case] = &[
        ("nvidia-z-ai-glm-5.3-flash", Some("z-ai/glm-5.3-flash"), true, "glm-5.3", &["low", "high", "max"]),
        ("z-glm-5.4", Some("glm-5.4"), true, "glm-5.3", &["low", "high", "max"]),
        ("z-glm-5.2", Some("glm-5.2"), true, "glm-5.2", &["none", "low", "medium", "high", "max"]),
        ("z-glm-5", Some("glm-5"), true, "glm-5", &["off", "low", "med", "high"]),
        ("z-glm-4.7", Some("glm-4.7"), true, "glm-4", &["off", "low", "med", "high"]),
        ("nv-inkling", Some("thinkingmachines/inkling-2-mini"), true, "inkling", &["none", "minimal", "low", "medium", "high", "xhigh"]),
        ("nv-kimi-k3", Some("moonshotai/kimi-k3.1-pro"), true, "kimi-k3", &["low", "high", "max"]),
        ("nv-kimi-k2", Some("moonshotai/kimi-k2.5"), true, "kimi", &[]),
        ("anth-opus", Some("claude-opus-5-5"), true, "claude-5.5", &["low", "medium", "high", "xhigh", "max"]),
        ("anth-sonnet", Some("claude-sonnet-5-5"), true, "claude-sonnet-5.5", &["off", "low", "medium", "high", "xhigh", "max"]),
        ("anth-46", Some("claude-sonnet-4-6"), true, "claude-4.6", &["off", "low", "medium", "high", "max"]),
        ("anth-new", Some("claude-poem-7"), true, "claude", &["low", "medium", "high"]),
        ("g-neon", Some("gemini-4-neon"), true, "gemini-4-flagship", &["low", "medium", "high", "xhigh"]),
        ("g-carbon", Some("gemini-4-carbon"), true, "gemini-4", &["low", "medium", "high"]),
        ("g-3pro", Some("gemini-3-pro-preview"), true, "gemini-3-pro", &["low", "high"]),
        ("g-3flash", Some("gemini-3-flash"), true, "gemini-3-flash", &["minimal", "low", "medium", "high"]),
        ("g-31pro", Some("gemini-3.1-pro"), true, "gemini-3", &["low", "medium", "high"]),
        ("g-25pro", Some("gemini-2.5-pro"), true, "gemini-2.5-pro", &["low", "medium", "high"]),
        ("g-25flash", Some("gemini-2.5-flash"), true, "gemini-2.5", &["none", "low", "medium", "high"]),
        ("nv-gpt-oss", Some("openai/gpt-oss-120b"), true, "gpt-oss", &["low", "medium", "high"]),
        ("oa-54", Some("gpt-5.4"), true, "gpt-5.2", &["none", "minimal", "low", "medium", "high", "xhigh"]),
        ("oa-5", Some("gpt-5"), true, "gpt-5", &["minimal", "low", "medium", "high"]),
        ("openai-o3", Some("o3"), true, "openai-o", &["low", "medium", "high"]),
        ("or-o3", Some("openai/o3"), true, "openai-o", &["low", "medium", "high"]),
        ("oa-o3-dated", Some("o3-2025-04-16"), true, "openai-o", &["low", "medium", "high"]),
        ("oa-o1-prev", Some("o1-preview"), true, "openai-o", &["low", "medium", "high"]),
        ("oa-o4-mini", Some("o4-mini"), true, "openai-o", &["low", "medium", "high"]),
        ("other-audio3", Some("vendor/audio3-chat"), true, "generic", &["off", "low", "med", "high"]),
        ("other-pro3", Some("vendor/pro3-instruct"), true, "generic", &["off", "low", "med", "high"]),
        ("ds-flash", Some("deepseek-flash"), true, "deepseek-v4", &["none", "low", "high", "max"]),
        ("ds-r1", Some("deepseek-r1"), true, "deepseek-r1", &[]),
        ("ds-v3", Some("deepseek-chat"), true, "deepseek", &["off", "low", "med", "high"]),
        ("gemma4", Some("gemma-4-26b-a4b-it"), true, "gemma4", &["off", "low", "med", "high"]),
        ("gemma3", Some("gemma-3-27b-it"), false, "gemma3", &[]),
        ("x-46", Some("grok-4.6"), true, "grok-4-flagship", &["low", "medium", "high", "xhigh"]),
        ("x-43", Some("grok-4.3"), true, "grok-4.3", &["none", "low", "medium", "high"]),
        ("x-3m", Some("grok-3-mini"), true, "grok-3-mini", &["low", "medium", "high"]),
        ("x-4fast", Some("grok-4.1-fast"), true, "grok", &[]),
        ("nv-nemo", Some("nvidia/nemotron-3-super"), true, "nemotron", &["off", "low", "med", "high"]),
        ("m-mag", Some("magistral-small-2509"), true, "magistral", &[]),
        ("m-4", Some("mistral-large-4"), true, "mistral4", &["low", "medium", "high"]),
        ("m-dev", Some("devstral-2"), false, "devstral", &[]),
        ("mm-m3", Some("minimax-m3"), true, "minimax-m3", &["off", "low", "med", "high"]),
        ("mm-m25", Some("minimax-m2.5"), true, "minimax", &[]),
        ("q-38", Some("qwen-3.8-flash"), true, "qwen4", &["off", "low", "med", "high"]),
        ("q-3coder", Some("qwen3-coder-480b"), false, "qwen3-coder", &[]),
        ("q-qwq", Some("qwq-32b"), true, "qwq", &[]),
        ("l-4", Some("llama-4-scout"), false, "llama4", &[]),
        ("l-3", Some("llama-3.3-70b"), false, "llama", &[]),
    ];

    for &(id, remote, thinking, expected_fam, expected_efforts) in cases {
        let m = model_of(id, remote, thinking);
        assert_eq!(families.for_model(&m).id, expected_fam, "model {id} ({remote:?})");
        let got = families.effort_levels_for(&m);
        let want: Vec<String> = expected_efforts.iter().map(|s| s.to_string()).collect();
        assert_eq!(got, want, "effort_levels for {id} ({remote:?})");
    }

    // Non-standard think tags resolved cleanly.
    let g4 = resolve(ResolveInput {
        families: &families,
        model: &model_of("g4", Some("gemma-4-26b-a4b-it"), true),
        effort: Effort::med(),
        custom: None,
        ctx_len: 32768,
        prompt_tokens_estimate: 500,
        local: true,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert_eq!(g4.think_open, "<|channel>thought\n");
    assert_eq!(g4.think_close, "<channel|>");

    let mag = resolve(ResolveInput {
        families: &families,
        model: &model_of("mag", Some("magistral-small"), true),
        effort: Effort::med(),
        custom: None,
        ctx_len: 32768,
        prompt_tokens_estimate: 500,
        local: true,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert_eq!(mag.think_open, "[THINK]");
    assert_eq!(mag.think_close, "[/THINK]");

    // omit_cloud_samplers: Kimi K3 omits temperature/top_p/presence_penalty in cloud default & RetryAntiRepeat,
    // sends them when user sets explicit Custom samplers, and sends full samplers when local.
    let kimi_m = model_of("nv-kimi", Some("moonshotai/kimi-k3.1-pro"), true);
    let mut r_cloud = resolve(ResolveInput {
        families: &families,
        model: &kimi_m,
        effort: Effort::high(),
        custom: None,
        ctx_len: 131072,
        prompt_tokens_estimate: 500,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert!(r_cloud.omit_cloud_samplers);
    let mut p_cloud = Map::new();
    apply_to_payload(&r_cloud, &mut p_cloud, false, 131072, "thinking_budget_tokens");
    assert!(!p_cloud.contains_key("temperature"), "strict cloud family must omit temperature: {p_cloud:?}");
    assert!(!p_cloud.contains_key("top_p"), "strict cloud family must omit top_p: {p_cloud:?}");
    assert!(!p_cloud.contains_key("presence_penalty"));
    assert_eq!(p_cloud["reasoning_effort"], "high");

    // RetryAntiRepeat on strict cloud family still omits samplers.
    r_cloud.samplers = anti_repeat(r_cloud.samplers);
    let mut p_retry = Map::new();
    apply_to_payload(&r_cloud, &mut p_retry, false, 131072, "thinking_budget_tokens");
    assert!(!p_retry.contains_key("temperature") && !p_retry.contains_key("presence_penalty"));

    // Explicit user custom samplers override omit_cloud_samplers.
    let custom = SamplerProfile { temperature: 0.8, top_p: 0.9, ..Default::default() };
    let r_custom = resolve(ResolveInput {
        families: &families,
        model: &kimi_m,
        effort: Effort::high(),
        custom: Some(&custom),
        ctx_len: 131072,
        prompt_tokens_estimate: 500,
        local: false,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert!(!r_custom.omit_cloud_samplers);
    let mut p_custom = Map::new();
    apply_to_payload(&r_custom, &mut p_custom, false, 131072, "thinking_budget_tokens");
    assert_eq!(p_custom["temperature"], json!(0.8));
    assert_eq!(p_custom["top_p"], json!(0.9));

    // Local GGUF ignores omit_cloud_samplers and sends full local samplers.
    let r_local = resolve(ResolveInput {
        families: &families,
        model: &kimi_m,
        effort: Effort::high(),
        custom: None,
        ctx_len: 32768,
        prompt_tokens_estimate: 500,
        local: true,
        anthropic: false,
        policy: GenerationPolicy::default(),
    });
    assert!(!r_local.omit_cloud_samplers);
    let mut p_local = Map::new();
    apply_to_payload(&r_local, &mut p_local, true, 32768, "thinking_budget_tokens");
    assert!(p_local.contains_key("temperature") && p_local.contains_key("top_p"));
}

/// "Off" per Claude family (04-inference §1.2, decision 0043): each model's
/// own off value, or the lowest effort where thinking can't stop.
#[test]
fn test_claude_thinking_off_per_family() {
    let families = Families::shipped();
    let body = |remote: &str, effort: &str, thinking: bool| {
        let model = ModelProfile { id: "c".into(), provider: "anthropic".into(), remote_model: Some(remote.into()), supports_thinking: thinking, ..Default::default() };
        let r = resolve(ResolveInput {
            families: &families, model: &model, effort: Effort::new(effort), custom: None, ctx_len: 200000, prompt_tokens_estimate: 0,
            local: false, anthropic: true, policy: GenerationPolicy::default(),
        });
        let mut p = Map::new();
        p.insert("messages".into(), json!([{ "role": "user", "content": "hi" }]));
        apply_to_payload(&r, &mut p, false, 200000, "");
        let b = orchid::inference::anthropic::to_request(&Value::Object(p));
        (b["thinking"].clone(), b["output_config"]["effort"].clone())
    };
    for (remote, thinking, effort) in [
        ("claude-opus-5-5", json!("adaptive"), json!("low")),
        ("claude-fable-5-2", json!("adaptive"), json!("low")),
        ("claude-poem-7", json!("adaptive"), json!("low")),
        ("claude-sonnet-5-5", json!("between_tools"), Value::Null),
        ("claude-opus-5", json!("disabled"), Value::Null),
        ("claude-haiku-5-5", json!("disabled"), Value::Null),
        ("claude-opus-4-7", json!("disabled"), Value::Null),
        ("claude-sonnet-4-6", json!("disabled"), Value::Null),
        ("claude-haiku-4-5", Value::Null, Value::Null),
    ] {
        for model_thinks in [true, false] {
            let (t, e) = body(remote, "off", model_thinks);
            assert_eq!((&t["type"], &e), (&thinking, &effort), "{remote} off, supports_thinking={model_thinks}");
            if t["type"] != "adaptive" && !t.is_null() {
                assert_eq!(t.as_object().unwrap().len(), 1, "nothing else goes with it: {t}");
            }
        }
    }
    let (t, e) = body("claude-sonnet-5-5", "high", true);
    assert_eq!((t["type"].as_str(), e.as_str()), (Some("adaptive"), Some("high")));
    // xhigh never turns into the dearer max.
    assert_eq!(body("claude-sonnet-4-6", "xhigh", true).1, "high");
}
