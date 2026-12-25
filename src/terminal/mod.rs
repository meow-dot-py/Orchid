//! The user's terminals (spec 05 §21, decision 0051): a shell in the chat's
//! workspace, shown under the chat. No model can read one.

mod screen;
pub mod shells;
#[cfg_attr(windows, path = "pty_windows.rs")]
#[cfg_attr(unix, path = "pty_unix.rs")]
mod pty;

use crate::events::EventBus;
use crate::library::SessionLocks;
use crate::platform::paths::{strip_verbatim, EditionMode, RuntimePaths};
use crate::processes::holds::{FolderHolds, Hold};
use crate::profile::config::load_config;
use pty::Pty;
use screen::Screen;
pub use screen::Next;
use serde_json::{json, Value};
use shells::Choice;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// How long the last output of a shell that has ended is waited for.
const LAST_OUTPUT: Duration = Duration::from_secs(3);
/// How long closing one is waited for.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Typed or pasted, and not taken by the shell yet: more is refused.
const MAX_TYPED: usize = 8 * 1024 * 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A shell about to start.
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub folder: PathBuf,
    pub env: Vec<(String, OsString)>,
    pub cols: u16,
    pub rows: u16,
}

/// How a shell ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exit(pub Option<i32>);

pub struct Terminal {
    pub id: String,
    pub session_id: String,
    pub title: String,
    /// What it was started with.
    pub shell: Choice,
    /// False in a chat that leaves no trace, for a shell that may.
    pub traceless: bool,
    pty: Pty,
    screen: Mutex<Screen>,
    /// The reader waits on it for the page.
    go_on: Condvar,
    size: Mutex<(u16, u16)>,
    keys: mpsc::UnboundedSender<Vec<u8>>,
    typed: Arc<AtomicUsize>,
    /// Goes up with every change.
    news: watch::Sender<u64>,
    /// Its end is on the way: what is left is read without waiting.
    ending: CancellationToken,
    exit: Mutex<Option<Exit>>,
    over: CancellationToken,
}

impl Terminal {
    pub fn exit(&self) -> Option<Exit> {
        *lock(&self.exit)
    }

    pub fn json(&self) -> Value {
        let exit = self.exit();
        json!({
            "id": self.id,
            "title": self.title,
            "shell": self.shell,
            "state": if exit.is_some() { "ended" } else { "running" },
            "exit_code": exit.and_then(|e| e.0),
            "busy": exit.is_none() && self.pty.busy(),
            "traceless": self.traceless,
            "windows_build": pty::windows_build(),
        })
    }

    fn tell(&self) {
        self.news.send_modify(|n| *n += 1);
    }

    /// What the shell prints, until there is no more.
    fn read(&self, mut output: impl Read) {
        let mut buf = vec![0u8; 32 * 1024];
        while let Ok(n @ 1..) = output.read(&mut buf) {
            let mut s = lock(&self.screen);
            s.push(&buf[..n]);
            self.tell();
            while s.wait() && !self.ending.is_cancelled() {
                s = self.go_on.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// What is typed. `false`: the shell takes nothing, and too much waits.
    pub fn write(&self, bytes: Vec<u8>) -> bool {
        if self.typed.load(Ordering::Relaxed) + bytes.len() > MAX_TYPED {
            return false;
        }
        self.typed.fetch_add(bytes.len(), Ordering::Relaxed);
        lock(&self.screen).typed();
        self.go_on.notify_all();
        self.keys.send(bytes).is_ok()
    }

    /// A page has taken in this much.
    pub fn seen(&self, page: u64, bytes: u64) {
        lock(&self.screen).seen(page, bytes);
        self.go_on.notify_all();
    }

    /// The page's size. `again`: right after a replay, when a full-screen
    /// program has to draw itself once more, also at the same size.
    pub fn resize(&self, cols: u16, rows: u16, again: bool) {
        let mut size = lock(&self.size);
        let (cols, rows) = (cols.clamp(2, 1000), rows.clamp(1, 1000));
        if again && *size == (cols, rows) && lock(&self.screen).full_screen() {
            self.pty.resize(cols, rows + 1);
            self.pty.resize(cols, rows);
        } else if *size != (cols, rows) {
            self.pty.resize(cols, rows);
        }
        *size = (cols, rows);
    }

    /// End it. What it started ends too.
    fn end(&self) {
        self.ending.cancel();
        {
            // The reader looks at `ending` with this lock held.
            let _s = lock(&self.screen);
            self.go_on.notify_all();
        }
        self.pty.close();
    }

    /// Show it on one page, instead of the one that did.
    pub fn attach(self: &Arc<Self>) -> Page {
        let id = lock(&self.screen).attach();
        self.go_on.notify_all();
        self.tell();
        Page { id, news: self.news.subscribe(), terminal: self.clone(), told: false }
    }
}

/// The one page that shows a terminal.
pub struct Page {
    pub terminal: Arc<Terminal>,
    id: u64,
    news: watch::Receiver<u64>,
    told: bool,
}

pub enum Event {
    Output(Vec<u8>),
    Replayed,
    Exit(Exit),
    TakenOver,
}

impl Page {
    /// What to send next. Can be dropped while it waits.
    pub async fn next(&mut self) -> Event {
        loop {
            self.news.borrow_and_update();
            let exit = self.terminal.exit();
            match lock(&self.terminal.screen).next(self.id) {
                Next::Output(o) => return Event::Output(o),
                Next::Replayed => return Event::Replayed,
                Next::TakenOver => return Event::TakenOver,
                Next::Nothing => {}
            }
            // Asked for before the output was: nothing comes after it.
            if let (Some(e), false) = (exit, self.told) {
                self.told = true;
                return Event::Exit(e);
            }
            if self.news.changed().await.is_err() {
                return Event::TakenOver;
            }
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        lock(&self.terminal.screen).detach(self.id);
        self.terminal.go_on.notify_all();
    }
}

#[derive(Debug, PartialEq)]
pub enum OpenError {
    TooMany(usize),
    NoShell(String),
    /// The chat, or Orchid, is closing.
    Closing,
    Failed(String),
}

#[derive(Default)]
struct All {
    open: Vec<Arc<Terminal>>,
    /// Being started now.
    coming: usize,
    closing: bool,
}

struct Inner {
    paths: Arc<RuntimePaths>,
    locks: SessionLocks,
    bus: EventBus,
    holds: FolderHolds,
    all: Mutex<All>,
}

#[derive(Clone)]
pub struct Terminals(Arc<Inner>);

impl Terminals {
    pub fn new(paths: Arc<RuntimePaths>, locks: SessionLocks, bus: EventBus, holds: FolderHolds) -> Self {
        Self(Arc::new(Inner { paths, locks, bus, holds, all: Mutex::default() }))
    }

    pub fn list(&self, session_id: &str) -> Vec<Arc<Terminal>> {
        lock(&self.0.all).open.iter().filter(|t| t.session_id == session_id).cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<Arc<Terminal>> {
        lock(&self.0.all).open.iter().find(|t| t.id == id).cloned()
    }

    /// Start a shell in the chat's workspace. Holds the chat's lock, so it
    /// can't come between a deletion's or a Keep's look at what runs and the
    /// folder's end.
    pub async fn open(&self, session_id: &str, choice: Option<Choice>, cols: u16, rows: u16) -> Result<Arc<Terminal>, OpenError> {
        let me = &self.0;
        let guard = me.locks.lock_for(session_id);
        let _g = guard.lock().await;
        if me.locks.is_deleted(session_id) {
            return Err(OpenError::Closing);
        }
        let cfg = load_config(&me.paths).unwrap_or_default();
        let max = cfg.limits.terminal_max;
        {
            let mut all = lock(&me.all);
            if all.closing {
                return Err(OpenError::Closing);
            }
            if all.open.iter().filter(|t| t.exit().is_none()).count() + all.coming >= max {
                return Err(OpenError::TooMany(max));
            }
            all.coming += 1;
        }
        let made = self.start(session_id, choice.unwrap_or(cfg.terminal.shell), (cols, rows), cfg.limits.terminal_scrollback_kb.saturating_mul(1024)).await;
        let mut all = lock(&me.all);
        all.coming -= 1;
        let t = made?;
        if all.closing {
            drop(all);
            t.end();
            return Err(OpenError::Closing);
        }
        all.open.push(t.clone());
        Ok(t)
    }

    async fn start(&self, session_id: &str, choice: Choice, (cols, rows): (u16, u16), cap: usize) -> Result<Arc<Terminal>, OpenError> {
        let me = &self.0;
        let failed = |e: &dyn std::fmt::Display| OpenError::Failed(e.to_string());
        let meta = crate::library::get_meta(&me.paths, session_id).map_err(|e| failed(&e))?;
        let folder = strip_verbatim(&crate::tools::exec_web::workspace_cwd(&me.paths, session_id).map_err(|e| failed(&e))?);
        let files = crate::library::files_dir_for(&me.paths, session_id).map_err(|e| failed(&e))?;
        let private = meta.incognito || me.paths.mode == EditionMode::Keiki;
        let hold = me.holds.hold(session_id);
        let (cols, rows) = (cols.clamp(2, 1000), rows.clamp(1, 1000));
        let opened = tokio::task::spawn_blocking(move || {
            let s = shells::start(&choice, &folder, private).map_err(OpenError::NoShell)?;
            let mut env = s.env;
            env.push(("ORCHID_FILES".into(), strip_verbatim(&files).into_os_string()));
            let launch = Launch { program: s.program, args: s.args, folder, env, cols, rows };
            let (pty, output, input) = Pty::open(&launch).map_err(|e| OpenError::Failed(format!("Could not start {}: {e}", launch.program.display())))?;
            Ok((s.name, s.choice, s.traceless, pty, output, input))
        });
        let (title, shell, traceless, pty, output, mut input) = opened.await.map_err(|e| failed(&e))??;
        let (keys, mut typed_keys) = mpsc::unbounded_channel::<Vec<u8>>();
        let typed = Arc::new(AtomicUsize::new(0));
        let t = Arc::new(Terminal {
            id: crate::library::ids::new_ulid(),
            session_id: session_id.to_string(),
            title,
            shell,
            traceless,
            pty,
            screen: Mutex::new(Screen::new(cap)),
            go_on: Condvar::new(),
            size: Mutex::new((cols, rows)),
            keys,
            typed: typed.clone(),
            news: watch::Sender::new(0),
            ending: CancellationToken::new(),
            exit: Mutex::new(None),
            over: CancellationToken::new(),
        });
        // Each can wait for the shell, so each has a thread.
        std::thread::spawn(move || {
            while let Some(k) = typed_keys.blocking_recv() {
                let written = input.write_all(&k).and_then(|_| input.flush());
                typed.fetch_sub(k.len(), Ordering::Relaxed);
                if written.is_err() {
                    break;
                }
            }
        });
        let (done, all_read) = std::sync::mpsc::channel();
        let reads = t.clone();
        std::thread::spawn(move || {
            reads.read(output);
            let _ = done.send(());
        });
        let (ends, me, now) = (t.clone(), self.clone(), tokio::runtime::Handle::current());
        std::thread::spawn(move || {
            let code = ends.pty.wait();
            ends.end();
            let _ = all_read.recv_timeout(LAST_OUTPUT);
            me.ended(&ends, Exit(code), hold, &now);
        });
        Ok(t)
    }

    fn ended(&self, t: &Arc<Terminal>, exit: Exit, hold: Hold, now: &tokio::runtime::Handle) {
        *lock(&t.exit) = Some(exit);
        t.tell();
        drop(hold);
        self.0.bus.publish("terminal.ended", Some(&t.session_id), None, json!({ "terminal": t.json() }));
        t.over.cancel();
        let (holds, id) = (self.0.holds.clone(), t.session_id.clone());
        now.spawn(async move { holds.settle(&id).await });
    }

    /// End one and forget it. Returns once it is gone.
    pub async fn close(&self, t: &Arc<Terminal>) {
        self.close_these(vec![t.clone()]).await;
    }

    /// The caller holds the chat's lock, so no other one opens.
    pub async fn close_chat(&self, session_id: &str) {
        self.close_these(self.list(session_id)).await;
    }

    /// Orchid is closing.
    pub async fn close_all(&self) {
        let all = {
            let mut all = lock(&self.0.all);
            all.closing = true;
            all.open.clone()
        };
        self.close_these(all).await;
    }

    async fn close_these(&self, these: Vec<Arc<Terminal>>) {
        let ends: Vec<_> = these
            .iter()
            .filter(|t| t.exit().is_none())
            .map(|t| {
                let t = t.clone();
                tokio::task::spawn_blocking(move || t.end())
            })
            .collect();
        let _ = tokio::time::timeout(CLOSE_WAIT, async {
            for e in ends {
                let _ = e.await;
            }
            for t in &these {
                t.over.cancelled().await;
            }
        })
        .await;
        lock(&self.0.all).open.retain(|t| !these.iter().any(|o| Arc::ptr_eq(o, t)));
    }
}
