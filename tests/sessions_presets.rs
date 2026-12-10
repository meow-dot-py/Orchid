use orchid::platform::paths::{EditionMode, PathOverrides, RuntimePaths};
use orchid::profile::presets::{ensure_defaults_seeded, list_commands, load_flavor, load_preset};
use std::process::Command;
use tempfile::TempDir;

#[test]
fn test_presets_seeding_and_frontmatter() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    ensure_defaults_seeded(&paths).unwrap();

    assert!(paths.instructions_md_path().exists());
    assert!(paths.about_me_md_path().exists());

    let p = load_preset(&paths, "pivot").unwrap();
    assert_eq!(p.label, "Pivot (Minimal)");
    assert_eq!(p.permissions.get("shell").map(|l| l.as_str()), Some("off"));
    assert!((p.temperature - 0.35).abs() < 1e-6);

    let cmds = list_commands(&paths);
    let sum = cmds.iter().find(|c| c.name == "summarize").unwrap();
    assert!(sum.template.contains("$ARGUMENTS"));
}

#[test]
fn test_flavor_json_preserved() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let real_flavor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("data")
        .join("flavor.json");
    if real_flavor.exists() {
        std::fs::create_dir_all(paths.profile_dir()).unwrap();
        std::fs::copy(&real_flavor, paths.flavor_json_path()).unwrap();
    }
    let flavor = load_flavor(&paths);
    assert!(flavor.get("greetings").is_some());
    let words = flavor["thinking_words"].as_array().unwrap();
    assert!(words.len() >= 4);
}

#[test]
fn test_runtime_paths_portable_isolation_and_child_env() {
    let tmp = TempDir::new().unwrap();
    let drive = tmp.path().join("usb_drive");
    std::fs::create_dir_all(&drive).unwrap();

    let portable = RuntimePaths::detect(PathOverrides {
        portable: true,
        home: Some(drive.clone()),
        ..Default::default()
    })
    .unwrap();

    assert_eq!(portable.mode, EditionMode::Keiki);
    assert!(portable.portable);
    // Orchid stores the long form of the path; a runner's TEMP may be 8.3 (RUNNER~1).
    let drive = orchid::platform::paths::strip_verbatim(&drive.canonicalize().unwrap());
    assert_eq!(portable.profile_dir(), drive.join("Profile"));
    assert!(portable.owns_ephemeral_runtime);
    assert!(portable.runtime.exists());
    assert!(!portable.runtime.starts_with(&drive), "Keiki runtime must be on the host temp, not the drive");
    // Active sessions live in the temp runtime; the drive's Sessions/ is the vault.
    assert!(portable.sessions_dir().starts_with(&portable.runtime));
    assert_eq!(portable.vault_dir(), drive.join("Sessions"));

    // Child env sets TEMP/TMP inside runtime/tmp and Python zero-trace flags
    let mut cmd = Command::new("cmd.exe");
    portable.configure_std_env(&mut cmd, true);
    let envs: std::collections::HashMap<_, _> = cmd
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
        .collect();
    assert_eq!(
        envs.get("TEMP").unwrap(),
        &portable.scratch_tmp_dir().to_string_lossy().to_string()
    );
    assert_eq!(envs.get("PYTHONDONTWRITEBYTECODE").unwrap(), "1");
    assert_eq!(envs.get("PYTHONNOUSERSITE").unwrap(), "1");

    let ephemeral_path = portable.runtime.clone();
    portable.cleanup_portable_runtime();
    assert!(!ephemeral_path.exists());
}
