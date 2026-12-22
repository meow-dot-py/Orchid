//! Skills (05-agent §15, decision 0045): folders in the shared Agent Skills
//! format (`<name>/SKILL.md`). Only a one-line catalog sits in the system
//! prompt; `load_skill` brings a body or one of its files in when needed. A
//! skill is text: it grants no permission and adds no tool.

use super::config::AppConfig;
use super::presets::parse_frontmatter;
use crate::library::SessionMeta;
use crate::permissions::PermissionLevel;
use crate::platform::paths::{user_home_dir, RuntimePaths};
use crate::tools::{find_tool_def, level_of};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const SKILL_FILE: &str = "SKILL.md";
/// Folders a linked project keeps its skills in.
const LINKED_DIRS: &[&str] = &[".agents/skills", ".claude/skills"];
/// Files listed after a skill's body.
const LIST_MAX: usize = 50;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// `profile`, `folder` (Also use skills from…) or `linked`.
    pub source: String,
    pub folder: PathBuf,
    pub on: bool,
    /// Comes with Orchid (its copy in `Profile/skills/`), and whether the
    /// user edited that copy.
    pub shipped: bool,
    pub edited: bool,
    /// The permission group it can't work without (`orchid-needs` under
    /// `metadata`): left out of a chat where that group is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// The tool call it isn't finished without (`orchid-finish` under
    /// `metadata`): a turn that typed the skill and never made it is reminded
    /// once, and the user is told (05 §15).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish: Option<String>,
    /// Fields Orchid reads and shows but does not act on.
    pub extra: BTreeMap<String, String>,
    pub warnings: Vec<String>,
}

/// A folder with a `SKILL.md` that could not be used, and why.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Skipped {
    pub folder: PathBuf,
    pub reason: String,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Found {
    pub skills: Vec<Skill>,
    pub skipped: Vec<Skipped>,
}

/// `~` and `%USERPROFILE%` at the start of a configured folder.
fn expand(path: &str) -> PathBuf {
    let p = path.trim();
    for prefix in ["~/", "~\\", "%USERPROFILE%/", "%USERPROFILE%\\"] {
        if let (Some(rest), Some(home)) = (p.strip_prefix(prefix), user_home_dir()) {
            return home.join(rest.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR));
        }
    }
    PathBuf::from(p)
}

/// Spec's name rule: 1–64 of `a-z 0-9 -`, no hyphen at either end, no `--`.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

fn yaml_text(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::String(s) => Some(s.trim().to_string()),
        serde_yaml::Value::Null => None,
        other => serde_yaml::to_string(other).ok().map(|s| s.trim().to_string()),
    }
}

/// Parse one skill folder (lenient, as the format asks).
pub fn read_skill(folder: &Path, source: &str) -> Result<Skill, String> {
    let raw = fs::read_to_string(folder.join(SKILL_FILE)).map_err(|e| format!("Can't read {SKILL_FILE}: {e}"))?;
    parse_skill(&raw, folder, source)
}

/// Parse a `SKILL.md` text as if it were in `folder`.
pub fn parse_skill(raw: &str, folder: &Path, source: &str) -> Result<Skill, String> {
    let (meta, _) = parse_frontmatter(raw.trim_start_matches('\u{feff}'))?;
    let field = |k: &str| meta.get(k).and_then(yaml_text).filter(|s| !s.is_empty());
    let folder_name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let description = field("description").ok_or("No description in the frontmatter")?;
    let mut warnings = Vec::new();
    let name = match field("name") {
        Some(n) => {
            if n != folder_name {
                warnings.push(format!("Its name, \"{n}\", differs from its folder's"));
            }
            if !valid_name(&n) {
                warnings.push("Names use lowercase letters, digits and single hyphens, up to 64".into());
            }
            n
        }
        None => {
            warnings.push("No name in the frontmatter: the folder's is used".into());
            folder_name
        }
    };
    if description.chars().count() > 1024 {
        warnings.push("Its description is over 1024 characters".into());
    }
    let mut extra = BTreeMap::new();
    for (k, v) in &meta {
        let Some(k) = k.as_str() else { continue };
        if k != "name" && k != "description" {
            if let Some(text) = yaml_text(v) {
                extra.insert(k.to_string(), text);
            }
        }
    }
    if extra.contains_key("allowed-tools") {
        warnings.push("allowed-tools is not used by Orchid: its own permissions apply".into());
    }
    let ours = |k: &str| meta.get("metadata").and_then(|m| m.get(k)).and_then(yaml_text).filter(|s| !s.is_empty());
    let (needs, finish) = (ours("orchid-needs"), ours("orchid-finish"));
    Ok(Skill { name, description, source: source.into(), folder: folder.to_path_buf(), on: true, shipped: false, edited: false, needs, finish, extra, warnings })
}

/// For a folder that is a shipped skill's copy: whether the user edited it.
/// Never on a portable Home, where nothing is copied or restored.
fn shipped_copy(paths: &RuntimePaths, folder: &Path) -> Option<bool> {
    let name = folder.strip_prefix(paths.skills_dir()).ok()?.to_str().filter(|_| !paths.portable)?;
    let prefix = format!("skills/{name}");
    let files = super::defaults::list(&prefix);
    let edited = |rel: &String| {
        let mine = rel.strip_prefix(&prefix).and_then(|r| fs::read_to_string(folder.join(r.trim_start_matches('/'))).ok());
        !mine.is_some_and(|text| super::presets::is_shipped_text(rel, &text))
    };
    (!files.is_empty()).then(|| files.iter().any(edited))
}

/// Skill folders under `root`: `<root>/<name>/SKILL.md`, and one level of
/// grouping folders below that.
fn folders_in(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(root) else { return };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for d in dirs {
        let hidden = d.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if d.join(SKILL_FILE).is_file() {
            out.push(d);
        } else if depth > 1 && !hidden {
            folders_in(&d, depth - 1, out);
        }
    }
}

/// Every skill this chat could use, on or off, plus those left out.
/// `session`: for the linked folder's skills.
pub fn find(paths: &RuntimePaths, cfg: &AppConfig, session: Option<&SessionMeta>) -> Found {
    let mut roots: Vec<(PathBuf, &str)> = vec![(paths.skills_dir(), "profile")];
    if !paths.portable {
        roots.extend(cfg.skills_from.iter().filter(|f| f.on).map(|f| (expand(&f.path), "folder")));
        if cfg.skills_in_linked_folder {
            if let Some(dir) = session.and_then(crate::library::workspace::linked_dir) {
                roots.extend(LINKED_DIRS.iter().map(|d| (dir.join(d), "linked")));
            }
        }
    }
    let mut found = Found::default();
    for (root, source) in roots {
        let mut folders = Vec::new();
        folders_in(&root, 2, &mut folders);
        for folder in folders {
            if found.skills.len() >= cfg.limits.skills_max {
                found.skipped.push(Skipped { folder, reason: format!("Over the limit of {} skills", cfg.limits.skills_max) });
                continue;
            }
            match read_skill(&folder, source) {
                Ok(mut s) => match found.skills.iter_mut().find(|x| x.name == s.name) {
                    // The user's own wins over a shipped one they didn't edit;
                    // a repository's must not (05 §15).
                    Some(first) if first.shipped && !first.edited && source != "linked" => {
                        s.on = first.on;
                        let yours = format!("Yours with the same name is used instead, from {}", s.folder.display());
                        let shipped = std::mem::replace(first, s);
                        found.skipped.push(Skipped { folder: shipped.folder, reason: yours });
                    }
                    Some(first) => found.skipped.push(Skipped { folder, reason: format!("A skill named \"{}\" comes first, from {}", s.name, first.folder.display()) }),
                    None => {
                        s.on = !cfg.skills_off.contains(&s.name);
                        if let Some(edited) = shipped_copy(paths, &s.folder) {
                            (s.shipped, s.edited) = (true, edited);
                        }
                        found.skills.push(s);
                    }
                },
                Err(reason) => found.skipped.push(Skipped { folder, reason }),
            }
        }
    }
    found
}

/// Whether `s` can work with this chat's permissions. Plan mode doesn't
/// count: the catalog must stay the same when it is switched (05 §2).
pub fn has_what_it_needs(paths: &RuntimePaths, s: &Skill, session: &SessionMeta) -> bool {
    s.needs.as_deref().is_none_or(|g| level_of(paths, session, g, false) != PermissionLevel::Off)
}

/// The skills a chat offers: switched on, able to work with its permissions,
/// and in its preset's list if it has one.
pub fn for_chat(paths: &RuntimePaths, cfg: &AppConfig, session: &SessionMeta) -> Vec<Skill> {
    let allowed = crate::profile::presets::load_preset(paths, &session.preset).ok().and_then(|p| p.skills);
    let mut skills: Vec<Skill> = find(paths, cfg, Some(session))
        .skills
        .into_iter()
        .filter(|s| s.on && has_what_it_needs(paths, s, session) && allowed.as_ref().is_none_or(|a| a.contains(&s.name)))
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// The system-prompt catalog (05 §2 item 2), or nothing without skills.
pub fn catalog(skills: &[Skill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let lines: Vec<String> = skills
        .iter()
        .map(|s| format!("- {}: {}", s.name, s.description.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    let intro = super::defaults::text("prompts/skills.md");
    Some(format!("{}\n<available_skills>\n{}\n</available_skills>", intro.trim(), lines.join("\n")))
}

/// Files in a skill's folder besides `SKILL.md`, one level of subfolders deep.
fn listing(folder: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let walk = |dir: &Path, prefix: &str, out: &mut Vec<String>| {
        let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
        let mut subdirs = Vec::new();
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (prefix.is_empty() && name == SKILL_FILE) {
                continue;
            }
            if e.path().is_dir() {
                subdirs.push(e.path());
            } else if out.len() < LIST_MAX {
                out.push(format!("{prefix}{name}"));
            }
        }
        subdirs
    };
    for sub in walk(folder, "", &mut out) {
        let prefix = format!("{}/", sub.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        walk(&sub, &prefix, &mut out);
    }
    out
}

/// A file inside a skill's folder, refusing `..` and links that lead out.
fn inside(folder: &Path, rel: &str) -> Result<PathBuf, String> {
    let clean = rel.trim().replace('\\', "/");
    if clean.is_empty() || clean.starts_with('/') || clean.contains(':') || clean.split('/').any(|p| p == "..") {
        return Err(format!("\"{rel}\" is not a path inside the skill's folder."));
    }
    let base = fs::canonicalize(folder).map_err(|e| e.to_string())?;
    let full = fs::canonicalize(folder.join(&clean)).map_err(|_| format!("The skill has no file \"{rel}\"."))?;
    if !full.starts_with(&base) {
        return Err(format!("\"{rel}\" leads outside the skill's folder."));
    }
    if !full.is_file() {
        return Err(format!("\"{rel}\" is a folder, not a file."));
    }
    Ok(full)
}

/// Did this chat already load `key` (name or name + file) since its last
/// compaction?
fn already_loaded(paths: &RuntimePaths, session: &SessionMeta, name: &str, file: Option<&str>) -> bool {
    let Ok(records) = crate::library::read_messages(paths, &session.id) else { return false };
    let from = session
        .compaction
        .through_message_id
        .as_deref()
        .and_then(|cut| records.iter().position(|r| r.id() == cut))
        .map_or(0, |i| i + 1);
    records[from..].iter().any(|r| match r {
        crate::library::MessageRecord::Assistant(a) => a.rounds.iter().flat_map(|r| &r.tool_calls).any(|c| {
            c.name == "load_skill"
                && c.status == crate::library::ToolStatus::Done
                && c.args["name"].as_str() == Some(name)
                && c.args.get("file").and_then(Value::as_str).filter(|f| !f.is_empty()) == file
                && !c.output.starts_with("Already loaded")
        }),
        _ => false,
    })
}

/// The `load_skill` tool.
pub fn load_skill_tool(paths: &RuntimePaths, session_id: &str, args: &Value) -> Result<String, String> {
    let cfg = super::config::load_config(paths).map_err(|e| e.to_string())?;
    let session = crate::library::get_meta(paths, session_id).map_err(|e| e.to_string())?;
    let name = args["name"].as_str().unwrap_or("").trim();
    let file = args.get("file").and_then(Value::as_str).map(str::trim).filter(|f| !f.is_empty());
    let skills = for_chat(paths, &cfg, &session);
    let Some(skill) = skills.iter().find(|s| s.name == name) else {
        if let Some(group) = find(paths, &cfg, Some(&session)).skills.iter().find(|s| s.name == name && s.on && !has_what_it_needs(paths, s, &session)).and_then(|s| s.needs.clone()) {
            return Err(format!("The skill \"{name}\" needs the permission \"{group}\", which is off in this chat."));
        }
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        return Err(format!("No skill \"{name}\" in this chat. Available: {}.", if names.is_empty() { "none".into() } else { names.join(", ") }));
    };
    if already_loaded(paths, &session, name, file) {
        return Ok(format!("Already loaded earlier in this chat: {}.", file.map_or(format!("skill {name}"), |f| format!("{name}/{f}"))));
    }
    let folder = skill.folder.display().to_string();
    match file {
        None => {
            let raw = fs::read_to_string(skill.folder.join(SKILL_FILE)).map_err(|e| e.to_string())?;
            let (_, body) = parse_frontmatter(raw.trim_start_matches('\u{feff}'))?;
            let files = listing(&skill.folder);
            let more = if files.is_empty() {
                String::new()
            } else {
                format!("\n\nOther files in this skill (read one with load_skill(name, file)):\n{}", files.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n"))
            };
            Ok(format!("<skill name=\"{name}\" folder=\"{folder}\">\n{}{more}\n</skill>", body.trim()))
        }
        Some(rel) => {
            let path = inside(&skill.folder, rel)?;
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            if bytes.iter().take(8192).any(|b| *b == 0) {
                return Err(format!("\"{rel}\" is not a text file. A script runs with run_command or run_python, by its path in {folder}."));
            }
            Ok(format!("<skill_file skill=\"{name}\" path=\"{rel}\" folder=\"{folder}\">\n{}\n</skill_file>", String::from_utf8_lossy(&bytes).trim_end()))
        }
    }
}

/// The real path of the file a `load_skill` call would read: its
/// `SKILL.md`, or the `file` it names.
pub fn file_asked_for(paths: &RuntimePaths, session: &SessionMeta, args: &Value) -> Option<PathBuf> {
    let cfg = super::config::load_config(paths).ok()?;
    let name = args["name"].as_str()?.trim();
    let file = args.get("file").and_then(Value::as_str).map(str::trim).filter(|f| !f.is_empty()).unwrap_or(SKILL_FILE);
    let skill = for_chat(paths, &cfg, session).into_iter().find(|s| s.name == name)?;
    inside(&skill.folder, file).ok()
}

fn loaded_note(name: &str) -> String {
    format!("[Skill {name} is loaded above in this chat.]")
}

/// What goes after the message of a user who typed `/name`, once its block
/// is in `inline`. After, not before: small models act on what they read
/// last, and took the skill for background (live runs, Phase 8.4).
pub fn mention_reminder(mentions: &[String], inline: &str) -> Option<String> {
    let given = |name: &&str| inline.contains(&format!("<skill name=\"{name}\"")) || inline.contains(&loaded_note(name));
    let name = mentions.iter().filter_map(|m| m.strip_prefix("skill:")).rfind(given)?;
    Some(super::defaults::text("prompts/skill-mention.md").trim().replace("{name}", name))
}

/// The typed skill of these mentions that names a call it must end with:
/// `(skill, tool)`.
pub fn typed_finish(paths: &RuntimePaths, session: &SessionMeta, mentions: &[String]) -> Option<(String, String)> {
    let name = mentions.iter().rev().find_map(|m| m.strip_prefix("skill:"))?;
    let cfg = super::config::load_config(paths).ok()?;
    let skill = for_chat(paths, &cfg, session).into_iter().find(|s| s.name == name)?;
    skill.finish.filter(|t| find_tool_def(paths, t).is_some()).map(|tool| (skill.name, tool))
}

/// The body to inline for a `skill:<name>` mention (`/name` in the composer).
pub fn mention_block(paths: &RuntimePaths, session_id: &str, name: &str) -> Result<String, String> {
    load_skill_tool(paths, session_id, &serde_json::json!({ "name": name }))
        .map(|text| if text.starts_with("Already loaded") { loaded_note(name) } else { text })
}

/// Skills a chat loaded in `records` (for the compaction summary).
pub fn loaded_in(records: &[crate::library::MessageRecord]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for r in records {
        if let crate::library::MessageRecord::Assistant(a) = r {
            for c in a.rounds.iter().flat_map(|r| &r.tool_calls) {
                if c.name == "load_skill" && c.status == crate::library::ToolStatus::Done {
                    if let Some(n) = c.args["name"].as_str().filter(|n| !names.iter().any(|x| x == n)) {
                        names.push(n.to_string());
                    }
                }
            }
        }
        if let crate::library::MessageRecord::User(u) = r {
            for n in u.mentions.iter().filter_map(|m| m.strip_prefix("skill:")) {
                if !names.iter().any(|x| x == n) {
                    names.push(n.to_string());
                }
            }
        }
    }
    names
}

/// A new skill's `SKILL.md`, from the shipped template.
pub fn template(name: &str) -> String {
    super::defaults::text("skill-template.md").replace("{name}", name)
}
