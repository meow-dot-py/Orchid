use crate::permissions::{PermissionLevel, PermissionMap};
use crate::platform::paths::{write_text_atomic, RuntimePaths};
use crate::profile::config::load_config;
use crate::profile::defaults::{self, field_defaults_value, section};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_yaml::Value as YamlValue;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PresetData {
    pub name: String,
    pub label: String,
    pub temperature: f64,
    pub min_p: f64,
    pub top_p: f64,
    pub top_k: i64,
    pub presence_penalty: f64,
    pub max_tokens: u32,
    pub permissions: PermissionMap,
    /// `skills:` in the frontmatter narrows a chat's skills (05 §15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    pub body: String,
    pub raw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandData {
    pub name: String,
    pub description: String,
    pub template: String,
}

fn validate_safe_name(name: &str) -> Result<(), String> {
    let re = Regex::new(r"^[a-zA-Z0-9_-]{1,64}$").unwrap();
    if !re.is_match(name) {
        return Err(format!("Invalid preset name: {name:?}"));
    }
    Ok(())
}

pub fn parse_frontmatter(raw: &str) -> Result<(serde_yaml::Mapping, String), String> {
    let text = raw.replace("\r\n", "\n");
    if let Some(after_open) = text.strip_prefix("---\n") {
        if let Some(end_idx) = after_open.find("\n---\n") {
            let yaml_part = &after_open[..end_idx];
            let body = after_open[end_idx + 5..].trim().to_string();
            let parsed: YamlValue = if yaml_part.trim().is_empty() {
                YamlValue::Mapping(serde_yaml::Mapping::new())
            } else {
                serde_yaml::from_str(yaml_part)
                    .map_err(|e| format!("Invalid frontmatter YAML: {e}"))?
            };
            match parsed {
                YamlValue::Null => Ok((serde_yaml::Mapping::new(), body)),
                YamlValue::Mapping(map) => Ok((map, body)),
                _ => Err("Preset frontmatter must be a mapping".to_string()),
            }
        } else if let Some(stripped) = after_open.strip_suffix("\n---") {
            let parsed: YamlValue = if stripped.trim().is_empty() {
                YamlValue::Mapping(serde_yaml::Mapping::new())
            } else {
                serde_yaml::from_str(stripped)
                    .map_err(|e| format!("Invalid frontmatter YAML: {e}"))?
            };
            match parsed {
                YamlValue::Null => Ok((serde_yaml::Mapping::new(), String::new())),
                YamlValue::Mapping(map) => Ok((map, String::new())),
                _ => Err("Preset frontmatter must be a mapping".to_string()),
            }
        } else {
            Err("Missing closing frontmatter delimiter".to_string())
        }
    } else {
        Ok((serde_yaml::Mapping::new(), text.trim().to_string()))
    }
}

pub fn dump_frontmatter(meta: &serde_yaml::Mapping, body: &str) -> Result<String, String> {
    let yaml_str = serde_yaml::to_string(&YamlValue::Mapping(meta.clone()))
        .map_err(|e| format!("Failed to serialize frontmatter: {e}"))?;
    let yaml_trimmed = yaml_str.trim();
    Ok(format!("---\n{yaml_trimmed}\n---\n\n{}\n", body.trim()))
}

/// Shipped files copied into the profile when missing (embedded path ->
/// profile-relative target). The user's copy always wins afterwards.
fn seed_targets(paths: &RuntimePaths) -> Vec<(String, std::path::PathBuf)> {
    let mut out = vec![
        ("instructions.md".to_string(), paths.instructions_md_path()),
        ("about-me.md".to_string(), paths.about_me_md_path()),
        ("flavor.json".to_string(), paths.flavor_json_path()),
        ("families.json".to_string(), paths.families_json_path()),
    ];
    for rel in ["presets", "commands", "skills"].into_iter().flat_map(defaults::list) {
        let target = paths.profile_dir().join(&rel);
        out.push((rel, target));
    }
    out
}

pub fn ensure_defaults_seeded(paths: &RuntimePaths) -> io::Result<()> {
    if paths.portable {
        // In portable mode, profile_dir may live on read-only media.
        return Ok(());
    }
    fs::create_dir_all(paths.profile_dir())?;
    fs::create_dir_all(paths.presets_dir())?;
    fs::create_dir_all(paths.commands_dir())?;
    for (rel, target) in seed_targets(paths) {
        if !target.exists() {
            write_text_atomic(&target, &defaults::text(&rel))?;
        }
    }
    Ok(())
}

/// SHA-256 with line endings as LF, as listed in `shipped-files.json`.
fn text_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.replace("\r\n", "\n").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The files copied into the profile, with the hash of today's version and
/// every version ever shipped.
pub fn shipped_file_hashes(paths: &RuntimePaths) -> Vec<(String, String, Vec<String>)> {
    let known: serde_json::Value = serde_json::from_str(&defaults::text("shipped-files.json")).expect("defaults/shipped-files.json is valid JSON");
    seed_targets(paths)
        .into_iter()
        .map(|(rel, _)| {
            let now = text_hash(&defaults::text(&rel));
            let past = known[&rel].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(str::to_string)).collect();
            (rel, now, past)
        })
        .collect()
}

/// Whether `text` is a version of the shipped file `rel`, today's or an
/// earlier one: nobody edited it.
pub fn is_shipped_text(rel: &str, text: &str) -> bool {
    static KNOWN: OnceLock<serde_json::Value> = OnceLock::new();
    let known = KNOWN.get_or_init(|| serde_json::from_str(&defaults::text("shipped-files.json")).expect("defaults/shipped-files.json is valid JSON"));
    let hash = text_hash(text);
    known[rel].as_array().into_iter().flatten().any(|h| h == hash.as_str())
}

/// At startup: a copy nobody edited follows the shipped file; an edited one
/// is never touched (03-storage §2.1, decision 0044).
pub fn refresh_unedited_copies(paths: &RuntimePaths) -> io::Result<()> {
    if paths.portable {
        return Ok(());
    }
    for ((rel, target), (_, now, past)) in seed_targets(paths).into_iter().zip(shipped_file_hashes(paths)) {
        let Ok(text) = fs::read_to_string(&target) else { continue };
        let hash = text_hash(&text);
        if hash != now && past.contains(&hash) {
            write_text_atomic(&target, &defaults::text(&rel))?;
        }
    }
    Ok(())
}

fn stem_of(rel: &str) -> String {
    std::path::Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

/// Shipped presets, parsed (fallback when the profile has none).
fn shipped_presets() -> Vec<PresetData> {
    defaults::list("presets")
        .into_iter()
        .filter_map(|rel| parse_preset(&stem_of(&rel), &defaults::text(&rel)).ok())
        .collect()
}

fn command_from_raw(name: String, raw: &str) -> Option<CommandData> {
    let (meta, body) = parse_frontmatter(raw).ok()?;
    let description = meta
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("Prompt template")
        .to_string();
    Some(CommandData {
        name,
        description,
        template: body,
    })
}

pub fn load_instructions(paths: &RuntimePaths) -> io::Result<String> {
    let _ = ensure_defaults_seeded(paths);
    let p = paths.instructions_md_path();
    if p.exists() {
        fs::read_to_string(p)
    } else {
        Ok(defaults::text("instructions.md"))
    }
}

pub fn save_instructions(paths: &RuntimePaths, content: &str) -> io::Result<String> {
    let _ = ensure_defaults_seeded(paths);
    write_text_atomic(&paths.instructions_md_path(), content)?;
    Ok(content.to_string())
}

pub fn load_about_me(paths: &RuntimePaths) -> io::Result<String> {
    let _ = ensure_defaults_seeded(paths);
    let p = paths.about_me_md_path();
    if p.exists() {
        fs::read_to_string(p)
    } else {
        Ok(defaults::text("about-me.md"))
    }
}

pub fn save_about_me(paths: &RuntimePaths, content: &str) -> io::Result<String> {
    let _ = ensure_defaults_seeded(paths);
    write_text_atomic(&paths.about_me_md_path(), content)?;
    Ok(content.to_string())
}

fn yaml_to_f64(val: Option<&YamlValue>, default: f64, field: &str) -> Result<f64, String> {
    match val {
        None | Some(YamlValue::Null) => Ok(default),
        Some(YamlValue::Number(n)) => n
            .as_f64()
            .ok_or_else(|| format!("Invalid float for {field}")),
        Some(YamlValue::String(s)) => s
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("Invalid float for {field}")),
        _ => Err(format!("Expected number for {field}")),
    }
}

fn yaml_to_i64(val: Option<&YamlValue>, default: i64, field: &str) -> Result<i64, String> {
    match val {
        None | Some(YamlValue::Null) => Ok(default),
        Some(YamlValue::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .ok_or_else(|| format!("Invalid integer for {field}")),
        Some(YamlValue::String(s)) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("Invalid integer for {field}")),
        _ => Err(format!("Expected integer for {field}")),
    }
}

/// Defaults for sampler keys a preset's frontmatter omits
/// (`defaults/field-defaults.json` -> `preset_sampler_defaults`). Preset
/// samplers are removed in roadmap Phase 4.
#[derive(Deserialize)]
struct PresetSamplerDefaults {
    temperature: f64,
    min_p: f64,
    top_p: f64,
    top_k: i64,
    presence_penalty: f64,
    max_tokens: i64,
}

fn preset_sampler_defaults() -> &'static PresetSamplerDefaults {
    static D: OnceLock<PresetSamplerDefaults> = OnceLock::new();
    D.get_or_init(|| section(field_defaults_value(), "preset_sampler_defaults"))
}

pub fn parse_preset(name: &str, raw: &str) -> Result<PresetData, String> {
    let (meta, body) =
        parse_frontmatter(raw).map_err(|e| format!("Invalid frontmatter in {name}: {e}"))?;
    let label = match meta.get("label") {
        Some(YamlValue::String(s)) => s.clone(),
        Some(other) if !other.is_null() => serde_yaml::to_string(other)
            .unwrap_or_else(|_| name.to_string())
            .trim()
            .to_string(),
        _ => name.to_string(),
    };

    let d = preset_sampler_defaults();
    let temperature = yaml_to_f64(meta.get("temperature"), d.temperature, "temperature")?;
    let min_p = yaml_to_f64(meta.get("min_p"), d.min_p, "min_p")?;
    let top_p = yaml_to_f64(meta.get("top_p"), d.top_p, "top_p")?;
    let top_k = yaml_to_i64(meta.get("top_k"), d.top_k, "top_k")?;
    let presence_penalty =
        yaml_to_f64(meta.get("presence_penalty"), d.presence_penalty, "presence_penalty")?;
    let max_tokens_raw = yaml_to_i64(meta.get("max_tokens"), d.max_tokens, "max_tokens")?;
    if max_tokens_raw < 1 {
        return Err("max_tokens must be positive".to_string());
    }

    let mut permissions = BTreeMap::new();
    match meta.get("permissions") {
        None | Some(YamlValue::Null) => {}
        Some(YamlValue::Mapping(pm)) => {
            for (k, v) in pm {
                let ks = k.as_str().map(str::to_string).unwrap_or_else(|| {
                    serde_yaml::to_string(k)
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                });
                let vs = v.as_str().map(str::to_string).unwrap_or_else(|| {
                    serde_yaml::to_string(v)
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                });
                permissions.insert(ks, PermissionLevel::from(vs));
            }
        }
        _ => return Err("permissions must be a mapping".to_string()),
    }

    Ok(PresetData {
        name: name.to_string(),
        label,
        temperature,
        min_p,
        top_p,
        top_k,
        presence_penalty,
        max_tokens: max_tokens_raw as u32,
        permissions,
        skills: match meta.get("skills") {
            Some(YamlValue::Sequence(list)) => Some(list.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).collect()),
            _ => None,
        },
        body,
        raw: raw.to_string(),
    })
}

pub fn load_preset(paths: &RuntimePaths, name: &str) -> Result<PresetData, String> {
    let _ = ensure_defaults_seeded(paths);
    validate_safe_name(name)?;
    let mut target_name = name.to_string();
    let mut path = paths.presets_dir().join(format!("{name}.md"));
    if !path.exists() {
        let default_name = load_config(paths)
            .map(|c| c.session_defaults.preset)
            .unwrap_or_default();
        let fallback = paths.presets_dir().join(format!("{default_name}.md"));
        if fallback.exists() {
            path = fallback;
            target_name = default_name;
        } else {
            let shipped = shipped_presets();
            return shipped
                .iter()
                .find(|p| p.name == name)
                .or_else(|| shipped.iter().find(|p| p.name == default_name))
                .or_else(|| shipped.first())
                .cloned()
                .ok_or_else(|| "No presets available".to_string());
        }
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Cannot read preset {target_name}: {e}"))?;
    parse_preset(&target_name, &raw)
}

pub fn save_preset_raw(paths: &RuntimePaths, name: &str, raw: &str) -> Result<PresetData, String> {
    let _ = ensure_defaults_seeded(paths);
    validate_safe_name(name)?;
    let parsed = parse_preset(name, raw)?;
    let p = paths.presets_dir().join(format!("{name}.md"));
    write_text_atomic(&p, raw).map_err(|e| format!("Failed saving preset {name}: {e}"))?;
    Ok(parsed)
}

pub fn list_presets(paths: &RuntimePaths, errors: &mut Vec<String>) -> Vec<PresetData> {
    let _ = ensure_defaults_seeded(paths);
    let dir = paths.presets_dir();
    let mut out = Vec::new();
    if !dir.exists() {
        return shipped_presets();
    }

    let mut files: Vec<_> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort();

    for p in files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("preset")
            .to_string();
        let file_name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("preset.md")
            .to_string();
        match fs::read_to_string(&p)
            .map_err(|e| e.to_string())
            .and_then(|raw| parse_preset(&stem, &raw))
        {
            Ok(preset) => out.push(preset),
            Err(exc) => errors.push(format!("{file_name}: {exc}")),
        }
    }
    out
}

pub fn list_commands(paths: &RuntimePaths) -> Vec<CommandData> {
    let _ = ensure_defaults_seeded(paths);
    let dir = paths.commands_dir();
    if !dir.exists() {
        return defaults::list("commands")
            .into_iter()
            .filter_map(|rel| command_from_raw(stem_of(&rel), &defaults::text(&rel)))
            .collect();
    }
    let mut files: Vec<_> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort();

    let mut out = Vec::new();
    for p in files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("cmd")
            .to_string();
        if let Some(cmd) = fs::read_to_string(&p)
            .ok()
            .and_then(|raw| command_from_raw(stem.clone(), &raw))
        {
            out.push(cmd);
        }
    }
    out
}

pub fn load_flavor(paths: &RuntimePaths) -> serde_json::Value {
    let _ = ensure_defaults_seeded(paths);
    if let Ok(raw) = fs::read_to_string(paths.flavor_json_path()) {
        if let Ok(val) = serde_json::from_str(&raw) {
            return val;
        }
    }
    serde_json::from_str(&defaults::text("flavor.json")).expect("defaults/flavor.json is valid JSON")
}
