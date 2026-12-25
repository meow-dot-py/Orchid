//! Background processes (spec 05-agent §20, decision 0051, Phase 8.7).

mod common;

use common::api::*;
use common::mcp::{alive, until};
use orchid::processes::State;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

/// A command line that runs the stub.
fn stub(args: &[&str]) -> String {
    let exe = common::proc_stub_exe();
    let words: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
    format!("{}'{}' {}", if cfg!(windows) { "& " } else { "" }, exe.display(), words.join(" "))
}

fn start(command: &str) -> Script {
    call("run_command", json!({ "command": command, "background": true }))
}

fn check(args: Value) -> Script {
    call("check_process", args)
}

fn calls(fin: &Value) -> Vec<Value> {
    fin["data"]["message"]["rounds"].as_array().unwrap().iter().flat_map(|r| r["tool_calls"].as_array().unwrap().clone()).collect()
}

fn text(call: &Value) -> &str {
    call["output"].as_str().unwrap()
}

/// One turn without cards; its calls.
async fn turn(h: &H, sid: &str, script: Vec<Script>) -> Vec<Value> {
    let (cards, fin) = turn_with(h, sid, json!([]), script, yes()).await;
    assert!(cards.is_empty(), "{cards:?}");
    calls(&fin)
}

async fn set(h: &H, limits: Value) {
    let r = h.c.put(h.url("/config")).json(&json!({ "limits": limits })).send().await.unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
}

async fn processes(h: &H, sid: &str) -> Vec<Value> {
    h.get(&format!("/sessions/{sid}/processes")).await["processes"].as_array().unwrap().clone()
}

/// The two process ids `family` and `leave` write down.
async fn family(file: &Path) -> Vec<u32> {
    until("the family", || std::fs::read_to_string(file).is_ok_and(|t| t.contains(' '))).await;
    std::fs::read_to_string(file).unwrap().split(' ').map(|p| p.parse().unwrap()).collect()
}

/// The last request the model got, as one text.
fn last_request(h: &H) -> Value {
    h.mock.seen.lock().unwrap().iter().rev().find(|r| r["stream"] == true).unwrap().clone()
}

fn user_text(request: &Value) -> String {
    let last = request["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "user").unwrap();
    last["content"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_is_started_checked_changed_and_stopped() {
    let h = H::new().await;
    let tmp = tempfile::TempDir::new().unwrap();
    // Every kind of quote PowerShell ends a string at, and its wildcards.
    let dir = tmp.path().join("it's [what’s] ‘new‛");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("page.txt"), "first").unwrap();
    let sid = chat_with(&h, "m", Some(&dir)).await;
    let c = turn(&h, &sid, vec![start(&stub(&["serve", "page.txt"]))]).await;
    let out = text(&c[0]);
    assert!(out.starts_with("Started p1 in the background.\np1 is running, for ") && c[0]["status"] == "done", "{out}");
    let at = out.split("Listening on ").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let page = || async { h.c.get(&at).send().await.unwrap().text().await.unwrap() };
    assert_eq!(page().await, "first", "it goes on after the answer");
    let list = processes(&h, &sid).await;
    assert_eq!((&list[0]["id"], &list[0]["state"], &list[0]["unread"]), (&json!("p1"), &json!("running"), &json!(true)));
    assert_eq!(list[0]["folder"].as_str().unwrap(), dir.canonicalize().unwrap().to_string_lossy().trim_start_matches(r"\\?\"));

    let c = turn(&h, &sid, vec![call("write_file", json!({ "path": "@/page.txt", "content": "second" })), check(json!({ "id": "p1", "wait_s": 0 }))]).await;
    assert!(text(&c[1]).contains("GET /") && !text(&c[1]).contains("Listening"), "only what is new: {}", text(&c[1]));
    assert_eq!(page().await, "second");
    let c = turn(&h, &sid, vec![call("stop_process", json!({ "id": "p1" })), check(json!({ "id": "p1" }))]).await;
    assert!(text(&c[0]).starts_with("p1 was stopped (by the model) after "), "{}", text(&c[0]));
    assert!(text(&c[1]).contains("No new output."), "{}", text(&c[1]));
    assert!(h.c.get(&at).send().await.is_err(), "the port is free");
    for (kind, state) in [("process.started", "running"), ("process.ended", "stopped")] {
        h.wait(kind, |e| e["type"] == kind && e["session_id"] == sid.as_str() && e["data"]["process"]["state"] == state).await;
    }
    let r = h.get(&format!("/sessions/{sid}/processes/p1/output?since=0")).await;
    assert!(r["text"].as_str().unwrap().starts_with("Listening on ") && r["line"] == "" && r["dropped"] == 0, "{r}");
    let next = r["next"].as_u64().unwrap();
    assert_eq!(h.get(&format!("/sessions/{sid}/processes/p1/output?since={next}")).await["text"], "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_waits_as_told_and_repeats_only_with_news() {
    let h = H::new().await;
    // Long enough for a busy PC; the wait ends with the command.
    set(&h, json!({ "background_first_wait_s": 20 })).await;
    let sid = chat_with(&h, "m", None).await;
    // One that fails is told at once. PowerShell makes every failure a 1, as
    // it does for a plain run_command.
    let code = if cfg!(windows) { 1 } else { 3 };
    let c = turn(&h, &sid, vec![start(&stub(&["fail"]))]).await;
    assert!(c[0]["status"] == "error" && c[0]["exit_code"] == code && text(&c[0]).contains("no such port"), "{}", c[0]);

    set(&h, json!({ "background_first_wait_s": 4 })).await;
    let c = turn(
        &h,
        &sid,
        vec![
            start(&stub(&["say", "early", "0", "ready", "6000", "bye", "1500", "end"])),
            check(json!({ "id": "p2", "wait_for": "ready", "wait_s": 60 })),
            check(json!({ "id": "p2", "wait_s": 60 })),
        ],
    )
    .await;
    assert!(text(&c[0]).contains("early"));
    assert!(text(&c[1]).ends_with("ready") && text(&c[1]).contains("is running"), "{}", text(&c[1]));
    assert!(text(&c[2]).starts_with("p2 ended with exit code 0") && text(&c[2]).ends_with("bye"), "{}", text(&c[2]));

    // Text that is there already is found at once.
    let p = h.state.processes.start(&sid, &stub(&["say", "one", "0", "two", "0"]), vec![]).await.unwrap();
    p.wait(Duration::from_secs(20), Some("two"), &Default::default()).await;
    let t0 = Instant::now();
    let same = json!({ "id": "p3", "wait_for": "two", "wait_s": 60 });
    turn(&h, &sid, vec![check(same)]).await;
    assert!(t0.elapsed() < Duration::from_secs(20));

    // Nothing new: the fourth is blocked, and says what to do.
    let again = || check(json!({ "id": "p3", "wait_s": 0 }));
    let c = turn(&h, &sid, vec![again(), again(), again(), again()]).await;
    assert_eq!(c.iter().map(|c| c["status"].as_str().unwrap()).collect::<Vec<_>>(), ["done", "done", "done", "blocked"]);
    assert!(text(&c[3]).contains("wait_s (up to 120)"), "{}", text(&c[3]));
    // Something new each time: none is.
    let ticks: Vec<&str> = ["tick", "400"].into_iter().cycle().take(40).collect();
    h.state.processes.start(&sid, &stub(&[&["say"], ticks.as_slice()].concat()), vec![]).await.unwrap();
    let next = || check(json!({ "id": "p4", "wait_s": 1 }));
    let c = turn(&h, &sid, (0..6).map(|_| next()).collect()).await;
    assert!(c.iter().all(|c| c["status"] == "done"), "{c:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn long_output_keeps_its_end_and_the_rest_can_be_read_again() {
    let h = H::new().await;
    set(&h, json!({ "background_output_kb": 64, "tool_output_max_chars": 2000 })).await;
    let sid = chat_with(&h, "m", None).await;
    // About 900 KB.
    let c = turn(&h, &sid, vec![start(&stub(&["lines", "10000"]))]).await;
    let out = text(&c[0]);
    assert!(out.contains("KB earlier are gone") && out.contains("line 9999 ") && out.chars().count() <= 2000, "{out}");
    let c = turn(&h, &sid, vec![start(&stub(&["lines", "100"]))]).await;
    let out = text(&c[0]).to_string();
    assert!(out.contains("before this left out; offset 0 reads them.") && out.contains("line 99 "), "{out}");
    let c = turn(&h, &sid, vec![check(json!({ "id": "p2", "offset": 0 })), check(json!({ "id": "p2" }))]).await;
    assert!(text(&c[0]).contains("\nline 0 ") && text(&c[0]).contains("[… goes on: offset "), "{}", text(&c[0]));
    assert!(text(&c[1]).contains("No new output."), "reading back changes nothing: {}", text(&c[1]));
    let c = turn(&h, &sid, vec![start(&stub(&["bar"]))]).await;
    assert!(text(&c[0]).ends_with(":\n100%\ndone"), "{}", text(&c[0]));

    // A rewind takes the messages that showed it, not the output.
    let messages = h.get(&format!("/sessions/{sid}")).await["messages"].as_array().unwrap().clone();
    let first = messages.iter().find(|m| m["type"] == "user").unwrap()["id"].clone();
    let r = h.post(&format!("/sessions/{sid}/rewind"), json!({ "message_id": first })).await;
    assert_eq!(r.status(), 200);
    let c = turn(&h, &sid, vec![check(json!({ "id": "p3" })), check(json!({ "id": "p3", "offset": 0 }))]).await;
    assert!(text(&c[0]).contains("No new output.") && text(&c[1]).ends_with("100%\ndone"), "{c:?}");
}

/// At most 250 tokens (05 §20.1). Gemini counts 204 for these; its 4 to 5
/// characters each are what is held here.
#[test]
fn the_definitions_stay_small() {
    let limits = orchid::profile::config::Limits::default();
    let size = |sub_agent| serde_json::to_string(&orchid::tools::get_active_schemas(&Default::default(), false, &limits, sub_agent)).unwrap().len();
    let more = size(false) - size(true);
    assert!(more <= 1100, "{more} characters");
}

/// The last ones to end stay, whenever they started.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_ten_that_ended_stay_listed() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let begin = |args: Vec<&'static str>| {
        let h = &h;
        let sid = &sid;
        async move { h.state.processes.start(sid, &stub(&args), vec![]).await.unwrap() }
    };
    let long = begin(vec!["say", "the last word", "0"]).await;
    long.wait(Duration::from_secs(20), Some("the last word"), &Default::default()).await;
    for _ in 0..5 {
        let (a, b) = tokio::join!(begin(vec!["bar"]), begin(vec!["bar"]));
        until("both to end", || !a.now().state.active() && !b.now().state.active()).await;
    }
    until("ten", || h.state.processes.list(&sid).len() == 11).await;
    h.state.processes.stop(&long, "by the test").await;
    let list = processes(&h, &sid).await;
    assert_eq!((list.len(), &list[0]["id"], &list[0]["state"]), (10, &json!("p1"), &json!("stopped")), "{list:?}");
    assert!(long.output(0)["text"].as_str().unwrap().contains("the last word"));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_way_it_ends_takes_its_children_along() {
    let h = H::new().await;
    let dir = tempfile::TempDir::new().unwrap();
    let file = |n: &str| dir.path().join(n);
    let begin = |sid: String, n: &'static str| {
        let (h, file) = (&h, file(n));
        async move {
            let p = h.state.processes.start(&sid, &stub(&["family", &file.to_string_lossy()]), vec![]).await.unwrap();
            let pids = family(&file).await;
            assert!(pids.iter().all(|p| alive(*p)), "{n}");
            (p, pids)
        }
    };
    let dead = |n: &'static str, pids: Vec<u32>| assert!(pids.iter().all(|p| !alive(*p)), "{n} left something: {pids:?}");

    // Stop on the answer ends a check that waits, and nothing else.
    let sid = chat_with(&h, "m", None).await;
    let (p, pids) = begin(sid.clone(), "user").await;
    h.mock.script.lock().unwrap().push_back(check(json!({ "id": "p1", "wait_s": 100 })));
    let t = h.send(&sid, "wait for it", json!([])).await;
    h.wait("the check", |e| e["type"] == "turn.usage" || h.mock.seen.lock().unwrap().iter().any(|r| r.to_string().contains("wait for it"))).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let t0 = Instant::now();
    h.post(&format!("/turns/{t}/cancel"), json!({})).await;
    let c = calls(&h.finished(&t).await);
    assert!(t0.elapsed() < Duration::from_secs(10) && c[0]["status"] == "cancelled" && text(&c[0]).contains("p1 goes on"), "{c:?}");
    assert!(pids.iter().all(|p| alive(*p)) && p.now().state == State::Running);
    // The user's Stop, twice.
    for _ in 0..2 {
        let v: Value = h.post(&format!("/sessions/{sid}/processes/p1/stop"), json!({})).await.json().await.unwrap();
        assert_eq!((&v["process"]["state"], &v["process"]["reason"]), (&json!("stopped"), &json!("by the user")));
    }
    dead("the user's Stop", pids);

    // The time limit.
    let p = h.state.processes.start_for(&sid, &stub(&["family", &file("time").to_string_lossy()]), vec![], Some(Duration::from_secs(4))).await.unwrap();
    let pids = family(&file("time")).await;
    until("the limit", || p.now().state == State::Stopped).await;
    dead("the time limit", pids);
    assert!(p.now().reason.unwrap().contains("time limit"));

    // Deleting the chat: its folder goes at once.
    let folder = orchid::library::locate(&h.paths, &sid).unwrap();
    let (p, pids) = begin(sid.clone(), "delete").await;
    // Keeping one that is saved already does nothing, also to what runs.
    assert_eq!(h.post(&format!("/sessions/{sid}/keep"), json!({})).await.status(), 400);
    assert!(p.now().state == State::Running && pids.iter().all(|p| alive(*p)));
    let v: Value = h.c.delete(h.url(&format!("/sessions/{sid}"))).send().await.unwrap().json().await.unwrap();
    assert_eq!((&v["deleted"], &v["files_in_use"]), (&json!(true), &json!(0)), "{v}");
    dead("deleting the chat", pids);
    assert!(!folder.exists() && processes(&h, &sid).await.is_empty());
    assert!(h.state.processes.start(&sid, "echo hi", vec![]).await.is_err(), "nothing starts in it any more");

    // Closing an incognito chat, and keeping one.
    for keep in [false, true] {
        let r: Value = h.post("/sessions", json!({ "incognito": true })).await.json().await.unwrap();
        let sid = r["session"]["id"].as_str().unwrap().to_string();
        let folder = orchid::library::locate(&h.paths, &sid).unwrap();
        let (_, pids) = begin(sid.clone(), if keep { "keep" } else { "close" }).await;
        let r = if keep { h.post(&format!("/sessions/{sid}/keep"), json!({})).await } else { h.c.delete(h.url(&format!("/sessions/{sid}"))).send().await.unwrap() };
        assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
        dead("an incognito chat", pids);
        assert!(!folder.exists(), "keep: {keep}");
    }

    // Closing Orchid.
    let sid = chat_with(&h, "m", None).await;
    let (_, pids) = begin(sid.clone(), "quit").await;
    orchid::lifecycle::shutdown_services(&h.state, None).await;
    dead("closing Orchid", pids);
    assert!(h.state.processes.start(&sid, "echo hi", vec![]).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_command_leaves_behind_counts_and_can_be_stopped() {
    let h = H::new().await;
    set(&h, json!({ "background_max": 1, "background_first_wait_s": 20 })).await;
    let dir = tempfile::TempDir::new().unwrap();
    let (a, b) = (chat_with(&h, "m", None).await, chat_with(&h, "m", None).await);
    let pids = dir.path().join("pids");
    let t0 = Instant::now();
    let c = turn(&h, &a, vec![start(&stub(&["leave", &pids.to_string_lossy()]))]).await;
    assert!(text(&c[0]).contains("ended with exit code 0") && text(&c[0]).contains("something it started still runs"), "{}", text(&c[0]));
    assert!(t0.elapsed() < Duration::from_secs(18), "the wait is over when the command ends");
    let kid = family(&pids).await[1];
    assert!(alive(kid));
    // It takes the only place, here and elsewhere.
    let c = turn(&h, &a, vec![start("echo hi")]).await;
    assert!(c[0]["status"] == "error" && text(&c[0]).contains("In this chat: p1 (") && !text(&c[0]).contains("other chats"), "{}", text(&c[0]));
    let c = turn(&h, &b, vec![start("echo hi")]).await;
    assert!(text(&c[0]).contains("In other chats: 1.") && !text(&c[0]).contains("p1"), "{}", text(&c[0]));
    turn(&h, &a, vec![call("stop_process", json!({ "id": "p1" }))]).await;
    assert!(!alive(kid));

    // Two at once for one place.
    let sleep = stub(&["sleep"]);
    for _ in 0..5 {
        let (x, y) = tokio::join!(h.state.processes.start(&a, &sleep, vec![]), h.state.processes.start(&b, &sleep, vec![]));
        assert!(x.is_ok() != y.is_ok(), "exactly one");
        h.state.processes.stop(&x.or(y).unwrap(), "by the test").await;
    }

    // Stop while a start waits for its first output: it goes too.
    h.mock.script.lock().unwrap().push_back(start(&stub(&["family", &dir.path().join("first").to_string_lossy()])));
    let t = h.send(&a, "go", json!([])).await;
    let pids = family(&dir.path().join("first")).await;
    h.post(&format!("/turns/{t}/cancel"), json!({})).await;
    let c = calls(&h.finished(&t).await);
    assert_eq!((&c[0]["status"], c[0].get("process")), (&json!("cancelled"), None), "{c:?}");
    assert!(pids.iter().all(|p| !alive(*p)));
    // One that took too long names the way that is open, and only then.
    set(&h, json!({ "run_command_timeout_s": 1 })).await;
    let slow = || call("run_command", json!({ "command": stub(&["sleep"]) }));
    let c = turn(&h, &a, vec![slow()]).await;
    assert!(c[0]["status"] == "timeout" && text(&c[0]).contains("background: true"), "{c:?}");
    // Off.
    set(&h, json!({ "background_max": 0 })).await;
    let c = turn(&h, &a, vec![slow()]).await;
    assert!(c[0]["status"] == "timeout" && !text(&c[0]).contains("background: true"), "{c:?}");
    let c = turn(&h, &a, vec![start("echo hi")]).await;
    assert!(text(&c[0]).contains("switched off"), "{}", text(&c[0]));
    assert!(!last_request(&h)["tools"].to_string().contains("check_process"));
}

/// The chat's folder gets a new name only before or after, never while a
/// command is being started in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_and_a_new_title_do_not_cross() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    for i in 0..60 {
        let title = h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&json!({ "title": format!("Name {i}") })).send();
        let (r, p) = tokio::join!(title, h.state.processes.start(&sid, "exit 0", vec![]));
        assert!(r.unwrap().status().is_success());
        let p = p.unwrap_or_else(|e| panic!("start {i}: {e}"));
        until("it to end", || !p.now().state.active()).await;
    }
}

/// Left behind without a hold on the output, as `Start-Process server` does:
/// all of the command's own output is read long before the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_one_left_behind_ends_like_any_other() {
    let h = H::new().await;
    let exe = common::proc_stub_exe();
    let command = if cfg!(windows) {
        format!("$p = Start-Process '{}' -ArgumentList sleep -WindowStyle Hidden -PassThru; \"kid $($p.Id) .\"", exe.display())
    } else {
        format!("'{}' sleep >/dev/null 2>&1 & echo \"kid $! .\"", exe.display())
    };
    let begin = |time: Option<u64>| {
        let (h, command) = (&h, &command);
        async move {
            let sid = chat_with(h, "m", None).await;
            let p = h.state.processes.start_for(&sid, command, vec![], time.map(Duration::from_secs)).await.unwrap();
            until("the command to end", || p.now().state != State::Running).await;
            let out = p.output(0)["text"].as_str().unwrap().to_string();
            let kid: u32 = out.split("kid ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
            assert!(p.now().state == State::Left && p.now().exit_code == Some(0) && alive(kid), "{out}");
            (sid, p, kid)
        }
    };
    let (user, limit, delete) = tokio::join!(begin(None), begin(Some(20)), begin(None));
    let boot = h.get("/bootstrap").await["processes"].as_array().unwrap().clone();
    assert!(boot.len() == 3 && boot.iter().any(|b| b["session_id"] == user.0.as_str() && b["process"]["state"] == "left"), "{boot:?}");

    let t0 = Instant::now();
    h.state.processes.stop(&user.1, "by the user").await;
    assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
    let now = user.1.now();
    assert_eq!((now.state, now.reason.as_deref(), now.exit_code), (State::Stopped, Some("by the user"), Some(0)));
    let t0 = Instant::now();
    h.c.delete(h.url(&format!("/sessions/{}", delete.0))).send().await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(4) && delete.1.now().state == State::Stopped, "{:?}", t0.elapsed());
    until("the time limit", || limit.1.now().state == State::Stopped).await;
    for (_, p, kid) in [&user, &limit, &delete] {
        until("the child to go", || !alive(*kid)).await;
        assert!(h.state.processes.running(&p.session_id).is_empty(), "no place is lost");
    }
    let sid = &user.0;
    h.wait("the end", |e| e["type"] == "process.ended" && e["session_id"] == sid.as_str() && e["data"]["process"]["state"] == "stopped").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_is_told_what_runs_and_ids_are_never_used_twice() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let sleep = stub(&["sleep"]);
    turn(&h, &sid, vec![start(&stub(&["say", "hi", "4000"]))]).await;
    let p1 = h.state.processes.get(&sid, "p1").unwrap();
    p1.wait(Duration::from_secs(20), Some("hi"), &Default::default()).await;
    turn(&h, &sid, vec![]).await;
    let first = user_text(&last_request(&h));
    assert!(first.contains("<processes>\n- p1 (") && first.contains("is running") && first.contains("haven't read"), "{first}");
    // Later it reads the same, whatever happened since.
    h.state.processes.stop(&p1, "by the user").await;
    turn(&h, &sid, vec![]).await;
    let r = last_request(&h);
    assert!(user_text(&r).contains("p1 (") && user_text(&r).contains("was stopped (by the user)"), "{}", user_text(&r));
    assert!(r["messages"].as_array().unwrap().iter().any(|m| m["content"] == first.as_str()), "the note stays as it was sent");
    turn(&h, &sid, vec![]).await;
    assert!(!user_text(&last_request(&h)).contains("<processes>"), "said once");

    // Retry: the answer it drops had started p2, and p2 still runs.
    h.mock.script.lock().unwrap().extend([start(&sleep), Script::Text("done")]);
    let t = h.send(&sid, "start it", json!([])).await;
    h.finished(&t).await;
    for (mode, script) in [("continue", "more"), ("retry_anti_repeat", "again")] {
        h.mock.script.lock().unwrap().push_back(Script::Text(script));
        let v: Value = h.post(&format!("/sessions/{sid}/turns"), json!({ "mode": mode })).await.json().await.unwrap();
        h.finished(v["turn_id"].as_str().unwrap()).await;
        let r = last_request(&h);
        let asked = r["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "user" && m["content"].to_string().contains("start it")).unwrap().clone();
        assert!(asked["content"].as_str().unwrap().contains("- p2 ("), "{mode}: {asked}");
    }

    // A fork goes on counting, and doesn't know them.
    let last = h.get(&format!("/sessions/{sid}")).await["messages"].as_array().unwrap().last().unwrap()["id"].clone();
    let v: Value = h.post(&format!("/sessions/{sid}/fork"), json!({ "message_id": last })).await.json().await.unwrap();
    let fork = v["session"]["id"].as_str().unwrap().to_string();
    let c = turn(&h, &fork, vec![check(json!({ "id": "p2" })), start(&sleep)]).await;
    assert!(c[0]["status"] == "error" && text(&c[0]).contains("not_found") && text(&c[0]).contains("forked from"), "{}", text(&c[0]));
    assert!(text(&c[1]).starts_with("Started p3 "), "{}", text(&c[1]));
    assert!(h.mock.seen.lock().unwrap().iter().any(|r| r.to_string().contains("- p2 (") && r.to_string().contains("is gone")));

    // Another chat's id means nothing.
    let other = chat_with(&h, "m", None).await;
    let c = turn(&h, &other, vec![check(json!({ "id": "p2" }))]).await;
    assert!(text(&c[0]).contains("not_found"));

    // A restart: the note says so, and counting goes on.
    orchid::lifecycle::shutdown_services(&h.state, None).await;
    let again = orchid::api::AppState::with_credentials(h.paths.clone(), orchid::platform::credentials::CredentialStore::new(true));
    assert!(again.processes.list(&sid).is_empty());
    assert_eq!(again.processes.start(&sid, "echo hi", vec![]).await.unwrap().id, "p3");
    again.processes.stop_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_it_writes_during_an_answer_can_be_undone() {
    let h = H::new().await;
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "before").unwrap();
    let sid = chat_with(&h, "m", Some(dir.path())).await;
    let p = h.state.processes.start(&sid, &stub(&["write", "a.txt", "3000"]), vec![]).await.unwrap();
    let (_, fin) = turn_with(&h, &sid, json!([]), vec![check(json!({ "id": "p1", "wait_for": "written", "wait_s": 60 }))], yes()).await;
    assert_eq!(fin["data"]["changes"], json!([{ "root": "linked", "path": "a.txt", "status": "modified" }]), "{fin}");
    let t = fin["turn_id"].as_str().unwrap();
    h.post(&format!("/sessions/{sid}/checkpoints/{t}/undo"), json!({})).await;
    assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "before");

    // The chat's folder waits for its name until nothing uses it.
    let folder = || orchid::library::locate(&h.paths, &sid).unwrap().file_name().unwrap().to_string_lossy().into_owned();
    let old = folder();
    h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&json!({ "title": "New name" })).send().await.unwrap();
    assert_eq!((h.get(&format!("/sessions/{sid}")).await["session"]["title"].as_str(), folder()), (Some("New name"), old));
    h.state.processes.stop(&p, "by the user").await;
    until("the new name", || folder().contains("New name")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_start_asks_like_any_command() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let level = |v: &'static str| json!({ "permissions": { "shell": v } });
    let patch = |p: Value| {
        let (h, sid) = (&h, sid.clone());
        async move { h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&p).send().await.unwrap() }
    };
    let run = |s: Vec<Script>, a: Value| {
        let (h, sid) = (&h, sid.clone());
        async move { turn_with(h, &sid, json!([]), s, a).await }
    };
    patch(level("ask")).await;
    let (cards, fin) = run(vec![start("git --version"), check(json!({ "id": "p1" })), call("stop_process", json!({ "id": "p1" }))], yes()).await;
    assert_eq!((cards.len(), &cards[0]["preview"]["background"]), (1, &json!(true)), "only the start asks: {cards:?}");
    assert!(calls(&fin).iter().all(|c| c["status"] == "done"), "{fin}");
    // Written as a word, which small models do.
    let (cards, fin) = run(vec![call("run_command", json!({ "command": "git --version", "background": "True" }))], no()).await;
    assert_eq!((&cards[0]["preview"]["background"], &calls(&fin)[0]["status"]), (&json!(true), &json!("declined")));

    // Always allowed: only an entry that says so, and the card's own does.
    h.c.put(h.url("/config")).json(&json!({ "always_allowed_commands": [{ "command": "git version", "folder": "*" }] })).send().await.unwrap();
    let (cards, _) = run(vec![call("run_command", json!({ "command": "git version" })), start("git version")], json!({ "approved": true, "always_allow": "git version" })).await;
    assert_eq!(cards.len(), 1, "the plain one ran by itself: {cards:?}");
    let list = orchid::profile::config::load_config(&h.paths).unwrap().always_allowed_commands;
    assert!(list.iter().any(|e| e.command == "git version" && e.background), "{list:?}");
    assert!(run(vec![start("git version")], no()).await.0.is_empty());

    patch(level("auto")).await;
    let (cards, _) = run(vec![start("winget install x")], no()).await;
    assert_eq!(cards.len(), 1, "installs ask on auto too");
    set_hooks(&h, json!([hook("no servers", "before_tool", json!({ "tools": ["run_command"], "block": "Not here." }))])).await;
    let (_, fin) = run(vec![start("echo hi")], yes()).await;
    assert!(text(&calls(&fin)[0]).contains("Not here."), "{fin}");
    set_hooks(&h, json!([])).await;

    for (p, why) in [(json!({ "plan_mode": true }), "Plan mode"), (json!({ "plan_mode": false, "permissions": { "shell": "off" } }), "OFF")] {
        let q = h.state.processes.start(&sid, &stub(&["sleep"]), vec![]).await.unwrap();
        patch(p).await;
        let (_, fin) = run(vec![start("echo hi"), check(json!({ "id": q.id })), call("stop_process", json!({ "id": q.id }))], yes()).await;
        assert!(calls(&fin).iter().all(|c| c["status"] == "blocked" && text(c).contains(why)), "{fin}");
        assert_eq!(q.now().state, State::Running, "what runs goes on");
        h.state.processes.stop(&q, "by the user").await;
    }
    // A sub-agent has none of it.
    patch(json!({ "permissions": { "shell": "auto" } })).await;
    let task = format!("CALL {}", json!({ "name": "run_command", "args": { "command": "echo hi", "background": true } }));
    run(vec![call("delegate", json!({ "model_id": "m", "task": task, "tools": ["shell"] }))], yes()).await;
    let seen = h.mock.seen.lock().unwrap().clone();
    let sub = seen.iter().rev().find(|r| r.to_string().contains("a sub-agent can't start")).unwrap();
    assert!(!sub["tools"].to_string().contains("background") && !sub["tools"].to_string().contains("check_process"));
}

#[tokio::test(flavor = "multi_thread")]
async fn output_of_a_private_file_asks_once_per_provider() {
    let h = H::new().await;
    with_clouds(&h).await;
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(".env"), "A=1").unwrap();
    std::fs::write(dir.path().join("id_rsa"), "key").unwrap();
    let sid = chat_with(&h, "cl", Some(dir.path())).await;
    let read = if cfg!(windows) { "Get-Content .env, id_rsa; Start-Sleep 600" } else { "cat .env id_rsa; sleep 600" };
    let ask = |s: Vec<Script>, a: Value| turn_with(&h, &sid, json!([]), s, a);
    let model = |m: &'static str| {
        let (h, sid) = (&h, sid.clone());
        async move { h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&json!({ "model": { "model_id": m } })).send().await.unwrap() }
    };
    let look = || check(json!({ "id": "p1", "wait_s": 0 }));
    let (cards, _) = ask(vec![start(read), look(), look()], yes()).await;
    assert_eq!((cards.len(), &cards[0]["name"]), (1, &json!("run_command")), "{cards:?}");
    // Another provider: once, and a no keeps it closed.
    model("cl2").await;
    let (cards, fin) = ask(vec![look()], no()).await;
    assert_eq!((cards.len(), &cards[0]["name"], &calls(&fin)[0]["status"]), (1, &json!("check_process"), &json!("declined")));
    assert_eq!(cards[0]["preview"]["private"]["providers"], json!(["Provider cl2"]));
    let (cards, _) = ask(vec![look(), look()], yes()).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(ask(vec![look()], no()).await.0.is_empty());

    // Started where nothing leaves this PC, then moved to a cloud model.
    model("m").await;
    assert!(ask(vec![start(read)], no()).await.0.is_empty());
    model("cl").await;
    let (cards, fin) = ask(vec![call("stop_process", json!({ "id": "p2" })), check(json!({ "id": "p2", "offset": 0 }))], yes()).await;
    let c = calls(&fin);
    assert!(text(&c[0]).contains("was stopped") && text(&c[0]).contains("isn't shown") && !text(&c[0]).contains("A=1"), "{}", text(&c[0]));
    assert!(cards.len() == 1 && text(&c[1]).contains("A=1"), "{c:?}");
}

/// Not a test: the Orchid that the next one kills.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn an_orchid_to_be_killed() {
    let Some(dir) = std::env::var_os("ORCHID_TEST_KILLED").map(std::path::PathBuf::from) else { return };
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    turn(&h, &sid, vec![start(&stub(&["family", &dir.join("process").to_string_lossy()]))]).await;
    let shell = json!({ "command": common::proc_stub_exe(), "args": ["family", dir.join("terminal")] });
    assert_eq!(h.post(&format!("/sessions/{sid}/terminals"), json!({ "shell": shell, "cols": 80, "rows": 24 })).await.status(), 200);
    tokio::time::sleep(Duration::from_secs(60)).await;
}

/// Nothing of it can clean up then: Windows does, through the Job Objects.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn killing_orchid_ends_what_it_left_running() {
    let dir = tempfile::TempDir::new().unwrap();
    let args = ["--exact", "an_orchid_to_be_killed", "--ignored"];
    let mut orchid = std::process::Command::new(std::env::current_exe().unwrap()).args(args).env("ORCHID_TEST_KILLED", dir.path()).stdout(std::process::Stdio::null()).spawn().unwrap();
    let all = [family(&dir.path().join("process")).await, family(&dir.path().join("terminal")).await].concat();
    assert!(all.len() == 4 && all.iter().all(|p| alive(*p)), "{all:?}");
    orchid.kill().unwrap();
    orchid.wait().unwrap();
    until("Windows to end them", || !all.iter().any(|p| alive(*p))).await;
}
