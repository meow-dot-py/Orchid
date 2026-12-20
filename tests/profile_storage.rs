//! The Profile keeps only what the user changed (03-storage §2.1, decision
//! 0044): `config.json` holds differences, old complete files are cleaned up
//! once, and copies nobody edited follow the shipped files.

use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::{load_config, save_config, tidy_config, AppConfig};
use orchid::profile::defaults::{self, merge_json};
use orchid::profile::presets::{ensure_defaults_seeded, refresh_unedited_copies};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

/// Complete files as earlier builds wrote them.
const BEFORE_7_12: &str = include_str!("fixtures/config-complete-7.11.json");
const FROM_7_12: &str = include_str!("fixtures/config-complete-7.12.json");
const FIRST_FAMILIES: &str = include_str!("fixtures/families-first.json");

fn home(portable: bool) -> (TempDir, RuntimePaths) {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), portable);
    paths.ensure_dirs().unwrap();
    fs::create_dir_all(paths.profile_dir()).unwrap();
    (tmp, paths)
}

fn on_disk(paths: &RuntimePaths) -> Value {
    serde_json::from_str(&fs::read_to_string(paths.config_path()).unwrap()).unwrap()
}

fn old_file(shipped: &str, mine: &Value) -> Value {
    let mut v: Value = serde_json::from_str(shipped).unwrap();
    merge_json(&mut v, mine.clone());
    v
}

#[test]
fn only_changed_settings_are_written() {
    let (_t, paths) = home(false);
    // Nothing changed: no file, also after a save that changes nothing.
    let cfg = load_config(&paths).unwrap();
    tidy_config(&paths).unwrap();
    save_config(&paths, cfg.clone()).unwrap();
    assert!(!paths.config_path().exists());

    // One change, saved as the UI does (everything sent): one setting on disk.
    let mut cfg = load_config(&paths).unwrap();
    cfg.limits.max_tool_rounds = 36;
    cfg.next_step_cues = vec!["Next: ".into()];
    save_config(&paths, cfg).unwrap();
    assert_eq!(on_disk(&paths), json!({ "format": 2, "limits": { "max_tool_rounds": 36 }, "next_step_cues": ["Next: "] }));
    let cfg = load_config(&paths).unwrap();
    assert_eq!(cfg.limits.max_tool_rounds, 36);
    assert_eq!(cfg.next_step_cues, ["Next: "], "a list is kept whole");
    assert_eq!(cfg.limits.stream_idle_timeout_s, AppConfig::default().limits.stream_idle_timeout_s);

    // Back to the shipped values: gone from the file.
    let mut cfg = cfg;
    cfg.limits.max_tool_rounds = AppConfig::default().limits.max_tool_rounds;
    cfg.next_step_cues = AppConfig::default().next_step_cues;
    save_config(&paths, cfg).unwrap();
    assert_eq!(on_disk(&paths), json!({ "format": 2 }));
}

#[test]
fn settings_of_another_build_survive_a_save() {
    let (_t, paths) = home(false);
    fs::write(paths.config_path(), json!({ "format": 2, "from_the_future": [1, 2], "limits": { "new_limit": 7, "web_timeout_s": 20 } }).to_string()).unwrap();
    let mut cfg = load_config(&paths).unwrap();
    cfg.offline = true;
    save_config(&paths, cfg).unwrap();
    assert_eq!(on_disk(&paths), json!({ "format": 2, "from_the_future": [1, 2], "offline": true, "limits": { "new_limit": 7, "web_timeout_s": 20 } }));
}

#[test]
fn old_complete_files_keep_only_the_users_choices() {
    let mine = json!({ "default_model_id": "my-model", "confirm_cloud": false, "notifications": true, "limits": { "max_tool_rounds": 36 } });
    let shipped = AppConfig::default();
    for old in [BEFORE_7_12, FROM_7_12] {
        let (_t, paths) = home(false);
        let text = old_file(old, &mine).to_string();
        fs::write(paths.config_path(), &text).unwrap();

        // Read before the cleanup: the corrected defaults already apply.
        let cfg = load_config(&paths).unwrap();
        assert_eq!(cfg.limits.stream_idle_timeout_s, shipped.limits.stream_idle_timeout_s);
        assert_eq!(cfg.quota_exhausted_cues, shipped.quota_exhausted_cues);
        assert_eq!((cfg.limits.subagent_max_rounds, cfg.limits.subagent_timeout_s), (shipped.limits.subagent_max_rounds, shipped.limits.subagent_timeout_s));
        assert_eq!((cfg.limits.max_tool_rounds, cfg.confirm_cloud), (36, false));

        tidy_config(&paths).unwrap();
        let mut want = mine.clone();
        want["format"] = json!(2);
        assert_eq!(on_disk(&paths), want);
        assert_eq!(load_config(&paths).unwrap(), cfg, "same settings after the rewrite");
        let bak = paths.config_path().with_extension("json.bak");
        assert_eq!(fs::read_to_string(&bak).unwrap(), text);

        // Once: a later start leaves file and backup alone, and the old value
        // chosen from now on is a choice.
        let mut cfg = cfg;
        cfg.limits.stream_idle_timeout_s = 120;
        save_config(&paths, cfg).unwrap();
        tidy_config(&paths).unwrap();
        assert_eq!(load_config(&paths).unwrap().limits.stream_idle_timeout_s, 120);
        assert_eq!(fs::read_to_string(&bak).unwrap(), text);

        // A build from before this change lays the file over its own defaults.
        let mut before: Value = serde_json::from_str(FROM_7_12).unwrap();
        merge_json(&mut before, on_disk(&paths));
        assert_eq!(before["default_model_id"], "my-model");
        assert_eq!(before["limits"]["max_tool_rounds"], 36);
    }
    // The rounds nobody chose follow the new default; in a file of today's
    // form the same number is a choice.
    let (_t, paths) = home(false);
    fs::write(paths.config_path(), old_file(FROM_7_12, &json!({})).to_string()).unwrap();
    assert_eq!(load_config(&paths).unwrap().limits.max_tool_rounds, shipped.limits.max_tool_rounds);
    fs::write(paths.config_path(), json!({ "format": 2, "limits": { "max_tool_rounds": 12 } }).to_string()).unwrap();
    assert_eq!(load_config(&paths).unwrap().limits.max_tool_rounds, 12);
    // A value the user did choose stays, even in a setting on the list.
    let (_t, paths) = home(false);
    fs::write(paths.config_path(), old_file(FROM_7_12, &json!({ "limits": { "stream_idle_timeout_s": 200 } })).to_string()).unwrap();
    tidy_config(&paths).unwrap();
    assert_eq!(on_disk(&paths), json!({ "format": 2, "limits": { "stream_idle_timeout_s": 200 } }));
}

#[test]
fn portable_applies_the_same_without_writing() {
    let (_t, paths) = home(true);
    let text = old_file(FROM_7_12, &json!({ "confirm_cloud": false })).to_string();
    fs::write(paths.config_path(), &text).unwrap();
    tidy_config(&paths).unwrap();
    let cfg = load_config(&paths).unwrap();
    assert_eq!(cfg.limits.stream_idle_timeout_s, AppConfig::default().limits.stream_idle_timeout_s);
    assert!(!cfg.confirm_cloud);
    assert_eq!(fs::read_to_string(paths.config_path()).unwrap(), text);
    assert!(!paths.config_path().with_extension("json.bak").exists());
}

#[test]
fn a_broken_file_is_left_alone() {
    let (_t, paths) = home(false);
    fs::write(paths.config_path(), "{ not json").unwrap();
    assert!(tidy_config(&paths).is_err() && load_config(&paths).is_err());
    assert_eq!(fs::read_to_string(paths.config_path()).unwrap(), "{ not json");
}

#[test]
fn unedited_copies_follow_the_shipped_file() {
    let (_t, paths) = home(false);
    let now = defaults::text("families.json");
    let target = paths.families_json_path();
    // Git may check the fixture out with CRLF.
    let first = FIRST_FAMILIES.replace("\r\n", "\n");
    let edited = first.replacen("\"qwen4\"", "\"qwen4-mine\"", 1);
    assert_ne!(edited, first);
    for (copy, want) in [
        (first.clone(), now.clone()),
        (first.replace('\n', "\r\n"), now.clone()),
        (edited.clone(), edited),
    ] {
        fs::write(&target, copy).unwrap();
        ensure_defaults_seeded(&paths).unwrap();
        refresh_unedited_copies(&paths).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), want);
    }
    // The user's own text is never touched.
    fs::write(paths.instructions_md_path(), "My rules").unwrap();
    refresh_unedited_copies(&paths).unwrap();
    assert_eq!(fs::read_to_string(paths.instructions_md_path()).unwrap(), "My rules");
}
