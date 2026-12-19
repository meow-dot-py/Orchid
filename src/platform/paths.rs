//! Runtime roots (spec 03-storage §1). `RuntimePaths` resolves every root
//! once at startup; nothing else builds paths from scratch, and no path is
//! compiled into the binary.
//!
//! * **Home**: the folder holding `orchid.exe` (or `--home` / `ORCHID_HOME`;
//!   a cargo `target/` build uses `<repo>/.dev/home`). Holds `engine/`,
//!   `models/`, `Profile/` and `Sessions/`.
//! * **Runtime**: disposable data (`%LOCALAPPDATA%\\Orchid`, or a wiped temp
//!   dir in Keiki): WebView2/browser profiles, temp scripts, logs, caches.

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use uuid::Uuid;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditionMode {
    Main,
    Keiki,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditionInfo {
    pub mode: EditionMode,
    pub portable: bool,
    pub home: String,
    pub runtime: String,
}

#[derive(Debug, Clone, Default)]
pub struct PathOverrides {
    pub portable: bool,
    pub home: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct RuntimePaths {
    pub mode: EditionMode,
    pub portable: bool,
    pub home: PathBuf,
    pub runtime: PathBuf,
    /// Where sessions live: `Home/Sessions`, a `sessions_dir` from config, or
    /// (Keiki) the temp runtime so the drive's Sessions/ stays a vault.
    pub sessions_root: PathBuf,
    /// The runtime is a temp dir this process created and must wipe on exit.
    pub owns_ephemeral_runtime: bool,
    /// The port llama-server actually got (0 = not started: config's). Shared
    /// by every clone, so requests follow the engine (decision 0030).
    pub llama_port_now: std::sync::Arc<std::sync::atomic::AtomicU16>,
    /// This process's incognito chats (03-storage §3.2), shared by every clone.
    pub incognito: super::incognito::IncognitoRun,
}

const PORTABLE_FLAG: &str = "portable.flag";

impl RuntimePaths {
    pub fn detect(overrides: PathOverrides) -> io::Result<Self> {
        let exe_dir = current_exe_dir()?;
        let dev_repo = dev_repo_root(&exe_dir);
        let portable = overrides.portable || exe_dir.join(PORTABLE_FLAG).is_file();

        let home = match (&overrides.home, env_path("ORCHID_HOME"), &dev_repo) {
            (Some(h), _, _) => normalize_existing_or_lexical(h),
            (None, Some(h), _) => h,
            (None, None, Some(repo)) => repo.join(".dev").join("home"),
            (None, None, None) => exe_dir.clone(),
        };

        let (runtime, owns_ephemeral_runtime) =
            match (&overrides.runtime, env_path("ORCHID_RUNTIME")) {
                (Some(r), _) => (normalize_existing_or_lexical(r), false),
                (None, Some(r)) => (r, false),
                (None, None) if portable => {
                    let id = Uuid::new_v4().simple().to_string();
                    let dir = std::env::temp_dir().join(format!("OrchidKeiki_{}", &id[..8]));
                    fs::create_dir_all(&dir)?;
                    (strip_verbatim(&dir), true)
                }
                (None, None) => match &dev_repo {
                    Some(repo) => (repo.join(".dev").join("runtime"), false),
                    None => (local_app_data()?.join("Orchid"), false),
                },
            };

        let sessions_root = if portable {
            runtime.join("sessions")
        } else {
            home.join("Sessions")
        };

        Ok(Self {
            mode: if portable {
                EditionMode::Keiki
            } else {
                EditionMode::Main
            },
            portable,
            home,
            runtime,
            sessions_root,
            owns_ephemeral_runtime,
            llama_port_now: Default::default(),
            incognito: Default::default(),
        })
    }

    /// Isolated paths for tests: Home = `root`, Runtime = `root/runtime`.
    pub fn for_test(root: &Path, portable: bool) -> Self {
        let root = strip_verbatim(root);
        let runtime = root.join("runtime");
        Self {
            mode: if portable {
                EditionMode::Keiki
            } else {
                EditionMode::Main
            },
            portable,
            sessions_root: if portable {
                runtime.join("sessions")
            } else {
                root.join("Sessions")
            },
            home: root,
            runtime,
            owns_ephemeral_runtime: false,
            llama_port_now: Default::default(),
            incognito: Default::default(),
        }
    }

    /// Apply the optional `sessions_dir` split from config.json (Main only;
    /// relative values resolve against Home).
    pub fn apply_sessions_dir(&mut self, sessions_dir: &str) {
        if !self.portable && !sessions_dir.trim().is_empty() {
            self.sessions_root = self.resolve_project_path(sessions_dir);
        }
    }

    pub fn edition_info(&self) -> EditionInfo {
        EditionInfo {
            mode: self.mode,
            portable: self.portable,
            home: to_slash_string(&self.home),
            runtime: to_slash_string(&self.runtime),
        }
    }

    // ---- Home/Profile -------------------------------------------------------

    pub fn profile_dir(&self) -> PathBuf {
        self.home.join("Profile")
    }
    pub fn config_path(&self) -> PathBuf {
        self.profile_dir().join("config.json")
    }
    pub fn providers_path(&self) -> PathBuf {
        self.profile_dir().join("providers.json")
    }
    pub fn models_path(&self) -> PathBuf {
        self.profile_dir().join("models.json")
    }
    pub fn families_json_path(&self) -> PathBuf {
        self.profile_dir().join("families.json")
    }
    pub fn instructions_md_path(&self) -> PathBuf {
        self.profile_dir().join("instructions.md")
    }
    pub fn about_me_md_path(&self) -> PathBuf {
        self.profile_dir().join("about-me.md")
    }
    pub fn flavor_json_path(&self) -> PathBuf {
        self.profile_dir().join("flavor.json")
    }
    /// `Profile/skills/` (05-agent §15).
    pub fn skills_dir(&self) -> PathBuf {
        self.profile_dir().join("skills")
    }

    pub fn presets_dir(&self) -> PathBuf {
        self.profile_dir().join("presets")
    }
    pub fn commands_dir(&self) -> PathBuf {
        self.profile_dir().join("commands")
    }

    // ---- Sessions -----------------------------------------------------------

    pub fn sessions_dir(&self) -> PathBuf {
        self.sessions_root.clone()
    }
    /// Keiki: the drive's saved sessions (import UI arrives with Keiki, Phase 8+).
    pub fn vault_dir(&self) -> PathBuf {
        self.home.join("Sessions")
    }

    // ---- Runtime --------------------------------------------------------------

    pub fn scratch_tmp_dir(&self) -> PathBuf {
        self.runtime.join("tmp")
    }
    /// Every run's incognito chats (03-storage §3.2).
    pub fn incognito_root(&self) -> PathBuf {
        self.runtime.join("incognito")
    }
    /// An open incognito chat of this run: its folder is named by its id.
    pub fn incognito_chat_dir(&self, id: &str) -> Option<PathBuf> {
        let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric());
        self.incognito.dir().filter(|_| plain).map(|d| d.join(id)).filter(|d| d.is_dir())
    }
    /// Where a chat's commands and scripts put temporary files. It goes with
    /// the chat (03-storage §3.3).
    pub fn chat_tmp_dir(&self, id: &str) -> PathBuf {
        match self.incognito_chat_dir(id) {
            Some(d) => d.join("tmp"),
            None => self.scratch_tmp_dir().join(id),
        }
    }
    pub fn webview2_dir(&self) -> PathBuf {
        self.runtime.join("webview2")
    }
    pub fn browser_profile_dir(&self) -> PathBuf {
        self.runtime.join("browser")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.runtime.join("logs")
    }
    pub fn log_path(&self) -> PathBuf {
        self.logs_dir().join("orchid.log")
    }
    pub fn index_dir(&self) -> PathBuf {
        self.runtime.join("index")
    }

    /// Where this Home's llama-server listens: the port it got, else config's.
    pub fn llama_port(&self, configured: u16) -> u16 {
        match self.llama_port_now.load(std::sync::atomic::Ordering::Relaxed) {
            0 => configured,
            p => p,
        }
    }

    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(self.profile_dir())?;
        fs::create_dir_all(self.sessions_dir())?;
        fs::create_dir_all(self.scratch_tmp_dir())?;
        fs::create_dir_all(self.logs_dir())?;
        Ok(())
    }

    /// Resolve a user-supplied path: `~` expands to the user profile,
    /// relative paths resolve against Home.
    pub fn resolve_project_path(&self, raw: &str) -> PathBuf {
        let trimmed = raw.trim();
        let candidate = if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
            match user_home_dir() {
                Some(h) if trimmed == "~" => h,
                Some(h) => h.join(&trimmed[2..]),
                None => PathBuf::from(trimmed),
            }
        } else {
            PathBuf::from(trimmed)
        };
        let joined = if candidate.is_absolute() {
            candidate
        } else {
            self.home.join(candidate)
        };
        normalize_existing_or_lexical(&joined)
    }

    /// Zero-trace environment for headless children (llama-server, Python, PowerShell).
    pub fn configure_tokio_headless(&self, cmd: &mut tokio::process::Command) {
        self.configure_tokio_headless_in(cmd, &self.scratch_tmp_dir());
    }

    /// The same, with `tmp` as the child's temporary folder.
    pub fn configure_tokio_headless_in(&self, cmd: &mut tokio::process::Command, tmp: &Path) {
        let _ = fs::create_dir_all(tmp);
        cmd.env("TEMP", tmp)
            .env("TMP", tmp)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONNOUSERSITE", "1");
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
    }

    /// Zero-trace environment for GUI/std children (e.g. Chromium --app mode).
    pub fn configure_std_env(&self, cmd: &mut std::process::Command, no_window: bool) {
        let tmp = self.scratch_tmp_dir();
        let _ = fs::create_dir_all(&tmp);
        cmd.env("TEMP", &tmp)
            .env("TMP", &tmp)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONNOUSERSITE", "1");
        #[cfg(not(windows))]
        let _ = no_window;
        #[cfg(windows)]
        if no_window {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
    }

    /// Keiki: wipe the temp runtime this process created.
    pub fn cleanup_portable_runtime(&self) {
        if self.portable && self.owns_ephemeral_runtime && self.runtime.exists() {
            for _ in 0..5 {
                if remove_dir_all_force(&self.runtime).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
        }
    }

    /// Keiki: remove stale `OrchidKeiki_*` runtimes left by a crash or power loss.
    pub fn sweep_stale_portable_runtimes(&self) -> usize {
        if !self.portable {
            return 0;
        }
        let mut removed = 0;
        if let Ok(rd) = fs::read_dir(std::env::temp_dir()) {
            for e in rd.flatten() {
                let p = strip_verbatim(&e.path());
                let is_keiki = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("OrchidKeiki_"))
                    .unwrap_or(false);
                if is_keiki && p != self.runtime && p.is_dir() && remove_dir_all_force(&p).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }
}

pub fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(|v| normalize_existing_or_lexical(Path::new(&v)))
}

/// Base of the Runtime root: `%LOCALAPPDATA%` on Windows, Application
/// Support on macOS, `$XDG_DATA_HOME` (or `~/.local/share`) elsewhere.
fn local_app_data() -> io::Result<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"));
    }
    if cfg!(target_os = "macos") {
        return user_home_dir()
            .map(|h| h.join("Library").join("Application Support"))
            .ok_or_else(|| io::Error::other("HOME is not set"));
    }
    env_path("XDG_DATA_HOME")
        .or_else(|| user_home_dir().map(|h| h.join(".local").join("share")))
        .ok_or_else(|| io::Error::other("HOME is not set"))
}

fn current_exe_dir() -> io::Result<PathBuf> {
    let exe = strip_verbatim(&std::env::current_exe()?);
    Ok(exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(std::env::current_dir()?))
}

/// The repository root when running a cargo build/test artifact from
/// `<repo>/target/...`; `None` for an installed binary.
fn dev_repo_root(exe_dir: &Path) -> Option<PathBuf> {
    let mut saw_target = false;
    for anc in exe_dir.ancestors() {
        if saw_target && anc.join("Cargo.toml").is_file() {
            return Some(strip_verbatim(anc));
        }
        if anc.file_name().and_then(|n| n.to_str()) == Some("target") {
            saw_target = true;
        }
    }
    None
}

pub fn strip_verbatim(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

pub fn normalize_existing_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return strip_verbatim(&canon);
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    strip_verbatim(&out)
}

pub fn to_slash_string(path: &Path) -> String {
    strip_verbatim(path).to_string_lossy().replace('\\', "/")
}

pub fn write_bytes_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    {
        let mut fh = File::create(&tmp_path)?;
        fh.write_all(data)?;
        fh.sync_all()?;
    }

    let replace_res = replace_file_atomic(&tmp_path, path);
    if replace_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    replace_res
}

pub fn write_text_atomic(path: &Path, text: &str) -> io::Result<()> {
    write_bytes_atomic(path, text.as_bytes())
}

pub fn write_json_atomic<T: Serialize>(path: &Path, payload: &T) -> io::Result<()> {
    let text = serde_json::to_string_pretty(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_bytes_atomic(path, text.as_bytes())
}

pub fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<T> {
    let raw = fs::read_to_string(path)?;
    serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn replace_file_atomic(tmp: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};

        let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst_w: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();

        let mut last_err = io::Error::last_os_error();
        for attempt in 0..5 {
            let ok = unsafe {
                MoveFileExW(
                    PCWSTR(src_w.as_ptr()),
                    PCWSTR(dst_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING,
                )
            };
            if ok.is_ok() {
                return Ok(());
            }
            last_err = io::Error::last_os_error();
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        Err(last_err)
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp, dest)
    }
}

pub fn remove_dir_all_force(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    clear_readonly_recursive(path);
    fs::remove_dir_all(path)
}

/// Delete a folder (or file) as far as possible: something another program
/// holds open doesn't keep the rest on disk. Links are removed, never
/// followed. Returns how many are left.
pub fn purge_dir(path: &Path) -> usize {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.permissions().readonly() && !meta.file_type().is_symlink() {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)] // as in clear_readonly_recursive
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
    if !meta.is_dir() {
        // A link to a folder is removed as a folder on Windows.
        return usize::from(fs::remove_file(path).is_err() && fs::remove_dir(path).is_err());
    }
    let mut left = 0;
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            left += purge_dir(&e.path());
        }
    }
    // A folder that stays counts too: its name may say something.
    if fs::remove_dir(path).is_err() && left == 0 {
        left = 1;
    }
    left
}

fn clear_readonly_recursive(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            // Windows-only target: clearing FILE_ATTRIBUTE_READONLY, not making
            // the file world-writable as the lint warns about on Unix.
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    clear_readonly_recursive(&entry.path());
                }
            }
        }
    }
}
