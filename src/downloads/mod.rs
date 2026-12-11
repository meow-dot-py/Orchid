//! Opt-in downloads (spec 04-inference §2.5, decision 0037): a queue that
//! fetches one download at a time from the hosts in `download-sources.json`
//! only, into `.part` files that resume with HTTP `Range`, checked against the
//! published SHA-256 when there is one. Nothing starts on its own: every item
//! comes from a user's click, and Offline refuses them all.

pub mod engine_release;
pub mod hub;
pub mod unpack;

use crate::api::AppState;
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use crate::profile::defaults;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// Where downloads may go (Profile copy wins over the shipped one).
#[derive(Debug, Clone, Deserialize)]
pub struct Sources {
    pub github_api: String,
    pub llama_repo: String,
    pub huggingface: String,
    pub hosts: Vec<String>,
}

impl Sources {
    pub fn load(paths: &RuntimePaths) -> Sources {
        let parse = |t: &str| serde_json::from_str::<Sources>(t).ok();
        std::fs::read_to_string(paths.profile_dir().join("download-sources.json"))
            .ok()
            .and_then(|t| parse(&t))
            .or_else(|| parse(&defaults::text("download-sources.json")))
            .expect("defaults/download-sources.json is valid")
    }

    /// The URL's origin is listed (`*.` = any subdomain).
    pub fn allowed(&self, u: &url::Url) -> bool {
        allowed(&self.hosts, u)
    }

    /// A Hugging Face URL (the only place the HF token may go).
    pub fn is_huggingface(&self, u: &url::Url) -> bool {
        url::Url::parse(&self.huggingface).is_ok_and(|h| h.origin() == u.origin())
    }
}

fn allowed(hosts: &[String], u: &url::Url) -> bool {
    let Some(host) = u.host_str() else { return false };
    hosts.iter().any(|entry| {
        let Ok(e) = url::Url::parse(&entry.replace("*.", "wildcard.")) else { return false };
        if e.scheme() != u.scheme() || e.port_or_known_default() != u.port_or_known_default() {
            return false;
        }
        let eh = e.host_str().unwrap_or_default();
        match eh.strip_prefix("wildcard.") {
            Some(suffix) if entry.contains("*.") => host.ends_with(&format!(".{suffix}")),
            _ => eh.eq_ignore_ascii_case(host),
        }
    })
}

/// An HTTP client that follows redirects only to allowed hosts.
pub fn client(sources: &Sources, timeout: Option<Duration>) -> reqwest::Client {
    let hosts = sources.hosts.clone();
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("Orchid/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > 10 {
                attempt.error("too many redirects")
            } else if allowed(&hosts, attempt.url()) {
                attempt.follow()
            } else {
                let to = attempt.url().host_str().unwrap_or("?").to_string();
                attempt.error(format!("redirect to a host not on the download list ({to})"))
            }
        }));
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    b.build().expect("reqwest client")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileJob {
    pub name: String,
    pub url: String,
    /// Absolute final path.
    pub dest: PathBuf,
    /// 0 = unknown.
    pub size: u64,
    pub sha256: Option<String>,
    #[serde(default)]
    pub done: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Running,
    Paused,
    Failed,
    Done,
}

/// What happens once every file is in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum After {
    /// Unpack the zips into `folder` (a new engine).
    Engine { folder: PathBuf },
    /// Scan `folder` and add its models to `models.json`.
    Model { folder: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Download {
    pub id: String,
    /// `engine` or `model`.
    pub kind: String,
    pub label: String,
    pub files: Vec<FileJob>,
    pub state: State,
    pub error: Option<String>,
    /// `sha256` when every file had a published hash, else `size`.
    pub verified: Option<String>,
    pub after: After,
}

#[derive(Default)]
struct Inner {
    list: Vec<Download>,
    /// The running item and how to stop it (`true` = cancel, `false` = pause).
    running: Option<(String, CancellationToken, Arc<Mutex<bool>>)>,
    worker: bool,
}

/// The queue, shared through `AppState`.
#[derive(Clone, Default)]
pub struct Manager {
    inner: Arc<Mutex<Inner>>,
}

fn store_path(paths: &RuntimePaths) -> PathBuf {
    paths.home.join(".orchid").join("downloads.json")
}

impl Manager {
    /// The queue saved by an earlier run; a download that was running is
    /// shown as paused (its `.part` file resumes).
    pub fn load(paths: &RuntimePaths) -> Manager {
        let mut list: Vec<Download> = read_json_file(&store_path(paths)).unwrap_or_default();
        for d in &mut list {
            if matches!(d.state, State::Running | State::Queued) {
                d.state = State::Paused;
                d.error = Some("Interrupted: Orchid was closed. Resume continues where it stopped.".into());
            }
        }
        Manager { inner: Arc::new(Mutex::new(Inner { list, ..Inner::default() })) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Vec<Download> {
        self.lock().list.clone()
    }

    fn save(&self, paths: &RuntimePaths) {
        let list = self.list();
        let _ = std::fs::create_dir_all(paths.home.join(".orchid"));
        let _ = write_json_atomic(&store_path(paths), &list);
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Download)) -> Option<Download> {
        let mut g = self.lock();
        let d = g.list.iter_mut().find(|d| d.id == id)?;
        f(d);
        Some(d.clone())
    }

    /// Queue a download and make sure the worker runs.
    pub fn enqueue(&self, state: &AppState, d: Download) -> String {
        let id = d.id.clone();
        self.lock().list.push(d);
        self.save(&state.paths);
        self.kick(state);
        id
    }

    pub fn resume(&self, state: &AppState, id: &str) -> bool {
        let ok = self
            .update(id, |d| {
                if matches!(d.state, State::Paused | State::Failed) {
                    d.state = State::Queued;
                    d.error = None;
                }
            })
            .is_some();
        self.save(&state.paths);
        self.kick(state);
        ok
    }

    /// Pause (keep `.part`) or cancel (delete it and forget the item).
    pub fn stop(&self, state: &AppState, id: &str, cancel: bool) -> bool {
        let mut g = self.lock();
        if let Some((rid, tok, flag)) = &g.running {
            if rid == id {
                *flag.lock().unwrap_or_else(|e| e.into_inner()) = cancel;
                tok.cancel();
                return true;
            }
        }
        let Some(pos) = g.list.iter().position(|d| d.id == id) else { return false };
        if cancel {
            let d = g.list.remove(pos);
            drop(g);
            remove_parts(&d);
        } else {
            g.list[pos].state = State::Paused;
            drop(g);
        }
        self.save(&state.paths);
        state.publish("download.finished", None, json!({ "id": id, "ok": false, "error": if cancel { "cancelled" } else { "paused" } }));
        true
    }

    fn kick(&self, state: &AppState) {
        {
            let mut g = self.lock();
            if g.worker {
                return;
            }
            g.worker = true;
        }
        let (me, st) = (self.clone(), state.clone());
        tokio::spawn(async move { me.work(st).await });
    }

    async fn work(&self, state: AppState) {
        loop {
            let next = {
                let mut g = self.lock();
                match g.list.iter_mut().find(|d| d.state == State::Queued) {
                    Some(d) => {
                        d.state = State::Running;
                        d.error = None;
                        let tok = CancellationToken::new();
                        let flag = Arc::new(Mutex::new(false));
                        let id = d.id.clone();
                        let item = d.clone();
                        g.running = Some((id, tok.clone(), flag.clone()));
                        Some((item, tok, flag))
                    }
                    None => {
                        g.worker = false;
                        None
                    }
                }
            };
            let Some((item, tok, cancel_flag)) = next else { return };
            self.save(&state.paths);
            let res = self.run_one(&state, &item, &tok).await;
            self.lock().running = None;
            let cancelled = *cancel_flag.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                _ if tok.is_cancelled() && cancelled => {
                    self.lock().list.retain(|d| d.id != item.id);
                    remove_parts(&item);
                    state.publish("download.finished", None, json!({ "id": item.id, "ok": false, "error": "cancelled" }));
                }
                _ if tok.is_cancelled() => {
                    self.update(&item.id, |d| d.state = State::Paused);
                    state.publish("download.finished", None, json!({ "id": item.id, "ok": false, "error": "paused" }));
                }
                Ok(verified) => {
                    self.update(&item.id, |d| {
                        d.state = State::Done;
                        d.verified = Some(verified);
                        for f in &mut d.files {
                            f.done = f.size;
                        }
                    });
                    state.publish("download.finished", None, json!({ "id": item.id, "ok": true, "kind": item.kind }));
                }
                Err(e) => {
                    self.update(&item.id, |d| {
                        d.state = State::Failed;
                        d.error = Some(e.clone());
                    });
                    state.publish("download.finished", None, json!({ "id": item.id, "ok": false, "error": e }));
                }
            }
            self.save(&state.paths);
        }
    }

    /// Every file, then the step after. `Ok` names the check that was done.
    async fn run_one(&self, state: &AppState, item: &Download, tok: &CancellationToken) -> Result<String, String> {
        let cfg = crate::profile::config::load_config(&state.paths).map_err(|e| e.to_string())?;
        if cfg.offline {
            return Err("Offline: downloads are off. Go online to continue.".into());
        }
        let sources = Sources::load(&state.paths);
        // Disk: everything still to fetch, plus the margin (and the unpacked
        // engine, about the zip's size again).
        let remaining: u64 = item.files.iter().map(|f| f.size.saturating_sub(part_len(&f.dest))).sum();
        let unpack_extra = if matches!(item.after, After::Engine { .. }) { item.files.iter().map(|f| f.size).sum() } else { 0 };
        let need = remaining + unpack_extra + cfg.downloads.disk_margin_mb * 1024 * 1024;
        if let Some(dir) = item.files.first().and_then(|f| f.dest.parent()) {
            if let Some(free) = crate::platform::disk::free_bytes(dir) {
                if free < need {
                    return Err(format!(
                        "Not enough disk space: this needs about {:.1} GB and {:.1} GB are free.",
                        need as f64 / (1u64 << 30) as f64,
                        free as f64 / (1u64 << 30) as f64
                    ));
                }
            }
        }
        let http = client(&sources, None);
        let token = state.creds.get(hub::TOKEN_KEY).filter(|t| !t.is_empty());
        let mut all_hashed = true;
        for (i, f) in item.files.iter().enumerate() {
            if f.dest.is_file() && (f.size == 0 || std::fs::metadata(&f.dest).map(|m| m.len()).ok() == Some(f.size)) {
                continue;
            }
            all_hashed &= f.sha256.is_some();
            self.fetch(state, &http, &sources, token.as_deref(), item, i, tok).await?;
        }
        if tok.is_cancelled() {
            return Err("stopped".into());
        }
        match &item.after {
            After::Engine { folder } => {
                let zips: Vec<PathBuf> = item.files.iter().map(|f| f.dest.clone()).collect();
                let folder = folder.clone();
                tokio::task::spawn_blocking(move || unpack::engine(&zips, &folder)).await.map_err(|e| e.to_string())??;
                let (p, c) = ((*state.paths).clone(), cfg.clone());
                let _ = tokio::task::spawn_blocking(move || crate::inference::engines::refresh(&p, &c)).await;
            }
            After::Model { folder } => {
                hub::register_models(&state.paths, folder)?;
            }
        }
        Ok(if all_hashed { "sha256" } else { "size" }.into())
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch(
        &self,
        state: &AppState,
        http: &reqwest::Client,
        sources: &Sources,
        token: Option<&str>,
        item: &Download,
        idx: usize,
        tok: &CancellationToken,
    ) -> Result<(), String> {
        let f = &item.files[idx];
        let url = url::Url::parse(&f.url).map_err(|e| e.to_string())?;
        if !sources.allowed(&url) {
            return Err(format!("{} is not on the download list", url.host_str().unwrap_or("?")));
        }
        if let Some(dir) = f.dest.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
        }
        let part = part_path(&f.dest);
        let mut have = part_len(&f.dest);
        if f.size > 0 && have > f.size {
            let _ = tokio::fs::remove_file(&part).await;
            have = 0;
        }
        let mut req = http.get(url.clone());
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        if let (Some(t), true) = (token, sources.is_huggingface(&url)) {
            req = req.bearer_auth(t);
        }
        let resp = tokio::select! {
            r = req.send() => r.map_err(|e| format!("{}: {}", f.name, err_text(&e)))?,
            _ = tok.cancelled() => return Err("stopped".into()),
        };
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(if sources.is_huggingface(&url) { hub::TOKEN_REQUIRED.into() } else { format!("{}: HTTP {status}", f.name) });
        }
        let append = match status {
            206 => true,
            200 => false,
            // The part already holds the whole file.
            416 if f.size > 0 && have == f.size => true,
            s => return Err(format!("{}: HTTP {s}", f.name)),
        };
        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&part)
            .await
            .map_err(|e| e.to_string())?;
        let mut done = if append { have } else { 0 };
        if status != 416 {
            use futures_util::StreamExt;
            let mut stream = resp.bytes_stream();
            let (mut last, mut last_done) = (Instant::now(), done);
            loop {
                let chunk = tokio::select! {
                    c = stream.next() => c,
                    _ = tok.cancelled() => { out.flush().await.ok(); return Err("stopped".into()) }
                };
                let Some(chunk) = chunk else { break };
                let chunk = chunk.map_err(|e| format!("{}: {}", f.name, err_text(&e)))?;
                out.write_all(&chunk).await.map_err(|e| e.to_string())?;
                done += chunk.len() as u64;
                if last.elapsed() >= Duration::from_millis(250) {
                    let rate = ((done - last_done) as f64 / last.elapsed().as_secs_f64()) as u64;
                    (last, last_done) = (Instant::now(), done);
                    self.update(&item.id, |d| d.files[idx].done = done);
                    let total: u64 = item.files.iter().map(|x| x.size).sum();
                    let before: u64 = item.files[..idx].iter().map(|x| x.size).sum();
                    state.publish(
                        "download.progress",
                        None,
                        json!({ "id": item.id, "file": f.name, "done": before + done, "total": total, "bytes_per_s": rate }),
                    );
                }
            }
        }
        out.flush().await.map_err(|e| e.to_string())?;
        drop(out);
        if f.size > 0 && done != f.size {
            return Err(format!("{}: got {done} bytes, expected {}", f.name, f.size));
        }
        if let Some(want) = &f.sha256 {
            let p = part.clone();
            let got = tokio::task::spawn_blocking(move || sha256_file(&p)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            if !got.eq_ignore_ascii_case(want) {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(format!("{}: the SHA-256 doesn't match the published one; the file was deleted.", f.name));
            }
        }
        tokio::fs::rename(&part, &f.dest).await.map_err(|e| e.to_string())?;
        self.update(&item.id, |d| d.files[idx].done = done);
        Ok(())
    }
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn part_len(dest: &Path) -> u64 {
    std::fs::metadata(part_path(dest)).map(|m| m.len()).unwrap_or(0)
}

fn remove_parts(d: &Download) {
    for f in &d.files {
        let _ = std::fs::remove_file(part_path(&f.dest));
    }
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A file or folder name from a remote listing, kept inside its folder:
/// no `..`, no absolute parts, no drive letters.
pub fn safe_relative(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(s) => out.push(s),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// A request error with its causes (reqwest hides a redirect policy's own
/// reason behind "error following redirect").
pub fn err_text(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut cur: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(c) = cur {
        let t = c.to_string();
        if !s.contains(&t) {
            s = format!("{s}: {t}");
        }
        cur = c.source();
    }
    s
}

pub fn new_id() -> String {
    crate::library::ids::new_ulid()
}

/// Shared JSON for the API.
pub fn view(list: &[Download]) -> Value {
    json!({ "downloads": list })
}
