//! Skills (05-agent §15, decision 0045): finding, checking and reading skills
//! in the Agent Skills format. The turn-level gates are in api_v2.

use orchid::library::{create_session, update_meta, NewSession};
use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{load_config, save_config, AppConfig, SkillFolder};
use orchid::profile::presets::{ensure_defaults_seeded, refresh_unedited_copies};
use orchid::profile::skills::{catalog, find, for_chat, load_skill_tool};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn skill(root: &Path, folder: &str, front: &str, body: &str) {
    fs::create_dir_all(root.join(folder)).unwrap();
    fs::write(root.join(folder).join("SKILL.md"), format!("---\n{front}\n---\n\n{body}\n")).unwrap();
}

fn home() -> (TempDir, RuntimePaths) {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    (tmp, paths)
}

#[test]
fn skills_are_found_checked_and_listed() {
    let (tmp, paths) = home();
    let mine = paths.skills_dir();
    skill(&mine, "advisor", "name: advisor\ndescription: >-\n  Ask a sibling agent for a\n  second opinion.", "Ask the user first.");
    skill(&mine, "broken", "name: broken\ndescription: [unclosed", "x");
    skill(&mine, "no-desc", "name: no-desc", "x");
    skill(&mine, "Odd_Folder", "name: renamed\ndescription: Name differs from its folder.\nallowed-tools: Bash(git:*) Read\nlicense: MIT", "x");
    let other = tmp.path().join("other");
    skill(&other, "advisor", "name: advisor\ndescription: The other advisor.", "Not this one.");
    skill(&other.join("group"), "nested", "name: nested\ndescription: One level of grouping folders.", "x");

    let mut cfg = load_config(&paths).unwrap();
    cfg.skills_from = vec![SkillFolder { path: other.to_string_lossy().into(), on: true }];
    save_config(&paths, cfg.clone()).unwrap();
    let f = find(&paths, &cfg, None);
    let names: Vec<&str> = f.skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["renamed", "advisor", "nested"], "{f:?}");
    assert_eq!(f.skills[1].description, "Ask a sibling agent for a second opinion.");
    assert_eq!(f.skills[1].source, "profile", "the Profile wins a name clash");
    let warned = &f.skills[0].warnings;
    assert!(warned.iter().any(|w| w.contains("differs from its folder")) && warned.iter().any(|w| w.contains("allowed-tools")), "{warned:?}");
    assert_eq!(f.skills[0].extra["license"], "MIT");
    let reasons: Vec<String> = f.skipped.iter().map(|s| format!("{} {}", s.folder.display(), s.reason)).collect();
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("broken") && r.contains("YAML")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("no-desc") && r.contains("description")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("comes first")), "{reasons:?}");

    // Off, a preset's list and no skills at all.
    let s = create_session(&paths, NewSession { title: Some("s"), preset: "general", model_id: None, ctx: None }).unwrap();
    cfg.skills_off = vec!["nested".into()];
    save_config(&paths, cfg.clone()).unwrap();
    let text = catalog(&for_chat(&paths, &cfg, &s)).unwrap();
    assert!(text.contains("<available_skills>\n- advisor: Ask a sibling agent") && text.contains("- renamed:") && !text.contains("nested"), "{text}");
    fs::write(paths.presets_dir().join("narrow.md"), "---\nlabel: Narrow\nskills: [advisor]\n---\nBody").unwrap();
    let narrow = update_meta(&paths, &s.id, &json!({ "preset": "narrow" })).unwrap();
    let only: Vec<String> = for_chat(&paths, &cfg, &narrow).into_iter().map(|s| s.name).collect();
    assert_eq!(only, ["advisor"]);
    cfg.skills_from.clear();
    cfg.skills_off = vec!["advisor".into(), "renamed".into(), "review-loop".into()];
    assert!(catalog(&for_chat(&paths, &cfg, &s)).is_none(), "no skills, no catalog");
}

#[test]
fn load_skill_reads_inside_the_folder_only() {
    let (tmp, paths) = home();
    let root = paths.skills_dir();
    skill(&root, "guide", "name: guide\ndescription: A guide.", "Read references/more.md when needed.");
    fs::create_dir_all(root.join("guide/references")).unwrap();
    fs::write(root.join("guide/references/more.md"), "More detail.").unwrap();
    fs::create_dir_all(root.join("guide/scripts")).unwrap();
    fs::write(root.join("guide/scripts/tool.bin"), [0u8, 1, 2, 3]).unwrap();
    fs::write(tmp.path().join("secret.txt"), "outside").unwrap();
    let s = create_session(&paths, NewSession { title: Some("s"), preset: "general", model_id: None, ctx: None }).unwrap();

    let body = load_skill_tool(&paths, &s.id, &json!({ "name": "guide" })).unwrap();
    assert!(body.starts_with("<skill name=\"guide\" folder=\"") && body.contains("Read references/more.md"), "{body}");
    assert!(body.contains("- references/more.md") && body.contains("- scripts/tool.bin"), "{body}");
    let more = load_skill_tool(&paths, &s.id, &json!({ "name": "guide", "file": "references/more.md" })).unwrap();
    assert!(more.contains("More detail."), "{more}");
    for bad in ["../../secret.txt", "references/../../secret.txt", "C:/Windows/win.ini", "/etc/passwd", "references"] {
        assert!(load_skill_tool(&paths, &s.id, &json!({ "name": "guide", "file": bad })).is_err(), "{bad}");
    }
    let bin = load_skill_tool(&paths, &s.id, &json!({ "name": "guide", "file": "scripts/tool.bin" })).unwrap_err();
    assert!(bin.contains("not a text file") && bin.contains("run_command"), "{bin}");
    let none = load_skill_tool(&paths, &s.id, &json!({ "name": "nope" })).unwrap_err();
    assert!(none.contains("Available: guide"), "{none}");
}

#[test]
fn linked_folder_skills_only_with_the_switch() {
    let (tmp, paths) = home();
    let repo = tmp.path().join("repo");
    skill(&repo.join(".agents/skills"), "repo-skill", "name: repo-skill\ndescription: From the repository.", "x");
    let s = create_session(&paths, NewSession { title: Some("s"), preset: "general", model_id: None, ctx: None }).unwrap();
    let s = update_meta(&paths, &s.id, &json!({ "workspace": { "linked_folder": repo.to_string_lossy() } })).unwrap();
    let mut cfg = load_config(&paths).unwrap();
    cfg.skills_off = vec!["review-loop".into()];
    assert!(for_chat(&paths, &cfg, &s).is_empty(), "off by default");
    cfg.skills_in_linked_folder = true;
    let got = for_chat(&paths, &cfg, &s);
    assert_eq!((got[0].name.as_str(), got[0].source.as_str()), ("repo-skill", "linked"));
}

/// Skills that come with Orchid (decision 0048): copied like presets; the
/// user's own of the same name wins over an unedited copy, a repository's
/// never does.
#[test]
fn shipped_skills_are_copied_and_give_way() {
    let (tmp, paths) = home();
    ensure_defaults_seeded(&paths).unwrap();
    let copy = paths.skills_dir().join("review-loop/SKILL.md");
    let shipped = fs::read_to_string(&copy).unwrap();
    let (other, repo) = (tmp.path().join("other"), tmp.path().join("repo"));
    for (root, text) in [(&other, "Mine."), (&repo.join(".agents/skills"), "Theirs.")] {
        skill(root, "review-loop", &format!("name: review-loop\ndescription: {text}"), "x");
    }
    let s = create_session(&paths, NewSession { title: Some("s"), preset: "general", model_id: None, ctx: None }).unwrap();
    let s = update_meta(&paths, &s.id, &json!({ "workspace": { "linked_folder": repo.to_string_lossy() } })).unwrap();
    let mut cfg = load_config(&paths).unwrap();
    cfg.skills_in_linked_folder = true;
    let source = |cfg: &AppConfig| {
        let f = find(&paths, cfg, Some(&s));
        let one = f.skills.iter().find(|s| s.name == "review-loop").unwrap().clone();
        assert_eq!(f.skills.iter().filter(|s| s.name == "review-loop").count(), 1);
        (one.source, one.shipped, one.edited)
    };
    assert_eq!(source(&cfg), ("profile".into(), true, false), "a repository can't replace it");
    cfg.skills_from = vec![SkillFolder { path: other.to_string_lossy().into(), on: true }];
    assert_eq!(source(&cfg), ("folder".into(), false, false), "the user's own wins");
    // Line endings aren't an edit; text is, and then the copy is theirs.
    fs::write(&copy, shipped.replace('\n', "\r\n")).unwrap();
    assert_eq!(source(&cfg).0, "folder");
    fs::write(&copy, format!("{shipped}\nMore.")).unwrap();
    assert_eq!(source(&cfg), ("profile".into(), true, true));
    refresh_unedited_copies(&paths).unwrap();
    ensure_defaults_seeded(&paths).unwrap();
    assert!(fs::read_to_string(&copy).unwrap().ends_with("More."), "an edited copy stays");

    // Another folder inside Profile/skills, found after it, wins too.
    fs::write(&copy, &shipped).unwrap();
    cfg.skills_from.clear();
    skill(&paths.skills_dir(), "z-mine", "name: review-loop\ndescription: Mine.", "x");
    assert_eq!(source(&cfg), ("profile".into(), false, false));

    // Hidden where it can't work; Plan mode changes nothing.
    fs::remove_dir_all(paths.skills_dir().join("z-mine")).unwrap();
    for (agents, plan, offered) in [("off", false, false), ("ask", false, true), ("ask", true, true)] {
        let s = update_meta(&paths, &s.id, &json!({ "permissions": { "agents": agents }, "plan_mode": plan })).unwrap();
        assert_eq!(for_chat(&paths, &cfg, &s).iter().any(|s| s.name == "review-loop"), offered, "{agents} {plan}");
    }
    let off = update_meta(&paths, &s.id, &json!({ "permissions": { "agents": "off" } })).unwrap();
    let why = load_skill_tool(&paths, &off.id, &json!({ "name": "review-loop" })).unwrap_err();
    assert!(why.contains("needs the permission \"agents\""), "{why}");
}

#[test]
fn nothing_is_copied_on_a_portable_home() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), true);
    paths.ensure_dirs().unwrap();
    ensure_defaults_seeded(&paths).unwrap();
    assert!(!paths.skills_dir().join("review-loop").exists());
}
