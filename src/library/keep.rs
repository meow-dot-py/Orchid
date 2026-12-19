//! Keep this chat (spec 03-storage §3.2): an incognito chat's folder moves to
//! `Sessions/`. The two can be on different drives, so it is copied, checked
//! and only then deleted.

use super::ids::{folder_base_name, unique_folder_name};
use super::schema::SessionMeta;
use super::store::{get_meta, locate, remember, KEEPING, MAKING, SESSION_FILE, UNTITLED};
use crate::platform::in_use;
use crate::platform::paths::{purge_dir, write_json_atomic, RuntimePaths};
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

#[derive(Debug)]
pub enum KeepError {
    /// Already a normal chat.
    NotIncognito,
    NotFound(io::Error),
    /// Nothing was lost: the chat is still incognito.
    Copy(io::Error),
}

/// Make an incognito chat a normal one. The caller holds the chat's lock and
/// its turn slot, so nothing writes in the folder meanwhile.
pub fn keep_session(paths: &RuntimePaths, id: &str) -> Result<SessionMeta, KeepError> {
    let from = locate(paths, id).map_err(KeepError::NotFound)?;
    let mut meta = get_meta(paths, id).map_err(KeepError::NotFound)?;
    if !meta.incognito {
        return Err(KeepError::NotIncognito);
    }
    meta.incognito = false;
    // Quitting waits for the copy.
    let _keeping = paths.incognito.keeping();
    let sessions = paths.sessions_dir();
    let staging = sessions.join(format!("{KEEPING}{id}"));
    let target = (|| {
        fs::create_dir_all(&sessions)?;
        purge_dir(&staging);
        let copied = copy_tree(&from, &staging, true)?;
        // The disk has what was read, before the original goes.
        if copied != count_tree(&staging)? {
            return Err(io::Error::other("the copy is not complete"));
        }
        // Last: until now the folder could not pass for a chat.
        write_json_atomic(&staging.join(SESSION_FILE), &meta)?;
        let making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
        let target = sessions.join(unique_folder_name(&sessions, &folder_base_name(&meta.created_at, &meta.title, UNTITLED)));
        patiently(|| fs::rename(&staging, &target))?;
        drop(making);
        // Until the original is gone as a chat, it is the one Orchid finds:
        // what is written next would go with it. So it goes, or nothing is kept.
        if let Err(e) = patiently(|| fs::remove_file(from.join(SESSION_FILE))) {
            // Hidden first, so it can't pass for a saved chat; if a file of it
            // is open too, the next start deletes it.
            let hidden = patiently(|| fs::rename(&target, &staging));
            let e = in_use::explain(e, SESSION_FILE);
            if hidden.is_err() && purge_dir(&target) > 0 {
                return Err(io::Error::new(e.kind(), format!("{e} A copy could not be removed: delete {} yourself", target.display())));
            }
            return Err(e);
        }
        Ok(target)
    })()
    .map_err(|e| {
        purge_dir(&staging);
        KeepError::Copy(e)
    })?;
    // From here the copy in Sessions/ is the chat.
    purge_dir(&from);
    remember(paths, id, &target);
    Ok(meta)
}

/// Copy `src` into `dst`; returns files and bytes. Anything that can't be
/// copied is an error, because the original is deleted afterwards. At the
/// top, `session.json` and `tmp/` stay behind.
fn copy_tree(src: &Path, dst: &Path, top: bool) -> io::Result<(u64, u64)> {
    fs::create_dir_all(dst)?;
    let mut sum = (0, 0);
    for e in fs::read_dir(src)? {
        let e = e?;
        let name = e.file_name();
        if top && (name == SESSION_FILE || name == "tmp") {
            continue;
        }
        let ft = e.file_type()?;
        if ft.is_symlink() {
            return Err(io::Error::other(format!("{} is a link, which can't be moved with the chat. Delete it and try again", name.to_string_lossy())));
        }
        let to = dst.join(&name);
        let (files, bytes) = if ft.is_dir() {
            copy_tree(&e.path(), &to, false)?
        } else {
            (1, fs::copy(e.path(), &to).map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", name.to_string_lossy())))?)
        };
        sum = (sum.0 + files, sum.1 + bytes);
    }
    Ok(sum)
}

fn count_tree(dir: &Path) -> io::Result<(u64, u64)> {
    let mut sum = (0, 0);
    for e in fs::read_dir(dir)? {
        let e = e?;
        let (files, bytes) = if e.file_type()?.is_dir() { count_tree(&e.path())? } else { (1, e.metadata()?.len()) };
        sum = (sum.0 + files, sum.1 + bytes);
    }
    Ok(sum)
}

/// Try for about a second: a virus scanner may hold a file it has just seen
/// written, or a command that was stopped is still letting go of it.
pub(super) fn patiently(mut act: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut last = act();
    for _ in 0..10 {
        match &last {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {}
            _ => break,
        }
        std::thread::sleep(Duration::from_millis(100));
        last = act();
    }
    last
}
