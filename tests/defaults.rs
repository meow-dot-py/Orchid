//! Shipped defaults (spec 02-architecture §5): every embedded file parses and
//! matches its schema, and no personal or machine-specific string leaks into
//! code or defaults.

use orchid::profile::config::{AppConfig, ModelProfile, SamplerProfile};
use orchid::profile::defaults;
use orchid::profile::families::Families;
use orchid::profile::presets::parse_preset;
use std::path::Path;

#[test]
fn test_shipped_defaults_parse() {
    // config.json is complete: AppConfig deserializes with no help.
    let cfg = AppConfig::default();
    assert!(cfg.limits.max_tool_rounds > 0);
    assert!(!cfg.permission_defaults.is_empty());
    assert_eq!(cfg.effort_fallback, "nearest");
    assert!(cfg.omit_max_tokens_when_auto);
    assert!(cfg.anthropic_default_max_output >= 1);
    assert!(cfg.guards.strip_thinking_history);

    // field defaults feed serde defaults without panicking.
    let _ = SamplerProfile::default();
    let m: ModelProfile = serde_json::from_str(r#"{"id":"x","label":"x","gguf_path":"x.gguf"}"#).unwrap();
    assert!(m.default_ctx > 0);

    // families: valid, unique ids, with exactly one trailing catch-all.
    let fam = Families::shipped();
    let catch_all: Vec<_> = fam.families.iter().filter(|f| f.match_any.is_empty()).collect();
    assert_eq!(catch_all.len(), 1, "exactly one catch-all family");
    assert!(fam.families.last().unwrap().match_any.is_empty(), "catch-all must be last");
    let mut ids = std::collections::HashSet::new();
    for f in &fam.families {
        assert!(ids.insert(f.id.as_str()), "duplicate family id: {}", f.id);
    }
    let generic_levels = fam
        .generic()
        .and_then(|g| g.effort_levels.as_ref())
        .expect("generic family must define effort_levels");
    assert!(!generic_levels.is_empty(), "generic effort_levels cannot be empty");
    for f in &fam.families {
        // Explicit empty `effort_levels: []` is valid (hides picker / non-effort models).
        let levels = match f.effort_levels.as_ref() {
            Some(v) => v,
            None => generic_levels,
        };
        for eff in levels {
            assert!(
                f.effort_wire.contains_key(eff),
                "{} lists effort_levels entry '{eff}' without effort_wire.{eff}",
                f.id
            );
        }
    }

    // presets and commands parse; text files are non-empty.
    for rel in defaults::list("presets") {
        let stem = Path::new(&rel).file_stem().unwrap().to_string_lossy().to_string();
        parse_preset(&stem, &defaults::text(&rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    }
    assert!(!defaults::list("commands").is_empty());
    for rel in ["instructions.md", "about-me.md", "prompts/installs.md", "prompts/freshness.md", "prompts/candor.md", "prompts/subagent.md"] {
        assert!(!defaults::text(rel).trim().is_empty(), "{rel} is empty");
    }
    let flavor: serde_json::Value = serde_json::from_str(&defaults::text("flavor.json")).unwrap();
    assert!(flavor["greetings"].is_object() && flavor["thinking_words"].is_array());
}

/// Fails the build if any line of the machine-local, git-ignored
/// `tests/fixtures/deny-strings.txt` appears (case-insensitive) in `src/`,
/// `frontend/src/`, `defaults/` or `build.rs`. Without that file the check is
/// skipped, so the personal strings themselves are never committed.
#[test]
fn test_no_personal_strings_in_code_or_defaults() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let Ok(list) = std::fs::read_to_string(root.join("tests/fixtures/deny-strings.txt")) else {
        eprintln!("deny-strings.txt not present; guard skipped");
        return;
    };
    let denied: Vec<String> = list
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();

    let mut hits = Vec::new();
    let mut stack = vec![
        root.join("src"),
        root.join("frontend/src"),
        root.join("defaults"),
        root.join("build.rs"),
    ];
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            for e in std::fs::read_dir(&p).unwrap().flatten() {
                stack.push(e.path());
            }
        } else if let Ok(text) = std::fs::read_to_string(&p) {
            let low = text.to_lowercase();
            for d in &denied {
                if low.contains(d.as_str()) {
                    hits.push(format!("{} contains {d:?}", p.strip_prefix(root).unwrap().display()));
                }
            }
        }
    }
    assert!(hits.is_empty(), "personal strings found:\n{}", hits.join("\n"));
}

/// Decision 0044: an unedited copy in a Profile is recognized by its hash, so
/// every shipped version of those files must be listed.
#[test]
fn test_shipped_files_are_listed_by_hash() {
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = orchid::platform::paths::RuntimePaths::for_test(tmp.path(), false);
    let files = orchid::profile::presets::shipped_file_hashes(&paths);
    assert!(files.len() >= 4);
    for (rel, now, known) in files {
        assert!(known.contains(&now), "defaults/{rel} changed: add \"{now}\" to it in defaults/shipped-files.json");
    }
}
