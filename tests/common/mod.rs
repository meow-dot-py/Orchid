//! Shared test helpers.
#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Path of the fake llama-server built from `examples/fake_llama_server.rs`.
/// Asks cargo for the artifact path (the target-dir layout is not stable
/// across cargo versions); a no-op build when it is already up to date.
pub fn fake_llama_exe() -> PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let out = Command::new(cargo)
            .args([
                "build",
                "--quiet",
                "--example",
                "fake_llama_server",
                "--message-format=json",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("spawn cargo build --example");
        assert!(out.status.success(), "building fake_llama_server failed");
        let exe = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|m| m["target"]["name"] == "fake_llama_server")
            .find_map(|m| m["executable"].as_str().map(PathBuf::from))
            .expect("cargo did not report the fake_llama_server executable");
        assert!(exe.is_file(), "missing fixture {}", exe.display());
        exe
    })
    .clone()
}

/// Extra args that make the fake engine relay to the test's own in-process
/// mock of the llama HTTP API on `mock_port` (the engine listens on a free
/// port of its own choosing, decision 0030).
pub fn fake_engine_forward_args(mock_port: u16) -> Vec<String> {
    vec!["--fake-forward-to".to_string(), mock_port.to_string()]
}

pub mod gguf_writer;
