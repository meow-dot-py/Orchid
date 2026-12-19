//! One-time cleanup (spec 03-storage §3.3, decision 0047) of chat copies that
//! builds before 8.3 left in Runtime: the window's browser cache and history,
//! the search index and commands' temporary files. All of it rebuilds itself.

use super::paths::{purge_dir, RuntimePaths};
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

/// What Chromium keeps from a page in its profile. `Local Storage` (zoom,
/// panel widths) is not here: it stays.
const PROFILE_PARTS: &[&str] = &["Cache", "Sessions", "Sessions_Encrypted", "History", "History-journal"];
const PUT_ASIDE: &str = ".orchid-old-";
/// Temporary files younger than this may belong to another running Orchid.
const TMP_AGE: Duration = Duration::from_secs(24 * 3600);

/// Clean once per Home, before the window opens. The marker is in the Home:
/// an older Orchid of another Home can fill the shared folders again, and
/// its own update then cleans them. `Ok(false)`: another Orchid is using a
/// profile, so the next start tries again.
pub fn clean(paths: &RuntimePaths) -> io::Result<bool> {
    let marker = paths.home.join(".orchid").join("cleaned-0047");
    if paths.portable || marker.exists() {
        return Ok(true);
    }
    let mut all = true;
    for profile in [paths.webview2_dir().join("EBWebView").join("Default"), paths.browser_profile_dir().join("Default")] {
        all &= clean_profile(&profile);
    }
    purge_dir(&paths.index_dir());
    clean_tmp(&paths.scratch_tmp_dir(), SystemTime::now());
    if all {
        fs::create_dir_all(paths.home.join(".orchid"))?;
        fs::write(&marker, "")?;
    }
    Ok(all)
}

/// Rename first, then delete: under a running browser the cache folder can't
/// be renamed, though its files could be deleted one by one. So the first
/// rename that fails means the profile is in use.
fn clean_profile(profile: &Path) -> bool {
    for part in PROFILE_PARTS {
        let from = profile.join(part);
        if !from.exists() {
            continue;
        }
        let aside = profile.join(format!("{PUT_ASIDE}{}", &Uuid::new_v4().simple().to_string()[..8]));
        if fs::rename(&from, &aside).is_err() {
            return false;
        }
    }
    let Ok(rd) = fs::read_dir(profile) else { return true };
    let mut all = true;
    for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(PUT_ASIDE)) {
        all &= purge_dir(&e.path()) == 0;
    }
    all
}

fn clean_tmp(tmp: &Path, now: SystemTime) {
    let Ok(rd) = fs::read_dir(tmp) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > TMP_AGE));
        if old {
            purge_dir(&e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn put(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }

    #[test]
    fn cleans_the_named_parts_once_per_home() {
        let t = TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(t.path(), false);
        let wv = paths.webview2_dir().join("EBWebView").join("Default");
        let br = paths.browser_profile_dir().join("Default");
        for p in [&wv, &br] {
            put(&p.join("Cache").join("Cache_Data").join("f_000001"));
            put(&p.join("Sessions").join("Apps_1"));
            put(&p.join("History"));
            put(&p.join("Local Storage").join("leveldb").join("1.log"));
            put(&p.join("Preferences"));
        }
        put(&paths.index_dir().join("X.json"));
        put(&paths.scratch_tmp_dir().join("new.py"));
        assert!(clean(&paths).unwrap());
        for p in [&wv, &br] {
            let mut left: Vec<String> = fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            left.sort();
            assert_eq!(left, ["Local Storage", "Preferences"]);
            assert!(p.join("Local Storage").join("leveldb").join("1.log").exists());
        }
        assert!(!paths.index_dir().exists());
        assert!(paths.scratch_tmp_dir().join("new.py").exists(), "maybe another Orchid's");
        clean_tmp(&paths.scratch_tmp_dir(), SystemTime::now() + TMP_AGE * 2);
        assert!(!paths.scratch_tmp_dir().join("new.py").exists());
        // Once: what this build writes later stays.
        put(&wv.join("Cache").join("a"));
        assert!(clean(&paths).unwrap());
        assert!(wv.join("Cache").join("a").exists());
    }

    /// A folder another program works in can't be renamed on Windows.
    #[cfg(windows)]
    #[test]
    fn a_profile_in_use_waits_for_the_next_start() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(t.path(), false);
        let wv = paths.webview2_dir().join("EBWebView").join("Default");
        put(&wv.join("Cache").join("index"));
        put(&wv.join("History"));
        let held = fs::OpenOptions::new().read(true).share_mode(7).open(wv.join("Cache").join("index")).unwrap();
        assert!(!clean(&paths).unwrap());
        assert!(wv.join("Cache").join("index").exists() && wv.join("History").exists(), "nothing in it is touched");
        drop(held);
        assert!(clean(&paths).unwrap());
        assert!(!wv.join("Cache").exists() && !wv.join("History").exists());
    }
}
