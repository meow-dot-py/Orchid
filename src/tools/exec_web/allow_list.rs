//! Always-allowed commands (05-agent §5, decision 0046): which `run_command`
//! calls run without asking while `shell` is `ask`. Every rule is data in
//! `command-flags.json`; a Profile copy missing a key takes the shipped one.

use super::exec::flags_for;
use crate::platform::paths::RuntimePaths;
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::fs;

/// `folder` value for an entry that applies everywhere.
pub const EVERYWHERE: &str = "*";

/// One entry of `always_allowed_commands`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AllowedCommand {
    pub command: String,
    /// A linked folder's path, `"*"` (everywhere) or `""` (chats without a
    /// linked folder).
    #[serde(default = "everywhere")]
    pub folder: String,
    /// Also when the command is to go on in the background (05 §20.2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
}

fn everywhere() -> String {
    EVERYWHERE.to_string()
}

/// Reads the list leniently: a plain string is an entry for everywhere, and
/// anything that isn't an entry is skipped rather than breaking the config.
pub fn de_allowed<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AllowedCommand>, D::Error> {
    let items = Vec::<Value>::deserialize(d)?;
    Ok(items
        .into_iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(AllowedCommand { command: s, folder: everywhere(), background: false }),
            // A missing or null folder means everywhere.
            Value::Object(o) => o.get("command").and_then(|c| c.as_str()).map(|c| AllowedCommand {
                command: c.to_string(),
                folder: o.get("folder").and_then(|f| f.as_str()).map(str::to_string).unwrap_or_else(everywhere),
                background: o.get("background").and_then(Value::as_bool).unwrap_or(false),
            }),
            _ => None,
        })
        .collect())
}

/// The rules, each key from the Profile copy if it has it, else shipped.
pub struct Rules {
    plain: Option<Regex>,
    blockers: Vec<Regex>,
    blocked_options: Vec<String>,
    exact_options: Vec<String>,
    interpreters: Vec<Regex>,
    extensions: Vec<String>,
    runners: Vec<Vec<String>>,
    needs_subcommand: Vec<String>,
    pub suggestions: Vec<String>,
}

fn doc_key(paths: Option<&RuntimePaths>, key: &str) -> Value {
    let parse = |t: String| serde_json::from_str::<Value>(&t).ok().and_then(|d| d.get(key).cloned());
    paths
        .and_then(|p| fs::read_to_string(p.profile_dir().join("command-flags.json")).ok())
        .and_then(parse)
        .or_else(|| parse(crate::profile::defaults::text("command-flags.json")))
        .unwrap_or(Value::Null)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str()).map(|s| s.to_ascii_lowercase()).collect()).unwrap_or_default()
}

/// A blocker regex: case-insensitive unless it starts with `(?-i)`.
fn ci_regex(p: &str) -> Option<Regex> {
    if p.starts_with("(?-i)") {
        Regex::new(p).ok()
    } else {
        Regex::new(&format!("(?i){p}")).ok()
    }
}

pub fn rules(paths: Option<&RuntimePaths>) -> Rules {
    let plain = doc_key(paths, "plain").as_str().filter(|s| !s.is_empty()).and_then(|s| Regex::new(s).ok());
    let regexes = |key: &str| -> Vec<Regex> {
        doc_key(paths, key).as_array().map(|a| a.iter().filter_map(|s| s.as_str()).filter_map(ci_regex).collect()).unwrap_or_default()
    };
    let mut blockers = regexes("always_allow_blockers");
    if !cfg!(windows) {
        blockers.extend(regexes("always_allow_blockers_unix"));
    }
    Rules {
        plain,
        blockers,
        blocked_options: strings(&doc_key(paths, "always_allow_blocked_options")),
        exact_options: strings(&doc_key(paths, "always_allow_exact_options")),
        // Patterns as written (not lowercased: `\S` must stay `\S`), matched
        // without case against the lowercased program name.
        interpreters: doc_key(paths, "interpreters")
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str()).filter_map(|p| Regex::new(&format!("(?i)^(?:{p})$")).ok()).collect())
            .unwrap_or_default(),
        extensions: strings(&doc_key(paths, "program_extensions")),
        runners: strings(&doc_key(paths, "runners")).iter().map(|r| words(r).iter().map(|w| w.to_string()).collect()).collect(),
        needs_subcommand: strings(&doc_key(paths, "needs_subcommand")),
        suggestions: doc_key(paths, "suggestions")
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str()).map(str::to_string).collect())
            .unwrap_or_default(),
    }
}

/// Words split on ASCII spaces and tabs only (anything else isn't plain).
fn words(s: &str) -> Vec<&str> {
    s.split([' ', '\t']).filter(|w| !w.is_empty()).collect()
}

impl Rules {
    /// A program word as the shell would find it: no folder, no extension.
    fn program(&self, w: &str) -> String {
        let base = w.rsplit(['\\', '/']).next().unwrap_or(w).to_ascii_lowercase();
        for ext in &self.extensions {
            if let Some(stem) = base.strip_suffix(ext.as_str()) {
                return stem.to_string();
            }
        }
        base
    }

    fn is_interpreter(&self, program: &str) -> bool {
        self.interpreters.iter().any(|re| re.is_match(program))
    }

    /// The first character `text` may not hold, if any. No `plain` rule
    /// means nothing is plain (always ask).
    fn not_plain(&self, text: &str) -> Option<char> {
        let Some(re) = &self.plain else {
            return text.chars().next().or(Some(' '));
        };
        if re.is_match(text) {
            return None;
        }
        text.chars().find(|c| !re.is_match(&c.to_string())).or(Some(' '))
    }

    /// A blocked regex match, or an option that abbreviates or extends a
    /// blocked one: `--out=x` is git's `--output`, and Go reads `-exec` like
    /// `--exec` (single-dash names of two letters or more).
    fn blocker(&self, text: &str) -> Option<String> {
        if let Some(m) = self.blockers.iter().find_map(|re| re.find(text)) {
            return Some(m.as_str().trim().to_string());
        }
        words(text).into_iter().find(|w| {
            let (name, min) = match w.strip_prefix("--") {
                Some(n) => (n, 1),
                None => match w.strip_prefix('-') {
                    Some(n) => (n, 2),
                    None => return false,
                },
            };
            let name = name.split('=').next().unwrap_or("").to_ascii_lowercase();
            name.len() >= min
                && !self.exact_options.contains(&name)
                && self.blocked_options.iter().any(|o| match o.strip_prefix('-') {
                    // A program without abbreviations (Go): whole or extended only.
                    Some(whole) => name.starts_with(whole),
                    None => o.starts_with(&name) || name.starts_with(o.as_str()),
                })
        }).map(str::to_string)
    }

    /// Why `entry` can't be on the list, if it can't.
    pub fn entry_problem(&self, paths: Option<&RuntimePaths>, entry: &str) -> Option<String> {
        let w = words(entry);
        if w.is_empty() {
            return Some("The entry is empty.".into());
        }
        if let Some(c) = self.not_plain(entry) {
            return Some(format!("It holds `{}`, which commands on the list can't contain.", c.escape_default()));
        }
        if let Some(f) = flags_for(paths, entry).first() {
            return Some(format!("It matches the flag \u{201c}{}\u{201d}, which always asks.", f.label));
        }
        if let Some(b) = self.blocker(entry) {
            return Some(format!("`{b}` always asks: it can write files, run programs or reach outside the workspace."));
        }
        let first = self.program(w[0]);
        let module_form = w.len() == 3 && w[1] == "-m" && !w[2].starts_with(['-', '/']);
        if self.is_interpreter(&first) && !module_form {
            return Some(format!("`{}` would allow anything after it. `{} -m <module>` is fine.", w[0], w[0]));
        }
        if w.len() > 1 && w[1].starts_with(['-', '/']) && !module_form {
            return Some(format!("Its second word `{}` is an option; list the command without it.", w[1]));
        }
        let lower: Vec<String> = w.iter().map(|s| s.to_ascii_lowercase()).collect();
        let mut lower_prog = lower.clone();
        lower_prog[0] = first.clone();
        if let Some(r) = self.runners.iter().find(|r| lower_prog.len() >= r.len() && lower_prog[..r.len()] == r[..]) {
            return Some(format!("`{}` runs any script, so it can't be always allowed.", r.join(" ")));
        }
        if w.len() == 1 && self.needs_subcommand.contains(&first) {
            return Some(format!("`{}` alone would allow every {} command; add the subcommand (like `{} status`).", w[0], w[0], w[0]));
        }
        None
    }

    /// A command that could run from the list at all: plain characters, no
    /// blocker, no flag.
    fn command_ok(&self, paths: Option<&RuntimePaths>, command: &str) -> bool {
        self.not_plain(command).is_none() && self.blocker(command).is_none() && flags_for(paths, command).is_empty()
    }

    /// The entry the card's box starts with, or None when the command's
    /// start can't be listed (05 §5).
    pub fn suggest_entry(&self, paths: Option<&RuntimePaths>, command: &str) -> Option<String> {
        if !self.command_ok(paths, command) {
            return None;
        }
        let w = words(command);
        let first = self.program(w.first()?);
        let take = if self.is_interpreter(&first) && w.get(1) == Some(&"-m") && w.len() >= 3 {
            3
        } else if self.needs_subcommand.contains(&first) {
            2
        } else {
            1
        };
        if w.len() < take {
            return None;
        }
        let entry = w[..take].join(" ");
        self.entry_problem(paths, &entry).is_none().then_some(entry)
    }
}

/// Does `command` start with `entry`'s words (ASCII case-insensitive)?
pub fn starts_with_entry(command: &str, entry: &str) -> bool {
    let (c, e) = (words(command), words(entry));
    !e.is_empty() && c.len() >= e.len() && c.iter().zip(&e).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// A folder path as compared: `/` as `\`, no trailing separator, and on
/// Windows without case.
pub fn norm_folder(p: &str) -> String {
    let s = p.replace('/', "\\");
    let s = s.trim_end_matches('\\');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// Does an entry for `entry_folder` apply in a chat whose folder is
/// `chat_folder` (`""` without a linked folder)?
pub fn folder_applies(entry_folder: &str, chat_folder: &str) -> bool {
    entry_folder == EVERYWHERE || norm_folder(entry_folder) == norm_folder(chat_folder)
}

/// A chat's folder as entries name it: its linked folder, else `""`.
pub fn chat_folder(paths: &RuntimePaths, session_id: &str) -> String {
    crate::library::get_meta(paths, session_id).map(|m| folder_of(&m)).unwrap_or_default()
}

pub fn folder_of(meta: &crate::library::schema::SessionMeta) -> String {
    match crate::library::workspace::linked_dir(meta) {
        Some(p) => p.display().to_string(),
        None => meta.workspace.linked_folder.clone().unwrap_or_default(),
    }
}

/// The linked folders of existing chats, for the Settings picker.
pub fn known_folders(paths: &RuntimePaths) -> Vec<String> {
    let mut seen = std::collections::BTreeMap::new();
    for (_, m) in crate::library::scan(paths) {
        let f = folder_of(&m);
        if !f.is_empty() {
            seen.entry(norm_folder(&f)).or_insert(f);
        }
    }
    seen.into_values().collect()
}

/// The list entry that lets `command` run without asking in a chat whose
/// folder is `chat_folder`, if any. Entries that break the rules are skipped,
/// and for a background start those that don't say they cover one.
pub fn allowed_by(paths: Option<&RuntimePaths>, list: &[AllowedCommand], chat_folder: &str, command: &str, background: bool) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let r = rules(paths);
    if !r.command_ok(paths, command) {
        return None;
    }
    list.iter()
        .filter(|e| folder_applies(&e.folder, chat_folder) && (e.background || !background))
        .filter(|e| r.entry_problem(paths, &e.command).is_none())
        .find(|e| starts_with_entry(command, &e.command))
        .map(|e| e.command.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(c: &str, f: &str) -> AllowedCommand {
        AllowedCommand { command: c.into(), folder: f.into(), background: false }
    }

    #[test]
    fn matching_words_and_case() {
        assert!(starts_with_entry("git status -s", "git status"));
        assert!(starts_with_entry("GIT   Status", "git status"));
        assert!(!starts_with_entry("git statuses", "git status"));
        assert!(!starts_with_entry("git stash", "git status"));
    }

    #[test]
    fn still_asks_after_an_allowed_start() {
        let list = [entry("git status", "*"), entry("git log", "*")];
        assert_eq!(allowed_by(None, &list, "", "git status -s", false).as_deref(), Some("git status"));
        for c in [
            "git status; rm x",
            "git status | more",
            "git status && echo x",
            "git status > out.txt",
            "git status\necho x",
            "git status\recho x",
            "git status `echo x`",
            "git status $(echo x)",
            "git status $env:APPDATA",
            "git status (Set-Content x y)",
            "git status {x}",
            "git status @(1)",
            "git status\u{a0}-s",
            "git status \u{2013}s",
            "git log --output=x",
            "git log -c a=b",
            "git log -C ..",
            "git log --no-index a b",
            "git log C:\\Users\\x",
            "git log \\\\server\\x",
            "git log ~/x",
            "git log /etc/passwd",
            "git log ..\\x",
            "git log ..",
            "git log -1 \"--output=x\"",
            "git log -1 '--output=x'",
            "git log --out'put'=x",
            "git log -\"\"-output=x",
            "git log --out=x",
            "git log --outp=x",
            "git diff --stat \\Users\\x\\secret.txt out.txt",
            "git diff \\/server/share",
            "git diff --stat --% %TEMP%\\secret.txt out.txt",
            "git log env:SECRET",
            "git log variable:x",
            "pytest --basetemp=src",
            "pytest --basete=src",
            "pytest --junitxml=src/app.py",
            "pytest --junit-xml=x",
            "cargo test --config=x",
            "git log -1 ,--output=.git/hooks/post-commit",
            "git diff --stat ,\\Users\\x\\secret.txt in.txt",
            "git diff --stat ,C:\\x\\secret.txt in.txt",
            "pytest --log-file=src/app.py",
            "pytest --debug=src/app.py",
            "pytest -olog_file=src/app.py",
            "pytest --pastebin=all",
            "cargo test -- --logfile=src/main.rs",
            "cargo test -Zunstable-options",
            "npm test --script-shell=calc",
        ] {
            assert_eq!(allowed_by(None, &list, "", c, false), None, "{c:?} should ask");
        }
        assert_eq!(allowed_by(None, &list, "", "git log -1 --format=%h:%s HEAD~1", false).as_deref(), Some("git log"));
        let py = [entry("pytest", "*")];
        assert!(allowed_by(None, &py, "", "pytest --cov=src -q", false).is_some(), "pytest --cov should run");
        for ok in ["git log --oneline -5", "git log -- src/main.rs", "git log main..HEAD", "git status --short", "git log -p -1", "git log -1 --stat"] {
            assert!(allowed_by(None, &list, "", ok, false).is_some(), "{ok:?} should run");
        }
        // sh reads `\` and `*` itself, so off Windows they ask.
        assert_eq!(allowed_by(None, &list, "", "git log --stat src\\x.rs", false).is_some(), cfg!(windows));
        assert_eq!(allowed_by(None, &list, "", "git log *.rs", false).is_some(), cfg!(windows));
    }

    #[test]
    fn single_dash_long_options() {
        let list = [entry("go test", "*"), entry("cargo test", "*")];
        for c in ["go test -exec=calc", "go test -toolexec=calc", "go test -exec calc", "go test -coverprofile=src/main.go", "go test -trace=x", "go test -memprofile=x"] {
            assert_eq!(allowed_by(None, &list, "", c, false), None, "{c:?} should ask");
        }
        for c in ["go test -v ./...", "go test -cover -race", "go test -tr", "cargo test --release", "cargo test -q"] {
            assert!(allowed_by(None, &list, "", c, false).is_some(), "{c:?} should run");
        }
    }

    #[test]
    fn flags_win() {
        let list = [entry("git clone", "*")];
        assert_eq!(allowed_by(None, &list, "", "git clone https://example.com/x", false), None);
    }

    #[test]
    fn folders() {
        let list = [entry("git status", "C:/Repos/A")];
        assert!(allowed_by(None, &list, "c:\\repos\\a\\", "git status", false).is_some() == cfg!(windows));
        assert_eq!(allowed_by(None, &list, "C:/Repos/B", "git status", false), None);
        assert_eq!(allowed_by(None, &list, "", "git status", false), None);
        let none = [entry("git status", "")];
        assert!(allowed_by(None, &none, "", "git status", false).is_some());
        assert_eq!(allowed_by(None, &none, "C:/Repos/A", "git status", false), None);
        let all = [entry("git status", "*")];
        assert!(allowed_by(None, &all, "C:/Repos/B", "git status", false).is_some());
        assert!(allowed_by(None, &all, "", "git status", false).is_some());
    }

    #[test]
    fn refused_entries() {
        let r = rules(None);
        for e in [
            "winget install", "curl", "git status; rm", "python", "python -c", "pwsh", "powershell -NoProfile", "node -e",
            "cmd /c", "git", "git -C", "git -c", "npm run", "uv run", "python.exe -c", "C:\\Python\\python.exe", ". ./x.ps1",
            "iex", "git status (x)", "", "python3.12", "python3.12 -c", "pythonw3.11", "nodejs", "pwsh-preview", "busybox",
            "npm run-script", "npm rum", "npm create", "cargo r", "bun x", "Python3.EXE -c", "py.exe -c", "ipython", "Rscript", "julia",
            "yarn node",
        ] {
            assert!(r.entry_problem(None, e).is_some(), "{e:?} should be refused");
        }
        for e in ["python -m pytest", "git status", "cargo test", "pytest", "npm test", "git log", "cargo check"] {
            assert_eq!(r.entry_problem(None, e), None, "{e:?} should be accepted");
        }
    }

    #[test]
    fn bad_entries_in_the_file_are_skipped() {
        let list = [entry("python", "*"), entry("git", "*")];
        assert_eq!(allowed_by(None, &list, "", "python -c print(1)", false), None);
        assert_eq!(allowed_by(None, &list, "", "git push", false), None);
    }

    #[test]
    fn the_box() {
        let r = rules(None);
        let s = |c: &str| r.suggest_entry(None, c);
        assert_eq!(s("git status -s").as_deref(), Some("git status"));
        assert_eq!(s("cargo test --release").as_deref(), Some("cargo test"));
        assert_eq!(s("python -m pytest -q").as_deref(), Some("python -m pytest"));
        assert_eq!(s("pytest tests/x.py").as_deref(), Some("pytest"));
        assert_eq!(s("npm run test"), None);
        assert_eq!(s("git -C sub status"), None);
        assert_eq!(s("git status; echo x"), None);
        assert_eq!(s("python -c print(1)"), None);
        assert_eq!(s("curl https://x"), None);
    }

    #[test]
    fn lenient_list() {
        #[derive(Deserialize)]
        struct W {
            #[serde(deserialize_with = "de_allowed")]
            l: Vec<AllowedCommand>,
        }
        let w: W = serde_json::from_str(r#"{"l": ["git status", {"command": "cargo test", "folder": "C:/a"}, 5, {"x": 1}, {"command": "pytest"}, {"command": "npm test", "folder": null}]}"#).unwrap();
        assert_eq!(w.l, vec![entry("git status", "*"), entry("cargo test", "C:/a"), entry("pytest", "*"), entry("npm test", "*")]);
    }
}
