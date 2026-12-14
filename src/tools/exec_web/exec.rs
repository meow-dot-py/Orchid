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
use tokio::io::AsyncReadExt;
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

/// A `run_command` / `run_python` call (raw JSON arguments) that installs or
/// downloads: it asks even on `auto` when `guards.ask_on_installs` is on.
pub fn installs_flagged(paths: &RuntimePaths, name: &str, raw_args: &str) -> bool {
    let key = match name {
        "run_command" => "command",
        "run_python" => "code",
        _ => return false,
    };
    let args: Value = serde_json::from_str(raw_args).unwrap_or(Value::Null);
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

pub(crate) async fn exec_subprocess(
    paths: &RuntimePaths,
    exe: &str,
    args: &[String],
    cwd: &Path,
    timeout_s: u64,
    session_id: &str,
    ctrl: &ExecutionController,
) -> Result<(SubprocOutcome, String, bool), String> {
    let cwd_owned = cwd.to_path_buf();
    let before = tokio::task::spawn_blocking(move || snapshot_mtimes(&cwd_owned))
        .await
        .unwrap_or_default();

    let mut cmd = tokio::process::Command::new(exe);
    // Commands in the linked folder still reach the chat's files/ this way.
    if let Ok(files) = files_dir_for(paths, session_id) {
        cmd.env("ORCHID_FILES", strip_verbatim(&files));
    }
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    paths.configure_tokio_headless(&mut cmd);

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

    let cancel_proc = ctrl.register_process(session_id, job);

    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let (stdout_cap, stderr_cap) = (
        limits.subprocess_stdout_max_bytes,
        limits.subprocess_stderr_max_bytes,
    );
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout {
            let mut chunk = [0u8; 8192];
            while buf.len() < stdout_cap {
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let take = (stdout_cap - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        buf
    });

    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr {
            let mut chunk = [0u8; 8192];
            while buf.len() < stderr_cap {
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let take = (stderr_cap - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        buf
    });

    let wait_res = tokio::select! {
        _ = cancel_proc.cancelled() => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(SubprocOutcome::Cancelled)
        }
        res = tokio::time::timeout(Duration::from_secs(timeout_s), child.wait()) => {
            match res {
                Ok(Ok(status)) => Ok(SubprocOutcome::Exited(status.code().unwrap_or(0))),
                Ok(Err(e)) => {
                    let _ = child.start_kill();
                    Err(format!("Error [subprocess]: Subprocess error: {e}"))
                }
                Err(_) => {
                    ctrl.clear_process(session_id);
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    Ok(SubprocOutcome::TimedOut)
                }
            }
        }
    };

    ctrl.clear_process(session_id);

    let cwd_owned2 = cwd.to_path_buf();
    let after = tokio::task::spawn_blocking(move || snapshot_mtimes(&cwd_owned2))
        .await
        .unwrap_or_default();
    let changed = after != before;

    match wait_res {
        Err(msg) => {
            out_task.abort();
            err_task.abort();
            Err(msg)
        }
        Ok(SubprocOutcome::Cancelled) => {
            out_task.abort();
            err_task.abort();
            Ok((SubprocOutcome::Cancelled, "Cancelled by user.".to_string(), changed))
        }
        Ok(SubprocOutcome::TimedOut) => {
            out_task.abort();
            err_task.abort();
            Ok((
                SubprocOutcome::TimedOut,
                format!("Timed out after {timeout_s}s and was terminated."),
                changed,
            ))
        }
        Ok(SubprocOutcome::Exited(rc)) => {
            let out_bytes = out_task.await.unwrap_or_default();
            let err_bytes = err_task.await.unwrap_or_default();
            let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
            let err_str = String::from_utf8_lossy(&err_bytes);
            if !err_str.trim().is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(err_str.trim_end());
            }
            Ok((SubprocOutcome::Exited(rc), combined.trim().to_string(), changed))
        }
    }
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
    let scratch = paths.scratch_tmp_dir();
    fs::create_dir_all(&scratch).map_err(|e| format!("Failed creating tmp dir: {e}"))?;

    let script_path = strip_verbatim(&scratch.join(format!(
        "orchid_py_{}.py",
        &Uuid::new_v4().simple().to_string()[..10]
    )));
    fs::write(&script_path, code.as_bytes())
        .map_err(|e| format!("Failed writing temp python script: {e}"))?;

    let mut args = py_prefix;
    args.push(script_path.to_string_lossy().to_string());

    let res = exec_subprocess(paths, &py_exe, &args, &cwd, limits.run_python_timeout_s, session_id, ctrl).await;
    let _ = fs::remove_file(&script_path);

    let (outcome, out, changed) = res?;
    let (rc, timed_out, output) = match outcome {
        SubprocOutcome::TimedOut => (-1, true, format!("Exit code: -1\n{out}")),
        SubprocOutcome::Cancelled => (-1, false, format!("Exit code: -1\n{out}")),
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

pub async fn run_command_tool(
    paths: &RuntimePaths,
    session_id: &str,
    command: &str,
    ctrl: &ExecutionController,
) -> Result<Value, String> {
    let limits = load_config(paths).map(|c| c.limits).unwrap_or_default();
    let cwd = workspace_cwd(paths, session_id)?;
    // PowerShell can't start in a folder whose path has [ or ] (wildcards,
    // e.g. a chat titled "[test] …") and silently falls back to System32:
    // set the location literally first (live test, 2026-12-10).
    #[cfg(windows)]
    let literal_cd = format!("Set-Location -LiteralPath '{}'; ", cwd.display().to_string().replace('\'', "''"));
    #[cfg(windows)]
    let (exe, args) = (
        "powershell.exe",
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            format!("{literal_cd}{command}"),
        ],
    );
    #[cfg(not(windows))]
    let (exe, args) = ("sh", vec!["-c".to_string(), command.to_string()]);

    let (outcome, out, changed) = exec_subprocess(paths, exe, &args, &cwd, limits.run_command_timeout_s, session_id, ctrl).await?;
    let (rc, timed_out, output) = match outcome {
        SubprocOutcome::TimedOut => (
            -1,
            true,
            format!(
                "Error [timeout]: Timed out after {}s and was terminated. Hint: narrow the command, avoid interactive or non-exiting processes, or raise run_command_timeout_s in Settings → Agent.",
                limits.run_command_timeout_s
            ),
        ),
        SubprocOutcome::Cancelled => (-1, false, "Error [cancelled]: Cancelled by user.".to_string()),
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

fn workspace_cwd(paths: &RuntimePaths, session_id: &str) -> Result<std::path::PathBuf, String> {
    if let Ok(meta) = get_meta(paths, session_id) {
        if let Some(dir) = workspace::linked_dir(&meta) {
            return Ok(dir);
        }
    }
    files_dir_for(paths, session_id)
}
