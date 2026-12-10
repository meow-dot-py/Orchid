//! Test fixture: a stand-in for `llama-server.exe`.
//!
//! Accepts the same CLI shape the engine builds (`--port <n>` and anything
//! else) and answers every HTTP request with `200 {"status":"ok"}`, so the
//! engine's `/health` poll succeeds. Extra flags drive failure scenarios:
//!
//! * `--fake-exit-after-ms <ms>`: exit with code 3 after the given delay
//!   (simulates a crash after the engine reported `ready`).
//! * `--fake-no-listen`: stay alive without binding the port.
//! * `--fake-forward-to <port>`: listen on `--port` and relay every
//!   connection to the test's in-process mock on `<port>` (the engine picks
//!   a free port of its own, decision 0030, so the mock can't sit on it).
//! * `--fake-reject-ctk`: exit with an error when `-ctk` is passed.
//! * `--fake-crash-with <text>`: print `<text>` on stderr and exit with
//!   `--fake-exit-code <n>` (default 1), like a load that fails (04 §2.3).
//! * `--version` / `--list-devices` / `--help`: print like a real build (one
//!   Vulkan0; `--help` lists `--fit`).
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

/// Copy bytes both ways between the engine's connection and the mock.
fn relay(client: std::net::TcpStream, target: u16) {
    let Ok(upstream) = std::net::TcpStream::connect(("127.0.0.1", target)) else { return };
    let (Ok(mut c_read), Ok(mut u_write)) = (client.try_clone(), upstream.try_clone()) else { return };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(std::net::Shutdown::Write);
    });
    let (mut u_read, mut c_write) = (upstream, client);
    let _ = std::io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(std::net::Shutdown::Write);
    let _ = up.join();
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
    if args.iter().any(|a| a == "--help") {
        println!("-fit,  --fit [on|off]                   whether to adjust unset arguments to fit in device memory");
        return;
    }
    if let Some(text) = arg_value(&args, "--fake-crash-with") {
        eprintln!("{text}");
        let code = arg_value(&args, "--fake-exit-code").and_then(|c| c.parse().ok()).unwrap_or(1);
        std::process::exit(code);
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
    if let Some(target) = arg_value(&args, "--fake-forward-to").and_then(|p| p.parse::<u16>().ok()) {
        for client in listener.incoming().flatten() {
            std::thread::spawn(move || relay(client, target));
        }
        return;
    }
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
