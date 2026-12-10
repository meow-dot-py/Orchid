//! GGUF folder scanner: pairs weights with mmproj projectors and seeds model profiles.

use super::models::{default_ctx, default_mmproj_delta, ModelKind, ModelProfile};
use crate::profile::families::load_families;
use crate::platform::paths::{to_slash_string, RuntimePaths};
use regex::Regex;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn slugify(name: &str) -> String {
    let non_alnum = Regex::new(r"[^a-z0-9]+").unwrap();
    let lower = name.to_lowercase();
    let slug = non_alnum.replace_all(&lower, "-");
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "model".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub(crate) fn prettify_label(stem: &str) -> String {
    let re = Regex::new(r"(?i)-(UD-)?(I?Q\d_[A-Za-z0-9_]+|F16|BF16)$").unwrap();
    let cleaned = re.replace(stem, "");
    let replaced = cleaned.replace(['-', '_'], " ");
    let trimmed = replaced.trim();
    if trimmed.is_empty() {
        stem.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn collect_ggufs(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_ggufs(&path, out)?;
        } else if path.is_file() {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if ext.eq_ignore_ascii_case("gguf") {
                    out.push(path);
                }
            }
        }
    }
    Ok(())
}

pub fn scan_models_dir(paths: &RuntimePaths, directory: &str) -> io::Result<Vec<ModelProfile>> {
    let trimmed = directory.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Models directory does not exist: ",
        ));
    }
    let root = paths.resolve_project_path(trimmed);
    if !root.exists() || !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Models directory does not exist: {directory}"),
        ));
    }

    let families = load_families(paths);
    // The model file's own header (04-inference §3.2) beats file-name guesses.
    let bounds = crate::inference::gguf::bounds(&super::load_config(paths).unwrap_or_default());
    let header = |p: &Path| crate::inference::gguf::read_cached(p, bounds).ok();
    let mut all_ggufs = Vec::new();
    collect_ggufs(&root, &mut all_ggufs)?;
    all_ggufs.sort();

    let shard_re = Regex::new(r"-(\d{5})-of-\d{5}\.gguf$").unwrap();
    let split_re = Regex::new(r"[-_.]").unwrap();

    let mut mmprojs: Vec<PathBuf> = Vec::new();
    let mut weights: Vec<PathBuf> = Vec::new();

    for p in all_ggufs {
        let low = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        if let Some(caps) = shard_re.captures(&low) {
            if &caps[1] != "00001" {
                continue;
            }
        }
        if low.contains("mmproj") || header(&p).is_some_and(|h| h.architecture == "clip") {
            mmprojs.push(p);
        } else {
            weights.push(p);
        }
    }

    let mut profiles = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mmproj_stop: HashSet<&str> = ["mmproj", "f16", "bf16", "q8", "0"].into_iter().collect();

    for w in weights {
        let low = w
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        let stem = w.file_stem().and_then(|s| s.to_str()).unwrap_or("model");

        let head = header(&w);
        let family = head
            .as_ref()
            .and_then(|h| families.match_arch(&h.architecture))
            .unwrap_or_else(|| families.match_name(&low));
        let is_moe = match &head {
            Some(h) => h.experts > 0,
            None => families.is_moe(family, &low),
        };
        let supports_thinking = head.as_ref().is_some_and(|h| h.thinking_template) || families.supports_thinking(family, &low);
        let ctx = match head.as_ref().and_then(|h| h.native_ctx) {
            Some(n) if n > 0 => default_ctx().min(n.min(u32::MAX as u64) as u32),
            _ => default_ctx(),
        };

        let w_lower_stem = stem.to_lowercase();
        let w_tokens: HashSet<&str> = split_re.split(&w_lower_stem).collect();

        let mut matched_mmproj: Option<String> = None;
        let mut best_score = 0usize;
        for mm in &mmprojs {
            let mut score = if mm.parent() == w.parent() { 2 } else { 0 };
            let mm_stem = mm
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            let mm_tokens: HashSet<&str> = split_re
                .split(&mm_stem)
                .filter(|t| !mmproj_stop.contains(t))
                .collect();
            score += w_tokens.intersection(&mm_tokens).count();
            if score > best_score && score >= 2 {
                best_score = score;
                matched_mmproj = Some(to_slash_string(mm));
            }
        }

        let base_id = slugify(stem);
        let mut model_id = base_id.clone();
        let mut idx = 2usize;
        while seen_ids.contains(&model_id) {
            let prefix: String = base_id.chars().take(58).collect();
            model_id = format!("{prefix}-{idx}");
            idx += 1;
        }
        seen_ids.insert(model_id.clone());

        profiles.push(ModelProfile {
            id: model_id,
            label: prettify_label(stem),
            model_type: if is_moe {
                ModelKind::Moe
            } else {
                ModelKind::Dense
            },
            gguf_path: to_slash_string(&w),
            mmproj_path: matched_mmproj,
            default_ctx: ctx,
            default_cpu_moe: is_moe.then(|| families.default_cpu_moe(family)),
            mmproj_cpu_moe_delta: default_mmproj_delta(),
            kv_quant: families.kv_quant(family, is_moe),
            supports_thinking,
            cache_reuse: family.cache_reuse,
            extra_args: family.extra_args.clone(),
            samplers_thinking: family.generation.as_ref().map(|g| g.thinking.clone()),
            samplers_instruct: family.generation.as_ref().map(|g| g.instruct.clone()),
            family: Some(family.id.clone()),
            ..ModelProfile::default()
        });
    }

    Ok(profiles)
}
