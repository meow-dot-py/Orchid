//! Where incognito chats live (spec 03-storage §3.2, decision 0047):
//! `Runtime/incognito/<run>/<id>/`. A `<run>` is one running Orchid. Two
//! Homes can run at once and share one Runtime, so each run holds an OS lock
//! on `<run>.lock`; a lock that can be taken belongs to no running Orchid.

use super::paths::purge_dir;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Held while a run is made and while dead runs are claimed, so a sweep
/// never sees a lock file its owner has made but not locked yet.
const SWEEP_LOCK: &str = "sweep.lock";
/// How long to wait for another Orchid that holds it (it never holds it
/// while deleting).
const SWEEP_TRIES: u32 = 50;
const SWEEP_WAIT: Duration = Duration::from_millis(100);
/// How long quitting waits for a chat being kept; the exit watchdog
/// (02-architecture §1) is longer.
const KEEP_WAIT: Duration = Duration::from_secs(8);

/// This process's run, made the first time a chat needs it. Shared by every
/// clone of `RuntimePaths`.
#[derive(Debug, Clone, Default)]
pub struct IncognitoRun {
    run: Arc<Mutex<Option<Run>>>,
    /// Read while a chat is being kept: its source must outlive the copy.
    keeping: Arc<RwLock<()>>,
}

#[derive(Debug)]
struct Run {
    dir: PathBuf,
    lock_path: PathBuf,
    /// The OS drops the lock with the process, crash included.
    lock: File,
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(path)
}

fn take_sweep_lock(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let f = open_lock(&root.join(SWEEP_LOCK))?;
    for _ in 0..SWEEP_TRIES {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(TryLockError::WouldBlock) => std::thread::sleep(SWEEP_WAIT),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::WouldBlock, "another Orchid is busy with its incognito chats"))
}

impl IncognitoRun {
    /// This run's folder, if a chat has needed one.
    pub fn dir(&self) -> Option<PathBuf> {
        self.run.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| r.dir.clone())
    }

    /// This run's folder, made and locked on first use. Without its lock
    /// another Orchid would delete it, so a lock that can't be had is an error.
    pub fn open(&self, root: &Path) -> io::Result<PathBuf> {
        let mut run = self.run.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = run.as_ref() {
            return Ok(r.dir.clone());
        }
        let _sweep = take_sweep_lock(root)?;
        let name = Uuid::new_v4().simple().to_string()[..12].to_string();
        let (dir, lock_path) = (root.join(&name), root.join(format!("{name}.lock")));
        let lock = open_lock(&lock_path)?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, "the folder's lock is taken"),
            TryLockError::Error(e) => e,
        })?;
        fs::create_dir_all(&dir)?;
        *run = Some(Run { dir: dir.clone(), lock_path, lock });
        Ok(dir)
    }

    /// Hold this while copying a chat out of the run.
    pub fn keeping(&self) -> RwLockReadGuard<'_, ()> {
        self.keeping.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Delete this run's chats. What another program still holds open keeps
    /// its lock file, now free, so the next start deletes it. Returns how
    /// many files are left.
    pub fn close(&self, tries: u32) -> usize {
        let until = Instant::now() + KEEP_WAIT;
        while matches!(self.keeping.try_write(), Err(std::sync::TryLockError::WouldBlock)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let Some(run) = self.run.lock().unwrap_or_else(|e| e.into_inner()).take() else { return 0 };
        let mut left = purge_dir(&run.dir);
        for _ in 1..tries {
            if !run.dir.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
            left = purge_dir(&run.dir);
        }
        drop(run.lock);
        if !run.dir.exists() {
            let _ = fs::remove_file(&run.lock_path);
        }
        left
    }
}

/// Delete the chats of every run that is no longer running. Returns how many
/// runs were removed.
pub fn sweep(root: &Path) -> io::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    // Claim them all under the sweep lock, then delete without holding it.
    let mut dead: Vec<(String, File)> = Vec::new();
    {
        let _sweep = take_sweep_lock(root)?;
        let mut names = std::collections::BTreeSet::new();
        for e in fs::read_dir(root)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == SWEEP_LOCK {
                continue;
            }
            if let Some(run) = name.strip_suffix(".lock") {
                names.insert(run.to_string());
            } else if e.file_type().is_ok_and(|t| t.is_dir()) {
                names.insert(name);
            }
        }
        for name in names {
            // Only a lock that was taken means nobody runs it: any error
            // leaves the folder alone.
            let Ok(f) = open_lock(&root.join(format!("{name}.lock"))) else { continue };
            if f.try_lock().is_ok() {
                dead.push((name, f));
            }
        }
    }
    let mut removed = 0;
    for (name, lock) in dead {
        let dir = root.join(&name);
        purge_dir(&dir);
        drop(lock);
        if !dir.exists() {
            let _ = fs::remove_file(root.join(format!("{name}.lock")));
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn chat(dir: &Path, id: &str) -> PathBuf {
        let c = dir.join(id);
        fs::create_dir_all(c.join("files")).unwrap();
        fs::write(c.join("files").join("a.txt"), "secret").unwrap();
        c
    }

    #[test]
    fn a_start_deletes_only_runs_that_ended() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("incognito");
        let (a, b) = (IncognitoRun::default(), IncognitoRun::default());
        let (ca, cb) = (chat(&a.open(&root).unwrap(), "A"), chat(&b.open(&root).unwrap(), "B"));
        assert_eq!(a.open(&root).unwrap(), ca.parent().unwrap(), "one folder per run");
        assert_eq!(sweep(&root).unwrap(), 0);
        assert!(ca.exists() && cb.exists(), "both are running");
        // A "crash": the process is gone, its lock with it, the folder stays.
        drop(a);
        // A folder that never had a lock file.
        let orphan = chat(&root.join("old"), "O");
        assert_eq!(sweep(&root).unwrap(), 2);
        assert!(!ca.exists() && !orphan.exists() && cb.exists());
        assert_eq!(b.close(3), 0);
        assert_eq!(b.dir(), None);
        let left: Vec<_> = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["sweep.lock"], "no folder and no lock file left");
    }

    /// The race the sweep lock exists for: a lock file made but not locked.
    #[test]
    fn a_sweep_waits_while_a_run_is_being_made() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("incognito");
        let making = take_sweep_lock(&root).unwrap();
        let lock = open_lock(&root.join("new.lock")).unwrap();
        let c = chat(&root.join("new"), "N");
        let r = root.clone();
        let sweeper = std::thread::spawn(move || sweep(&r).unwrap());
        std::thread::sleep(Duration::from_millis(250));
        assert!(root.join("new.lock").exists() && c.exists(), "left alone while it is being made");
        lock.try_lock().unwrap();
        drop(making);
        assert_eq!(sweeper.join().unwrap(), 0);
        assert!(c.exists());
    }

    /// Quitting waits for a chat that is being kept.
    #[test]
    fn closing_waits_for_a_keep() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("incognito");
        let run = IncognitoRun::default();
        let c = chat(&run.open(&root).unwrap(), "A");
        let guard = run.keeping();
        let closer = { let r = run.clone(); std::thread::spawn(move || r.close(1)) };
        std::thread::sleep(Duration::from_millis(250));
        assert!(c.exists());
        drop(guard);
        assert_eq!(closer.join().unwrap(), 0);
        assert!(!c.exists());
    }

    /// Read-only files and folders go too; a link's target stays.
    #[test]
    fn purge_takes_read_only_and_leaves_link_targets() {
        let t = TempDir::new().unwrap();
        let c = chat(t.path(), "A");
        for p in [c.join("files").join("a.txt"), c.join("files")] {
            let mut perms = fs::metadata(&p).unwrap().permissions();
            if cfg!(windows) {
                perms.set_readonly(true);
                fs::set_permissions(&p, perms).unwrap();
            }
        }
        let outside = chat(t.path(), "outside");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(c.join("link")).arg(&outside).output().unwrap().status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, c.join("link")).unwrap();
        assert_eq!(purge_dir(&c), 0);
        assert!(!c.exists() && outside.join("files").join("a.txt").exists());
    }

    /// A file another program holds doesn't keep the others on disk.
    #[cfg(windows)]
    #[test]
    fn a_file_in_use_goes_at_the_next_start() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new().unwrap();
        let root = t.path().join("incognito");
        let run = IncognitoRun::default();
        let c = chat(&run.open(&root).unwrap(), "A");
        fs::write(c.join("messages.jsonl"), "x").unwrap();
        let held = OpenOptions::new().read(true).share_mode(1).open(c.join("files").join("a.txt")).unwrap();
        assert_eq!(run.close(2), 1);
        assert!(!c.join("messages.jsonl").exists() && c.join("files").join("a.txt").exists());
        drop(held);
        assert_eq!(sweep(&root).unwrap(), 1);
        assert!(!c.exists());
    }
}
