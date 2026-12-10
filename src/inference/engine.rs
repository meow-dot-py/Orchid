use crate::platform::paths::RuntimePaths;
use crate::platform::win_job::WindowsJobObject;
use crate::profile::config::{
    get_model_by_id, load_config, AppConfig, Limits, ModelKind, ModelProfile,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use crate::inference::engines::{self, Selection};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Why one launch attempt ended without a ready engine.
enum LoadFail {
    /// The process exited before `/health`: retryable once without KV quant.
    Exited(String),
    Cancelled,
    Other(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareTierOverrides {
    pub ngl: Option<i32>,
    pub cpu_moe: Option<i32>,
    pub ctx: Option<u32>,
    pub threads: Option<u32>,
    pub load_mode: Option<String>,
}

/// Lifecycle of the local llama-server process (wire: `idle|loading|ready|error`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EngineState {
    #[default]
    Idle,
    Loading,
    Ready,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineStatus {
    pub state: EngineState,
    pub model_id: Option<String>,
    pub model_label: Option<String>,
    pub ctx: u32,
    pub vision: bool,
    pub error: Option<String>,
    pub uptime_s: u64,
    /// Engine folder and device of the running load (04-inference §2.1).
    pub engine: Option<String>,
    pub device: Option<String>,
    /// What the load changed on its own, e.g. KV quantization dropped.
    pub notice: Option<String>,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            state: EngineState::Idle,
            model_id: None,
            model_label: None,
            ctx: AppConfig::default().session_defaults.ctx,
            vision: false,
            error: None,
            uptime_s: 0,
            engine: None,
            device: None,
            notice: None,
        }
    }
}

/// How one load is built: the engine choice, and whether KV quantization is
/// still on (it is dropped for the one retry, 04-inference §2.1.5).
pub struct LoadPlan<'a> {
    pub sel: &'a Selection,
    pub kv_quant: bool,
}

pub fn build_llama_args(
    model: &ModelProfile,
    ctx: u32,
    vision: bool,
    cfg: &AppConfig,
    paths: &RuntimePaths,
    overrides: Option<&HardwareTierOverrides>,
    plan: &LoadPlan,
) -> Vec<String> {
    let exe = &plan.sel.exe;
    let gguf = paths.resolve_project_path(&model.gguf_path);
    let target_ctx = overrides.and_then(|o| o.ctx).unwrap_or(ctx).max(1024);
    let ngl = if plan.sel.cpu { 0 } else { overrides.and_then(|o| o.ngl).unwrap_or(99) };

    let mut args = vec![
        exe.to_string_lossy().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        cfg.llama_port.to_string(),
        "-m".to_string(),
        gguf.to_string_lossy().to_string(),
        "-ngl".to_string(),
        ngl.to_string(),
        "-c".to_string(),
        target_ctx.to_string(),
        "-fa".to_string(),
        "on".to_string(),
        "--jinja".to_string(),
        "--reasoning-format".to_string(),
        "auto".to_string(),
    ];

    if let Some(dev) = &plan.sel.device {
        args.push("--device".to_string());
        args.push(dev.clone());
    }

    if model.cache_reuse > 0 {
        args.push("--cache-reuse".to_string());
        args.push(model.cache_reuse.to_string());
    }

    if model.supports_thinking && !cfg.reasoning_budget_message.is_empty() {
        args.push("--reasoning-budget-message".to_string());
        args.push(cfg.reasoning_budget_message.clone());
    }

    if model.model_type == ModelKind::Moe {
        let cpu_moe = overrides.and_then(|o| o.cpu_moe).or_else(|| {
            model.default_cpu_moe.map(|d| {
                d + if vision {
                    model.mmproj_cpu_moe_delta
                } else {
                    0
                }
            })
        });
        if let Some(val) = cpu_moe {
            args.push("--n-cpu-moe".to_string());
            args.push(val.to_string());
        }
    }

    if let Some(kv) = model.kv_quant.as_ref().filter(|_| plan.kv_quant) {
        if !kv.is_empty() {
            args.push("-ctk".to_string());
            args.push(kv.clone());
            args.push("-ctv".to_string());
            args.push(kv.clone());
        }
    }

    if vision {
        if let Some(mm) = &model.mmproj_path {
            if !mm.is_empty() {
                args.push("--mmproj".to_string());
                args.push(paths.resolve_project_path(mm).to_string_lossy().to_string());
            }
        }
    }

    if let Some(t) = overrides.and_then(|o| o.threads) {
        args.push("-t".to_string());
        args.push(t.to_string());
    }

    if let Some(lm) = overrides.and_then(|o| o.load_mode.as_ref()) {
        args.push("--lazy-mode".to_string());
        args.push(lm.clone());
    }

    if !model.extra_args.is_empty() {
        args.extend(model.extra_args.iter().cloned());
    }

    args
}

struct EngineInner {
    state: EngineState,
    model_id: Option<String>,
    model_label: Option<String>,
    ctx: u32,
    vision: bool,
    error: Option<String>,
    loaded_at: Option<Instant>,
    engine: Option<String>,
    device: Option<String>,
    notice: Option<String>,
    logs: VecDeque<String>,
    child: Option<Child>,
    job: Option<WindowsJobObject>,
    log_tasks: Vec<JoinHandle<()>>,
    /// From `limits.engine_log_lines` / `limits.engine_stop_grace_s`,
    /// refreshed on every load.
    log_cap: usize,
    stop_grace: Duration,
}

impl Default for EngineInner {
    fn default() -> Self {
        Self {
            state: EngineState::Idle,
            model_id: None,
            model_label: None,
            ctx: AppConfig::default().session_defaults.ctx,
            vision: false,
            error: None,
            loaded_at: None,
            engine: None,
            device: None,
            notice: None,
            logs: VecDeque::new(),
            child: None,
            job: None,
            log_tasks: Vec::new(),
            log_cap: Limits::default().engine_log_lines.max(10),
            stop_grace: Duration::from_secs(Limits::default().engine_stop_grace_s),
        }
    }
}

#[derive(Clone)]
pub struct LlamaEngine {
    load_lock: Arc<AsyncMutex<()>>,
    inner: Arc<StdMutex<EngineInner>>,
    http: reqwest::Client,
}

impl Default for LlamaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LlamaEngine {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .expect("reqwest client");
        Self {
            load_lock: Arc::new(AsyncMutex::new(())),
            inner: Arc::new(StdMutex::new(EngineInner::default())),
            http,
        }
    }

    pub fn append_log(&self, line: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.logs.len() >= g.log_cap {
            g.logs.pop_front();
        }
        g.logs
            .push_back(line.trim_end_matches(&['\r', '\n'][..]).to_string());
    }

    pub fn logs(&self) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.logs.iter().cloned().collect()
    }

    pub fn status(&self) -> EngineStatus {
        let mut g = self.inner.lock().unwrap();
        Self::detect_crash(&mut g);
        let uptime_s = if g.state == EngineState::Ready {
            g.loaded_at.map(|t| t.elapsed().as_secs()).unwrap_or(0)
        } else {
            0
        };
        EngineStatus {
            state: g.state,
            model_id: g.model_id.clone(),
            model_label: g.model_label.clone(),
            ctx: g.ctx,
            vision: g.vision,
            error: g.error.clone(),
            uptime_s,
            engine: g.engine.clone(),
            device: g.device.clone(),
            notice: g.notice.clone(),
        }
    }

    /// A `ready` engine whose child has exited (e.g. Vulkan OOM) is reported
    /// as `error` with the tail of its log, instead of staying `ready` until
    /// the next turn fails.
    fn detect_crash(g: &mut EngineInner) {
        if g.state != EngineState::Ready {
            return;
        }
        let exit_code = match g.child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(Some(status))) => status.code().unwrap_or(-1),
            Some(Ok(None)) => return,
            Some(Err(_)) | None => -1,
        };
        let tail: Vec<&str> = g
            .logs
            .iter()
            .rev()
            .take(12)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let msg = format!(
            "llama-server exited unexpectedly ({exit_code}): {}",
            tail.join("\n")
        );
        g.child = None;
        g.job = None;
        g.state = EngineState::Error;
        g.loaded_at = None;
        g.error = Some(msg.clone());
        if g.logs.len() >= g.log_cap {
            g.logs.pop_front();
        }
        g.logs.push_back(format!("[orchid] {msg}"));
    }

    /// Process id of the running llama-server, if any.
    pub fn pid(&self) -> Option<u32> {
        let mut g = self.inner.lock().unwrap();
        let child = g.child.as_mut()?;
        matches!(child.try_wait(), Ok(None)).then(|| child.id()).flatten()
    }

    pub fn proc_alive(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        if let Some(child) = g.child.as_mut() {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        }
    }

    async fn stop_process(&self) {
        let (stop_grace, child_opt, job_opt, tasks) = {
            let mut g = self.inner.lock().unwrap();
            (
                g.stop_grace,
                g.child.take(),
                g.job.take(),
                std::mem::take(&mut g.log_tasks),
            )
        };

        for t in tasks {
            t.abort();
        }

        if let Some(mut child) = child_opt {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(stop_grace, child.wait()).await;
            }
        }
        drop(job_opt);
    }

    pub async fn unload(&self) -> EngineStatus {
        let _guard = self.load_lock.lock().await;
        self.append_log("[orchid] Unloading llama-server and releasing VRAM...");
        self.stop_process().await;
        {
            let mut g = self.inner.lock().unwrap();
            g.state = EngineState::Idle;
            g.error = None;
            g.loaded_at = None;
        }
        self.status()
    }

    pub fn unload_sync(&self) {
        let mut g = self.inner.lock().unwrap();
        for t in std::mem::take(&mut g.log_tasks) {
            t.abort();
        }
        if let Some(mut child) = g.child.take() {
            let _ = child.start_kill();
        }
        if let Some(mut job) = g.job.take() {
            job.close();
        }
        g.state = EngineState::Idle;
        g.loaded_at = None;
    }

    pub async fn load(
        &self,
        paths: &RuntimePaths,
        model_id: &str,
        ctx: Option<u32>,
        vision: bool,
        cancel: Option<&CancellationToken>,
    ) -> Result<EngineStatus, String> {
        let _guard = self.load_lock.lock().await;
        let cfg = load_config(paths).map_err(|e| format!("Failed to load config: {e}"))?;
        {
            let mut g = self.inner.lock().unwrap();
            g.log_cap = cfg.limits.engine_log_lines.max(10);
            g.stop_grace = Duration::from_secs(cfg.limits.engine_stop_grace_s);
        }
        let model = get_model_by_id(paths, model_id)
            .map_err(|e| format!("Failed to load models.json: {e}"))?
            .ok_or_else(|| {
                let msg = format!("Model '{model_id}' not found in models.json");
                let mut g = self.inner.lock().unwrap();
                g.state = EngineState::Error;
                g.error = Some(msg.clone());
                msg
            })?;

        // Probing engines runs their binaries: keep it off the async thread.
        let sel = {
            let (p, c) = (paths.clone(), cfg.clone());
            tokio::task::spawn_blocking(move || engines::resolve(&p, &c))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
        };
        let sel = match sel {
            Ok(s) if s.exe.exists() => s,
            Ok(s) => Err(format!("llama-server not found at {}", s.exe.display())).map_err(|m| self.fail(m))?,
            Err(m) => return Err(self.fail(m)),
        };

        // A cloud model has nothing to load; refuse without touching the
        // engine's state (the running local model, if any, stays as it is).
        if crate::inference::providers::is_cloud(&model) {
            return Err(format!("{} is a cloud model: the local engine has nothing to load.", model.label));
        }
        let gguf_resolved = paths.resolve_project_path(&model.gguf_path);
        // An empty path resolves to the Home folder, which exists: require a file.
        if model.gguf_path.trim().is_empty() || !gguf_resolved.is_file() {
            let msg = format!("GGUF file not found: {}", gguf_resolved.display());
            let mut g = self.inner.lock().unwrap();
            g.state = EngineState::Error;
            g.error = Some(msg.clone());
            return Err(msg);
        }

        let mmproj_resolved = model
            .mmproj_path
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| paths.resolve_project_path(s));
        let mut effective_vision = vision;
        if effective_vision
            && !mmproj_resolved
                .as_ref()
                .map(|p| p.exists())
                .unwrap_or(false)
        {
            effective_vision = false;
            self.append_log(
                "[orchid] Vision requested but mmproj_path missing; loading text-only.",
            );
        }

        let target_ctx = ctx.unwrap_or(model.default_ctx).max(1024);
        {
            let mut g = self.inner.lock().unwrap();
            g.state = EngineState::Loading;
            g.model_id = Some(model.id.clone());
            g.model_label = Some(model.label.clone());
            g.ctx = target_ctx;
            g.vision = effective_vision;
            g.error = None;
            g.loaded_at = None;
            g.engine = Some(sel.engine.clone());
            g.device = if sel.cpu { Some(engines::CPU.to_string()) } else { sel.device.clone() };
            g.notice = None;
        }

        let has_kv = model.kv_quant.as_ref().is_some_and(|k| !k.is_empty());
        for attempt in 0..2 {
            let plan = LoadPlan { sel: &sel, kv_quant: attempt == 0 };
            let cmd_args = build_llama_args(&model, target_ctx, effective_vision, &cfg, paths, None, &plan);
            match self.spawn_and_wait(paths, &cfg, &cmd_args, target_ctx, cancel).await {
                Ok(()) => return Ok(self.status()),
                // Some backends reject a quantized KV cache: once, without it.
                Err(LoadFail::Exited(msg)) if attempt == 0 && has_kv => {
                    let q = model.kv_quant.clone().unwrap_or_default();
                    self.append_log(&format!("[orchid] Load failed with -ctk/-ctv {q}; retrying without KV cache quantization."));
                    let mut g = self.inner.lock().unwrap();
                    g.state = EngineState::Loading;
                    g.error = None;
                    g.notice = Some(format!("This engine refused the {q} KV cache, so it runs without KV quantization."));
                    drop(g);
                    let _ = msg;
                }
                Err(LoadFail::Cancelled) => {
                    let mut g = self.inner.lock().unwrap();
                    g.state = EngineState::Idle;
                    g.loaded_at = None;
                    return Err("Stopped by user".to_string());
                }
                Err(LoadFail::Exited(msg)) | Err(LoadFail::Other(msg)) => return Err(self.fail(msg)),
            }
        }
        Err(self.fail("llama-server failed to load".into()))
    }

    /// Is the running load still on the engine and device `config.json` asks
    /// for? A change in Settings → Engine reloads on the next message.
    async fn same_engine_choice(&self, paths: &RuntimePaths, st: &EngineStatus) -> bool {
        let p = paths.clone();
        let sel = tokio::task::spawn_blocking(move || load_config(&p).map_err(|e| e.to_string()).and_then(|c| engines::resolve(&p, &c))).await;
        match sel {
            Ok(Ok(s)) => {
                let dev = if s.cpu { Some(engines::CPU.to_string()) } else { s.device };
                st.engine.as_deref() == Some(s.engine.as_str()) && st.device == dev
            }
            // Can't tell: keep what runs.
            _ => true,
        }
    }

    /// Mark the engine as failed with `msg` and hand `msg` back.
    fn fail(&self, msg: String) -> String {
        let mut g = self.inner.lock().unwrap();
        g.state = EngineState::Error;
        g.error = Some(msg.clone());
        msg
    }

    /// Start llama-server with `cmd_args` and wait for `/health`.
    async fn spawn_and_wait(
        &self,
        paths: &RuntimePaths,
        cfg: &AppConfig,
        cmd_args: &[String],
        target_ctx: u32,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), LoadFail> {
        self.stop_process().await;
        // Another Home's Orchid may hold the configured port: take the next
        // free one, and let requests follow it (decision 0030).
        // A reload keeps the port it had when it can.
        let port = crate::platform::instance::free_port_or_any(paths.llama_port(cfg.llama_port)).unwrap_or(cfg.llama_port);
        paths.llama_port_now.store(port, std::sync::atomic::Ordering::Relaxed);
        let mut cmd_args = cmd_args.to_vec();
        if let Some(i) = cmd_args.iter().position(|a| a == "--port") {
            if let Some(v) = cmd_args.get_mut(i + 1) {
                *v = port.to_string();
            }
        }
        self.append_log(&format!("[orchid] Spawning: {}", cmd_args.join(" ")));

        let mut cmd = tokio::process::Command::new(&cmd_args[0]);
        cmd.args(&cmd_args[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        paths.configure_tokio_headless(&mut cmd);
        // Windows: the Job Object below. Unix: its own process group, killed
        // with the Child, and on Linux a signal when Orchid dies.
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        {
            cmd.process_group(0);
            #[cfg(target_os = "linux")]
            // SAFETY: prctl is async-signal-safe; nothing else runs here.
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Err(LoadFail::Other(format!("Failed to spawn llama-server: {e}"))),
        };

        let job = match WindowsJobObject::new(0) {
            Ok(j) => j,
            Err(e) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(LoadFail::Other(format!("Failed to create Job Object: {e}")));
            }
        };

        if let Some(pid) = child.id() {
            if let Err(e) = job.assign_pid(pid) {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(LoadFail::Other(format!("Failed to assign llama-server to Job Object: {e}")));
            }
        }

        let mut log_tasks = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let eng = self.clone();
            log_tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    eng.append_log(&line);
                }
            }));
        }
        if let Some(stderr) = child.stderr.take() {
            let eng = self.clone();
            log_tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    eng.append_log(&line);
                }
            }));
        }

        {
            let mut g = self.inner.lock().unwrap();
            g.child = Some(child);
            g.job = Some(job);
            g.log_tasks = log_tasks;
        }

        let health_url = format!("http://127.0.0.1:{port}/health");
        let deadline = Instant::now() + Duration::from_secs(cfg.limits.engine_health_timeout_s);

        while Instant::now() < deadline {
            if let Some(tok) = cancel {
                if tok.is_cancelled() {
                    self.stop_process().await;
                    return Err(LoadFail::Cancelled);
                }
            }

            let exited_code = {
                let mut g = self.inner.lock().unwrap();
                if let Some(ch) = g.child.as_mut() {
                    match ch.try_wait() {
                        Ok(Some(status)) => Some(status.code().unwrap_or(-1)),
                        _ => None,
                    }
                } else {
                    Some(-1)
                }
            };

            if let Some(code) = exited_code {
                let tail: Vec<String> = self
                    .logs()
                    .into_iter()
                    .rev()
                    .take(12)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let msg = format!("llama-server exited ({code}): {}", tail.join("\n"));
                self.stop_process().await;
                return Err(LoadFail::Exited(msg));
            }

            if let Ok(resp) = self.http.get(&health_url).send().await {
                if resp.status().is_success() {
                    {
                        let mut g = self.inner.lock().unwrap();
                        g.state = EngineState::Ready;
                        g.loaded_at = Some(Instant::now());
                    }
                    self.append_log(&format!(
                        "[orchid] Ready on 127.0.0.1:{} (-c {})",
                        port, target_ctx
                    ));
                    return Ok(());
                }
            }

            if let Some(tok) = cancel {
                tokio::select! {
                    _ = tok.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(350)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }

        self.stop_process().await;
        Err(LoadFail::Other("Timed out waiting for llama-server /health".to_string()))
    }

    pub async fn ensure_loaded(
        &self,
        paths: &RuntimePaths,
        model_id: &str,
        ctx: u32,
        vision: bool,
        cancel: Option<&CancellationToken>,
    ) -> Result<EngineStatus, String> {
        let st = self.status();
        if st.state == EngineState::Ready
            && self.proc_alive()
            && st.model_id.as_deref() == Some(model_id)
            && st.ctx == ctx
            && st.vision == vision
            && self.same_engine_choice(paths, &st).await
        {
            return Ok(st);
        }
        self.load(paths, model_id, Some(ctx), vision, cancel).await
    }
}
