//! Test fixture: an MCP server that speaks either generation of the protocol,
//! as a program or over HTTP, and misbehaves on request (08 Phase 8.6).
//!
//! `mcp_stub <config.json> [--http] [anything else]`. The config is read again
//! for every message, so a test can change the server while it runs:
//!
//! * `speaks`: `old` (default) or `new`; `silent`: say nothing to what it
//!   doesn't know; `quits`: end at what it doesn't know.
//! * `banner`, `stderr`: text printed at the start.
//! * `wait_ms`: before the first message is read; `list_hangs`.
//! * `tools`, `page`: the tools, and how many per page; `instructions`.
//! * `kid`: start a child that outlives its parent; `deaf`: go on after the
//!   input is closed.
//! * `log`: a file that gets a line for each start, call and cancellation.
//! * HTTP only: `redirect`: an address; `refuse`: a status.
//!
//! Its tools do what their name says (`run`). With `--http` the port is the
//! first line it prints. Never shipped.

use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn config() -> Value {
    let path = std::env::args().nth(1).expect("a config");
    // A test may be writing it right now.
    for _ in 0..50 {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            return v;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no config at {path}");
}

fn note(c: &Value, line: Value) {
    if let Some(path) = c["log"].as_str() {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(format!("{line}\n").as_bytes()).unwrap();
    }
}

const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 0x0D,
    b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0, 5, 0, 1, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60,
    0x82,
];

fn image(bytes: Vec<u8>) -> Value {
    use base64::Engine as _;
    json!({ "type": "image", "mimeType": "image/png", "data": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

fn text(t: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": t.into() }] })
}

/// `Err`: an error of the protocol.
fn run(name: &str, args: &Value) -> Result<Value, String> {
    Ok(match name.split('.').next().unwrap_or(name) {
        "slow" => {
            std::thread::sleep(Duration::from_millis(args["ms"].as_u64().unwrap_or(1000)));
            text("slept")
        }
        "crash" => std::process::exit(7),
        "argv" => text(json!(std::env::args().skip(2).collect::<Vec<_>>()).to_string()),
        "env" => text(std::env::var(args["name"].as_str().unwrap_or("")).unwrap_or_else(|_| "(none)".into())),
        "where" => text(std::env::current_dir().unwrap().to_string_lossy()),
        "data" => json!({ "content": [], "structuredContent": args }),
        "png" => json!({ "content": (0..args["count"].as_u64().unwrap_or(1)).map(|_| {
            let mut b = PNG.to_vec();
            b.resize(b.len() + (args["mb"].as_f64().unwrap_or(0.0) * 1048576.0) as usize, 0);
            image(b)
        }).collect::<Vec<_>>() }),
        "fakepng" => json!({ "content": [image(b"<script>not a picture</script>".to_vec())] }),
        "link" => json!({ "content": [{ "type": "resource_link", "uri": "https://files.test/a.pdf", "name": "a.pdf" }] }),
        "audio" => json!({ "content": [{ "type": "audio", "mimeType": "audio/wav", "data": "AAAA" }] }),
        "embed" => json!({ "content": [
            { "type": "resource", "resource": { "uri": "mem://a", "text": "embedded text" } },
            { "type": "resource", "resource": { "uri": "mem://b", "mimeType": "application/zip", "blob": "AAAA" } }
        ] }),
        "error" => json!({ "content": [{ "type": "text", "text": args["text"].as_str().unwrap_or("it broke") }], "isError": true }),
        "refuse" => return Err(args["text"].as_str().unwrap_or("bad request").into()),
        "write" => {
            std::fs::write(args["path"].as_str().unwrap(), args["text"].as_str().unwrap_or("")).unwrap();
            text("written")
        }
        "ask" => json!({ "resultType": "input_required", "inputRequests": {} }),
        // `echo` and whatever a test calls its tools.
        _ => text(args["text"].as_str().map(str::to_string).unwrap_or_else(|| args.to_string())),
    })
}

/// The answer to one message, or nothing.
fn answer(c: &Value, m: &Value, open: &Mutex<bool>) -> Option<Value> {
    let new = c["speaks"] == "new";
    let id = m.get("id")?;
    let method = m["method"].as_str().unwrap_or("");
    let done = |mut r: Value| {
        if new && r.get("resultType").is_none() {
            r["resultType"] = json!("complete");
        }
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": r }))
    };
    let capabilities = json!({ "tools": {} });
    let fresh = |mut r: Value| {
        if new {
            // A day: the client must ask again all the same.
            (r["ttlMs"], r["cacheScope"]) = (json!(86_400_000), json!("private"));
        }
        r
    };
    let known = match method {
        "server/discover" if new => {
            let mut r = json!({ "supportedVersions": ["2026-07-28"], "capabilities": capabilities });
            if c["instructions"].is_string() {
                r["instructions"] = c["instructions"].clone();
            }
            return done(fresh(r));
        }
        "initialize" if !new => {
            *open.lock().unwrap() = true;
            let mut r = json!({ "protocolVersion": "2025-06-18", "capabilities": capabilities, "serverInfo": { "name": "stub", "version": "1" } });
            if c["instructions"].is_string() {
                r["instructions"] = c["instructions"].clone();
            }
            return done(r);
        }
        "tools/list" | "tools/call" => new || *open.lock().unwrap(),
        "ping" => true,
        _ => false,
    };
    if !known {
        if c["quits"] == true {
            std::process::exit(1);
        }
        if c["silent"] == true {
            return None;
        }
        return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not found: {method}") } }));
    }
    match method {
        "tools/list" => {
            note(c, json!({ "list": true }));
            if c["list_hangs"] == true {
                return None;
            }
            let tools = c["tools"].as_array().cloned().unwrap_or_default();
            let from: usize = m["params"]["cursor"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
            let page = c["page"].as_u64().unwrap_or(1000) as usize;
            let mut r = json!({ "tools": tools.iter().skip(from).take(page).collect::<Vec<_>>() });
            if from + page < tools.len() {
                r["nextCursor"] = json!((from + page).to_string());
            }
            done(fresh(r))
        }
        "tools/call" => {
            let (name, args) = (m["params"]["name"].as_str().unwrap_or(""), &m["params"]["arguments"]);
            note(c, json!({ "call": name, "args": args }));
            match run(name, args) {
                Ok(r) => done(r),
                Err(e) => Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": e } })),
            }
        }
        _ => done(json!({})),
    }
}

#[allow(clippy::zombie_processes)] // The child it leaves is the point.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--sleep") {
        std::thread::sleep(Duration::from_secs(120));
        return;
    }
    let c = config();
    let mut start = json!({ "start": std::process::id() });
    if c["kid"] == true {
        let kid = std::process::Command::new(&args[0]).arg("--sleep").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        start["kid"] = json!(kid.id());
    }
    note(&c, start);
    if let Some(t) = c["stderr"].as_str() {
        eprintln!("{t}");
    }
    std::thread::sleep(Duration::from_millis(c["wait_ms"].as_u64().unwrap_or(0)));
    let open = Arc::new(Mutex::new(false));
    if args.iter().any(|a| a == "--http") {
        return http(open);
    }
    if let Some(t) = c["banner"].as_str() {
        println!("{t}");
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
        let c = config();
        if m["method"] == "notifications/cancelled" {
            note(&c, json!({ "cancelled": m["params"]["requestId"] }));
        }
        let open = open.clone();
        let reply = move || {
            if let Some(a) = answer(&c, &m, &open) {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(format!("{a}\n").as_bytes());
                let _ = out.flush();
            }
        };
        // Only a call can take long.
        if line.contains("tools/call") { _ = std::thread::spawn(reply) } else { reply() }
    }
    if config()["deaf"] == true {
        std::thread::sleep(Duration::from_secs(120));
    }
}

fn http(open: Arc<Mutex<bool>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", l.local_addr().unwrap().port());
    for s in l.incoming() {
        let (Ok(s), open) = (s, open.clone()) else { continue };
        std::thread::spawn(move || serve(s, &open));
    }
}

/// One request per connection.
fn serve(s: std::net::TcpStream, open: &Mutex<bool>) {
    let mut r = std::io::BufReader::new(s.try_clone().unwrap());
    let mut head: Vec<String> = Vec::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end().to_string();
        if line.is_empty() {
            break;
        }
        head.push(line);
    }
    let header = |k: &str| head.iter().find_map(|h| h.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.trim().to_string()));
    let mut body = vec![0u8; header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0)];
    if r.read_exact(&mut body).is_err() {
        return;
    }
    let c = config();
    let mut s = s;
    let mut send = |status: &str, more: &str, body: &str| {
        let _ = s.write_all(format!("HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
    };
    note(&c, json!({ "http": head[0], "key": header("x-api-key") }));
    if let Some(to) = c["redirect"].as_str() {
        return send("307 Temporary Redirect", &format!("Location: {to}\r\n"), "");
    }
    if let Some(n) = c["refuse"].as_u64() {
        return send(&format!("{n} No"), "", "no");
    }
    if !head[0].starts_with("POST") {
        return send("405 Method Not Allowed", "", "");
    }
    let m: Value = serde_json::from_slice(&body).unwrap_or_default();
    if m["method"] == "notifications/cancelled" {
        note(&c, json!({ "cancelled": m["params"]["requestId"] }));
    }
    match answer(&c, &m, open) {
        Some(a) => send("200 OK", "Content-Type: application/json\r\n", &a.to_string()),
        None => send("202 Accepted", "", ""),
    }
}
