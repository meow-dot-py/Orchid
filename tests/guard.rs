//! The API answers Orchid's own page and programs on this PC, nobody else
//! (spec 06 §1, decision 0051).

mod common;

use common::api::*;
use serde_json::{json, Value};
use std::io::{Read, Write};

/// One request, exactly as written. Returns the status and the whole answer.
fn send(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    s.write_all(format!("{text}\r\n{body}").as_bytes()).unwrap();
    // The event stream never ends: its head is enough.
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n @ 1..) = s.read(&mut chunk) {
        out.extend_from_slice(&chunk[..n]);
        if path.starts_with("/api/events") {
            break;
        }
    }
    let out = String::from_utf8_lossy(&out).into_owned();
    (out.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0), out)
}

fn port_of(h: &H) -> u16 {
    url::Url::parse(&h.url("/config")).unwrap().port().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_call() {
    let h = H::new().await;
    let port = port_of(&h);
    let (own, evil) = (format!("127.0.0.1:{port}"), format!("evil.example:{port}"));
    let (page, local) = (format!("http://{own}"), format!("localhost:{port}"));
    // A read, writes with and without a body, an upload, the event stream.
    let sid = h.c.post(h.url("/sessions")).json(&json!({})).send().await.unwrap().json::<Value>().await.unwrap()["session"]["id"].as_str().unwrap().to_string();
    let upload = format!("/api/sessions/{sid}/files");
    let form = "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"up.txt\"\r\n\r\nhi\r\n--x--\r\n";
    let calls: [(&str, &str, &str, &str); 5] = [
        ("GET", "/api/config", "", ""),
        ("POST", "/api/engine/unload", "", ""),
        ("PATCH", &format!("/api/sessions/{sid}"), "application/json", "{\"title\":\"theirs\"}"),
        ("POST", &upload, "multipart/form-data; boundary=x", form),
        ("GET", "/api/events", "", ""),
    ];
    let bad_hosts: [&[(&str, &str)]; 9] = [
        &[],
        &[("Host", &evil)],
        &[("Host", "")],
        &[("Host", "127.0.0.1.evil.example")],
        &[("Host", "127.0.0.1:")],
        &[("Host", "127.0.0.1:+80")],
        &[("Host", "127.0.0.2")],
        &[("Host", "x@127.0.0.1")],
        &[("Host", &own), ("Host", &evil)],
    ];
    let (local_page, evil_page, other_port) = (format!("http://{local}"), format!("http://{evil}"), "http://127.0.0.1:1".to_string());
    let bad_origins: [&[(&str, &str)]; 11] = [
        &[("Host", &own), ("Origin", "https://evil.example")],
        &[("Host", &own), ("Origin", "null")],
        &[("Host", &own), ("Origin", "")],
        &[("Host", &own), ("Origin", &other_port)],
        &[("Host", &own), ("Origin", &local_page)],
        &[("Host", &local), ("Origin", &local_page)],
        &[("Host", &local), ("Sec-Fetch-Site", "same-origin")],
        &[("Host", &own), ("Origin", &page), ("Origin", "https://evil.example")],
        &[("Host", &own), ("Sec-Fetch-Site", "cross-site")],
        &[("Host", &own), ("Sec-Fetch-Site", "same-site")],
        &[("Host", &evil), ("Origin", &evil_page), ("Sec-Fetch-Site", "same-origin")],
    ];
    for (method, path, kind, body) in calls {
        let with = |extra: &[(&str, &str)]| {
            let mut hs = extra.to_vec();
            if !kind.is_empty() {
                hs.push(("Content-Type", kind));
            }
            send(port, method, path, &hs, body)
        };
        for hs in bad_hosts {
            let (status, text) = with(hs);
            // Without a Host the server itself may answer first.
            assert!(status == 403 || (hs.is_empty() && status == 400), "{method} {path} {hs:?}: {text}");
        }
        for hs in bad_origins {
            let (status, text) = with(hs);
            assert_eq!(status, 403, "{method} {path} {hs:?}: {text}");
            assert!(text.contains("foreign_") && text.to_ascii_lowercase().contains("cache-control: no-store"), "{text}");
        }
        assert_eq!(h.get(&format!("/sessions/{sid}")).await["session"]["title"], "New chat");
        assert_eq!(h.get(&format!("/sessions/{sid}/files")).await["files"], json!([]));
    }
    // Orchid's page, a script, and `localhost` from a program or typed.
    let good: [&[(&str, &str)]; 6] = [
        &[("Host", &own), ("Origin", &page), ("Sec-Fetch-Site", "same-origin")],
        &[("Host", &own), ("Sec-Fetch-Site", "same-origin")],
        &[("Host", &own), ("Sec-Fetch-Site", "none")],
        &[("Host", &own)],
        &[("Host", &local)],
        &[("Host", &local), ("Sec-Fetch-Site", "none")],
    ];
    for hs in good {
        for path in ["/api/config", "/api/events"] {
            assert_eq!(send(port, "GET", path, hs, "").0, 200, "{path} {hs:?}");
        }
    }
    // A socket says where it comes from.
    let socket = |origin: Option<&str>| {
        let mut hs = vec![("Host", own.as_str()), ("Upgrade", "websocket"), ("Sec-WebSocket-Version", "13"), ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")];
        hs.extend(origin.map(|o| ("Origin", o)));
        send(port, "GET", "/api/terminals/x/ws", &hs, "").0
    };
    assert_eq!((socket(None), socket(Some("https://evil.example"))), (403, 403));
    assert_ne!(socket(Some(&page)), 403);
}

/// How what Orchid serves may be used.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_browser_may_do_with_it() {
    let h = H::new().await;
    let port = port_of(&h);
    let own = format!("127.0.0.1:{port}");
    let get = |path: &str, host: &str, site: &str| {
        let (status, text) = send(port, "GET", path, &[("Host", host), ("Sec-Fetch-Site", site)], "");
        (status, text.to_ascii_lowercase())
    };
    // A link on another site can still open Orchid, but not in a frame.
    let (status, page) = get("/", &own, "cross-site");
    assert!(status == 200 && page.contains("content-security-policy: frame-ancestors 'none'") && page.contains("x-content-type-options: nosniff"), "{page}");
    assert!(!page.contains("access-control-allow"), "{page}");
    assert_eq!(get("/", "evil.example", "same-origin").0, 403);
    // `localhost` leads to where the page lives.
    let (status, text) = get("/x?y=1", &format!("localhost:{port}"), "none");
    assert!(status == 307 && text.contains(&format!("location: http://{own}/x?y=1")), "{text}");

    let sid = h.c.post(h.url("/sessions")).json(&json!({})).send().await.unwrap().json::<Value>().await.unwrap()["session"]["id"].as_str().unwrap().to_string();
    h.c.put(h.url(&format!("/sessions/{sid}/files/a.html"))).json(&json!({ "content": "<script>1</script>" })).send().await.unwrap();
    for raw in ["", "?raw=true"] {
        let (status, text) = get(&format!("/api/sessions/{sid}/files/a.html{raw}"), &own, "same-origin");
        assert!(status == 200 && text.contains("content-security-policy: sandbox;") && text.contains("nosniff"), "{text}");
    }
    for (name, sandboxed) in [("a.svg", true), ("a.pdf", true), ("a.xhtml", true), ("a.unknown", true), ("a.png", false)] {
        h.c.put(h.url(&format!("/sessions/{sid}/files/{name}"))).json(&json!({ "content": "x" })).send().await.unwrap();
        let (status, text) = get(&format!("/api/sessions/{sid}/files/{name}?raw=true"), &own, "same-origin");
        assert!(status == 200 && text.contains("policy: sandbox;") == sandboxed && text.contains("frame-ancestors 'none'"), "{text}");
    }
}
