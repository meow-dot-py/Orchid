//! Session store v2 (spec 03): layout, naming, rename, torn lines, migration.

use orchid::library::ids::{folder_base_name, new_ulid};
use orchid::library::migrate::migrate_from;
use orchid::library::{
    append_message, create_session, get_meta, list_files, list_sessions, locate, read_messages,
    read_recap, reload_about_me, resolve_sandbox_path, retry_pending_renames, update_meta,
    write_file_text, MessageRecord, NewSession, UserMessage,
};
use orchid::permissions::PermissionLevel;
use orchid::platform::paths::RuntimePaths;
use orchid::profile::presets::save_about_me;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

fn new_session(paths: &RuntimePaths, title: Option<&str>) -> String {
    create_session(paths, NewSession { title, preset: "code", model_id: None, ctx: None })
        .unwrap()
        .id
}

#[test]
fn test_layout_naming_ids_and_sandbox() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);

    let a = new_ulid();
    let b = new_ulid();
    assert_eq!(a.len(), 26);
    assert_ne!(a, b);
    assert_eq!(
        &folder_base_name("2026-12-09T12:00:00Z", "Fix: <login>/bug?", "S")[11..],
        "Fix- -login--bug-"
    );

    let id = new_session(&paths, Some("OAuth refactor"));
    let folder = locate(&paths, &id).unwrap();
    let name = folder.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.ends_with(" OAuth refactor"), "{name}");
    assert!(folder.starts_with(paths.home.join("Sessions")));
    for f in ["session.json", "messages.jsonl", "recap.md", "files"] {
        assert!(folder.join(f).exists(), "missing {f}");
    }
    // Same title same day -> " (2)"
    let id2 = new_session(&paths, Some("OAuth refactor"));
    assert!(locate(&paths, &id2).unwrap().to_string_lossy().ends_with("OAuth refactor (2)"));

    // Provisional title from config; permissions use the new wire values.
    let p = get_meta(&paths, &new_session(&paths, None)).unwrap();
    assert!(p.title_is_provisional);
    assert_eq!(p.permissions.get("files_write"), Some(&PermissionLevel::Ask));
    assert!(p.permissions.contains_key("recaps"));
    assert_eq!(list_sessions(&paths).len(), 3);

    for bad in ["../secret.txt", "../../session.json", "C:/Windows/win.ini", "/etc/passwd", "a\0b"] {
        assert!(resolve_sandbox_path(&paths, &id, bad).is_err(), "{bad:?}");
    }
    write_file_text(&paths, &id, "notes/plan.md", "hello\nworld\n").unwrap();
    let files = list_files(&paths, &id).unwrap();
    assert_eq!(files[0].name, "notes/plan.md");
    assert_eq!(files[0].tier, "inline");
}

#[test]
fn test_rename_follows_title_and_retries_when_locked() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let id = new_session(&paths, Some("First name"));
    update_meta(&paths, &id, &json!({ "title": "Second name" })).unwrap();
    let folder = locate(&paths, &id).unwrap();
    assert!(folder.to_string_lossy().ends_with(" Second name"));

    // Hold a file open inside the folder: Windows refuses the directory rename.
    let lock = fs::File::open(folder.join("recap.md")).unwrap();
    let meta = update_meta(&paths, &id, &json!({ "title": "Third name" })).unwrap();
    assert_eq!(meta.title, "Third name", "the title change itself must succeed");
    let still = locate(&paths, &id).unwrap();
    if still.to_string_lossy().ends_with(" Second name") {
        // Rename was refused (Windows): it is queued and retried later.
        assert!(get_meta(&paths, &id).unwrap().pending_folder_rename.is_some());
        drop(lock);
        assert_eq!(retry_pending_renames(&paths), 1);
    } else {
        drop(lock);
    }
    let fin = locate(&paths, &id).unwrap();
    assert!(fin.to_string_lossy().ends_with(" Third name"), "{fin:?}");
    assert!(get_meta(&paths, &id).unwrap().pending_folder_rename.is_none());
}

#[test]
fn test_append_only_messages_heal_torn_tail_and_about_me_snapshot() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let id = new_session(&paths, Some("t"));
    let user = |text: &str| {
        MessageRecord::User(UserMessage { id: new_ulid(), at: "2026-12-09T00:00:00Z".into(), text: text.into(), mentions: vec![], ..Default::default() })
    };
    append_message(&paths, &id, &user("one")).unwrap();
    // Simulate a crash mid-append.
    let file = locate(&paths, &id).unwrap().join("messages.jsonl");
    let mut raw = fs::read_to_string(&file).unwrap();
    raw.push_str("{\"type\":\"user\",\"id\":\"torn");
    fs::write(&file, raw).unwrap();
    assert_eq!(read_messages(&paths, &id).unwrap().len(), 1, "torn line is ignored on read");
    append_message(&paths, &id, &user("two")).unwrap();
    let texts: Vec<String> = read_messages(&paths, &id)
        .unwrap()
        .into_iter()
        .filter_map(|r| match r {
            MessageRecord::User(u) => Some(u.text),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["one", "two"], "torn tail truncated on next write");

    save_about_me(&paths, "- GPU: 8 GB\n").unwrap();
    let m = update_meta(&paths, &id, &json!({ "about_me": { "enabled": true } })).unwrap();
    assert!(m.about_me.snapshot.unwrap().contains("8 GB"));
    save_about_me(&paths, "- GPU: 16 GB\n").unwrap();
    assert!(get_meta(&paths, &id).unwrap().about_me.snapshot.unwrap().contains("8 GB"), "snapshot is stable");
    assert!(reload_about_me(&paths, &id).unwrap().about_me.snapshot.unwrap().contains("16 GB"));
}

/// Gate (roadmap Phase 3): an old `data/` produces the same content in the new layout.
#[test]
fn test_migration_from_old_layout() {
    let tmp = TempDir::new().unwrap();
    let old = tmp.path().join("old");
    let s = old.join("data").join("sessions").join("budget-q4");
    fs::create_dir_all(s.join("files").join("sub")).unwrap();
    fs::write(s.join("files").join("sub").join("notes.md"), "keep me").unwrap();
    fs::write(s.join("summary.md"), "# Budget\n- done").unwrap();
    fs::write(
        s.join("chat.json"),
        json!({
            "id": "budget-q4", "title": "Budget Q4", "created_at": "2026-11-02T10:00:00Z",
            "updated_at": "2026-11-02T11:00:00Z", "preset": "code", "model_id": "qwen3.5-9b",
            "ctx": 8192, "effort": "high", "vision": false, "plan_mode": true,
            "memory_enabled": true, "memory_snapshot": "- me", "custom_samplers": false,
            "samplers": {}, "permissions": { "memory": "auto", "shell": "confirm", "files_write": "off" },
            "compacted_summary": "earlier stuff", "used_tokens": 1234,
            "messages": [
                { "id": "u1", "role": "user", "content": "sum it", "mentions": ["sub/notes.md"] },
                { "id": "a1", "role": "assistant", "thinking": "hmm", "think_duration_s": 1.5,
                  "content": "Total is 42", "steps": [
                    { "type": "tool", "call_id": "c1", "name": "calc", "args": { "expression": "40+2" }, "status": "done", "output": "42" }
                  ] }
            ]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(old.join("data").join("global.md"), "My rules").unwrap();
    fs::write(old.join("data").join("memory.md"), "About me").unwrap();
    fs::write(old.join("config.json"), json!({ "port": 8123, "llama_server_path": "bin/llama/llama-server.exe", "global_memory_default": true }).to_string()).unwrap();

    let home = tmp.path().join("home");
    let paths = RuntimePaths::for_test(&home, false);
    paths.ensure_dirs().unwrap();
    let report = migrate_from(&paths, &old).unwrap();
    assert_eq!(report.sessions_imported.len(), 1, "{report:?}");

    let sessions = list_sessions(&paths);
    let sum = &sessions[0];
    assert_eq!(sum.title, "Budget Q4");
    assert!(sum.folder.ends_with("Budget Q4"));
    let m = get_meta(&paths, &sum.id).unwrap();
    assert_eq!((m.model.model_id.as_str(), m.model.ctx), ("qwen3.5-9b", 8192));
    assert_eq!(m.model.effort.as_str(), "high");
    assert!(m.plan_mode && m.about_me.enabled);
    assert_eq!(m.permissions.get("recaps"), Some(&PermissionLevel::Auto));
    assert_eq!(m.permissions.get("shell"), Some(&PermissionLevel::Ask));
    assert_eq!(m.compaction.summary, "earlier stuff");
    assert_eq!(m.usage.context_tokens, 1234);

    let recs = read_messages(&paths, &sum.id).unwrap();
    assert_eq!(recs.len(), 2);
    let MessageRecord::Assistant(a) = &recs[1] else { panic!("assistant expected") };
    assert!(a.migrated);
    assert_eq!(a.rounds.len(), 2, "tools round then text round");
    assert_eq!(a.rounds[0].tool_calls[0].output, "42");
    assert_eq!(a.rounds[0].think_ms, 1500);
    assert_eq!(a.rounds[1].content, "Total is 42");

    assert_eq!(read_recap(&paths, &sum.id).unwrap(), "# Budget\n- done");
    let copied = locate(&paths, &sum.id).unwrap().join("files").join("sub").join("notes.md");
    assert_eq!(fs::read_to_string(copied).unwrap(), "keep me");
    assert_eq!(fs::read_to_string(paths.instructions_md_path()).unwrap(), "My rules");
    let cfg: serde_json::Value = serde_json::from_str(&fs::read_to_string(paths.config_path()).unwrap()).unwrap();
    assert_eq!(cfg["port"], 8123);
    assert_eq!(cfg["llama_server_path"], "engine/llama/llama-server.exe");
    assert_eq!(cfg["about_me_default"], true);
    assert!(old.join("data").join("sessions").join("budget-q4").join("chat.json").exists(), "old data untouched");

    // Idempotent: a second run skips already-imported sessions.
    let again = migrate_from(&paths, &old).unwrap();
    assert_eq!(again.sessions_imported.len(), 0);
    assert_eq!(list_sessions(&paths).len(), 1);
}
