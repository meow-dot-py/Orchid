//! The servers that run (spec 05 §19, *Running the programs*): one process or
//! connection per server, shared by all chats, started at the first call.

use super::client::{connect, Conn, End, Fail, InUse, Launch, Log, Stopper};
use super::entry::Entry;
use super::secrets::{self, Secrets};
use super::shipped;
use super::store::{self, Offered, Protocol};
use crate::events::EventBus;
use crate::platform::credentials::CredentialStore;
use crate::platform::paths::RuntimePaths;
use crate::profile::config::load_config;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How often unused servers are looked for.
const SWEEP: Duration = Duration::from_secs(30);

type Started = Result<Arc<Conn>, Fail>;

#[derive(Clone)]
pub struct Manager(Arc<Inner>);

struct Inner {
    paths: Arc<RuntimePaths>,
    creds: CredentialStore,
    bus: EventBus,
    slots: Mutex<HashMap<String, Slot>>,
    tried: Mutex<Option<Tried>>,
    starts: AtomicU64,
    closing: AtomicBool,
    sweeping: AtomicBool,
    /// Offline was switched on.
    went_offline: tokio::sync::Notify,
}

#[derive(Default)]
struct Slot {
    state: State,
    log: Log,
    /// The one before may still be ending, and hold a port.
    last: Option<Arc<Conn>>,
    /// Offline closes it, as last saved: the user can change that while it
    /// starts or runs.
    blocked_offline: bool,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Starting {
        no: u64,
        launch: Value,
        stopper: Stopper,
        done: watch::Receiver<Option<Started>>,
    },
    Running(Arc<Conn>),
    Failed(Fail),
}

/// A server that was started from the form and isn't saved yet.
/// A connection to call a tool on.
pub struct Ready {
    pub conn: Arc<Conn>,
    _using: InUse,
    pub news: bool,
    /// What it offers now, by name and hash. Orchid's copy says it too, but
    /// a full disk must not make a changed tool look like the accepted one.
    pub tools: Arc<HashMap<String, String>>,
}

pub struct Tried {
    pub id: String,
    /// `Entry::launch` and the secrets it was tried with.
    pub launch: Value,
    pub given: BTreeMap<String, String>,
    pub secrets: Arc<Secrets>,
    pub conn: Arc<Conn>,
    pub offered: Offered,
    pub at: Instant,
    blocked_offline: bool,
    log: Log,
}

pub enum TryError {
    /// The saved one is answering a call.
    Busy,
    Failed { fail: Fail, log: Vec<String> },
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Manager {
    pub fn new(paths: Arc<RuntimePaths>, creds: CredentialStore, bus: EventBus) -> Self {
        Self(Arc::new(Inner {
            paths,
            creds,
            bus,
            slots: Mutex::default(),
            tried: Mutex::default(),
            starts: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            sweeping: AtomicBool::new(false),
            went_offline: tokio::sync::Notify::new(),
        }))
    }

    // ---- what Settings shows ------------------------------------------------------

    /// `stopped`, `starting`, `running` or `failed`, with the reason.
    pub fn state(&self, id: &str) -> (&'static str, Option<Fail>) {
        match lock(&self.0.slots).get(id).map(|s| &s.state) {
            None | Some(State::Idle) => ("stopped", None),
            Some(State::Starting { .. }) => ("starting", None),
            Some(State::Running(c)) if !c.is_open() => ("stopped", None),
            Some(State::Running(..)) => ("running", None),
            Some(State::Failed(f)) => ("failed", Some(f.clone())),
        }
    }

    pub fn log(&self, id: &str) -> Vec<String> {
        lock(&self.0.slots).get(id).map(|s| s.log.lines()).unwrap_or_default()
    }

    /// Tell every window.
    pub fn publish(&self, id: &str) {
        let (state, error) = self.state(id);
        let mut data = json!({ "id": id, "state": state });
        if let Some(f) = error {
            data["error"] = json!(f.reason);
        }
        self.0.bus.publish("mcp.updated", None, None, data);
    }

    // ---- starting -------------------------------------------------------------------

    fn limits(&self) -> crate::profile::config::Limits {
        load_config(&self.0.paths).unwrap_or_default().limits
    }

    fn offline(&self) -> bool {
        load_config(&self.0.paths).is_ok_and(|c| c.offline)
    }

    pub fn is_running(&self, entry: &Entry) -> bool {
        matches!(lock(&self.0.slots).get(&entry.id).map(|s| &s.state), Some(State::Running(c)) if c.is_open() && c.launch == entry.launch())
    }

    /// The connection to a server, started if it has to be. Whoever waits
    /// can stop waiting: the start goes on for the others.
    pub async fn get(&self, entry: &Entry) -> Started {
        let mut done = match self.start(entry) {
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(done)) => done,
            Err(f) => return Err(f),
        };
        let r = done.wait_for(Option::is_some).await.ok().and_then(|r| r.clone());
        r.unwrap_or_else(|| Err(End::Stopped.fail()))
    }

    /// The connection there is, or the start to wait for.
    #[allow(clippy::type_complexity)]
    fn start(&self, entry: &Entry) -> Result<Result<Arc<Conn>, watch::Receiver<Option<Started>>>, Fail> {
        if self.0.closing.load(Ordering::SeqCst) {
            return Err(Fail::new("start_failed", "Orchid is closing."));
        }
        if entry.blocked_offline() && self.offline() {
            return Err(offline_is_on());
        }
        let launch = entry.launch();
        let mut slots = lock(&self.0.slots);
        let slot = slots.entry(entry.id.clone()).or_default();
        match &slot.state {
            State::Running(c) if c.is_open() && c.launch == launch => return Ok(Ok(c.clone())),
            State::Starting { launch: l, done, .. } if *l == launch => return Ok(Err(done.clone())),
            _ => {}
        }
        // `entry` is from when the call was made; a hook or a card can take
        // minutes. And Offline may have come since it was looked at above.
        let refused = match store::in_force(&self.0.paths, &entry.id).filter(|e| e.enabled && e.launch() == launch) {
            None => Some(Fail::new("changed", "This server was changed or switched off meanwhile.")),
            Some(now) => {
                slot.end(End::Stopped);
                slot.blocked_offline = now.blocked_offline();
                (slot.blocked_offline && self.offline()).then(offline_is_on)
            }
        };
        if let Some(f) = refused {
            drop(slots);
            self.publish(&entry.id);
            return Err(f);
        }
        let secrets = Secrets::of(entry, &entry.id, &self.0.creds, &BTreeMap::new()).map_err(|m| missing(&m));
        let secrets = match secrets {
            Ok(s) => Arc::new(s),
            Err(f) => {
                slot.state = State::Failed(f.clone());
                drop(slots);
                self.publish(&entry.id);
                return Err(f);
            }
        };
        let no = self.0.starts.fetch_add(1, Ordering::SeqCst);
        let (tx, done) = watch::channel(None);
        let stopper = Stopper::default();
        slot.state = State::Starting { no, launch: launch.clone(), stopper: stopper.clone(), done: done.clone() };
        let (last, log) = (slot.last.take(), slot.log.clone());
        drop(slots);
        self.publish(&entry.id);
        self.sweep_from_now_on();
        let how = self.launch(entry, secrets, log.clone());
        let known = store::known_protocol(&self.0.paths, &entry.id);
        let (me, id) = (self.clone(), entry.id.clone());
        tokio::spawn(async move {
            if let Some(l) = last {
                l.ended().await;
            }
            let r = tokio::select! {
                why = stopper.stopped() => Err(why.fail()),
                r = connect(&how, launch, known, stopper.clone()) => r.map(Arc::new),
            };
            let mine = {
                let mut slots = lock(&me.0.slots);
                let slot = slots.entry(id.clone()).or_default();
                let mine = matches!(&slot.state, State::Starting { no: n, .. } if *n == no);
                if mine {
                    slot.state = match &r {
                        Ok(c) => State::Running(c.clone()),
                        Err(_) if stopper.why().is_some() => State::Idle,
                        Err(f) => State::Failed(f.clone()),
                    };
                }
                mine
            };
            match &r {
                Ok(c) if mine => {
                    log.say("connected.");
                    store::note(&me.0.paths, &id, None, Some(c.protocol));
                }
                // Stopped at the very last moment.
                Ok(c) => c.stopper.stop(End::Stopped),
                Err(f) => log.say(&f.reason),
            }
            let conn = r.as_ref().ok().cloned();
            let _ = tx.send(Some(r));
            me.publish(&id);
            if let Some(c) = conn {
                me.until_it_ends(&id, &c, &log).await;
            }
        });
        Ok(Err(done))
    }

    async fn until_it_ends(&self, id: &str, conn: &Arc<Conn>, log: &Log) {
        conn.ended().await;
        if conn.stopper.why().is_none() {
            log.say("the server ended by itself.");
        }
        let was_there = {
            let mut slots = lock(&self.0.slots);
            match slots.get_mut(id) {
                Some(slot) if matches!(&slot.state, State::Running(c) if Arc::ptr_eq(c, conn)) => {
                    slot.state = State::Idle;
                    true
                }
                _ => false,
            }
        };
        if was_there {
            self.publish(id);
        }
    }

    fn launch(&self, entry: &Entry, secrets: Arc<Secrets>, log: Log) -> Launch {
        let limits = self.limits();
        Launch {
            place: secrets.filled(&entry.place),
            origin: entry.origin(),
            secrets,
            limit: Duration::from_secs(limits.mcp_start_timeout_s),
            connect_timeout: Duration::from_secs(limits.provider_connect_timeout_s.max(1)),
            log,
        }
    }

    /// The connection, with its tools compared with the accepted ones: at
    /// each start, and at the first call of each turn. The flag says that
    /// something new differs.
    pub async fn ready(&self, entry: &Entry, turn_id: &str) -> Result<Ready, Fail> {
        let conn = self.get(entry).await?;
        let using = conn.in_use();
        let mut news = false;
        // Held meanwhile: a second call of the turn must not get past it.
        let mut listed = conn.listed.lock().await;
        if !listed.turns.contains(turn_id) {
            let offered = conn.offered(Duration::from_secs(self.limits().mcp_start_timeout_s)).await?;
            listed.turns.insert(turn_id.to_string());
            listed.tools = Arc::new(offered.tools.iter().map(|t| (t.name.clone(), t.hash())).collect());
            let noted = store::note(&self.0.paths, &entry.id, Some(&offered), None);
            news = noted.news;
            if noted.changed {
                self.publish(&entry.id);
            }
        }
        let tools = listed.tools.clone();
        drop(listed);
        Ok(Ready { conn, _using: using, news, tools })
    }

    // ---- ending ---------------------------------------------------------------------

    pub fn stop(&self, id: &str) {
        if let Some(slot) = lock(&self.0.slots).get_mut(id) {
            slot.end(End::Stopped);
        }
        self.publish(id);
    }

    /// Offline was switched on: end what it blocks.
    pub fn went_offline(&self) {
        let mut ended = Vec::new();
        for (id, slot) in lock(&self.0.slots).iter_mut() {
            if slot.close_offline() {
                ended.push(id.clone());
            }
        }
        ended.iter().for_each(|id| self.publish(id));
        if let Some(t) = lock(&self.0.tried).take_if(|t| t.blocked_offline) {
            t.conn.stopper.stop(End::Offline);
        }
        self.0.went_offline.notify_waiters();
    }

    /// It was saved, and what runs stays the same: go by its new settings.
    pub fn saved(&self, entry: &Entry) {
        if let Some(slot) = lock(&self.0.slots).get_mut(&entry.id) {
            // As it is now: two saves can get here in the other order.
            slot.blocked_offline = store::in_force(&self.0.paths, &entry.id).as_ref().map_or(entry, |e| e.as_ref()).blocked_offline();
            if self.offline() {
                slot.close_offline();
            }
        }
        self.publish(&entry.id);
    }

    /// Ends when Offline closes this entry.
    async fn until_offline(&self, entry: &Entry) {
        loop {
            // Before looking, so nothing is missed in between.
            let told = self.0.went_offline.notified();
            if entry.blocked_offline() && self.offline() {
                return;
            }
            told.await;
        }
    }

    /// Orchid is closing: all of them at once, killed after the grace.
    pub async fn stop_all(&self) {
        self.0.closing.store(true, Ordering::SeqCst);
        let mut conns: Vec<Arc<Conn>> = Vec::new();
        for slot in lock(&self.0.slots).values_mut() {
            slot.end(End::Stopped);
            conns.extend(slot.last.clone());
        }
        if let Some(t) = lock(&self.0.tried).take() {
            t.conn.stopper.stop(End::Stopped);
            conns.push(t.conn);
        }
        futures_util::future::join_all(conns.iter().map(|c| c.ended())).await;
    }

    /// Stop what nobody used for a while, and a try that was forgotten.
    pub fn sweep(&self, idle: Option<Duration>) {
        let mut ended = Vec::new();
        for (id, slot) in lock(&self.0.slots).iter_mut() {
            if idle.is_some_and(|idle| matches!(&slot.state, State::Running(c) if c.unused_for(idle))) {
                slot.log.say("stopped, because nothing used it for a while.");
                slot.end(End::Idle);
                ended.push(id.clone());
            }
        }
        ended.iter().for_each(|id| self.publish(id));
        let old = lock(&self.0.tried).take_if(|t| t.at.elapsed() >= Duration::from_secs(shipped().try_minutes * 60));
        if let Some(t) = old {
            t.conn.stopper.stop(End::Stopped);
        }
    }

    fn sweep_from_now_on(&self) {
        if self.0.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        let me: Weak<Inner> = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                let Some(inner) = me.upgrade() else { return };
                let me = Manager(inner);
                let minutes = me.limits().mcp_idle_stop_min;
                me.sweep((minutes > 0).then(|| Duration::from_secs(minutes * 60)));
            }
        });
    }

    // ---- trying one that isn't saved --------------------------------------------------

    /// Start `entry` as the form has it. `id`: the saved server it changes,
    /// which is stopped first, since two copies can fight over a port.
    pub async fn try_one(&self, entry: &Entry, id: &str, given: BTreeMap<String, String>) -> Result<(String, Offered, Protocol), TryError> {
        let log = Log::default();
        let failed = |fail: Fail| TryError::Failed { fail, log: log.lines() };
        let offline = || failed(Fail::new("offline", "Offline is on. Switch it off to reach this server."));
        if entry.blocked_offline() && self.offline() {
            return Err(offline());
        }
        let running = {
            let slots = lock(&self.0.slots);
            match slots.get(id).map(|s| &s.state) {
                Some(State::Running(c)) if c.busy() => return Err(TryError::Busy),
                Some(State::Running(c)) => Some(c.clone()),
                _ => None,
            }
        };
        self.end_try(None).await;
        if !id.is_empty() {
            self.stop(id);
        }
        if let Some(c) = running {
            c.ended().await;
        }
        let secrets = Arc::new(Secrets::of(entry, id, &self.0.creds, &given).map_err(|m| failed(missing(&m)))?);
        let launch = entry.launch();
        let how = self.launch(entry, secrets.clone(), log.clone());
        let stopper = Stopper::default();
        // The page can go away while this waits.
        let guard = StopOnDrop(Some(stopper.clone()));
        let reach = async {
            let conn = Arc::new(connect(&how, launch.clone(), None, stopper).await?);
            let offered = conn.offered(how.limit).await?;
            Ok((conn, offered))
        };
        let (conn, offered) = tokio::select! {
            r = reach => r.map_err(failed)?,
            _ = self.until_offline(entry) => return Err(offline()),
        };
        guard.keep();
        let (try_id, protocol) = (uuid::Uuid::new_v4().simple().to_string(), conn.protocol);
        let t = Tried { id: try_id.clone(), launch, given, secrets, conn, offered: offered.clone(), at: Instant::now(), blocked_offline: entry.blocked_offline(), log };
        if let Some(old) = lock(&self.0.tried).replace(t) {
            old.conn.stopper.stop(End::Stopped);
        }
        // It came just before the try was there to be stopped.
        if entry.blocked_offline() && self.offline() {
            self.end_try(Some(&try_id)).await;
            return Err(TryError::Failed { fail: Fail::new("offline", "Offline was switched on."), log: Vec::new() });
        }
        self.sweep_from_now_on();
        Ok((try_id, offered, protocol))
    }

    /// `None`: whichever there is.
    pub async fn end_try(&self, try_id: Option<&str>) {
        let t = lock(&self.0.tried).take_if(|t| try_id.is_none_or(|id| id == t.id));
        if let Some(t) = t {
            t.conn.stopper.stop(End::Stopped);
            t.conn.ended().await;
        }
    }

    /// Take the try `try_id` if it is of exactly this entry.
    pub fn take_try(&self, try_id: &str, entry: &Entry, given: &BTreeMap<String, String>) -> Option<Tried> {
        lock(&self.0.tried).take_if(|t| t.id == try_id && t.launch == entry.launch() && given.iter().all(|(k, v)| t.given.get(k) == Some(v)))
    }

    /// A save that failed: the form can try to save it again.
    pub fn give_back(&self, t: Tried) {
        let mut tried = lock(&self.0.tried);
        // Offline may have come while it was away.
        if t.blocked_offline && self.offline() {
            t.conn.stopper.stop(End::Offline);
        } else {
            tried.get_or_insert(t);
        }
    }

    /// The tried one was saved as `entry`: it goes on as the server.
    pub fn adopt(&self, entry: &Entry, t: Tried) {
        let conn = t.conn;
        {
            let mut slots = lock(&self.0.slots);
            let slot = slots.entry(entry.id.clone()).or_default();
            slot.end(End::Stopped);
            slot.log = t.log.clone();
            slot.state = State::Running(conn.clone());
            slot.blocked_offline = entry.blocked_offline();
            if !entry.enabled || !conn.is_open() || (slot.blocked_offline && self.offline()) {
                slot.end(End::Stopped);
            }
        }
        self.publish(&entry.id);
        let (me, id) = (self.clone(), entry.id.clone());
        tokio::spawn(async move { me.until_it_ends(&id, &conn, &t.log).await });
    }

    /// Forget a server that was removed.
    pub fn forget(&self, id: &str) {
        self.stop(id);
        lock(&self.0.slots).remove(id);
    }

    /// Which of its secrets have a value.
    pub fn secrets_of(&self, entry: &Entry) -> Vec<Value> {
        entry.secrets().iter().map(|n| json!({ "name": n, "set": secrets::is_set(&self.0.creds, &entry.id, n) })).collect()
    }
}

fn offline_is_on() -> Fail {
    Fail::new("offline", "Offline is on, and this server is outside this PC or set to stop with it.")
}

impl Slot {
    /// Offline is on. Returns whether that ended it.
    fn close_offline(&mut self) -> bool {
        let ends = self.blocked_offline && matches!(self.state, State::Starting { .. } | State::Running(_));
        if ends {
            self.end(End::Offline);
        }
        ends
    }

    fn end(&mut self, why: End) {
        match std::mem::take(&mut self.state) {
            State::Starting { stopper, .. } => stopper.stop(why),
            State::Running(c) => {
                c.stopper.stop(why);
                self.last = Some(c);
            }
            State::Idle | State::Failed(_) => {}
        }
    }
}

struct StopOnDrop(Option<Stopper>);

impl StopOnDrop {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            s.stop(End::Stopped);
        }
    }
}

fn missing(names: &[String]) -> Fail {
    let list = names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ");
    Fail::new("start_failed", format!("Its secret {list} has no value on this PC. Give it in Settings → MCP servers."))
}
