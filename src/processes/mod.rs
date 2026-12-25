//! Commands the model leaves running (spec 05 §20, decision 0051): each in a
//! Job Object of its own, with the last part of its output in memory. They
//! outlive the answer that started them, and end with the chat or Orchid.

pub mod holds;
mod output;

use crate::events::EventBus;
use crate::library::{utc_now_iso, SessionLocks};
use crate::platform::paths::{strip_verbatim, RuntimePaths};
use crate::profile::config::load_config;
use holds::{FolderHolds, Hold};
use output::Output;
pub use output::Part;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Ended ones that stay listed, per chat.
const KEEP_ENDED: usize = 10;
/// How long a stop waits for everything to be gone.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// What a command printed last can still be on its way when it has ended.
const LAST_OUTPUT: Duration = Duration::from_millis(300);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    /// The command ended; something it started still runs.
    Left,
    Ended,
    /// Orchid ended it: `reason` says why.
    Stopped,
    /// Not known here any more. Only in what the model is told.
    Gone,
}

impl State {
    pub fn active(self) -> bool {
        matches!(self, State::Running | State::Left)
    }
}

#[derive(Debug, Clone)]
pub struct Now {
    pub state: State,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub ended_at: Option<String>,
    /// How long the command ran, once it ended.
    ran: Option<Duration>,
}

struct Inside {
    out: Output,
    now: Now,
    /// Up to where the model has read.
    seen: u64,
    /// The state the model was told last.
    told: Option<State>,
    /// Providers that may see what it prints, if its command names a private
    /// file (05 §20.2).
    providers: Vec<String>,
    /// When the last of it was gone.
    over_at: Option<Instant>,
}

pub struct Process {
    pub id: String,
    pub session_id: String,
    pub command: String,
    pub folder: PathBuf,
    pub started_at: String,
    began: Instant,
    stop: CancellationToken,
    why: OnceLock<String>,
    inside: Mutex<Inside>,
    /// Goes up with every change.
    news: watch::Sender<u64>,
    /// Nothing of it is left to happen.
    over: CancellationToken,
}

/// What a read by the model found.
pub struct Reading {
    pub part: Part,
    /// All it printed so far.
    pub total: u64,
    /// Something the model didn't have: output, or another state.
    pub fresh: bool,
}

impl Process {
    pub fn now(&self) -> Now {
        lock(&self.inside).now.clone()
    }

    pub fn ran(&self) -> Duration {
        self.now().ran.unwrap_or_else(|| self.began.elapsed())
    }

    pub fn unread(&self) -> bool {
        let i = lock(&self.inside);
        i.out.end() > i.seen
    }

    pub fn json(&self) -> Value {
        let now = self.now();
        json!({
            "id": self.id,
            "command": self.command,
            "folder": strip_verbatim(&self.folder).to_string_lossy(),
            "state": now.state,
            "exit_code": now.exit_code,
            "reason": now.reason,
            "started_at": self.started_at,
            "ended_at": now.ended_at,
            "unread": self.unread(),
        })
    }

    /// Whole lines from `since`, the unfinished one, where to read on, and
    /// how much of what was asked for is gone. For the page.
    pub fn output(&self, since: u64) -> Value {
        let i = lock(&self.inside);
        let (text, line, next) = i.out.lines(since);
        json!({ "text": text, "line": line, "next": next, "dropped": i.out.start().saturating_sub(since) })
    }

    /// What the model gets: what is new, or what is at `offset`.
    pub fn read(&self, offset: Option<u64>, max: usize) -> Reading {
        let mut i = lock(&self.inside);
        let (seen, told) = (i.seen, i.told);
        let part = match offset {
            Some(at) => i.out.next(at, max),
            None => i.out.last(seen, max),
        };
        // Reading further back moves nothing.
        if offset.is_none_or(|at| at <= seen) {
            i.seen = seen.max(part.to);
        }
        i.told = Some(i.now.state);
        Reading { fresh: i.seen > seen || told != i.told, total: i.out.end(), part }
    }

    /// Until the command has ended, `text` is in what the model hasn't read,
    /// or the time is over.
    pub async fn wait(&self, time: Duration, text: Option<&str>, stop: &CancellationToken) {
        let mut news = self.news.subscribe();
        let end = tokio::time::Instant::now() + time;
        loop {
            news.borrow_and_update();
            {
                let i = lock(&self.inside);
                if i.now.state != State::Running || text.is_some_and(|t| i.out.from(i.seen).contains(t)) {
                    return;
                }
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep_until(end) => return,
                _ = news.changed() => {}
            }
            // One that prints without a pause isn't searched each time.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The providers in `to` that have had no yes for what it prints.
    pub fn not_allowed(&self, to: &[String]) -> Vec<String> {
        let i = lock(&self.inside);
        to.iter().filter(|p| !i.providers.contains(p)).cloned().collect()
    }

    pub fn allow(&self, more: &[String]) {
        lock(&self.inside).providers.extend_from_slice(more);
    }

    fn change(&self, f: impl FnOnce(&mut Inside)) {
        f(&mut lock(&self.inside));
        self.news.send_modify(|n| *n += 1);
    }

    fn printed(&self, bytes: &[u8]) {
        self.change(|i| {
            i.out.push(bytes);
            if let Some(at) = i.out.take_rewritten() {
                i.seen = i.seen.min(at);
            }
        });
    }

    /// The command has ended, and with `left` something it started has not.
    fn ended(&self, state: State, more: impl FnOnce(&mut Now)) {
        self.change(|i| {
            i.now.state = state;
            i.now.ended_at.get_or_insert_with(utc_now_iso);
            i.now.ran.get_or_insert(self.began.elapsed());
            if !state.active() {
                i.over_at = Some(Instant::now());
            }
            more(&mut i.now);
        });
    }

    /// Ask it to end. The first reason stays.
    fn end(&self, why: &str) {
        let _ = self.why.set(why.to_string());
        self.stop.cancel();
    }
}

/// Lets those go who wait for the end of a process, whatever becomes of the
/// task that looks after it: one that panics must not keep a place for good.
struct Over(Arc<Process>);

impl Drop for Over {
    fn drop(&mut self) {
        if self.0.now().state.active() {
            self.0.ended(State::Ended, |_| {});
        }
        self.0.over.cancel();
    }
}

#[derive(Default)]
struct Chats {
    all: HashMap<String, Vec<Arc<Process>>>,
    closing: bool,
}

struct Inner {
    paths: Arc<RuntimePaths>,
    locks: SessionLocks,
    bus: EventBus,
    holds: FolderHolds,
    chats: Mutex<Chats>,
}

#[derive(Clone)]
pub struct Processes(Arc<Inner>);

impl Processes {
    pub fn new(paths: Arc<RuntimePaths>, locks: SessionLocks, bus: EventBus, holds: FolderHolds) -> Self {
        Self(Arc::new(Inner { paths, locks, bus, holds, chats: Mutex::default() }))
    }

    pub fn list(&self, session_id: &str) -> Vec<Arc<Process>> {
        lock(&self.0.chats).all.get(session_id).cloned().unwrap_or_default()
    }

    pub fn get(&self, session_id: &str, id: &str) -> Option<Arc<Process>> {
        self.list(session_id).into_iter().find(|p| p.id == id)
    }

    pub fn running(&self, session_id: &str) -> Vec<Arc<Process>> {
        self.list(session_id).into_iter().filter(|p| p.now().state.active()).collect()
    }

    /// What runs in all chats, for a page that has just opened.
    pub fn all_running(&self) -> Vec<Arc<Process>> {
        lock(&self.0.chats).all.values().flatten().filter(|p| p.now().state.active()).cloned().collect()
    }

    /// Start `command` as `run_command` would, and leave it running.
    /// `providers`: where the model that starts it is.
    pub async fn start(&self, session_id: &str, command: &str, providers: Vec<String>) -> Result<Arc<Process>, String> {
        let minutes = load_config(&self.0.paths).map(|c| c.limits).unwrap_or_default().background_max_min;
        let time = (minutes > 0).then(|| Duration::from_secs(minutes.saturating_mul(60)));
        self.start_for(session_id, command, providers, time).await
    }

    /// The same, for at most `time`.
    pub async fn start_for(&self, session_id: &str, command: &str, providers: Vec<String>, time: Option<Duration>) -> Result<Arc<Process>, String> {
        let me = &self.0;
        let limits = load_config(&me.paths).map(|c| c.limits).unwrap_or_default();
        // Held before it is looked up, and `next_id` waits for a rename that is
        // under way: the folder keeps its name from here on.
        let hold = me.holds.hold(session_id);
        let ready = match self.next_id(session_id).await {
            Ok(id) => crate::tools::exec_web::workspace_cwd(&me.paths, session_id).map(|folder| (id, folder)),
            Err(e) => Err(e),
        };
        let (id, folder) = match ready {
            Ok(r) => r,
            Err(e) => {
                hold.release().await;
                return Err(e);
            }
        };
        let p = Arc::new(Process {
            id,
            session_id: session_id.to_string(),
            command: command.to_string(),
            folder,
            started_at: utc_now_iso(),
            began: Instant::now(),
            stop: CancellationToken::new(),
            why: OnceLock::new(),
            inside: Mutex::new(Inside {
                out: Output::new(limits.background_output_kb.saturating_mul(1024)),
                now: Now { state: State::Running, exit_code: None, reason: None, ended_at: None, ran: None },
                seen: 0,
                told: None,
                providers,
                over_at: None,
            }),
            news: watch::Sender::new(0),
            over: CancellationToken::new(),
        });
        if let Err(e) = self.take_place(&p, limits.background_max) {
            hold.release().await;
            return Err(e);
        }
        let (child, printed) = match self.launch(&p) {
            Ok(c) => c,
            Err(e) => {
                if let Some(chat) = lock(&me.chats).all.get_mut(session_id) {
                    chat.retain(|o| !Arc::ptr_eq(o, &p));
                }
                // Whoever stops the chat meanwhile waits for this.
                p.change(|i| i.now.state = State::Ended);
                p.over.cancel();
                hold.release().await;
                return Err(e);
            }
        };
        me.bus.publish("process.started", Some(session_id), None, json!({ "process": p.json() }));
        tokio::spawn(self.clone().look_after(p.clone(), child, printed, time, hold));
        Ok(p)
    }

    /// `p1`, `p2`…: kept in the chat, so none comes twice.
    async fn next_id(&self, session_id: &str) -> Result<String, String> {
        let me = &self.0;
        let guard = me.locks.lock_for(session_id);
        let _g = guard.lock().await;
        if me.locks.is_deleted(session_id) {
            return Err("This chat was deleted.".into());
        }
        let mut meta = crate::library::get_meta(&me.paths, session_id).map_err(|e| e.to_string())?;
        let n = meta.next_process.max(1);
        meta.next_process = n + 1;
        crate::library::save_meta(&me.paths, &mut meta).map_err(|e| e.to_string())?;
        Ok(format!("p{n}"))
    }

    /// Under one lock with the look at who runs, so neither a deletion nor
    /// another start slips in between.
    fn take_place(&self, p: &Arc<Process>, max: usize) -> Result<(), String> {
        let mut chats = lock(&self.0.chats);
        if chats.closing || self.0.locks.is_deleted(&p.session_id) {
            return Err("Error [closed]: This chat, or Orchid, is closing.".into());
        }
        if max == 0 {
            return Err("Error [off]: Background processes are switched off in Settings → Agent.".into());
        }
        let active = |l: &Vec<Arc<Process>>| l.iter().filter(|o| o.now().state.active()).cloned().collect::<Vec<_>>();
        let here = chats.all.get(&p.session_id).map(active).unwrap_or_default();
        let others: usize = chats.all.iter().filter(|(sid, _)| **sid != p.session_id).map(|(_, l)| active(l).len()).sum();
        if here.len() + others >= max {
            let mut why = format!("Error [too_many]: {max} background processes already run, the most Orchid allows (Settings → Agent).");
            if !here.is_empty() {
                let names: Vec<String> = here.iter().map(|o| format!("{} ({})", o.id, short(&o.command))).collect();
                why.push_str(&format!(" In this chat: {}. Stop one you no longer need with stop_process.", names.join(", ")));
            }
            if others > 0 {
                why.push_str(&format!(" In other chats: {others}."));
            }
            return Err(why);
        }
        chats.all.entry(p.session_id.clone()).or_default().push(p.clone());
        Ok(())
    }

    /// The command, in its job before it runs, and a sign for when all it
    /// printed is read. Both kinds of output go through one pipe, so they
    /// keep their order.
    fn launch(&self, p: &Arc<Process>) -> Result<(Box<dyn ChildWrapper>, CancellationToken), String> {
        let (exe, args) = crate::tools::exec_web::shell_call(&p.folder, &p.command, false);
        let failed = |e: std::io::Error| format!("Error [spawn]: Failed spawning {exe}: {e}. Hint: verify the shell is installed and on PATH.");
        let mut cmd = crate::tools::exec_web::tool_command(&self.0.paths, &p.session_id, exe, &args, &p.folder);
        let (mut reader, writer) = std::io::pipe().map_err(failed)?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(writer.try_clone().map_err(failed)?))
            .stderr(Stdio::from(writer))
            // Python holds its output back when nobody looks at a console.
            .env("PYTHONUNBUFFERED", "1");
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            wrap.wrap(process_wrap::tokio::CreationFlags(CREATE_NO_WINDOW)).wrap(process_wrap::tokio::JobObject);
        }
        #[cfg(unix)]
        wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
        wrap.wrap(KillOnDrop);
        let child = wrap.spawn().map_err(failed)?;
        // It holds the pipe's other end: reading would never finish.
        drop(wrap);
        let printed = CancellationToken::new();
        let (p, done) = (p.clone(), printed.clone().drop_guard());
        std::thread::spawn(move || {
            let _done = done;
            let mut buf = vec![0u8; 16 * 1024];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                p.printed(&buf[..n]);
            }
        });
        Ok((child, printed))
    }

    async fn look_after(self, p: Arc<Process>, mut child: Box<dyn ChildWrapper>, printed: CancellationToken, time: Option<Duration>, hold: Hold) {
        let end = Over(p.clone());
        let group = child.id();
        let over = async {
            tokio::select! {
                biased;
                _ = p.stop.cancelled() => p.why.get().cloned().unwrap_or_default(),
                _ = async { match time { Some(t) => tokio::time::sleep(t).await, None => std::future::pending().await } } => {
                    format!("the time limit of {} minutes was over", time.unwrap_or_default().as_secs() / 60)
                }
            }
        };
        tokio::pin!(over);
        // The command itself, not what it started.
        let first = tokio::select! {
            biased;
            why = &mut over => Err(why),
            status = child.inner_mut().wait() => Ok(status.ok().and_then(|s| s.code())),
        };
        let stopped = match first {
            Err(why) => Some(why),
            Ok(code) => {
                let _ = tokio::time::timeout(LAST_OUTPUT, printed.cancelled()).await;
                let left = tokio::time::timeout(LAST_OUTPUT, all_gone(&mut child, group)).await.is_err();
                if left {
                    p.ended(State::Left, |now| now.exit_code = code);
                    self.0.bus.publish("process.ended", Some(&p.session_id), None, json!({ "process": p.json() }));
                    tokio::select! {
                        biased;
                        why = &mut over => Some(why),
                        _ = all_gone(&mut child, group) => None,
                    }
                } else {
                    p.change(|i| i.now.exit_code = code);
                    None
                }
            }
        };
        if stopped.is_some() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(STOP_WAIT, all_gone(&mut child, group)).await;
            let _ = tokio::time::timeout(LAST_OUTPUT, printed.cancelled()).await;
        }
        drop(child);
        drop(hold);
        p.ended(if stopped.is_some() { State::Stopped } else { State::Ended }, |now| now.reason = stopped);
        self.put_away(&p.session_id);
        self.0.bus.publish("process.ended", Some(&p.session_id), None, json!({ "process": p.json() }));
        drop(end);
        self.0.holds.settle(&p.session_id).await;
    }

    /// Only the last ones to end stay listed.
    fn put_away(&self, session_id: &str) {
        let mut chats = lock(&self.0.chats);
        let Some(chat) = chats.all.get_mut(session_id) else { return };
        let gone = too_many(chat.iter().map(|o| lock(&o.inside).over_at));
        let mut n = 0..;
        chat.retain(|_| n.next().is_none_or(|n| !gone.contains(&n)));
    }

    /// End it with all it started. Returns once it is gone.
    pub async fn stop(&self, p: &Process, why: &str) {
        p.end(why);
        let _ = tokio::time::timeout(STOP_WAIT + Duration::from_secs(1), p.over.cancelled()).await;
    }

    /// End everything of a chat, and with `forget` also drop what is listed.
    /// The caller has marked the chat deleted, or holds its turn slot, so
    /// nothing new starts.
    pub async fn stop_chat(&self, session_id: &str, why: &str, forget: bool) {
        self.stop_these(self.list(session_id), why).await;
        if forget {
            lock(&self.0.chats).all.remove(session_id);
        }
    }

    /// Orchid is closing.
    pub async fn stop_all(&self) {
        let all: Vec<_> = {
            let mut chats = lock(&self.0.chats);
            chats.closing = true;
            chats.all.values().flatten().cloned().collect()
        };
        self.stop_these(all, "Orchid closed").await;
    }

    async fn stop_these(&self, all: Vec<Arc<Process>>, why: &str) {
        all.iter().for_each(|p| p.end(why));
        let _ = tokio::time::timeout(STOP_WAIT + Duration::from_secs(1), async {
            for p in &all {
                p.over.cancelled().await;
            }
        })
        .await;
    }
}

/// Which ones to drop, by when each was over: all but the last ones. Two can
/// be over at the very same moment; then the one started first goes.
fn too_many(over_at: impl Iterator<Item = Option<Instant>>) -> Vec<usize> {
    let mut over: Vec<(Instant, usize)> = over_at.enumerate().filter_map(|(n, at)| Some((at?, n))).collect();
    over.sort_unstable();
    over.truncate(over.len().saturating_sub(KEEP_ENDED));
    over.into_iter().map(|(_, n)| n).collect()
}

/// Until nothing the command started is left.
#[cfg(windows)]
async fn all_gone(child: &mut Box<dyn ChildWrapper>, _group: Option<u32>) {
    let _ = child.wait().await;
}

#[cfg(unix)]
async fn all_gone(child: &mut Box<dyn ChildWrapper>, group: Option<u32>) {
    let _ = child.inner_mut().wait().await;
    // Its grandchildren are nobody's to wait for: ask after the group.
    // SAFETY: signal 0 only asks whether the group exists.
    while group.is_some_and(|g| unsafe { libc::killpg(g as i32, 0) } == 0) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A command on one line, for a list.
pub fn short(command: &str) -> String {
    let line = command.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(100) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_stay_also_when_two_ended_together() {
        let t = Instant::now();
        let later = |s| Some(t + Duration::from_secs(s));
        // The first one ran longest, the second still runs.
        let mut all = vec![later(9), None, later(0), later(0)];
        all.extend((1..=7).map(later));
        assert_eq!(too_many(all.iter().copied()), Vec::<usize>::new());
        all.push(later(8));
        assert_eq!(too_many(all.iter().copied()), vec![2]);
        assert_eq!(too_many([None; 20].into_iter()), Vec::<usize>::new());
    }
}
