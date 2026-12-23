//! run_python and run_command: host subprocesses in a Job Object with timeouts and risk flags.

use crate::library::{files_dir_for, get_meta, workspace};
use crate::permissions::ExecutionController;
use crate::platform::paths::{strip_verbatim, to_slash_string, RuntimePaths};
use crate::platform::win_job::WindowsJobObject;
use crate::profile::config::load_config;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// One flag a command or code matched (05-agent §5, decision 0038).
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct CommandFlag {
    pub label: String,
    /// `install` (installs and downloads) or `danger`.
    pub kind: String,
    #[serde(default, skip_serializing)]
    pub patterns: Vec<String>,
}

/// The flag list: a `Profile/command-flags.json` copy, else the shipped one.
pub fn command_flags(paths: Option<&RuntimePaths>) -> Vec<CommandFlag> {
    #[derive(serde::Deserialize)]
    struct Doc {
        flags: Vec<CommandFlag>,
    }
    let parse = |t: &str| serde_json::from_str::<Doc>(t).ok().map(|d| d.flags);
    paths
        .and_then(|p| fs::read_to_string(p.profile_dir().join("command-flags.json")).ok())
        .and_then(|t| parse(&t))
        .or_else(|| parse(&crate::profile::defaults::text("command-flags.json")))
        .unwrap_or_default()
}

/// Every flag `text` (a command, or Python code) matches.
pub fn flags_for(paths: Option<&RuntimePaths>, text: &str) -> Vec<CommandFlag> {
    command_flags(paths)
        .into_iter()
        .filter(|f| f.patterns.iter().any(|p| Regex::new(&format!("(?i){p}")).is_ok_and(|re| re.is_match(text))))
        .collect()
}

/// Labels of the shipped flags `command` matches.
pub fn detect_risky_command(command: &str) -> Vec<String> {
    flags_for(None, command).into_iter().map(|f| f.label).collect()
}

/// A `run_command` / `run_python` call that installs or downloads: it asks
/// even on `auto` when `guards.ask_on_installs` is on.
pub fn installs_flagged(paths: &RuntimePaths, name: &str, args: &Value) -> bool {
    let key = match name {
        "run_command" => "command",
        "run_python" => "code",
        _ => return false,
    };
    let text = args.get(key).and_then(|v| v.as_str()).unwrap_or("");
    flags_for(Some(paths), text).iter().any(|f| f.kind == "install")
}

/// Modification times under `folder`, `.gitignore` applied (a linked repo's
/// `target/` or `node_modules/` would otherwise be walked twice per call).
pub(crate) fn snapshot_mtimes(folder: &Path) -> BTreeMap<String, SystemTime> {
    let mut map = BTreeMap::new();
    let gi = crate::library::workspace::GitIgnore::load(folder);
    snapshot_rec(folder, folder, &gi, &mut map);
    map
}

pub(crate) fn snapshot_rec(base: &Path, dir: &Path, gi: &crate::library::workspace::GitIgnore, map: &mut BTreeMap<String, SystemTime>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let rel_s = p.strip_prefix(base).map(to_slash_string).unwrap_or_default();
        if p.is_dir() {
            if !gi.is_ignored(&rel_s, true) {
                snapshot_rec(base, &p, gi, map);
            }
        } else if p.is_file() && !gi.is_ignored(&rel_s, false) {
            if let Ok(rel) = p.strip_prefix(base) {
                let mtime = fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                map.insert(to_slash_string(rel), mtime);
            }
        }
    }
}

pub(crate) enum SubprocOutcome {
    Exited(i32),
    TimedOut,
    Cancelled,
}

type SharedBuf = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

/// Collect a pipe into `buf` up to `cap` bytes. Shared, so what was read is
/// there even when the process is stopped (05-agent §9). The rest is read
/// and thrown away: a program whose pipe nobody reads fails or hangs (§18).
async fn read_capped(pipe: Option<impl tokio::io::AsyncRead + Unpin>, cap: usize, buf: SharedBuf) {
    let Some(mut pipe) = pipe else { return };
    let mut chunk = [0u8; 8192];
    let mut len = 0;
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let take = (cap - len).min(n);
                if take == 0 {
                    continue;
                }
                len += take;
                buf.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..take]);
            }
        }
    }
}

/// What a process printed, for a result that already starts with an error.
fn printed_so_far(out: &str) -> String {
    if out.is_empty() { String::new() } else { format!("\nOutput before it stopped:\n{out}") }
}

/// A process to run for a chat.
pub(crate) struct Subprocess<'a> {
    pub exe: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub timeout_s: u64,
    /// Written to its stdin, which is then closed.
    pub stdin: Option<String>,
    pub env: Vec<(&'static str, String)>,
    /// Look whether files changed: two walks of the working folder.
    pub watch_files: bool,
    /// Ends it, besides Stop in the chat.
    pub stop: Option<tokio_util::sync::CancellationToken>,
}

impl<'a> Subprocess<'a> {
    /// As `run_command` and `run_python` run: watched, with no input.
    fn plain(exe: &'a str, args: &'a [String], cwd: &'a Path, timeout_s: u64) -> Self {
        Self { exe, args, cwd, timeout_s, stdin: None, env: Vec::new(), watch_files: true, stop: None }
    }
}

/// Ends a process and all it started when dropped, also when the run itself
/// is dropped midway. Windows has the Job Object for that.
#[cfg(unix)]
struct ProcessGroup(u32);

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // SAFETY: it only sends a signal, to the group made for this process.
        unsafe { libc::killpg(self.0 as i32, libc::SIGKILL) };
    }
}

/// A program of the chat: its folder, its temporary folder, no window.
pub(crate) fn tool_command(paths: &RuntimePaths, session_id: &str, exe: &str, args: &[String], cwd: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(exe);
    // Commands in the linked folder still reach the chat's files/ this way.
    if let Ok(files) = files_dir_for(paths, session_id) {
        cmd.env("ORCHID_FILES", strip_verbatim(&files));
    }
    cmd.args(args).current_dir(cwd);
    paths.configure_tokio_headless_in(&mut cmd, &paths.chat_tmp_dir(session_id));
    // Python writes the console's old code page to a pipe otherwise.
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd
}

pub(crate) async fn exec_subprocess(
    paths: &RuntimePaths,
    run: Subprocess<'_>,
    session_id: &str,
    ctrl: &ExecutionController,
) -> Result<(SubprocOutcome, String, bool), String> {
    let Subprocess { exe, args, cwd, timeout_s, stdin, env, watch_files, stop } = run;
    let snapshot = || {
        let cwd = cwd.to_path_buf();
        async move {
            if !watch_files {
                return BTreeMap::new();
            }
            tokio::task::spawn_blocking(move || snapshot_mtimes(&cwd)).await.unwrap_or_default()
        }
    };
    let before = snapshot().await;

    let mut cmd = tool_command(paths, session_id, exe, args, cwd);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).envs(env);
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }

    // Windows: the Job Object below ends it with all it started. Unix: its
    // own process group.
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Error [spawn]: Failed spawning {exe}: {e}. Hint: verify the shell/executable is installed and on PATH."))?;

    let job = WindowsJobObject::new(0).map_err(|e| format!("Failed creating Job Object: {e}"))?;
    if let Some(pid) = child.id() {
        if let Err(e) = job.assign_pid(pid) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(format!("Failed assigning subprocess to Job Object: {e}"));
        }
    }

    let process = ctrl.register_process(session_id, job);
    #[cfg(unix)]
    let group = child.id().map(ProcessGroup);
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // On its own: a program that never reads it must not hold this up.
        tokio::spawn(async move {
            let _ = pipe.write_all(text.as_bytes()).await;
        });
    }
    let stopped = async {
        match &stop {
            Some(s) => tokio::select! { _ = process.cancel.cancelled() => {}, _ = s.cancelled() => {} },
            None => process.cancel.cancelled().await,
        }
    };

    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let (stdout_cap, stderr_cap) = (
        limits.subprocess_stdout_max_bytes,
        limits.subprocess_stderr_max_bytes,
    );
    let (out_buf, err_buf) = (SharedBuf::default(), SharedBuf::default());
    let out_task = tokio::spawn(read_capped(child.stdout.take(), stdout_cap, out_buf.clone()));
    let err_task = tokio::spawn(read_capped(child.stderr.take(), stderr_cap, err_buf.clone()));

    let wait_res = tokio::select! {
        _ = stopped => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(SubprocOutcome::Cancelled)
        }
        res = tokio::time::timeout(Duration::from_secs(timeout_s), child.wait()) => {
            match res {
                Ok(Ok(status)) => Ok(SubprocOutcome::Exited(status.code().unwrap_or(-1))),
                Ok(Err(e)) => {
                    let _ = child.start_kill();
                    Err(format!("Error [subprocess]: Subprocess error: {e}"))
                }
                Err(_) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    Ok(SubprocOutcome::TimedOut)
                }
            }
        }
    };

    // Ends whatever it left running, which could hold its pipes open.
    drop(process);
    #[cfg(unix)]
    drop(group);

    let changed = snapshot().await != before;

    let (out_stop, err_stop) = (out_task.abort_handle(), err_task.abort_handle());
    // A child that got away may still hold a pipe, so don't wait for long.
    let read = |wait: Duration| async move {
        if tokio::time::timeout(wait, async { tokio::join!(out_task, err_task) }).await.is_err() {
            out_stop.abort();
            err_stop.abort();
        }
    };
    let outcome = match wait_res {
        Err(msg) => {
            read(Duration::ZERO).await;
            return Err(msg);
        }
        // All it printed is in the pipe by now, and counts.
        Ok(SubprocOutcome::Exited(rc)) => {
            read(Duration::from_secs(10)).await;
            SubprocOutcome::Exited(rc)
        }
        Ok(stopped) => {
            read(Duration::from_millis(500)).await;
            stopped
        }
    };
    let text = |b: &SharedBuf| String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).trim_start_matches('\u{feff}').to_string();
    let mut combined = text(&out_buf);
    let err_str = text(&err_buf);
    if !err_str.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(err_str.trim_end());
    }
    Ok((outcome, combined.trim().to_string(), changed))
}

pub(crate) fn verify_python_candidate(exe: &str, prefix: &[&str]) -> bool {
    let low = exe.to_lowercase();
    if low.contains("windowsapps\\python") || low.contains("windowsapps/python") {
        return false;
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.args(prefix).arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            combined.trim().starts_with("Python ")
        }
        _ => false,
    }
}

pub fn discover_host_python(paths: &RuntimePaths) -> Result<(String, Vec<String>), String> {
    if let Ok(cfg) = load_config(paths) {
        let configured = cfg.python_path.trim();
        if !configured.is_empty() {
            let resolved = paths.resolve_project_path(configured);
            let exe = resolved.to_string_lossy().to_string();
            if verify_python_candidate(&exe, &[]) {
                return Ok((exe, Vec::new()));
            }
            return Err(format!(
                "Configured python_path '{configured}' is not a valid Python executable."
            ));
        }
    }

    if verify_python_candidate("python", &[]) {
        return Ok(("python".to_string(), Vec::new()));
    }
    if verify_python_candidate("py", &["-3"]) {
        return Ok(("py".to_string(), vec!["-3".to_string()]));
    }
    if verify_python_candidate("python3", &[]) {
        return Ok(("python3".to_string(), Vec::new()));
    }

    Err(
        "Host Python 3 not found on PATH (and python_path is not configured in config.json). Install Python 3 or set python_path."
            .to_string(),
    )
}

pub async fn run_python_tool(
    paths: &RuntimePaths,
    session_id: &str,
    code: &str,
    ctrl: &ExecutionController,
) -> Result<Value, String> {
    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let (py_exe, py_prefix) = discover_host_python(paths)?;
    let cwd = workspace_cwd(paths, session_id)?;
    let scratch = paths.chat_tmp_dir(session_id);
    fs::create_dir_all(&scratch).map_err(|e| format!("Failed creating tmp dir: {e}"))?;

    let script_path = strip_verbatim(&scratch.join(format!(
        "orchid_py_{}.py",
        &Uuid::new_v4().simple().to_string()[..10]
    )));
    fs::write(&script_path, code.as_bytes())
        .map_err(|e| format!("Failed writing temp python script: {e}"))?;

    let mut args = py_prefix;
    args.push(script_path.to_string_lossy().to_string());

    let res = exec_subprocess(paths, Subprocess::plain(&py_exe, &args, &cwd, limits.run_python_timeout_s), session_id, ctrl).await;
    let _ = fs::remove_file(&script_path);

    let (outcome, out, changed) = res?;
    let (rc, timed_out, output) = match outcome {
        SubprocOutcome::TimedOut => (-1, true, format!("Exit code: -1\nTimed out after {}s and was terminated.{}", limits.run_python_timeout_s, printed_so_far(&out))),
        SubprocOutcome::Cancelled => (-1, false, format!("Exit code: -1\nCancelled by user.{}", printed_so_far(&out))),
        SubprocOutcome::Exited(rc) => {
            let display_out = if out.is_empty() { "(no output)" } else { &out };
            let hint = prefix_hint(paths, session_id, code, rc);
            (rc, false, format!("Exit code: {rc}\n{display_out}{hint}"))
        }
    };
    Ok(json!({
        "output": output,
        "exit_code": rc,
        "error": rc != 0,
        "timed_out": timed_out,
        "artifacts_changed": changed,
    }))
}

/// `text` as it goes between single quotes in PowerShell. The curly ones end
/// a string there too, and folders are named after chats: *What’s new*.
pub(crate) fn in_single_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out
}

/// Said when a command took too long, to whom has it (05 §20.1).
pub(crate) const RUN_IT_IN_THE_BACKGROUND: &str = " run a server or a long task with background: true,";

/// How a command line of the model's or the user's is started.
/// `stop_on_error`: a script that fails halfway ends there, with a failure.
pub(crate) fn shell_call(cwd: &Path, command: &str, stop_on_error: bool) -> (&'static str, Vec<String>) {
    if cfg!(windows) {
        // PowerShell can't start in a folder whose path has [ or ] (wildcards,
        // e.g. a chat titled "[test] …") and silently falls back to System32:
        // set the location literally first (live test, 2026-12-10). Its output
        // would come in the console's old code page.
        let mut line = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; Set-Location -LiteralPath '{}'; ", in_single_quotes(&cwd.display().to_string()));
        if stop_on_error {
            line.push_str("$ErrorActionPreference = 'Stop'; ");
        }
        line.push_str(command);
        ("powershell.exe", vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), line])
    } else {
        ("sh", vec!["-c".into(), if stop_on_error { format!("set -e\n{command}") } else { command.to_string() }])
    }
}

pub async fn run_command_tool(
    paths: &RuntimePaths,
    session_id: &str,
    command: &str,
    ctrl: &ExecutionController,
) -> Result<Value, String> {
    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let cwd = workspace_cwd(paths, session_id)?;
    let (exe, args) = shell_call(&cwd, command, false);
    let (outcome, out, changed) = exec_subprocess(paths, Subprocess::plain(exe, &args, &cwd, limits.run_command_timeout_s), session_id, ctrl).await?;
    let (rc, timed_out, output) = match outcome {
        SubprocOutcome::TimedOut => (
            -1,
            true,
            format!(
                "Error [timeout]: Timed out after {}s and was terminated. Hint: narrow the command, avoid interactive or non-exiting processes,{} or raise run_command_timeout_s in Settings → Agent.{}",
                limits.run_command_timeout_s,
                if limits.background_max > 0 { RUN_IT_IN_THE_BACKGROUND } else { "" },
                printed_so_far(&out)
            ),
        ),
        SubprocOutcome::Cancelled => (-1, false, format!("Error [cancelled]: Cancelled by user.{}", printed_so_far(&out))),
        SubprocOutcome::Exited(0) => {
            let display_out = if out.is_empty() { "(no output)" } else { &out };
            (0, false, format!("Exit code: 0\n{display_out}"))
        }
        SubprocOutcome::Exited(rc) => {
            let display_out = if out.is_empty() { "(no output)" } else { &out };
            let hint = prefix_hint(paths, session_id, command, rc);
            (rc, false, format!("Exit code: {rc} [exit_code]\n{display_out}{hint}"))
        }
    };
    Ok(json!({
        "output": output,
        "exit_code": rc,
        "error": rc != 0,
        "timed_out": timed_out,
        "artifacts_changed": changed,
    }))
}

/// Working directory of subprocess tools (spec 05 §5): the linked folder when
/// one is set, else the session's files/.
/// A failed command that names a file tools' path (files/… or @/…) gets told
/// where it ran: models keep that prefix in shell paths (live test, 2026-12-10).
fn prefix_hint(paths: &RuntimePaths, session_id: &str, code: &str, rc: i32) -> String {
    if rc == 0 {
        return String::new();
    }
    let linked = get_meta(paths, session_id).ok().and_then(|m| workspace::linked_dir(&m)).is_some();
    if linked && (code.contains("@/") || code.contains("\"@\"") || code.contains("'@'")) {
        "\n(Note: commands run in the linked folder itself: drop the @/ prefix. files/ is at $ORCHID_FILES.)".into()
    } else if !linked && code.contains("files/") {
        "\n(Note: commands run inside files/ already: drop the files/ prefix.)".into()
    } else if linked && code.contains("files/") {
        "\n(Note: commands run in the linked folder; files/ is at $ORCHID_FILES, e.g. os.environ['ORCHID_FILES'].)".into()
    } else {
        String::new()
    }
}

pub(crate) fn workspace_cwd(paths: &RuntimePaths, session_id: &str) -> Result<std::path::PathBuf, String> {
    if let Ok(meta) = get_meta(paths, session_id) {
        if let Some(dir) = workspace::linked_dir(&meta) {
            return Ok(dir);
        }
    }
    files_dir_for(paths, session_id)
}
