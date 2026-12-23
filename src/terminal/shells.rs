//! The shells a terminal can start (spec 05 §21): the ones of
//! `defaults/terminal.json` that are on this PC, or a program of the user's.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// `terminal.shell`, and what **+** asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Choice {
    /// `auto`, or the id of a shell found.
    Id(String),
    Program {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

impl Default for Choice {
    fn default() -> Self {
        Self::Id("auto".into())
    }
}

/// A file next to a program that is on the PATH.
#[derive(Deserialize)]
struct Beside {
    program: String,
    path: String,
}

#[derive(Deserialize)]
struct Known {
    id: String,
    name: String,
    os: String,
    paths: Vec<String>,
    beside: Option<Beside>,
    needs: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    /// Put in the place of `{private}` where nothing may be written down.
    private: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    private_env: Option<BTreeMap<String, String>>,
    /// Its start-up files may undo that, as macOS' do for zsh and a user's
    /// own can for bash, or it doesn't know it, as fish.
    #[serde(default)]
    may_still_write: bool,
}

#[derive(Deserialize)]
struct File {
    shells: Vec<Known>,
}

static KNOWN: LazyLock<Vec<Known>> = LazyLock::new(|| {
    let file: File = serde_json::from_str(&crate::profile::defaults::text("terminal.json")).expect("the shipped terminal.json");
    file.shells.into_iter().filter(|k| k.os == std::env::consts::FAMILY).collect()
});

#[derive(Debug, Clone, Serialize)]
pub struct Shell {
    pub id: String,
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// A shell as it is started for one chat.
pub struct Start {
    pub name: String,
    /// What starts the same one again.
    pub choice: Choice,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, OsString)>,
    /// It keeps no history of its own, as far as Orchid knows how to say so.
    pub traceless: bool,
}

/// `%NAME%` from the environment. `None` if one isn't set.
fn expanded(path: &str) -> Option<String> {
    let mut out = String::new();
    for (i, part) in path.split('%').enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        } else {
            out.push_str(std::env::var(part).ok().filter(|v| !v.is_empty())?.as_str());
        }
    }
    Some(out)
}

/// A program by its full path, or by its name on the PATH. Never one that is
/// just in the folder at hand.
fn program(path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf()).or_else(|| p.symlink_metadata().is_ok_and(|m| !m.is_dir()).then(|| p.to_path_buf()));
    }
    if p.components().count() != 1 {
        return None;
    }
    let dirs = std::env::var_os("PATH")?;
    let ends = if cfg!(windows) && p.extension().is_none() { &[".exe", ".com"][..] } else { &[""][..] };
    std::env::split_paths(&dirs)
        .filter(|d| d.is_absolute())
        .flat_map(|d| ends.iter().map(move |e| d.join(format!("{path}{e}"))))
        // The Store's are links that can't be opened as files.
        .find(|f| f.symlink_metadata().is_ok_and(|m| !m.is_dir()))
}

/// `wsl.exe` is there on every Windows 11, also with nothing to run in it.
#[cfg(windows)]
fn has_wsl_distribution() -> bool {
    use windows::core::{w, PWSTR};
    use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ};
    let mut key = HKEY::default();
    // SAFETY: the key is ours and closed here; `name` is as long as `len` says.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss"), 0, KEY_READ, &mut key).is_err() {
            return false;
        }
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let found = RegEnumKeyExW(key, 0, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None).is_ok();
        let _ = RegCloseKey(key);
        found
    }
}

#[cfg(not(windows))]
fn has_wsl_distribution() -> bool {
    false
}

fn place_of(k: &Known) -> Option<PathBuf> {
    if k.needs.as_deref() == Some("wsl_distribution") && !has_wsl_distribution() {
        return None;
    }
    let beside = || {
        let b = k.beside.as_ref()?;
        program(program(&b.program)?.parent()?.join(&b.path).canonicalize().ok().map(|p| crate::platform::paths::strip_verbatim(&p))?.to_str()?)
    };
    k.paths.iter().filter_map(|p| program(&expanded(p)?)).next().or_else(beside)
}

/// What is on this PC, the one *Automatic* takes first.
pub fn found() -> Vec<Shell> {
    KNOWN.iter().filter_map(|k| Some(Shell { id: k.id.clone(), name: k.name.clone(), command: place_of(k)?, args: k.args.clone() })).collect()
}

/// How to start `choice` in `folder`. `private`: it should write down nothing
/// of what is typed.
pub fn start(choice: &Choice, folder: &Path, private: bool) -> Result<Start, String> {
    let id = match choice {
        Choice::Program { command, args } => {
            let program = program(command.trim()).ok_or_else(|| format!("The program \"{command}\" wasn't found. Check it in Settings → Terminal."))?;
            let name = program.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return Ok(Start { name, choice: choice.clone(), program, args: args.clone(), env: Vec::new(), traceless: !private });
        }
        Choice::Id(id) => id,
    };
    let auto = id == "auto";
    let (k, program) = KNOWN
        .iter()
        .filter(|k| auto || k.id == *id)
        .find_map(|k| Some((k, place_of(k)?)))
        .ok_or_else(|| if auto { "No shell was found on this PC. Choose a program in Settings → Terminal.".to_string() } else { format!("The shell \"{id}\" isn't on this PC. Choose another in Settings → Terminal.") })?;
    // Only PowerShell's arguments name it, in single quotes.
    let place = crate::tools::exec_web::in_single_quotes(&folder.to_string_lossy());
    let mut env: BTreeMap<&str, &str> = k.env.iter().map(|(k, v)| (&**k, &**v)).collect();
    if private {
        env.extend(k.private_env.iter().flatten().map(|(k, v)| (&**k, &**v)));
    }
    Ok(Start {
        name: k.name.clone(),
        choice: Choice::Id(k.id.clone()),
        program,
        args: k.args.iter().map(|a| a.replace("{private}", k.private.as_deref().filter(|_| private).unwrap_or("")).replace("{folder}", &place)).collect(),
        env: env.into_iter().map(|(k, v)| (k.to_string(), v.into())).collect(),
        traceless: !private || !k.may_still_write && (k.private.is_some() || k.private_env.is_some()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_is_found_by_its_path_or_on_the_path_only() {
        let all = found();
        assert!(!all.is_empty() && all.iter().all(|s| s.command.is_absolute()), "{all:?}");
        assert!(start(&Choice::default(), Path::new("."), false).is_ok());
        assert!(start(&Choice::Id("nope".into()), Path::new("."), false).is_err());
        for bad in ["./here", "sub/here.exe", "", "surely-not-a-program"] {
            assert!(program(bad).is_none(), "{bad}");
        }
        assert_eq!(expanded("%SURELY_NOT_SET%\\x"), None);
    }

    #[test]
    fn only_what_is_sure_is_called_traceless() {
        for s in found() {
            let private = start(&Choice::Id(s.id.clone()), Path::new("."), true).unwrap();
            assert_eq!(private.traceless, matches!(&*s.id, "pwsh" | "powershell" | "cmd" | "sh"), "{}", s.id);
            assert!(start(&Choice::Id(s.id), Path::new("."), false).unwrap().traceless);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_with_a_quote_stays_one_word() {
        // PowerShell ends a string at the curly ones too.
        let s = start(&Choice::Id("powershell".into()), Path::new(r"C:\it's [what’s] ‘here‛ ‚"), true).unwrap();
        assert_eq!(s.args.last().unwrap(), r"Set-Location -LiteralPath 'C:\it''s [what’’s] ‘‘here‛‛ ‚‚'; Set-PSReadLineOption -HistorySaveStyle SaveNothing");
        assert!(s.traceless && !start(&Choice::Program { command: "cmd".into(), args: vec![] }, Path::new("."), true).unwrap().traceless);
    }
}
