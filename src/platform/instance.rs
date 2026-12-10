//! One Orchid per Home (02-architecture §1, decision 0030): an OS file lock
//! in `Home/.orchid/`, the running instance's address beside it, and free-port
//! picking so two Homes can run side by side.
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

/// What a second launch needs to reach the running Orchid of the same Home.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceInfo {
    pub pid: u32,
    pub port: u16,
    pub nonce: String,
    /// `window`, `app` or `browser`.
    pub mode: String,
}

/// Held for the life of the process. The OS drops the lock when the process
/// ends, crash included, so it never goes stale.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    dir: PathBuf,
}

pub enum Acquired {
    /// This process is the Home's Orchid.
    Owner(InstanceLock),
    /// Another process holds the Home; its info if it has published it yet.
    Running(Option<InstanceInfo>),
}

fn dir_of(home: &Path) -> PathBuf {
    home.join(".orchid")
}

/// Take the Home's lock, or report the Orchid that holds it.
pub fn acquire(home: &Path) -> io::Result<Acquired> {
    let dir = dir_of(home);
    fs::create_dir_all(&dir)?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Acquired::Owner(InstanceLock { _file: file, dir })),
        Err(TryLockError::WouldBlock) => Ok(Acquired::Running(read_info(home))),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The running instance's info, if published.
pub fn read_info(home: &Path) -> Option<InstanceInfo> {
    let raw = fs::read_to_string(dir_of(home).join("instance.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

impl InstanceLock {
    /// Publish where this Orchid answers (written whole, then renamed).
    pub fn publish(&self, info: &InstanceInfo) -> io::Result<()> {
        let tmp = self.dir.join("instance.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(info).map_err(io::Error::other)?)?;
        fs::rename(&tmp, self.dir.join("instance.json"))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("instance.json"));
    }
}

/// Bind `preferred`, or when `fallback` is on and it's taken, the first free
/// port of the `tries` after it. The listener is returned bound, so nothing
/// can take the port between the check and the bind.
pub fn bind_port(preferred: u16, fallback: bool, tries: u16) -> io::Result<TcpListener> {
    let first = TcpListener::bind(("127.0.0.1", preferred));
    if first.is_ok() || !fallback {
        return first;
    }
    for p in (1..=tries).filter_map(|i| preferred.checked_add(i)) {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", p)) {
            return Ok(l);
        }
    }
    first
}

/// A port for a child process that binds it itself: `preferred` when free,
/// else one the OS hands out (random, so two Orchids starting together don't
/// pick the same one, as "the next free port" would).
pub fn free_port_or_any(preferred: u16) -> Option<u16> {
    if TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
        return Some(preferred);
    }
    TcpListener::bind(("127.0.0.1", 0)).ok().and_then(|l| l.local_addr().ok()).map(|a| a.port())
}

/// Let the running Orchid take the foreground: Windows only lets the process
/// that received the user's launch give it away.
#[cfg(windows)]
pub fn allow_foreground(pid: u32) {
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    // SAFETY: a plain Win32 call with a process id; failure is harmless.
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
}

#[cfg(not(windows))]
pub fn allow_foreground(_pid: u32) {}

/// A startup message for someone with no console: a native box on Windows.
#[cfg(windows)]
pub fn show_message(title: &str, text: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
    // SAFETY: plain Win32 call with owned wide strings and no parent window.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONINFORMATION);
    }
}

#[cfg(not(windows))]
pub fn show_message(title: &str, text: &str) {
    eprintln!("{title}: {text}");
}
