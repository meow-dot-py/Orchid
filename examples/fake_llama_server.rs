//! Test fixture: a stand-in for `llama-server.exe`.
//!
//! Accepts the same CLI shape the engine builds (`--port <n>` and anything
//! else) and answers every HTTP request with `200 {"status":"ok"}`, so the
//! engine's `/health` poll succeeds. Extra flags drive failure scenarios:
//!
//! * `--fake-exit-after-ms <ms>`: exit with code 3 after the given delay
//!   (simulates a crash after the engine reported `ready`).
//! * `--fake-no-listen`: stay alive without binding the port, so an
//!   in-process mock HTTP server owned by the test can answer instead.
//! * `--fake-reject-ctk`: exit with an error when `-ctk` is passed.
//! * `--version` / `--list-devices`: print like a real build (one Vulkan0).
//!
//! Tests obtain its path from cargo (`tests/common/mod.rs`). Never shipped.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Engine probes (04-inference §2.1): answer like a real build.
    if args.iter().any(|a| a == "--version") {
        println!("version: 0.0.0-fake (build 4242, commit fake)");
        return;
    }
    if args.iter().any(|a| a == "--list-devices") {
        println!("Available devices:
  Vulkan0: Fake GPU (8192 MiB, 7000 MiB free)");
        return;
    }
    // `--fake-reject-ctk`: fail like a backend without quantized KV caches.
    if args.iter().any(|a| a == "--fake-reject-ctk") && args.iter().any(|a| a == "-ctk") {
        eprintln!("error: unsupported cache type (fake)");
        std::process::exit(1);
    }
    let port: u16 = arg_value(&args, "--port")
        .and_then(|p| p.parse().ok())
        .expect("--port <n> is required");

    if let Some(ms) = arg_value(&args, "--fake-exit-after-ms").and_then(|v| v.parse::<u64>().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            std::process::exit(3);
        });
    }

    if args.iter().any(|a| a == "--fake-no-listen") {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind fake llama port");
    eprintln!("fake llama-server listening on 127.0.0.1:{port}");
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let mut buf = [0u8; 4096];
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.read(&mut buf);
        let body = br#"{"status":"ok"}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }
}
