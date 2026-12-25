//! The user's terminals (spec 05-agent §21, decision 0051, Phase 8.7).

mod common;

use common::api::*;
use common::mcp::{alive, until};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// A page that shows a terminal. `reads`: it takes in what it gets.
struct Shown {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    text: String,
    bytes: u64,
    reads: bool,
}

#[derive(Debug, PartialEq)]
enum Got {
    Output,
    Replayed,
    Exit(Option<i64>),
    Closed(u16),
}

impl Shown {
    async fn new(h: &H, id: &str) -> Self {
        let at = h.url(&format!("/terminals/{id}/ws")).replace("http://", "ws://");
        let mut req = at.into_client_request().unwrap();
        let origin = h.base.clone();
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        Self { ws, text: String::new(), bytes: 0, reads: true }
    }

    async fn got(&mut self) -> Got {
        loop {
            match tokio::time::timeout(Duration::from_secs(30), self.ws.next()).await.unwrap_or_else(|_| panic!("nothing more from the terminal; it showed: {:?}", self.text)) {
                Some(Ok(Message::Binary(b))) => {
                    self.bytes += b.len() as u64;
                    self.text.push_str(&String::from_utf8_lossy(&b));
                    if self.reads {
                        // It may be closed by now: the next read says so.
                        let _ = self.ws.send(Message::Text(json!({ "seen": b.len() }).to_string())).await;
                    }
                    return Got::Output;
                }
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    return if v["replayed"] == true { Got::Replayed } else { Got::Exit(v["exit"].as_i64()) };
                }
                Some(Ok(Message::Close(f))) => return Got::Closed(f.map_or(0, |f| f.code.into())),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Got::Closed(0),
            }
        }
    }

    async fn tell(&mut self, v: Value) {
        self.ws.send(Message::Text(v.to_string())).await.unwrap();
    }

    async fn typed(&mut self, keys: &str) {
        self.ws.send(Message::Binary(keys.as_bytes().to_vec())).await.unwrap();
    }

    /// Read until `what` was shown since the last time.
    async fn until(&mut self, what: &str) -> String {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let plain = plain(&self.text);
            if let Some(i) = plain.find(what) {
                self.text.clear();
                return plain[..i + what.len()].to_string();
            }
            assert!(Instant::now() < end, "never showed {what:?}: {plain:?}");
            let got = self.got().await;
            assert!(got == Got::Output || got == Got::Replayed, "{got:?} before {what:?}: {plain:?}");
        }
    }
}

/// Without terminal codes, and without the line breaks a narrow screen makes.
fn plain(s: &str) -> String {
    let codes = regex::Regex::new(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][A-Z0-9]|\x1b[=>78M]").unwrap();
    codes.replace_all(s, "").into_owned()
}

async fn open_as(h: &H, sid: &str, shell: Value) -> (u16, Value) {
    let mut body = json!({ "cols": 100, "rows": 30 });
    if !shell.is_null() {
        body["shell"] = shell;
    }
    let r = h.post(&format!("/sessions/{sid}/terminals"), body).await;
    (r.status().as_u16(), r.json().await.unwrap())
}

async fn open(h: &H, sid: &str, shell: Value) -> String {
    let (status, v) = open_as(h, sid, shell).await;
    assert_eq!(status, 200, "{v}");
    v["terminal"]["id"].as_str().unwrap().to_string()
}

fn stub(args: &[&str]) -> Value {
    json!({ "command": common::proc_stub_exe(), "args": args })
}

async fn terminals(h: &H, sid: &str) -> Vec<Value> {
    h.get(&format!("/sessions/{sid}/terminals")).await["terminals"].as_array().unwrap().clone()
}

/// Those that still run, asked for all at once.
fn left_of(pids: &[u32]) -> Vec<u32> {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist").args(["/FI", "IMAGENAME eq proc_stub*", "/NH", "/FO", "CSV"]).output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        pids.iter().filter(|p| out.contains(&format!("\"{p}\""))).copied().collect()
    }
    #[cfg(unix)]
    pids.iter().filter(|p| alive(**p)).copied().collect()
}

/// The plain shell every system of its kind has.
const SHELL: &str = if cfg!(windows) { "powershell" } else { "sh" };

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_in_the_workspace_answers_and_comes_back() {
    let h = H::new().await;
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("it's [what’s] ‘new‛");
    std::fs::create_dir(&dir).unwrap();
    // The console's own library is Windows', not one that lies about.
    std::fs::write(dir.join("conpty.dll"), "no library").unwrap();
    let sid = chat_with(&h, "m", Some(&dir)).await;
    let id = open(&h, &sid, json!(SHELL)).await;
    let mut a = Shown::new(&h, &id).await;
    // What the shell asked so far is this page's to answer.
    assert_eq!(a.got().await, Got::Replayed);
    a.tell(json!({ "resize": [90, 25] })).await;
    a.until(if cfg!(windows) { ">" } else { "$" }).await;
    let (show, size, files) = if cfg!(windows) {
        ("Write-Output ('<' + (Split-Path -Leaf (Get-Location)) + '>')\r", "Write-Output ('<' + [Console]::WindowWidth + 'x' + [Console]::WindowHeight + '>')\r", "Write-Output ('<' + (Test-Path $env:ORCHID_FILES) + '>')\r")
    } else {
        ("echo \"<$(basename \"$PWD\")>\"\n", "set -- $(stty size); echo \"<$2x$1>\"\n", "test -d \"$ORCHID_FILES\" && echo \"<\"True\">\"\n")
    };
    a.typed(show).await;
    a.until("<it's [what’s] ‘new‛>").await;
    a.typed(size).await;
    a.until("<90x25>").await;
    a.typed(files).await;
    a.until("<True>").await;
    #[cfg(windows)]
    // SAFETY: only asks whether it is loaded.
    assert!(unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!("conpty.dll")) }.is_err());

    // Something runs in it, or not.
    assert_eq!((terminals(&h, &sid).await[0]["busy"].clone(), terminals(&h, &sid).await.len()), (json!(false), 1));
    let exe = common::proc_stub_exe();
    // Not the word as it is typed: Ctrl+C is lost on one that hasn't begun.
    a.typed(&format!("{}'{}' say {} 0{}", if cfg!(windows) { "& " } else { "" }, exe.display(), if cfg!(windows) { "('de' + 'ep')" } else { "'de''ep'" }, if cfg!(windows) { "\r" } else { "\n" })).await;
    a.until("deep").await;
    until("something to run", || h.state.terminals.get(&id).unwrap().json()["busy"] == true).await;
    a.typed("\x03").await;
    until("nothing to run", || h.state.terminals.get(&id).unwrap().json()["busy"] == false).await;

    // A second page takes it over, with what was there, and types nothing.
    let mut b = Shown::new(&h, &id).await;
    let mut seen = Got::Output;
    while seen == Got::Output {
        seen = b.got().await;
    }
    assert!(seen == Got::Replayed && plain(&b.text).contains("<90x25>"), "{seen:?} {}", b.text);
    loop {
        match a.got().await {
            Got::Closed(code) => break assert_eq!(code, 4001),
            _ => continue,
        }
    }
    b.text.clear();
    b.typed(if cfg!(windows) { "Write-Output ('<' + 'on' + '>'); exit 7\r" } else { "echo \"<\"on\">\"; exit 7\n" }).await;
    b.until("<on>").await;
    let mut last = Got::Output;
    while last == Got::Output {
        last = b.got().await;
    }
    assert_eq!(last, Got::Exit(Some(7)));
    let t = &terminals(&h, &sid).await[0];
    assert_eq!((&t["state"], &t["exit_code"], &t["busy"], &t["shell"]), (&json!("ended"), &json!(7), &json!(false), &json!(SHELL)));
    assert_eq!(h.c.delete(h.url(&format!("/terminals/{id}"))).send().await.unwrap().status(), 200);
    assert!(terminals(&h, &sid).await.is_empty());
    assert_eq!(h.c.delete(h.url(&format!("/terminals/{id}"))).send().await.unwrap().status(), 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_does_not_read_holds_the_shell_and_ctrl_c_still_works() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let id = open(&h, &sid, json!(SHELL)).await;
    let mut a = Shown::new(&h, &id).await;
    a.typed(if cfg!(windows) { "Write-Output ('<' + 'up' + '>')\r" } else { "echo \"<\"up\">\"\n" }).await;
    a.until("<up>").await;
    let pids = h.paths.home.join("flood.pid");
    a.reads = false;
    a.typed(&format!("{}'{}' flood '{}'{}", if cfg!(windows) { "& " } else { "" }, common::proc_stub_exe().display(), pids.display(), if cfg!(windows) { "\r" } else { "\n" })).await;
    let before = a.bytes;
    // It is sent what may be under way, and no more.
    while tokio::time::timeout(Duration::from_secs(3), a.got()).await.is_ok() {}
    let sent = a.bytes - before;
    assert!((256 * 1024..=1024 * 1024).contains(&sent), "{sent}");
    let pid: u32 = std::fs::read_to_string(&pids).unwrap().parse().unwrap();
    assert!(alive(pid));
    a.typed("\x03").await;
    until("Ctrl+C to end it", || !alive(pid)).await;
    // The page catches up, and the shell answers.
    a.tell(json!({ "seen": a.bytes })).await;
    a.reads = true;
    a.text.clear();
    a.typed(if cfg!(windows) { "Write-Output ('<' + 'back' + '>')\r" } else { "echo \"<\"back\">\"\n" }).await;
    a.until("<back>").await;
}

/// Keys don't queue behind output that nobody takes.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_is_heard_while_the_connection_is_full() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let file = h.paths.home.join("full.pid");
    let id = open(&h, &sid, stub(&["flood", &file.to_string_lossy()])).await;
    let mut a = Shown::new(&h, &id).await;
    until("its number", || std::fs::read_to_string(&file).is_ok_and(|t| !t.is_empty())).await;
    let pid: u32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();
    // This page says it has taken in plenty, and takes in nothing.
    for _ in 0..20 {
        a.tell(json!({ "seen": 64 * 1024 * 1024 })).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let t0 = Instant::now();
    a.typed("\x03").await;
    until("Ctrl+C to end it", || !alive(pid)).await;
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_never_hangs_and_leaves_nothing() {
    let h = H::new().await;
    let sid = chat_with(&h, "m", None).await;
    let h = &h;
    // With output running, some of them on a page that doesn't read.
    let one = |i: usize| {
        let sid = sid.clone();
        async move {
            let file = h.paths.home.join(format!("{i}.pid"));
            let id = open(h, &sid, stub(&["flood", &file.to_string_lossy()])).await;
            let page = if i.is_multiple_of(3) { Some(Shown::new(h, &id).await) } else { None };
            until("its number", || std::fs::read_to_string(&file).is_ok_and(|t| !t.is_empty())).await;
            let pid: u32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();
            let t0 = Instant::now();
            assert_eq!(h.c.delete(h.url(&format!("/terminals/{id}"))).send().await.unwrap().status(), 200);
            let took = t0.elapsed();
            drop(page);
            (took, pid)
        }
    };
    let done: Vec<(Duration, u32)> = futures_util::stream::iter((0..200).map(one)).buffer_unordered(6).collect().await;
    let worst = done.iter().max().unwrap().0;
    assert!(worst < Duration::from_secs(4), "{worst:?}");
    let pids: Vec<u32> = done.iter().map(|d| d.1).collect();
    assert_eq!(left_of(&pids), Vec::<u32>::new());
    assert!(terminals(h, &sid).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_ends_with_its_chat_and_with_orchid() {
    let h = H::new().await;
    h.c.put(h.url("/config")).json(&json!({ "limits": { "terminal_max": 2 } })).send().await.unwrap();
    let dir = tempfile::TempDir::new().unwrap();
    let family = |n: &str| dir.path().join(n);
    let begin = |sid: String, n: &'static str| {
        let (h, file) = (&h, family(n));
        async move {
            open(h, &sid, stub(&["family", &file.to_string_lossy()])).await;
            until("the family", || std::fs::read_to_string(&file).is_ok_and(|t| t.contains(' '))).await;
            std::fs::read_to_string(&file).unwrap().split(' ').map(|p| p.parse::<u32>().unwrap()).collect::<Vec<_>>()
        }
    };
    let dead = |n: &str, pids: Vec<u32>| assert!(pids.iter().all(|p| !alive(*p)), "{n} left something: {pids:?}");
    let locate = |sid: &str| orchid::library::locate(&h.paths, sid).unwrap();

    let sid = chat_with(&h, "m", None).await;
    let a = begin(sid.clone(), "a").await;
    // Its folder keeps its name while a shell stands in it.
    let old = locate(&sid);
    h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&json!({ "title": "Other name" })).send().await.unwrap();
    assert_eq!(locate(&sid), old);
    let b = begin(sid.clone(), "b").await;
    let (status, v) = open_as(&h, &sid, Value::Null).await;
    assert_eq!((status, &v["error"]["code"]), (409, &json!("too_many")));
    let v: Value = h.c.delete(h.url(&format!("/sessions/{sid}"))).send().await.unwrap().json().await.unwrap();
    assert_eq!((&v["deleted"], old.exists()), (&json!(true), false), "{v}");
    dead("deleting", [a, b].concat());
    assert_eq!(open_as(&h, &sid, Value::Null).await.0, 404);

    for keep in [false, true] {
        let v: Value = h.post("/sessions", json!({ "incognito": true })).await.json().await.unwrap();
        let sid = v["session"]["id"].as_str().unwrap().to_string();
        let old = locate(&sid);
        let pids = begin(sid.clone(), if keep { "keep" } else { "close" }).await;
        let r = if keep { h.post(&format!("/sessions/{sid}/keep"), json!({})).await } else { h.c.delete(h.url(&format!("/sessions/{sid}"))).send().await.unwrap() };
        assert_eq!(r.status(), 200);
        dead("an incognito chat", pids);
        assert!(!old.exists() && terminals(&h, &sid).await.is_empty(), "{keep}");
    }

    let sid = chat_with(&h, "m", None).await;
    for (shell, code) in [(json!("nope"), "shell_not_found"), (json!({ "command": "surely-not-here" }), "shell_not_found")] {
        let (status, v) = open_as(&h, &sid, shell).await;
        assert_eq!((status, &v["error"]["code"]), (400, &json!(code)));
    }
    let id = open(&h, &sid, stub(&["say", "x", "0", "end"])).await;
    until("it to end", || h.state.terminals.get(&id).unwrap().exit().is_some()).await;
    // The folder gets the name that waited, and an ended one takes no place.
    h.c.patch(h.url(&format!("/sessions/{sid}"))).json(&json!({ "title": "Third name" })).send().await.unwrap();
    until("the new name", || locate(&sid).to_string_lossy().contains("Third name")).await;
    let pids = begin(sid.clone(), "quit").await;
    begin(sid.clone(), "quit2").await;
    orchid::lifecycle::shutdown_services(&h.state, None).await;
    dead("closing Orchid", pids);
    assert_eq!(open_as(&h, &sid, Value::Null).await.0, 404);
}

/// Where nothing may be written down, the shell writes nothing down.
#[tokio::test(flavor = "multi_thread")]
async fn an_incognito_shell_keeps_no_history() {
    let h = H::new().await;
    let v: Value = h.post("/sessions", json!({ "incognito": true })).await.json().await.unwrap();
    let sid = v["session"]["id"].as_str().unwrap().to_string();
    let found = h.get("/terminals/shells").await["shells"].as_array().unwrap().clone();
    assert!(found.iter().all(|s| Path::new(s["command"].as_str().unwrap()).is_absolute()), "{found:?}");
    let mark = format!("canary{}", std::process::id());
    let mut tried = 0;
    for s in found.iter().map(|s| s["id"].as_str().unwrap()) {
        let (ask, want) = match s {
            "pwsh" | "powershell" => ("Write-Output ('<' + (Get-PSReadLineOption).HistorySaveStyle + '>')", "<SaveNothing>"),
            "git-bash" | "sh" => ("echo \"<${HISTFILE-unset}>\"", "<>"),
            _ => continue,
        };
        let enter = if cfg!(windows) { "\r" } else { "\n" };
        let id = open(&h, &sid, json!(s)).await;
        // Bash's own start-up files come after: no promise there.
        assert_eq!(terminals(&h, &sid).await[0]["traceless"], s != "git-bash");
        // Another of the same beside it: Windows is particular about the
        // Store's PowerShell there.
        let second = open(&h, &sid, json!(s)).await;
        h.c.delete(h.url(&format!("/terminals/{second}"))).send().await.unwrap();
        let mut p = Shown::new(&h, &id).await;
        p.typed(&format!("echo {mark}{enter}")).await;
        p.typed(&format!("{ask}{enter}")).await;
        p.until(want).await;
        p.typed(&format!("exit{enter}")).await;
        while !matches!(p.got().await, Got::Exit(_)) {}
        h.c.delete(h.url(&format!("/terminals/{id}"))).send().await.unwrap();
        tried += 1;
    }
    assert!(tried > 0);
    let home = |v: &str| std::env::var_os(v).map(std::path::PathBuf::from);
    let files = [
        home("APPDATA").map(|d| d.join(r"Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt")),
        home("USERPROFILE").map(|d| d.join(".bash_history")),
        home("HOME").map(|d| d.join(".bash_history")),
        home("HOME").map(|d| d.join(".sh_history")),
    ];
    for f in files.into_iter().flatten() {
        assert!(!std::fs::read_to_string(&f).unwrap_or_default().contains(&mark), "{}", f.display());
    }
}

/// A token opens the API to another PC, but no shell.
#[tokio::test(flavor = "multi_thread")]
async fn another_pc_gets_no_shell() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    use tower::ServiceExt;
    let h = H::new().await;
    h.c.put(h.url("/config")).json(&json!({ "auth_token": "t0ken" })).send().await.unwrap();
    let sid = chat_with(&h, "m", None).await;
    let id = open(&h, &sid, stub(&["sleep"])).await;
    let ask = |method: &'static str, path: String, from: Option<&'static str>| {
        let app = orchid::api::build_router(h.state.clone());
        async move {
            let mut req = axum::http::Request::builder().method(method).uri(path).header("Host", "127.0.0.1:1").header("Authorization", "Bearer t0ken").header("Content-Type", "application/json").body(axum::body::Body::from("{}")).unwrap();
            if let Some(ip) = from {
                req.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip.parse().unwrap(), 5)));
            }
            app.oneshot(req).await.unwrap().status().as_u16()
        }
    };
    let there = Some("192.168.1.7");
    assert_eq!(ask("GET", "/api/config".into(), there).await, 200);
    for (method, path) in [("GET", "/terminals/shells".to_string()), ("GET", format!("/sessions/{sid}/terminals")), ("POST", format!("/sessions/{sid}/terminals")), ("GET", format!("/terminals/{id}/ws")), ("DELETE", format!("/terminals/{id}"))] {
        // Nor one that nobody knows where it comes from.
        assert_eq!((ask(method, format!("/api{path}"), there).await, ask(method, format!("/api{path}"), None).await), (403, 403), "{path}");
    }
    assert_eq!(ask("GET", format!("/api/sessions/{sid}/terminals"), Some("127.0.0.1")).await, 200);
}
