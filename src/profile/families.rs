//! Model families (`families.json`): how to recognize a model family from its
//! id / remote name / file name, what local defaults the scanner seeds, which
//! effort levels it supports, and how reasoning effort is expressed on the
//! wire. Pure data; the code only matches and merges.

use super::config::{ModelProfile, SamplerProfile};
use super::defaults;
use crate::inference::generation::{DrySettings, LoopGuardCfg, PerEffortMap};
use crate::inference::Effort;
use crate::platform::paths::RuntimePaths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KvQuantByKind {
    pub dense: Option<String>,
    pub moe: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GenerationPair {
    pub thinking: SamplerProfile,
    pub instruct: SamplerProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Family {
    pub id: String,
    /// Lowercase substrings of model id / remote_model / GGUF file name. Empty = catch-all.
    #[serde(rename = "match")]
    pub match_any: Vec<String>,
    /// `general.architecture` values of the model file (04-inference §3.2);
    /// checked before `match`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// `null` = decide from the top-level `thinking_match` tags.
    pub thinking: Option<bool>,
    #[serde(default)]
    pub force_moe: Option<bool>,
    #[serde(default)]
    pub default_cpu_moe: Option<i32>,
    #[serde(default)]
    pub kv_quant: Option<KvQuantByKind>,
    pub cache_reuse: i32,
    pub extra_args: Vec<String>,
    pub generation: Option<GenerationPair>,
    /// Ordered reasoning effort levels supported by this family (e.g.
    /// `["none", "minimal", "low", "medium", "high", "xhigh"]`). Unset =
    /// inherit from `generic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_levels: Option<Vec<String>>,
    /// Effort level -> JSON object merged into the request.
    pub effort_wire: BTreeMap<String, Map<String, Value>>,
    /// Optional `max_tokens` per effort (legacy/custom override; missing = Auto).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<PerEffortMap>,
    /// Local-only thinking tokens per effort. Missing key = no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<PerEffortMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_guard: Option<LoopGuardCfg>,
    /// Chat-template text a model sometimes writes as plain text (a fake next
    /// turn, its own tool list). The round is cut at the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leak_markers: Option<Vec<String>>,
    /// A whole reply that is only one of these (a role name: the model began a
    /// fake next turn and stopped) counts as a leak too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leak_replies: Option<Vec<String>>,
    /// DRY used when a sampler profile has none (local models only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry: Option<DrySettings>,
    /// Markers that open and close a reasoning block in this family's
    /// template, used to close reasoning with an assistant prefill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think_open: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think_close: Option<String>,
    /// When true, cloud OpenAI-compat requests omit `temperature`, `top_p`, and
    /// `presence_penalty` in model-default mode (strict APIs like Moonshot Kimi
    /// K3/K2.7 and OpenAI o3/o4-mini/GPT-5 return HTTP 400 on custom samplers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omit_cloud_samplers: Option<bool>,
    /// Claude only: the `thinking` value that turns thinking off; `{}` leaves
    /// the field out; missing means the model can't stop (04-inference §1.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_off: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FamilyDefaults {
    pub force_moe: bool,
    pub default_cpu_moe: i32,
    pub kv_quant: KvQuantByKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Families {
    pub moe_match: Vec<String>,
    pub thinking_match: Vec<String>,
    pub families: Vec<Family>,
    pub family_defaults: FamilyDefaults,
}

/// Match one `families.json` pattern against candidate identifier parts
/// (`id`, `remote_model`, `gguf_path` or file name):
/// - `"=exact"` matches iff a trimmed, lowercased part equals `exact` OR its
///   trailing path segment (after `/` or `\`) equals `exact`.
/// - Any other non-empty pattern matches as a case-insensitive substring.
fn pattern_matches(pattern: &str, parts: &[&str]) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if let Some(raw_exact) = pattern.strip_prefix('=') {
        let exact = raw_exact.trim().to_ascii_lowercase();
        if exact.is_empty() {
            return false;
        }
        return parts.iter().any(|part| {
            let p = part.trim().to_ascii_lowercase();
            !p.is_empty()
                && (p == exact
                    || p.rsplit(['/', '\\']).next().is_some_and(|seg| seg == exact))
        });
    }
    let pat = pattern.to_ascii_lowercase();
    parts
        .iter()
        .any(|part| part.to_ascii_lowercase().contains(&pat))
}

impl Families {
    /// The shipped `defaults/families.json`.
    pub fn shipped() -> Self {
        serde_json::from_str(&defaults::text("families.json"))
            .expect("defaults/families.json matches the Families schema")
    }

    /// The catch-all family (empty `match`), which holds the generation
    /// defaults other families inherit.
    pub fn generic(&self) -> Option<&Family> {
        self.families.iter().find(|f| f.match_any.is_empty())
    }

    pub fn by_id(&self, id: &str) -> Option<&Family> {
        self.families.iter().find(|f| f.id == id)
    }

    /// The family listing this model-file architecture, if any.
    pub fn match_arch(&self, arch: &str) -> Option<&Family> {
        self.families
            .iter()
            .find(|f| f.architectures.iter().any(|a| a.eq_ignore_ascii_case(arch)))
    }

    fn catch_all_idx(&self) -> usize {
        self.families
            .iter()
            .position(|f| f.match_any.is_empty())
            .unwrap_or_else(|| self.families.len() - 1)
    }

    fn match_parts_idx(&self, parts: &[&str]) -> Option<usize> {
        self.families.iter().position(|f| {
            !f.match_any.is_empty() && f.match_any.iter().any(|m| pattern_matches(m, parts))
        })
    }

    /// First family whose `match` pattern matches any element of `parts`
    /// (supporting `"=exact"` and substring patterns), else the catch-all.
    pub fn match_parts(&self, parts: &[&str]) -> &Family {
        let idx = self
            .match_parts_idx(parts)
            .unwrap_or_else(|| self.catch_all_idx());
        &self.families[idx]
    }

    /// First family matching `name`, else the catch-all family.
    pub fn match_name(&self, name: &str) -> &Family {
        self.match_parts(&[name])
    }

    /// Precedence-respecting match for a local GGUF file: picks the **earlier**
    /// family index between `arch` (GGUF header `general.architecture`) and
    /// `file_name`. Renamed files still match by header architecture, while
    /// specific sub-families listed earlier (e.g. `qwen3-coder` before `qwen3`,
    /// `glm-5.2` before `glm-5`, `kimi` / `deepseek-r1` before `deepseek`) win
    /// over broader shared architectures.
    pub fn match_gguf(&self, arch: Option<&str>, file_name: &str) -> &Family {
        let arch_idx = arch.and_then(|a| {
            self.families
                .iter()
                .position(|f| f.architectures.iter().any(|x| x.eq_ignore_ascii_case(a)))
        });
        let name_idx = self.match_parts_idx(&[file_name]);
        let idx = match (arch_idx, name_idx) {
            (Some(a), Some(n)) => a.min(n),
            (Some(a), None) => a,
            (None, Some(n)) => n,
            (None, None) => self.catch_all_idx(),
        };
        &self.families[idx]
    }

    /// Family of a registered model: its explicit `family`, else matched from
    /// id, remote_model, and GGUF path.
    pub fn for_model(&self, model: &ModelProfile) -> &Family {
        model
            .family
            .as_deref()
            .and_then(|id| self.by_id(id))
            .unwrap_or_else(|| {
                self.match_parts(&[
                    model.id.as_str(),
                    model.remote_model.as_deref().unwrap_or(""),
                    model.gguf_path.as_str(),
                ])
            })
    }

    pub fn is_moe(&self, family: &Family, file_name_lower: &str) -> bool {
        family.force_moe.unwrap_or(self.family_defaults.force_moe)
            || self
                .moe_match
                .iter()
                .any(|tag| file_name_lower.contains(tag.as_str()))
    }

    pub fn supports_thinking(&self, family: &Family, file_name_lower: &str) -> bool {
        family.thinking.unwrap_or_else(|| {
            self.thinking_match
                .iter()
                .any(|tag| file_name_lower.contains(tag.as_str()))
        })
    }

    pub fn default_cpu_moe(&self, family: &Family) -> i32 {
        family
            .default_cpu_moe
            .unwrap_or(self.family_defaults.default_cpu_moe)
    }

    pub fn kv_quant(&self, family: &Family, is_moe: bool) -> Option<String> {
        let by_kind = family
            .kv_quant
            .as_ref()
            .unwrap_or(&self.family_defaults.kv_quant);
        if is_moe {
            by_kind.moe.clone()
        } else {
            by_kind.dense.clone()
        }
    }

    /// Ordered effort levels for a model: empty when `supports_thinking` is
    /// false or `model.effort_levels` is explicitly `Some([])`; otherwise the
    /// model override, else the matched family's levels, else generic's.
    pub fn effort_levels_for(&self, model: &ModelProfile) -> Vec<String> {
        if !model.supports_thinking {
            return Vec::new();
        }
        if let Some(ref custom) = model.effort_levels {
            return custom
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        let fam = self.for_model(model);
        fam.effort_levels
            .clone()
            .or_else(|| self.generic().and_then(|g| g.effort_levels.clone()))
            .or_else(|| Self::shipped().generic().and_then(|g| g.effort_levels.clone()))
            .unwrap_or_default()
    }

    /// Resolve the wire fields for `effort` on `family`:
    /// 1. Exact key in `family.effort_wire`.
    /// 2. Explicit `"none"` (when no `"none"` entry exists) preserves
    ///    `reasoning_effort: "none"` for cloud models + `enable_thinking: false`
    ///    for local (never aliased to `"off"` which drops `reasoning_effort`).
    /// 3. Alias lookup: one-way `"off" -> "none"`, `"medium" <-> "med"`,
    ///    `"max" <-> "xhigh"`.
    /// 4. Free-text fallback for user-typed levels not in `effort_wire`.
    pub fn effort_wire(&self, family: &Family, effort: &Effort) -> Map<String, Value> {
        let key = effort.as_str();
        if let Some(m) = family.effort_wire.get(key) {
            return m.clone();
        }
        if key == "none" {
            let mut m = Map::new();
            m.insert("reasoning_effort".into(), json!("none"));
            m.insert("chat_template_kwargs".into(), json!({ "enable_thinking": false }));
            return m;
        }
        let alias = match key {
            "off" => Some("none"),
            "med" => Some("medium"),
            "medium" => Some("med"),
            "max" => Some("xhigh"),
            "xhigh" => Some("max"),
            _ => None,
        };
        if let Some(a) = alias {
            if let Some(m) = family.effort_wire.get(a) {
                return m.clone();
            }
        }
        let mut m = Map::new();
        if key == "off" {
            m.insert("chat_template_kwargs".into(), json!({ "enable_thinking": false }));
        } else {
            m.insert("chat_template_kwargs".into(), json!({ "enable_thinking": true }));
            m.insert("reasoning_effort".into(), json!(key));
        }
        m
    }

    /// Merge shipped families into a user's `Profile/families.json` without
    /// overwriting user customizations:
    /// - Missing `moe_match` / `thinking_match` tokens are appended (case-insensitive dedup).
    /// - Existing families keep user overrides while gaining missing
    ///   `effort_levels`, `omit_cloud_samplers`, `think_open`/`think_close`,
    ///   `architectures`, `match` patterns (non-catch-all), `effort_wire` entries,
    ///   and `thinking_budget` entries.
    /// - Newly shipped families are inserted in their shipped precedence order
    ///   (before the first existing family that comes later in `shipped`, else
    ///   before the trailing catch-all), so specific families like `kimi-k3` or
    ///   `glm-5.3` never get shadowed by an older broader family like `kimi`.
    pub fn merge_shipped(mut user: Families, shipped: Families) -> Families {
        for tag in shipped.moe_match {
            if !user.moe_match.iter().any(|u| u.eq_ignore_ascii_case(&tag)) {
                user.moe_match.push(tag);
            }
        }
        for tag in shipped.thinking_match {
            if !user
                .thinking_match
                .iter()
                .any(|u| u.eq_ignore_ascii_case(&tag))
            {
                user.thinking_match.push(tag);
            }
        }
        let shipped_order: HashMap<String, usize> = shipped
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.id.clone(), i))
            .collect();
        for (s_idx, sf) in shipped.families.into_iter().enumerate() {
            if let Some(uf) = user.families.iter_mut().find(|f| f.id == sf.id) {
                if uf.effort_levels.is_none() {
                    uf.effort_levels = sf.effort_levels;
                }
                if uf.omit_cloud_samplers.is_none() {
                    uf.omit_cloud_samplers = sf.omit_cloud_samplers;
                }
                if uf.thinking_off.is_none() {
                    uf.thinking_off = sf.thinking_off;
                }
                if uf.think_open.is_none() {
                    uf.think_open = sf.think_open;
                }
                if uf.think_close.is_none() {
                    uf.think_close = sf.think_close;
                }
                for arch in sf.architectures {
                    if !uf
                        .architectures
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&arch))
                    {
                        uf.architectures.push(arch);
                    }
                }
                if !uf.match_any.is_empty() {
                    for pat in sf.match_any {
                        if !uf.match_any.iter().any(|m| m.eq_ignore_ascii_case(&pat)) {
                            uf.match_any.push(pat);
                        }
                    }
                }
                for (ek, swire) in sf.effort_wire {
                    match uf.effort_wire.get_mut(&ek) {
                        Some(uwire) => {
                            for (wk, wv) in swire {
                                uwire.entry(wk).or_insert(wv);
                            }
                        }
                        None => {
                            uf.effort_wire.insert(ek, swire);
                        }
                    }
                }
                if let Some(stb) = sf.thinking_budget {
                    match uf.thinking_budget.as_mut() {
                        Some(utb) => {
                            for (k, v) in stb {
                                utb.entry(k).or_insert(v);
                            }
                        }
                        None => uf.thinking_budget = Some(stb),
                    }
                }
            } else {
                let insert_at = user
                    .families
                    .iter()
                    .position(|f| {
                        shipped_order
                            .get(&f.id)
                            .is_some_and(|&u_sidx| u_sidx > s_idx)
                    })
                    .or_else(|| user.families.iter().position(|f| f.match_any.is_empty()))
                    .unwrap_or(user.families.len());
                user.families.insert(insert_at, sf);
            }
        }
        user
    }
}

/// The user's `families.json` in the profile merged with shipped additions, or
/// the shipped copy when missing/unreadable.
pub fn load_families(paths: &RuntimePaths) -> Families {
    let shipped = Families::shipped();
    match fs::read_to_string(paths.families_json_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<Families>(&raw).ok())
    {
        Some(user) => Families::merge_shipped(user, shipped),
        None => shipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_shipped_upgrades_legacy_profile_families_without_clobbering_edits() {
        let legacy_json = r#"{
            "moe_match": ["-moe"],
            "thinking_match": ["thinking"],
            "families": [
                {
                    "id": "inkling",
                    "match": ["inkling"],
                    "thinking": true,
                    "cache_reuse": 0,
                    "extra_args": ["--custom-flag"],
                    "generation": null,
                    "effort_wire": {
                        "low": { "chat_template_kwargs": { "reasoning_effort": "low" } },
                        "high": { "chat_template_kwargs": { "reasoning_effort": "high" } }
                    }
                },
                {
                    "id": "generic",
                    "match": [],
                    "thinking": null,
                    "cache_reuse": 256,
                    "extra_args": [],
                    "generation": null,
                    "effort_wire": {
                        "off": { "chat_template_kwargs": { "enable_thinking": false } }
                    }
                }
            ],
            "family_defaults": { "force_moe": false, "default_cpu_moe": 34, "kv_quant": { "dense": "q8_0", "moe": null } }
        }"#;
        let legacy: Families = serde_json::from_str(legacy_json).unwrap();
        let merged = Families::merge_shipped(legacy, Families::shipped());

        // New shipped families inserted before trailing generic catch-all.
        assert!(merged.by_id("kimi").is_some());
        assert!(merged.by_id("claude").is_some() && merged.by_id("claude-5.5").is_some());
        assert!(merged.families.last().unwrap().match_any.is_empty());

        // Legacy inkling keeps user's extra_args, gains effort_levels + top-level reasoning_effort + missing levels.
        let ink = merged.by_id("inkling").unwrap();
        assert_eq!(ink.extra_args, vec!["--custom-flag"]);
        assert_eq!(
            ink.effort_levels.as_deref(),
            Some(&["none", "minimal", "low", "medium", "high", "xhigh"].map(String::from)[..])
        );
        assert_eq!(ink.effort_wire["low"].get("reasoning_effort"), Some(&json!("low")));
        assert_eq!(ink.effort_wire["xhigh"].get("reasoning_effort"), Some(&json!("xhigh")));

        // Cloud model matched via remote_model even when id lacks family keyword.
        let claude_m = ModelProfile {
            id: "an-opus".into(),
            remote_model: Some("claude-opus-5-5".into()),
            supports_thinking: true,
            ..ModelProfile::default()
        };
        assert_eq!(merged.for_model(&claude_m).id, "claude-5.5");
        assert_eq!(
            merged.effort_levels_for(&claude_m),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn merge_shipped_preserves_precedence_and_upgrades_existing_broad_families() {
        // User already has `kimi` and `glm-5` and `qwen3.5` (missing qwen35moe).
        let existing_json = r#"{
            "moe_match": ["-moe"],
            "thinking_match": ["thinking"],
            "families": [
                {
                    "id": "qwen3.5",
                    "architectures": ["qwen35"],
                    "match": ["qwen3.5"],
                    "thinking": true,
                    "cache_reuse": 0,
                    "extra_args": [],
                    "generation": null,
                    "effort_wire": {}
                },
                {
                    "id": "glm-5",
                    "match": ["glm-5"],
                    "thinking": true,
                    "cache_reuse": 0,
                    "extra_args": [],
                    "generation": null,
                    "effort_wire": {}
                },
                {
                    "id": "kimi",
                    "match": ["kimi"],
                    "thinking": true,
                    "cache_reuse": 0,
                    "extra_args": [],
                    "generation": null,
                    "effort_levels": ["low", "high", "max"],
                    "effort_wire": { "low": { "reasoning_effort": "low" } }
                },
                {
                    "id": "generic",
                    "match": [],
                    "thinking": null,
                    "cache_reuse": 256,
                    "extra_args": [],
                    "generation": null,
                    "effort_wire": {}
                }
            ],
            "family_defaults": { "force_moe": false, "default_cpu_moe": 34, "kv_quant": { "dense": "q8_0", "moe": null } }
        }"#;
        let existing: Families = serde_json::from_str(existing_json).unwrap();
        let merged = Families::merge_shipped(existing, Families::shipped());

        let idx = |id: &str| merged.families.iter().position(|f| f.id == id).unwrap();
        assert!(idx("kimi-k3") < idx("kimi"), "kimi-k3 must precede existing kimi");
        assert!(idx("glm-5.3") < idx("glm-5"), "glm-5.3 must precede existing glm-5");
        assert!(idx("glm-5.2") < idx("glm-5"), "glm-5.2 must precede existing glm-5");
        assert!(merged.by_id("qwen3.5").unwrap().architectures.iter().any(|a| a == "qwen35moe"));
        assert!(merged.by_id("kimi").unwrap().omit_cloud_samplers == Some(true));
        assert!(merged.moe_match.iter().any(|t| t == "gpt-oss"));
        assert!(merged.thinking_match.iter().any(|t| t == "glm-5"));
    }

    #[test]
    fn match_gguf_and_exact_patterns_respect_precedence_and_avoid_false_positives() {
        let fam = Families::shipped();

        // Renamed file still matches via GGUF header architecture.
        assert_eq!(fam.match_gguf(Some("qwen35"), "plain-model.gguf").id, "qwen3.5");
        assert_eq!(fam.match_gguf(Some("qwen35moe"), "renamed.gguf").id, "qwen3.5");
        assert_eq!(fam.match_gguf(Some("inkling2"), "renamed.gguf").id, "inkling");

        // Specific sub-families earlier in families.json beat shared broader architectures.
        assert_eq!(fam.match_gguf(Some("qwen3moe"), "qwen3-coder-30b-a3b.gguf").id, "qwen3-coder");
        assert_eq!(fam.match_gguf(Some("glm-dsa"), "glm-5.2-q4.gguf").id, "glm-5.2");
        assert_eq!(fam.match_gguf(Some("deepseek2"), "kimi-k2-thinking.gguf").id, "kimi");
        assert_eq!(fam.match_gguf(Some("deepseek2"), "deepseek-r1-q4.gguf").id, "deepseek-r1");

        // Exact-match `=o3` / `=o1` patterns match bare/namespaced/path forms without false positives.
        assert!(pattern_matches("=o3", &["o3"]));
        assert!(pattern_matches("=o3", &["openai/o3"]));
        assert!(pattern_matches("=o3", &[r"C:\Models\o3"]));
        assert!(!pattern_matches("=o3", &["audio3"]));
        assert!(!pattern_matches("=o3", &["pro3"]));
        assert!(!pattern_matches("=o3", &["My o3 test.gguf"]));
        assert!(!pattern_matches("", &["anything"]));
        assert!(!pattern_matches("=", &["anything"]));
        assert_eq!(fam.match_name("My o3 test.gguf").id, "generic");
    }
}
