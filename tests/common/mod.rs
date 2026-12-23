//! Shared test helpers.
#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Path of the fake llama-server built from `examples/fake_llama_server.rs`.
pub fn fake_llama_exe() -> PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| example("fake_llama_server")).clone()
}

/// Path of the misbehaving MCP server of `examples/mcp_stub.rs`.
pub fn mcp_stub_exe() -> PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| example("mcp_stub")).clone()
}

/// Path of the programs to leave running of `examples/proc_stub.rs`.
pub fn proc_stub_exe() -> PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| example("proc_stub")).clone()
}

/// Asks cargo for the artifact path (the target-dir layout is not stable
/// across cargo versions); a no-op build when it is already up to date.
fn example(name: &str) -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["build", "--quiet", "--example", name, "--message-format=json"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("spawn cargo build --example");
    assert!(out.status.success(), "building {name} failed");
    let exe = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["target"]["name"] == name)
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .unwrap_or_else(|| panic!("cargo did not report the {name} executable"));
    assert!(exe.is_file(), "missing fixture {}", exe.display());
    exe
}

/// Extra args that make the fake engine relay to the test's own in-process
/// mock of the llama HTTP API on `mock_port` (the engine listens on a free
/// port of its own choosing, decision 0030).
pub fn fake_engine_forward_args(mock_port: u16) -> Vec<String> {
    vec!["--fake-forward-to".to_string(), mock_port.to_string()]
}

pub mod api;
pub mod gguf_writer;
pub mod mcp;
