//! Unpacking a downloaded engine (04-inference §2.5, decision 0039): the
//! release zip (and its runtime companion) into a new folder, every entry kept
//! inside it, never over an existing engine.

use std::fs;
use std::path::{Path, PathBuf};

fn fail(tmp: &Path, msg: String) -> Result<(), String> {
    let _ = fs::remove_dir_all(tmp);
    Err(msg)
}

/// Unpack `zips` into `folder`, which must not exist yet. A single top
/// folder in the zip is flattened so `llama-server` sits at the root. The
/// zips are deleted afterwards.
pub fn engine(zips: &[PathBuf], folder: &Path) -> Result<(), String> {
    if folder.exists() {
        return Err(format!("{} already exists: Orchid never overwrites an engine.", folder.display()));
    }
    let mut tmp = folder.as_os_str().to_os_string();
    tmp.push(".unpacking");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

    for z in zips {
        let file = fs::File::open(z).map_err(|e| e.to_string())?;
        let mut zip = match zip::ZipArchive::new(file) {
            Ok(a) => a,
            Err(e) => return fail(&tmp, format!("{}: not a readable zip ({e})", z.display())),
        };
        for i in 0..zip.len() {
            let mut entry = match zip.by_index(i) {
                Ok(e) => e,
                Err(e) => return fail(&tmp, format!("{}: {e}", z.display())),
            };
            // `enclosed_name` refuses `..`, absolute paths and drive letters.
            let Some(rel) = entry.enclosed_name() else {
                return fail(&tmp, format!("{}: an entry ({}) would land outside the engine folder", z.display(), entry.name()));
            };
            let out = tmp.join(rel);
            if entry.is_dir() {
                fs::create_dir_all(&out).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(p) = out.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut w = fs::File::create(&out).map_err(|e| e.to_string())?;
            if let Err(e) = std::io::copy(&mut entry, &mut w) {
                return fail(&tmp, format!("{}: {e}", out.display()));
            }
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode));
            }
        }
    }

    // The root holding llama-server: the folder itself, or its only subfolder
    // (or the `bin/` many release zips use).
    let exe = crate::inference::engines::exe_name();
    let root = find_root(&tmp, exe);
    let Some(root) = root else {
        return fail(&tmp, format!("The download holds no {exe}."));
    };
    if let Err(e) = fs::rename(&root, folder) {
        return fail(&tmp, format!("{}: {e}", folder.display()));
    }
    let _ = fs::remove_dir_all(&tmp);
    for z in zips {
        let _ = fs::remove_file(z);
    }
    Ok(())
}

fn find_root(dir: &Path, exe: &str) -> Option<PathBuf> {
    if dir.join(exe).is_file() {
        return Some(dir.to_path_buf());
    }
    // The one subfolder holding the server (a zip with a top folder).
    let subs: Vec<PathBuf> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.join(exe).is_file()).collect();
    let [main] = &subs[..] else { return None };
    // A companion zip (CUDA runtime) unpacked beside it: its files join it.
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_file() {
            fs::rename(&p, main.join(e.file_name())).ok()?;
        }
    }
    Some(main.clone())
}
