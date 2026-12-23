//! One connection to a server (spec 05 §19, *Running the programs*): starting
//! the program or reaching the address, finding out which protocol it speaks,
//! listing its tools, calling one, and closing it.

use super::entry::Place;
use super::secrets::Secrets;
use super::shipped;
use super::store::{Offered, Protocol};
use super::tools::Listed;
use rmcp::model::{CallToolRequestParams, CallToolResponse, ClientCapabilities, Implementation, InitializeRequestParams, ProtocolVersion};
use rmcp::service::{serve_client_with_lifecycle_and_ct, ClientCacheConfig, ClientInitializeError, ClientLifecycleMode, Peer, ServiceError};
use rmcp::transport::child_process::process_wrap::tokio::{CommandWrap, KillOnDrop};
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig};
use rmcp::transport::which_command;
use rmcp::RoleClient;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;

/// The longest line of a server's error output that is kept.
const LOG_LINE_MAX: usize = 2000;
/// Left of the start's time for finding out again how a server speaks, when
/// it no longer answers the way it did.
const FIND_OUT: Duration = Duration::from_secs(20);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a server can't be used, with the code the model and the API get.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub code: &'static str,
    pub reason: String,
}

impl Fail {
    pub fn new(code: &'static str, reason: impl Into<String>) -> Self {
        Self { code, reason: reason.into() }
    }
}

/// Why Orchid closed a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Offline,
    Stopped,
    Idle,
}

impl End {
    pub fn fail(self) -> Fail {
        match self {
            End::Offline => Fail::new("offline", "Offline is on, so Orchid closed the connection to this server."),
            End::Stopped | End::Idle => Fail::new("server_error", "The server was stopped."),
        }
    }
}

/// Asks a start or a connection to end, and says why.
#[derive(Clone, Default)]
pub struct Stopper {
    token: CancellationToken,
    why: Arc<OnceLock<End>>,
}

impl Stopper {
    pub fn stop(&self, why: End) {
        let _ = self.why.set(why);
        self.token.cancel();
    }

    pub async fn stopped(&self) -> End {
        self.token.cancelled().await;
        self.why.get().copied().unwrap_or(End::Stopped)
    }

    pub fn why(&self) -> Option<End> {
        self.token.is_cancelled().then(|| self.why.get().copied().unwrap_or(End::Stopped))
    }
}

/// The last lines of a server's error output, in memory only.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<VecDeque<String>>>);

impl Log {
    pub fn push(&self, line: String) {
        let mut l = lock(&self.0);
        l.push_back(line);
        while l.len() > shipped().log_lines {
            l.pop_front();
        }
    }

    /// A line of Orchid's own.
    pub fn say(&self, text: &str) {
        self.push(format!("[{}] Orchid: {text}", chrono::Local::now().format("%H:%M:%S")));
    }

    pub fn lines(&self) -> Vec<String> {
        lock(&self.0).iter().cloned().collect()
    }
}

/// What a start needs besides the entry.
#[derive(Clone)]
pub struct Launch {
    /// With the secrets in it.
    pub place: Place,
    /// Of the address as the user wrote it: what they were told and asked
    /// about went by that.
    pub origin: Option<url::Origin>,
    pub secrets: Arc<Secrets>,
    pub limit: Duration,
    pub connect_timeout: Duration,
    pub log: Log,
}

pub struct Conn {
    peer: Peer<RoleClient>,
    pub protocol: Protocol,
    instructions: Option<String>,
    pub secrets: Arc<Secrets>,
    /// `Entry::launch` it was started with.
    pub launch: Value,
    pub stopper: Stopper,
    ended: watch::Receiver<bool>,
    redirect: Redirect,
    is_program: bool,
    active: AtomicUsize,
    last_used: Mutex<Instant>,
    pub listed: tokio::sync::Mutex<Seen>,
}

/// What it offered when last asked.
#[derive(Default)]
pub struct Seen {
    /// Turns that already compared its tools.
    pub turns: HashSet<String>,
    /// Each tool's name and hash.
    pub tools: Arc<HashMap<String, String>>,
}

/// Where the address wanted to send Orchid on to.
type Redirect = Arc<Mutex<Option<String>>>;

/// Counts as in use while it lives.
pub struct InUse(Arc<Conn>);

impl Drop for InUse {
    fn drop(&mut self) {
        *lock(&self.0.last_used) = Instant::now();
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Conn {
    pub fn is_open(&self) -> bool {
        self.stopper.why().is_none() && !*self.ended.borrow() && !self.peer.is_transport_closed()
    }

    pub fn busy(&self) -> bool {
        self.active.load(Ordering::SeqCst) > 0
    }

    /// Nothing used it for `idle`.
    pub fn unused_for(&self, idle: Duration) -> bool {
        !self.busy() && lock(&self.last_used).elapsed() >= idle
    }

    pub fn in_use(self: &Arc<Self>) -> InUse {
        self.active.fetch_add(1, Ordering::SeqCst);
        InUse(self.clone())
    }

    /// Resolves once it ended, whoever ended it.
    pub async fn ended(&self) {
        let _ = self.ended.clone().wait_for(|e| *e).await;
    }

    /// What it offers now, asked of the server itself.
    pub async fn offered(&self, limit: Duration) -> Result<Offered, Fail> {
        let tools = tokio::select! {
            why = self.stopper.stopped() => return Err(why.fail()),
            r = tokio::time::timeout(limit, self.peer.list_all_tools()) => match r {
                Err(_) => return Err(Fail::new("timeout", format!("The server didn't list its tools in {} s.", limit.as_secs()))),
                Ok(Ok(tools)) => tools,
                // It has none.
                Ok(Err(ServiceError::McpError(e))) if e.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND => Vec::new(),
                Ok(Err(e)) => return Err(self.failed(&e)),
            },
        };
        let mut names = HashSet::new();
        let tools = tools.into_iter().map(|t| self.blank(Listed::from_sdk(t))).filter(|t| names.insert(t.name.clone())).collect();
        Ok(Offered { tools, instructions: self.instructions.as_deref().map(|i| self.secrets.blank(i)) })
    }

    fn blank(&self, t: Listed) -> Listed {
        Listed {
            // Changed, the server wouldn't know it.
            name: t.name,
            description: self.secrets.blank(&t.description),
            parameters: self.secrets.blank_in(&t.parameters),
            claims: t.claims,
        }
    }

    /// One call, never repeated. The caller watches `stop`; the server is
    /// told that nobody waits any more, and may go on all the same.
    pub async fn call(&self, tool: &str, args: Map<String, Value>, limit: Duration) -> Result<CallToolResponse, Fail> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(args);
        tokio::select! {
            why = self.stopper.stopped() => Err(why.fail()),
            r = tokio::time::timeout(limit, self.peer.call_tool_once(params)) => match r {
                Err(_) => Err(Fail::new("timeout", format!("The server didn't answer in {} s. It may still be doing the work.", limit.as_secs()))),
                Ok(Ok(r)) => Ok(r),
                Ok(Err(e)) => Err(self.failed(&e)),
            },
        }
    }

    fn failed(&self, e: &ServiceError) -> Fail {
        if let Some(why) = self.stopper.why() {
            return why.fail();
        }
        let text = self.secrets.blank(&chain(e));
        if let Some(f) = self.redirect_fail() {
            return f;
        }
        match e {
            e if e.is_authorization_required() || refuses_key(&text) => sign_in(),
            ServiceError::McpError(e) => Fail::new("server_error", self.secrets.blank(&e.message)),
            ServiceError::TransportClosed if self.is_program => Fail::new("server_error", "The server ended before it answered. It may have done the work."),
            ServiceError::ResponseTooLarge { .. } => too_large(),
            _ if text.contains("exceeded the maximum") => too_large(),
            _ => Fail::new("server_error", text),
        }
    }

    fn redirect_fail(&self) -> Option<Fail> {
        lock(&self.redirect).take().map(|to| redirected(&self.secrets.blank(&to)))
    }
}

fn redirected(to: &str) -> Fail {
    Fail::new("start_failed", format!("This address sends on to {to}. Orchid doesn't follow that, because your keys would go there too. If you trust it, use that address."))
}

fn too_large() -> Fail {
    Fail::new("server_error", format!("The server sent more than {} MB in one message.", shipped().message_max_mb))
}

fn sign_in() -> Fail {
    Fail::new("needs_sign_in", "The server wants you to sign in, or refused the key. Orchid can't sign in through the browser yet; if the server takes a fixed token, add it as a header.")
}

/// A refusal without the header that says how to sign in.
fn refuses_key(text: &str) -> bool {
    text.contains("HTTP 401") || text.contains("HTTP 403")
}

/// An error with what caused it, each said once.
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut next = e.source();
    while let Some(s) = next {
        let text = s.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        next = s.source();
    }
    super::tools::clip(&out, LOG_LINE_MAX)
}

/// How to open the conversation.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Ask the new way, then the old one on the same process.
    Auto,
    Only(Protocol),
}

impl Way {
    fn mode(self) -> ClientLifecycleMode {
        let preferred_versions = vec![ProtocolVersion::V_2026_07_28];
        match self {
            Way::Auto => ClientLifecycleMode::Auto { preferred_versions, legacy_version: None },
            Way::Only(Protocol::New) => ClientLifecycleMode::Discover { preferred_versions },
            Way::Only(Protocol::Old) => ClientLifecycleMode::Initialize,
        }
    }
}

enum Tried {
    /// Another way can't help.
    Final(Fail),
    Way(Box<ClientInitializeError>, Redirect),
}

/// Start or reach the server. `known`: how it spoke last time; only a guess,
/// since an update can change it. All tries together take at most `limit`.
pub async fn connect(l: &Launch, launch: Value, known: Option<Protocol>, stopper: Stopper) -> Result<Conn, Fail> {
    let until = tokio::time::Instant::now() + l.limit;
    let late = || Fail::new("timeout", format!("The server didn't start in {} s.", l.limit.as_secs()));
    let mut ways = VecDeque::from([Way::Auto]);
    if let Some(p) = known {
        let own = l.limit.saturating_sub(FIND_OUT).max(l.limit / 2);
        match tokio::time::timeout(own, attempt(l, &launch, Way::Only(p), &stopper)).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(Tried::Final(f))) => return Err(f),
            Ok(Err(Tried::Way(..))) | Err(_) => l.log.say("it doesn't answer the way it did last time; finding out again."),
        }
    }
    loop {
        let way = ways.pop_front().expect("one is left");
        let (e, redirect) = match timeout_at(until, attempt(l, &launch, way, &stopper)).await {
            Err(_) => return Err(late()),
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(Tried::Final(f))) => return Err(f),
            Ok(Err(Tried::Way(e, redirect))) => (e, redirect),
        };
        let fail = init_fail(l, &e, &redirect);
        if way == Way::Auto && fail.code == "start_failed" && lock(&redirect).is_none() {
            use ClientInitializeError::{ConnectionClosed, JsonRpcError, LegacyFallbackFailed, TransportError};
            let program = matches!(l.place, Place::Program { .. });
            match &*e {
                // The question it didn't know ended it, at once or after it
                // said so.
                ConnectionClosed(_) | TransportError { .. } if program => ways.push_back(Way::Only(Protocol::Old)),
                LegacyFallbackFailed { fallback, .. } if program && matches!(**fallback, ConnectionClosed(_) | TransportError { .. }) => {
                    ways.push_back(Way::Only(Protocol::Old))
                }
                // Slow to start: it missed the first question, and doesn't
                // know the old one.
                JsonRpcError(_) => ways.push_back(Way::Only(Protocol::New)),
                _ => {}
            }
        }
        if ways.is_empty() {
            return Err(fail);
        }
        l.log.say("starting it again to try another version of the protocol.");
    }
}

fn init_fail(l: &Launch, e: &ClientInitializeError, redirect: &Redirect) -> Fail {
    if let Some(to) = &*lock(redirect) {
        return redirected(&l.secrets.blank(to));
    }
    let text = l.secrets.blank(&match e {
        // What the old way answered says more than that the new one failed.
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => chain(&**fallback),
        e => chain(e),
    });
    if e.is_authorization_required() || refuses_key(&text) {
        return sign_in();
    }
    let program = matches!(l.place, Place::Program { .. });
    if program && matches!(e, ClientInitializeError::ConnectionClosed(_)) || program && text.starts_with("connection closed") {
        return Fail::new("start_failed", "The program ended before it answered. Its last lines are in the log.");
    }
    let hint = if !program && (text.contains("HTTP 404") || text.contains("HTTP 405")) {
        " Check the address: it may be wrong, or one of the old HTTP+SSE kind, which Orchid doesn't support."
    } else {
        ""
    };
    Fail::new("start_failed", format!("The server didn't answer as an MCP server does: {text}.{hint}"))
}

async fn attempt(l: &Launch, launch: &Value, way: Way, stopper: &Stopper) -> Result<Conn, Tried> {
    let redirect = Redirect::default();
    let me = InitializeRequestParams::new(ClientCapabilities::default(), Implementation::new("Orchid", env!("CARGO_PKG_VERSION")));
    let ct = CancellationToken::new();
    let program = matches!(l.place, Place::Program { .. });
    let (service, group) = match &l.place {
        Place::Program { .. } => {
            let (transport, group) = spawn(l).map_err(Tried::Final)?;
            (serve_client_with_lifecycle_and_ct(me, transport, way.mode(), ct).await, group)
        }
        Place::Address { .. } => {
            let transport = reach(l, &redirect).map_err(Tried::Final)?;
            (serve_client_with_lifecycle_and_ct(me, transport, way.mode(), ct).await, Group::default())
        }
    };
    let service = service.map_err(|e| Tried::Way(Box::new(e), redirect.clone()))?;
    let peer = service.peer().clone();
    // Its default answers from memory when the server fails, or when the
    // server says its list may be kept.
    peer.set_response_cache_config(ClientCacheConfig::disabled()).await;
    let info = peer.peer_info();
    let protocol = if info.as_ref().is_some_and(|i| !i.protocol_version.has_initialize()) { Protocol::New } else { Protocol::Old };
    let instructions = info.and_then(|i| i.instructions.clone()).filter(|i| !i.trim().is_empty());

    let (tx, ended) = watch::channel(false);
    let asked = stopper.clone();
    tokio::spawn(async move {
        let token = service.cancellation_token();
        let mut done = std::pin::pin!(service.waiting());
        tokio::select! {
            _ = &mut done => {}
            _ = asked.stopped() => {
                token.cancel();
                // Input closed; past this it is killed with all it started.
                if tokio::time::timeout(Duration::from_secs(shipped().stop_grace_s), &mut done).await.is_err() {
                    group.kill();
                    let _ = tokio::time::timeout(Duration::from_secs(1), &mut done).await;
                }
            }
        }
        // What a program started can outlive it.
        group.kill();
        let _ = tx.send(true);
    });
    Ok(Conn {
        peer,
        protocol,
        instructions,
        secrets: l.secrets.clone(),
        launch: launch.clone(),
        stopper: stopper.clone(),
        ended,
        redirect,
        is_program: program,
        active: AtomicUsize::new(0),
        last_used: Mutex::new(Instant::now()),
        listed: Default::default(),
    })
}

/// Off Windows, the process group of a program: killed when this goes, so a
/// start that is given up leaves nothing. On Windows the Job Object does it.
#[derive(Default)]
struct Group {
    #[cfg(unix)]
    id: std::sync::atomic::AtomicI32,
}

impl Group {
    fn new(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        return Self { id: std::sync::atomic::AtomicI32::new(pid.and_then(|p| i32::try_from(p).ok()).unwrap_or(0)) };
        #[cfg(not(unix))]
        {
            let _ = pid;
            Self::default()
        }
    }

    /// Only once: later the number can be another program's.
    fn kill(&self) {
        #[cfg(unix)]
        {
            let id = self.id.swap(0, Ordering::SeqCst);
            if id > 1 {
                // SAFETY: plain system call; the group was made for this program.
                unsafe { libc::killpg(id, libc::SIGKILL) };
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

fn spawn(l: &Launch) -> Result<(TokioChildProcess, Group), Fail> {
    let Place::Program { command, args, cwd, env } = &l.place else { unreachable!("only for programs") };
    let no = |why: String| Fail::new("start_failed", l.secrets.blank(&why));
    // `npx` is `npx.cmd`.
    let mut cmd = which_command(command).map_err(|_| no(format!("There is no program \"{command}\" on this PC. Install it, or write its full path.")))?;
    let home = crate::platform::paths::user_home_dir();
    let dir = if cwd.is_empty() { home } else { Some(cwd.into()) };
    if let Some(dir) = dir {
        if !dir.is_dir() {
            return Err(no(format!("The folder {} is not there.", dir.display())));
        }
        cmd.current_dir(dir);
    }
    cmd.args(args).envs(env.iter().map(|(k, v)| (k, v)));
    let mut wrap = CommandWrap::from(cmd);
    // No console window. Set on the command itself, the Job Object would
    // lose it.
    #[cfg(windows)]
    wrap.wrap(rmcp::transport::child_process::process_wrap::tokio::CreationFlags(CREATE_NO_WINDOW));
    // Without it, what the program started outlives an Orchid that is killed.
    wrap.wrap(KillOnDrop);
    let (child, stderr) = TokioChildProcess::builder(wrap)
        .stderr(Stdio::piped())
        .max_line_length(shipped().message_max_mb << 20)
        .spawn()
        .map_err(|e| no(format!("The program \"{command}\" didn't start: {e}.")))?;
    let group = Group::new(child.id());
    l.log.say(&l.secrets.blank(&format!("started {command}.")));
    if let Some(err) = stderr {
        tokio::spawn(keep_log(err, l.log.clone(), l.secrets.clone()));
    }
    Ok((child, group))
}

async fn keep_log(mut from: impl tokio::io::AsyncRead + Unpin, log: Log, secrets: Arc<Secrets>) {
    let (mut buf, mut line) = (vec![0u8; 8192], Vec::<u8>::new());
    let say = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line);
        let text = text.trim_end();
        if !text.is_empty() {
            log.push(super::tools::clip(&secrets.blank(text), LOG_LINE_MAX));
        }
        line.clear();
    };
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            // A line without an end can't fill the memory. Cut far past what
            // is shown, so a secret is whole.
            if b == b'\n' || line.len() >= 1 << 20 {
                say(&mut line);
            } else {
                line.push(b);
            }
        }
    }
    say(&mut line);
}

fn reach(l: &Launch, redirect: &Redirect) -> Result<StreamableHttpClientTransport<reqwest::Client>, Fail> {
    let Place::Address { url, headers } = &l.place else { unreachable!("only for addresses") };
    let no = |why: String| Fail::new("start_failed", l.secrets.blank(&why));
    let Ok(filled) = url::Url::parse(url) else {
        return Err(no("With its secrets filled in, this is not an address.".into()));
    };
    if l.origin.as_ref().is_some_and(|o| *o != filled.origin()) {
        return Err(no("With its secrets filled in, this address leads to another server than the one it names.".into()));
    }
    let noted = redirect.clone();
    // The system's proxy would see calls to this PC, and a redirect would
    // carry the keys elsewhere.
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(l.connect_timeout)
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            *lock(&noted) = Some(a.url().to_string());
            a.error("Orchid doesn't follow redirects")
        }))
        .build()
        .map_err(|e| no(format!("HTTP client error: {e}")))?;
    let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.as_str());
    for (k, v) in headers {
        let name = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|_| no(format!("`{k}` can't be the name of a header.")))?;
        let mut value = reqwest::header::HeaderValue::from_str(v).map_err(|_| no(format!("The value of the header `{k}` holds a character that a header can't have.")))?;
        value.set_sensitive(true);
        cfg.custom_headers.insert(name, value);
    }
    let max = shipped().message_max_mb << 20;
    (cfg.max_sse_event_size, cfg.max_json_response_size) = (max, max);
    // A failed call is never sent again: it may have done its work.
    cfg.reinit_on_expired_session = false;
    Ok(StreamableHttpClientTransport::with_client(client, cfg))
}
