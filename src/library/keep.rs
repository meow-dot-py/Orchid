//! Keep this chat (spec 03-storage §3.2): an incognito chat's folder moves to
//! `Sessions/`. The two can be on different drives, so it is copied, checked
//! and only then deleted.

use super::ids::{folder_base_name, unique_folder_name};
use super::schema::SessionMeta;
use super::store::{get_meta, locate, remember, KEEPING, SESSION_FILE, UNTITLED};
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
        let target = sessions.join(unique_folder_name(&sessions, &folder_base_name(&meta.created_at, &meta.title, UNTITLED)));
        rename_patiently(&staging, &target)?;
        Ok(target)
    })()
    .map_err(|e| {
        purge_dir(&staging);
        KeepError::Copy(e)
    })?;
    // From here the copy in Sessions/ is the chat.
    let _ = fs::remove_file(from.join(SESSION_FILE));
    purge_dir(&from);
    remember(paths, id, &target);
    Ok(meta)
}

/// Copies a crash left half done. Their chats were incognito, so they are
/// gone as any other.
pub fn drop_unfinished_keeps(paths: &RuntimePaths) {
    let Ok(rd) = fs::read_dir(paths.sessions_dir()) else { return };
    for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(KEEPING)) {
        purge_dir(&e.path());
    }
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

/// A virus scanner may hold a file it has just seen written for a moment.
fn rename_patiently(from: &Path, to: &Path) -> io::Result<()> {
    let mut last = fs::rename(from, to);
    for _ in 0..10 {
        if last.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        last = fs::rename(from, to);
    }
    last
}
