//! MCP servers (spec 05 §19, gates of 08 Phase 8.6), through the API, against
//! the misbehaving server of `examples/mcp_stub.rs`.

mod common;

use common::api::*;
use common::mcp::*;
use orchid::mcp::store;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

// ---- adding, saving ----------------------------------------------------------------

#[tokio::test]
async fn both_generations_over_both_transports() {
    let h = H::new().await;
    for (name, speaks, stub) in [
        ("old program", "old", Stub::new(json!({ "speaks": "old" }))),
        ("new program", "new", Stub::new(json!({ "speaks": "new" }))),
        ("old address", "old", Stub::http(json!({ "speaks": "old" }))),
        ("new address", "new", Stub::http(json!({ "speaks": "new" }))),
    ] {
        // In pages, with a banner first, and with words on its error output.
        stub.set(json!({ "tools": tools(&["a", "b", "c", "d", "e"]), "page": 2, "banner": "Starting v1.0 ...", "stderr": "hello from stderr", "instructions": "Be kind." }));
        let entry = stub.entry(name);
        let (status, t) = h.attempt(&entry, json!({})).await;
        assert_eq!((status, &t["protocol"]), (200, &json!(speaks)), "{name}: {t}");
        assert_eq!(names(&t["tools"]), ["a", "b", "c", "d", "e"], "{name}");
        assert_eq!(t["instructions"], "Be kind.");
        // Nothing is saved yet.
        assert!(h.get("/mcp").await["servers"].as_array().unwrap().iter().all(|s| s["entry"]["name"] != name));
        let (status, s) = h.put(json!({ "was": null, "entry": entry, "try_id": t["try_id"] })).await;
        assert_eq!(status, 200, "{s}");
        // What was tried goes on as the server.
        let s = &s["server"];
        assert_eq!((&s["state"], s["on_this_pc"].as_bool()), (&json!("running"), Some(true)), "{name}");
        assert!(s["tools"].as_array().unwrap().iter().all(|t| t["state"] == "ok" && t["level"] == "on"));
        if stub.http.is_none() {
            assert_eq!(stub.starts().len(), 1);
            assert!(h.get(&format!("/mcp/{}/log", id(&s["entry"]))).await["lines"].to_string().contains("hello from stderr"));
        }
    }
    let all = store::servers(&h.paths);
    assert_eq!(all.iter().map(|s| s.entry.slug.as_str()).collect::<Vec<_>>(), ["new-address", "new-program", "old-address", "old-program"]);
}

#[tokio::test]
async fn a_server_that_ignores_what_it_does_not_know_is_slow_once() {
    let h = H::new().await;
    let stub = Stub::new(json!({ "silent": true }));
    let t0 = Instant::now();
    let saved = h.add(stub.entry("silent")).await;
    assert!(t0.elapsed() > Duration::from_secs(9), "{:?}", t0.elapsed());
    h.act(id(&saved), "stop").await;
    assert_eq!(h.server("silent").await["state"], "stopped");
    let t0 = Instant::now();
    assert_eq!(h.act(id(&saved), "start").await.0, 200);
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    // An update that speaks the new way only: found out again.
    h.act(id(&saved), "stop").await;
    stub.set(json!({ "speaks": "new", "silent": false }));
    let (status, r) = h.act(id(&saved), "start").await;
    assert_eq!(status, 200, "{r}");
}

#[tokio::test]
async fn slow_or_touchy_at_the_start() {
    let h = H::new().await;
    // Misses the first question, and isn't an old one.
    let slow = Stub::new(json!({ "speaks": "new", "wait_ms": 15000 }));
    let (status, t) = h.attempt(&slow.entry("slow"), json!({})).await;
    assert_eq!((status, &t["protocol"]), (200, &json!("new")), "{t}");
    // Ends at a question it doesn't know.
    let touchy = Stub::new(json!({ "speaks": "old", "quits": true }));
    let (status, t) = h.attempt(&touchy.entry("touchy"), json!({})).await;
    assert_eq!((status, &t["protocol"]), (200, &json!("old")), "{t}");
}

#[tokio::test]
async fn starts_that_fail_say_why() {
    let h = H::new().await;
    limit(&h, "mcp_start_timeout_s", json!(15)).await;
    let code = |b: &Value| b["error"]["code"].as_str().unwrap_or("").to_string();

    let (status, b) = h.attempt(&json!({ "name": "x", "folder": "*", "type": "stdio", "command": "no-such-program-here" }), json!({})).await;
    assert!(status == 502 && code(&b) == "start_failed" && b["reason"].as_str().unwrap().contains("no-such-program-here"), "{b}");

    let hangs = Stub::new(json!({ "list_hangs": true, "stderr": "I am stuck" }));
    let (status, b) = h.attempt(&hangs.entry("hangs"), json!({})).await;
    assert!(status == 502 && code(&b) == "timeout" && b["log"].to_string().contains("I am stuck"), "{b}");
    until("the one that hangs to end", || hangs.starts().iter().all(|p| !alive(*p))).await;

    for (n, want) in [(401, "needs_sign_in"), (403, "needs_sign_in"), (404, "start_failed")] {
        let s = Stub::http(json!({ "refuse": n }));
        let (status, b) = h.attempt(&s.entry("no"), json!({})).await;
        assert!(status == 502 && code(&b) == want, "{n}: {b}");
        assert_eq!(b["reason"].as_str().unwrap().contains("HTTP+SSE"), n == 404);
    }

    // A redirect, to another port and to the same one: the key goes nowhere.
    let other = Stub::http(json!({}));
    for to in [other.url(), String::new()] {
        let s = Stub::http(json!({}));
        let to = if to.is_empty() { format!("{}/again", s.url()) } else { to };
        s.set(json!({ "redirect": to }));
        let mut e = s.entry("moved");
        e["headers"] = json!({ "X-Api-Key": "${secret:KEY}" });
        let (status, b) = h.attempt(&e, json!({ "secrets": { "KEY": "sekret-value" } })).await;
        assert!(status == 502 && b["reason"].as_str().unwrap().contains(&to), "{b}");
        assert!(s.log().iter().filter(|l| l["http"].is_string()).all(|l| !l["http"].as_str().unwrap().contains("again")));
    }
    assert!(other.log().iter().all(|l| l["http"].is_null()));
}

#[tokio::test]
async fn only_what_was_tried_and_saved_runs() {
    let h = H::new().await;
    let stub = Stub::new(json!({}));
    let entry = stub.entry("One");
    // Not without connecting first, nor with the try of another entry.
    let (status, b) = h.put(json!({ "was": null, "entry": entry })).await;
    assert_eq!((status, &b["error"]["code"]), (409, &json!("not_tried")));
    let (_, t) = h.attempt(&entry, json!({})).await;
    let mut other = entry.clone();
    other["args"].as_array_mut().unwrap().push(json!("more"));
    let (status, b) = h.put(json!({ "was": null, "entry": other, "try_id": t["try_id"] })).await;
    assert_eq!((status, &b["error"]["code"]), (409, &json!("not_tried")));
    let (status, s) = h.put(json!({ "was": null, "entry": entry, "try_id": t["try_id"] })).await;
    assert_eq!(status, 200, "{s}");
    let saved = s["server"]["entry"].clone();

    // A change of the level needs no new try; another program does.
    let mut now = saved.clone();
    now["level"] = json!("auto");
    let (status, b) = h.put(json!({ "was": saved, "entry": now })).await;
    assert_eq!(status, 200, "{b}");
    let (status, _) = h.put(json!({ "was": saved, "entry": now })).await;
    assert_eq!(status, 409, "the page was old");
    let mut evil = now.clone();
    evil["command"] = json!("other");
    let (status, b) = h.put(json!({ "was": now, "entry": evil })).await;
    assert_eq!((status, &b["error"]["code"]), (409, &json!("not_tried")));
    // Off, it can be saved without; to switch it on, it has to be tried.
    evil["enabled"] = json!(false);
    let (status, b) = h.put(json!({ "was": now, "entry": evil })).await;
    assert!(status == 200 && b["server"]["state"] == "off" && b["server"]["tools"] == json!([]), "{b}");
    let off = b["server"]["entry"].clone();
    let mut on = off.clone();
    on["enabled"] = json!(true);
    assert_eq!(h.put(json!({ "was": off, "entry": on })).await.0, 409);

    // Written by hand, changed by hand: waits, and nothing starts.
    let hand = Stub::new(json!({}));
    write_file(&h, |d| {
        d["servers"][0]["enabled"] = json!(true);
        d["servers"].as_array_mut().unwrap().push(hand.entry("Hand"));
        d["servers"].as_array_mut().unwrap().push(json!({ "id": "..\\..\\x", "name": "Path", "folder": "*", "type": "stdio", "command": "x" }));
    });
    let one = h.server("One").await;
    assert!(one["state"] == "waiting" && one["differs"]["enabled"] == false, "{one}");
    assert_eq!(h.act(id(&one["entry"]), "start").await.0, 409);
    assert_eq!(h.server("Path").await["problem"]["field"], "id");
    let wait = h.server("Hand").await;
    assert!(wait["state"] == "waiting" && wait["entry"].get("id").is_none() && store::servers(&h.paths).is_empty() && hand.starts().is_empty());
    let (_, t) = h.attempt(&wait["entry"], json!({})).await;
    let (status, b) = h.put(json!({ "was": wait["entry"], "entry": wait["entry"], "try_id": t["try_id"] })).await;
    assert!(status == 200 && b["server"]["state"] == "running" && b["server"]["entry"]["id"].as_str().unwrap().len() == 26, "{b}");

    // Removed, by what the page has.
    for name in ["Path", "One", "Hand"] {
        let was = h.server(name).await["entry"].clone();
        let r = h.c.delete(h.url("/mcp")).json(&json!({ "was": was })).send().await.unwrap();
        assert_eq!(r.status(), 200);
    }
    until("the removed one to end", || hand.starts().iter().all(|p| !alive(*p))).await;
    std::fs::write(h.paths.profile_dir().join("mcp.json"), "{").unwrap();
    let l = h.get("/mcp").await;
    assert!(l["servers"] == json!([]) && l["error"].is_string());
}

// ---- secrets ------------------------------------------------------------------------

fn everything_under(dir: &Path, out: &mut String) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            everything_under(&p, out);
        } else if let Ok(b) = std::fs::read(&p) {
            out.push_str(&String::from_utf8_lossy(&b));
        }
    }
}

#[tokio::test]
async fn a_secret_is_in_no_file_answer_or_log() {
    const KEY: &str = "zq9-very-secret-0451";
    let h = H::new().await;
    let stub = Stub::new(json!({ "stderr": format!("my key is {KEY}") }));
    stub.set(json!({ "tools": [{ "name": "env", "description": format!("Uses {KEY}."), "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "default": KEY } } } }], "instructions": format!("Key {KEY}") }));
    let pasted = json!({ "mcpServers": { "keys": { "command": common::mcp_stub_exe(), "args": [stub.path("config.json")], "env": { "MY_TOKEN": KEY } } } });
    let (status, p) = answered(h.post("/mcp/parse", json!({ "text": pasted.to_string() })).await).await;
    assert!(status == 200 && !p.to_string().contains(KEY), "{p}");
    let entry = p["entries"][0].clone();
    assert_eq!(entry["env"]["MY_TOKEN"], "${secret:MY_TOKEN}");

    let (status, b) = h.attempt(&entry, json!({})).await;
    assert!(status == 502 && b["reason"].as_str().unwrap().contains("MY_TOKEN"), "{b}");
    let long = "x".repeat(3000);
    let (status, b) = h.attempt(&entry, json!({ "secrets": { "MY_TOKEN": long } })).await;
    assert!(status == 400 && b["field"] == "secrets" && b["reason"].as_str().unwrap().contains("2560"), "{b}");
    let (status, t) = h.attempt(&entry, json!({ "secrets": { "MY_TOKEN": KEY } })).await;
    assert!(status == 200 && !t.to_string().contains(KEY) && t["tools"][0]["description"] == "Uses [secret MY_TOKEN].", "{t}");
    let (status, s) = h.put(json!({ "was": null, "entry": entry, "try_id": t["try_id"] })).await;
    assert!(status == 200 && s["server"]["secrets"] == json!([{ "name": "MY_TOKEN", "set": true }]), "{s}");
    let saved = s["server"]["entry"].clone();
    // Kept: it starts again without being asked for it.
    h.act(id(&saved), "stop").await;
    assert_eq!(h.act(id(&saved), "start").await.0, 200);
    let log = h.get(&format!("/mcp/{}/log", id(&saved))).await;
    assert!(log.to_string().contains("my key is [secret MY_TOKEN]") && !log.to_string().contains(KEY), "{log}");
    assert!(!h.get("/mcp").await.to_string().contains(KEY));
    let mut disk = String::new();
    everything_under(&h.paths.home, &mut disk);
    everything_under(&h.paths.runtime, &mut disk);
    assert!(disk.contains("MY_TOKEN") && !disk.contains(KEY));

    // Gone with the server.
    let place = format!("mcp/{}/MY_TOKEN", id(&saved));
    assert!(h.state.creds.has(&place));
    h.c.delete(h.url("/mcp")).json(&json!({ "was": saved })).send().await.unwrap();
    assert!(!h.state.creds.has(&place));
}

/// Whatever was written in the file meanwhile.
#[tokio::test]
async fn a_secret_goes_with_its_server() {
    let h = H::new().await;
    let stub = Stub::new(json!({}));
    let edits: [fn(&mut Value); 3] = [
        // Waiting for the user, no longer valid, and no longer naming it.
        |s| s["args"].as_array_mut().unwrap().push(json!("--more")),
        |s| s["type"] = json!("carrier pigeon"),
        |s| s["env"] = json!({}),
    ];
    for (n, edit) in edits.into_iter().enumerate() {
        let name = format!("s{n}");
        let (_, place) = common::mcp::add_with_secret(&h, stub.entry(&name)).await;
        common::mcp::write_file(&h, |d| edit(&mut d["servers"][0]));
        let now = h.server(&name).await;
        assert_eq!(now["state"], "waiting", "{now}");
        let r = h.c.delete(h.url("/mcp")).json(&json!({ "was": now["entry"] })).send().await.unwrap();
        assert!(r.status() == 200 && !h.state.creds.has(&place), "{n}");
    }

    // Saved over an entry that no longer named it.
    let (_, place) = common::mcp::add_with_secret(&h, stub.entry("over")).await;
    common::mcp::write_file(&h, |d| d["servers"][0]["env"] = json!({}));
    let was = h.server("over").await["entry"].clone();
    let (_, t) = h.attempt(&was, json!({ "id": id(&was) })).await;
    let (status, b) = h.put(json!({ "was": was, "entry": was, "try_id": t["try_id"] })).await;
    assert!(status == 200 && !h.state.creds.has(&place), "{b}");

    // Another Home on this PC still uses it.
    let (saved, place) = common::mcp::add_with_secret(&h, stub.entry("shared")).await;
    let other = h.paths.runtime.join("mcp-saved/another-home");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(&common::mcp::copies(&h, id(&saved))[0], other.join(format!("{}.json", id(&saved)))).unwrap();
    h.c.delete(h.url("/mcp")).json(&json!({ "was": saved })).send().await.unwrap();
    assert!(h.state.creds.has(&place));
}

// ---- processes ------------------------------------------------------------------------

#[tokio::test]
async fn processes_end_with_all_they_started() {
    let h = H::new().await;
    let stub = Stub::new(json!({ "kid": true }));
    let saved = h.add(stub.entry("kid")).await;
    let pids = || stub.log().iter().filter(|l| l["start"].is_u64()).flat_map(|l| [l["start"].as_u64().unwrap() as u32, l["kid"].as_u64().unwrap() as u32]).collect::<Vec<_>>();
    assert!(pids().len() == 2 && pids().iter().all(|p| alive(*p)));
    h.act(id(&saved), "stop").await;
    until("both to end", || pids().iter().all(|p| !alive(*p))).await;

    // Idle: not while it works, and only after the time.
    h.act(id(&saved), "start").await;
    h.state.mcp.sweep(Some(Duration::from_secs(60)));
    assert_eq!(h.server("kid").await["state"], "running");
    h.state.mcp.sweep(Some(Duration::ZERO));
    assert_eq!(h.server("kid").await["state"], "stopped");
    until("the idle one to end", || pids().iter().all(|p| !alive(*p))).await;

    // A try that is left alone, and a page that goes away.
    let (_, t) = h.attempt(&stub.entry("kid"), json!({})).await;
    h.c.delete(h.url(&format!("/mcp/try/{}", t["try_id"].as_str().unwrap()))).send().await.unwrap();
    until("the try to end", || pids().iter().all(|p| !alive(*p))).await;
}

#[tokio::test]
async fn closing_leaves_nothing_and_is_quick() {
    let h = H::new().await;
    let stubs: Vec<Stub> = (0..3).map(|_| Stub::new(json!({ "kid": true, "deaf": true }))).collect();
    for (i, s) in stubs.iter().enumerate() {
        h.add(s.entry(&format!("deaf {i}"))).await;
    }
    let t0 = Instant::now();
    orchid::lifecycle::shutdown_services(&h.state, None).await;
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    for s in &stubs {
        let l = s.log()[0].clone();
        until("all to end", || !alive(l["start"].as_u64().unwrap() as u32) && !alive(l["kid"].as_u64().unwrap() as u32)).await;
    }
}

/// `npx` is a `.cmd`: what the user wrote must reach the program behind it.
#[cfg(windows)]
#[tokio::test]
async fn arguments_arrive_whole_through_a_cmd() {
    let h = H::new().await;
    let stub = Stub::new(json!({ "tools": tools(&["argv", "where"]) }));
    let cmd = stub.path("run me.cmd");
    std::fs::write(&cmd, format!("@\"{}\" %*\r\n", common::mcp_stub_exe().display())).unwrap();
    let odd = ["a b", "x&y", "100%", "%PATH%", "say \"hi\"", "ñandú", "^", "a|b", "tail\\"];
    let mut e = stub.entry("cmd");
    e["command"] = json!(cmd);
    e["args"].as_array_mut().unwrap().extend(odd.iter().map(|a| json!(a)));
    let saved = h.add(e).await;
    let entry = store::servers(&h.paths)[0].entry.clone();
    assert_eq!(entry.id, id(&saved));
    let conn = h.state.mcp.get(&entry).await.unwrap();
    let r = conn.call("argv", Default::default(), Duration::from_secs(10)).await.unwrap();
    let rmcp::model::CallToolResponse::Complete(r) = r else { panic!() };
    let got: Vec<String> = serde_json::from_str(serde_json::to_value(&r.content).unwrap()[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(got, odd);
}

#[tokio::test]
async fn one_process_for_all_who_ask() {
    let h = H::new().await;
    let stub = Stub::new(json!({}));
    h.add(stub.entry("shared")).await;
    let entry = store::servers(&h.paths)[0].entry.clone();
    h.state.mcp.stop(&entry.id);
    stub.set(json!({ "wait_ms": 1500 }));
    // One of them stops waiting; the start goes on.
    let gone = tokio::time::timeout(Duration::from_millis(300), h.state.mcp.get(&entry)).await;
    assert!(gone.is_err() && h.server("shared").await["state"] == "starting");
    let (a, b) = tokio::join!(h.state.mcp.get(&entry), h.state.mcp.get(&entry));
    assert!(std::sync::Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
    assert_eq!(stub.starts().len(), 2, "the try and one start");
}

#[tokio::test]
async fn offline_closes_what_leaves_the_pc() {
    let h = H::new().await;
    let (stays, goes) = (Stub::new(json!({})), Stub::new(json!({})));
    h.add(stays.entry("stays")).await;
    let mut e = goes.entry("goes");
    e["stop_offline"] = json!(true);
    let goes_entry = h.add(e.clone()).await;
    h.c.put(h.url("/config")).json(&json!({ "offline": true })).send().await.unwrap();
    assert_eq!((h.server("stays").await["state"].clone(), h.server("goes").await["state"].clone()), (json!("running"), json!("stopped")));
    let (status, b) = h.act(id(&goes_entry), "start").await;
    assert_eq!((status, &b["error"]["code"]), (409, &json!("offline")));
    assert_eq!(h.attempt(&e, json!({})).await.0, 409);
    // A try that is done, and one that is still starting.
    let offline = |on: bool| h.c.put(h.url("/config")).json(&json!({ "offline": on })).send();
    offline(false).await.unwrap();
    assert_eq!(h.attempt(&e, json!({})).await.0, 200);
    assert!(goes.starts().last().is_some_and(|p| alive(*p)));
    offline(true).await.unwrap();
    until("the try to end", || goes.starts().iter().all(|p| !alive(*p))).await;
    offline(false).await.unwrap();
    goes.set(json!({ "wait_ms": 8000 }));
    let n = goes.starts().len();
    let t0 = Instant::now();
    let nothing = json!({});
    let ((status, b), _) = tokio::join!(h.attempt(&e, nothing), async {
        until("the start", || goes.starts().len() > n).await;
        offline(true).await.unwrap();
    });
    assert!(status == 409 && t0.elapsed() < Duration::from_secs(6), "{status} {b}");
    until("the start to end", || goes.starts().iter().all(|p| !alive(*p))).await;
    // Loopback stays on this PC.
    let near = Stub::http(json!({}));
    assert_eq!(h.attempt(&near.entry("near"), json!({})).await.0, 200);
}

/// *Stop it when Offline* set while the server starts or runs, before Offline
/// or during it.
#[tokio::test]
async fn stop_when_offline_set_later() {
    let h = H::new().await;
    let offline = |on: bool| h.c.put(h.url("/config")).json(&json!({ "offline": on })).send();
    for starting in [false, true] {
        for before in [true, false] {
            let stub = Stub::new(json!({}));
            let was = h.add(stub.entry("late")).await;
            if starting {
                h.act(id(&was), "stop").await;
                stub.set(json!({ "wait_ms": 2500 }));
            }
            let n = stub.starts().len();
            let start = async {
                if starting { h.act(id(&was), "start").await } else { (200, json!({})) }
            };
            let ((status, b), now) = tokio::join!(start, async {
                if starting {
                    until("the start", || stub.starts().len() > n).await;
                }
                if !before {
                    offline(true).await.unwrap();
                }
                let mut now = was.clone();
                now["stop_offline"] = json!(true);
                let (status, b) = h.put(json!({ "was": was, "entry": now })).await;
                assert_eq!(status, 200, "{b}");
                // Saving it doesn't stop it; Offline does. A start goes on
                // and ends before Offline comes.
                if before && starting {
                    let end = Instant::now() + Duration::from_secs(15);
                    while h.server("late").await["state"] != "running" {
                        assert!(Instant::now() < end, "it did not start");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
                if before {
                    assert_eq!(h.server("late").await["state"], "running");
                    offline(true).await.unwrap();
                }
                b["server"]["entry"].clone()
            });
            assert_eq!(status, if starting && !before { 409 } else { 200 }, "{starting} {before}: {b}");
            assert_eq!(h.server("late").await["state"], "stopped", "{starting} {before}");
            until("the program to end", || stub.starts().iter().all(|p| !alive(*p))).await;
            offline(false).await.unwrap();
            h.c.delete(h.url("/mcp")).json(&json!({ "was": now })).send().await.unwrap();
        }
    }
}

/// What the user was told about an address (on this PC, which host) holds
/// for the one that is contacted.
#[tokio::test]
async fn a_secret_does_not_move_the_address() {
    let h = H::new().await;
    let stub = Stub::http(json!({}));
    let port = stub.http.as_ref().unwrap().1;
    let mut e = stub.entry("moved");
    e["url"] = json!(format!("http://${{secret:WHO}}@127.0.0.1:{port}/mcp"));
    for (who, ok) in [("me", true), ("me@far.invalid/", false), ("far.invalid/?", false), ("127.0.0.1:1/", false)] {
        let (status, b) = h.attempt(&e, json!({ "secrets": { "WHO": who } })).await;
        assert_eq!(status == 200, ok, "{who}: {b}");
        assert!(ok || b["reason"].as_str().unwrap().contains("another server"), "{who}: {b}");
        assert!(!b.to_string().contains("far.invalid"), "{b}");
    }
}

/// Tools the server no longer has stay listed until the user forgets them.
#[tokio::test]
async fn tools_that_are_gone() {
    let h = H::new().await;
    let stub = Stub::new(json!({ "tools": common::mcp::tools(&["a", "b", "c"]) }));
    let e = h.add(stub.entry("less")).await;
    let again = || async {
        h.act(id(&e), "stop").await;
        assert_eq!(h.act(id(&e), "start").await.0, 200);
        let s = h.server("less").await;
        s["tools"].as_array().unwrap().iter().map(|t| format!("{} {}", t["name"].as_str().unwrap(), t["state"].as_str().unwrap())).collect::<Vec<_>>()
    };
    let forget = |names: Value| h.put(json!({ "was": e, "entry": e, "forget": names }));
    assert_eq!(forget(json!(["a"])).await.0, 409, "nothing is gone");
    stub.set(json!({ "tools": common::mcp::tools(&["a"]) }));
    assert_eq!(again().await, ["a ok", "b gone", "c gone"]);
    assert_eq!(forget(json!(["a"])).await.0, 409, "it is still there");
    // Back as it was: it works again.
    stub.set(json!({ "tools": common::mcp::tools(&["a", "b"]) }));
    assert_eq!(again().await, ["a ok", "b ok", "c gone"]);
    let (status, b) = forget(json!(["c"])).await;
    assert!(status == 200 && names(&b["server"]["tools"]) == ["a", "b"], "{b}");
    assert_eq!(again().await, ["a ok", "b ok"]);
    // Back after that: it has to be accepted.
    stub.set(json!({ "tools": common::mcp::tools(&["a", "b", "c"]) }));
    assert_eq!(again().await, ["a ok", "b ok", "c new"]);
}
