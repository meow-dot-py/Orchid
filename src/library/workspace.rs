//! Workspace (spec 05 §6): the session's `files/` plus an optional linked
//! folder. Tools write paths as `files/…` (or bare, meaning `files/`) and
//! `@/…` for the linked folder; nothing outside these roots is reachable,
//! including through `..`, symlinks or junctions.

use super::sandbox::files_dir_for;
use super::SessionMeta;
use crate::platform::paths::{strip_verbatim, RuntimePaths};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Rules files looked for at the linked folder's root, in order.
pub const RULES_FILES: &[&str] = &["ORCHID.md", "AGENTS.md", "CLAUDE.md"];
pub const RULES_MAX_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct WsPath {
    /// `files` or `linked`.
    pub root: &'static str,
    pub root_dir: PathBuf,
    /// Path inside the root, `/`-separated (empty = the root itself).
    pub rel: String,
    pub abs: PathBuf,
}

impl WsPath {
    /// How tools and the UI write it: `files/a.txt`, `@/src/main.rs`.
    pub fn display(&self) -> String {
        let prefix = if self.root == "linked" { "@" } else { "files" };
        if self.rel.is_empty() { format!("{prefix}/") } else { format!("{prefix}/{}", self.rel) }
    }
}

fn canon(p: &Path) -> PathBuf {
    strip_verbatim(&fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

pub fn linked_dir(meta: &SessionMeta) -> Option<PathBuf> {
    let lf = meta.workspace.linked_folder.as_deref().filter(|p| !p.is_empty())?;
    let p = PathBuf::from(lf);
    p.is_dir().then(|| canon(&p))
}

/// The linked folder is read-only for tools (`workspace.access: read`).
pub fn linked_read_only(meta: &SessionMeta) -> bool {
    meta.workspace.access == "read"
}

/// Resolve a tool path to a root and a checked absolute path. `allow_root`
/// lets directory listings name the root itself.
pub fn resolve(paths: &RuntimePaths, meta: &SessionMeta, raw: &str, allow_root: bool) -> Result<WsPath, String> {
    if raw.contains('\0') {
        return Err("Invalid path".into());
    }
    // Models sometimes wrap paths in quotes or backticks ("@/shop.py"): drop them.
    let clean = raw.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`').trim().replace('\\', "/");
    let (root, rest, root_dir) = if let Some(rest) = clean.strip_prefix("@/").or_else(|| (clean == "@").then_some("")) {
        let dir = linked_dir(meta).ok_or("No folder is linked to this session (paths starting with @/ need one).")?;
        ("linked", rest.to_string(), dir)
    } else {
        let rest = clean.strip_prefix("files/").or_else(|| (clean == "files").then_some("")).unwrap_or(&clean);
        let dir = canon(&files_dir_for(paths, &meta.id)?);
        ("files", rest.to_string(), dir)
    };
    let first = rest.split('/').next().unwrap_or("");
    if rest.starts_with('/') || first.contains(':') {
        return Err("Drive letters and absolute paths are not allowed: use files/… or @/…".into());
    }
    // `.env::$DATA` is another way to open `.env` (05 §5.1).
    if rest.contains(':') {
        return Err("A path can't hold \":\" after its root: use the file's plain name.".into());
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(&rest).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !rel.pop() {
                    return Err(format!("Path escapes the workspace: {raw:?}"));
                }
            }
            Component::Normal(s) => rel.push(s),
            _ => return Err(format!("Path escapes the workspace: {raw:?}")),
        }
    }
    if rel.as_os_str().is_empty() && !allow_root {
        return Err(format!("Not a file path: {raw:?}"));
    }
    let abs = root_dir.join(&rel);
    // Whatever exists along the way must still resolve inside the root
    // (symlinks and junctions included).
    let mut probe = Some(abs.as_path());
    while let Some(p) = probe {
        if p.exists() {
            if !canon(p).starts_with(&root_dir) {
                return Err(format!("Path escapes the workspace: {raw:?}"));
            }
            break;
        }
        probe = p.parent();
    }
    let rel = rel.to_string_lossy().replace('\\', "/");
    Ok(WsPath { root, root_dir, rel, abs })
}

/// First rules file at the linked folder's root (≤ 16 KB): (name, text).
pub fn rules_file(meta: &SessionMeta) -> Option<(String, String)> {
    let dir = linked_dir(meta)?;
    RULES_FILES.iter().find_map(|name| {
        let p = dir.join(name);
        let len = fs::metadata(&p).ok()?.len();
        if !p.is_file() || len > RULES_MAX_BYTES {
            return None;
        }
        Some((name.to_string(), fs::read_to_string(&p).ok()?))
    })
}

// ---- .gitignore -----------------------------------------------------------

struct Rule {
    re: Regex,
    negate: bool,
    dir_only: bool,
}

/// `.gitignore` rules of one root: the root file plus nested ones, each
/// relative to its own folder. Covers `*`, `**`, `?`, `[...]`, `!`, a
/// trailing `/` (folders only) and a leading or inner `/` (anchored).
#[derive(Default)]
pub struct GitIgnore {
    sets: Vec<(RuleFile, Vec<Rule>)>,
    /// The rules above the root ignore the root itself, or a folder it is in.
    all: bool,
}

/// One `.gitignore`, as read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleFile {
    /// Where the root is inside this file's folder, when the file is above
    /// the root: the repository a linked subfolder belongs to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    above: String,
    /// The file's folder inside the root.
    folder: String,
    text: String,
}

impl RuleFile {
    /// Whether its rules can say anything about `rel`.
    fn reaches(&self, rel: &str) -> bool {
        self.folder.is_empty() || below(rel, &self.folder).is_some()
    }
}

/// Glob (`*`, `**`, `?`, `[...]`) to a regex body, matched on `/` paths.
pub fn glob_to_regex(glob: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '*' if chars.get(i + 1) == Some(&'*') => {
                let slash_after = chars.get(i + 2) == Some(&'/');
                if slash_after {
                    out.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => {
                if let Some(end) = chars[i..].iter().position(|&x| x == ']') {
                    let class: String = chars[i + 1..i + end].iter().collect();
                    let class = class.strip_prefix('!').map(|c| format!("^{c}")).unwrap_or(class);
                    out.push('[');
                    out.push_str(&class.replace('\\', "\\\\"));
                    out.push(']');
                    i += end + 1;
                    continue;
                }
                out.push_str("\\[");
            }
            '\\' if i + 1 < chars.len() => {
                out.push_str(&regex::escape(&chars[i + 1].to_string()));
                i += 2;
                continue;
            }
            _ => out.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    out
}

fn parse_rules(text: &str) -> Vec<Rule> {
    let mut rules = Vec::new();
    // Some editors start the file with a BOM; git skips it.
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negate, pat) = match line.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, line.strip_prefix('\\').unwrap_or(line)),
        };
        let dir_only = pat.ends_with('/');
        let pat = pat.trim_end_matches('/');
        if pat.is_empty() {
            continue;
        }
        let anchored = pat.contains('/');
        let pat = pat.trim_start_matches('/');
        let body = glob_to_regex(pat);
        let re = if anchored { format!("^{body}$") } else { format!("^(?:.*/)?{body}$") };
        // As git does on Windows: `.ENV` is `.env`.
        if let Ok(re) = regex::RegexBuilder::new(&re).case_insensitive(cfg!(windows)).build() {
            rules.push(Rule { re, negate, dir_only });
        }
    }
    rules
}

/// `rel` inside `folder`, whose name Windows takes in any case.
fn below<'a>(rel: &'a str, folder: &str) -> Option<&'a str> {
    let head = rel.get(..folder.len())?;
    let same = if cfg!(windows) { head.to_lowercase() == folder.to_lowercase() } else { head == folder };
    rel[folder.len()..].strip_prefix('/').filter(|_| same)
}

impl GitIgnore {
    /// Load every `.gitignore` under `root` (skipping folders the rules
    /// already exclude, and `.git`).
    pub fn load(root: &Path) -> Self {
        let mut gi = GitIgnore::default();
        gi.load_dir(root, "");
        gi
    }

    /// `load`, plus the rules that reach `root` from the repository it is
    /// inside of: the `.gitignore` files above it and `.git/info/exclude`.
    /// For deciding what must not leave this PC (05 §13).
    fn load_with_repository(root: &Path) -> Self {
        let mut gi = Self::load_above(root);
        gi.load_dir(root, "");
        gi
    }

    /// The repository's rules from above `root` only.
    fn load_above(root: &Path) -> Self {
        let mut gi = GitIgnore::default();
        let top = root.ancestors().find(|d| d.join(".git").exists());
        for dir in top.iter().flat_map(|top| root.ancestors().take_while(move |d| d.starts_with(top))).collect::<Vec<_>>().into_iter().rev() {
            let above = root.strip_prefix(dir).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            if Some(dir) == top {
                if let Ok(text) = fs::read_to_string(dir.join(".git/info/exclude")) {
                    gi.add(RuleFile { above: above.clone(), folder: String::new(), text });
                }
            }
            if !above.is_empty() {
                if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
                    gi.add(RuleFile { above, folder: String::new(), text });
                }
            }
        }
        gi.all = gi.ignores_root();
        gi
    }

    /// Whether a folder on the way down to the root, or the root itself, is
    /// ignored by the files above it. Git never looks inside one of those.
    fn ignores_root(&self) -> bool {
        let depth = self.sets.iter().filter(|(f, _)| !f.above.is_empty()).map(|(f, _)| f.above.split('/').count()).max().unwrap_or(0);
        // `up`: how many folders above the root.
        (0..depth).rev().any(|up| {
            let mut ignored = false;
            for (file, rules) in &self.sets {
                let parts: Vec<&str> = file.above.split('/').filter(|p| !p.is_empty()).collect();
                if parts.len() <= up {
                    continue;
                }
                let folder = parts[..parts.len() - up].join("/");
                for r in rules.iter().filter(|r| r.re.is_match(&folder)) {
                    ignored = !r.negate;
                }
            }
            ignored
        })
    }

    /// What must not leave this PC from a workspace root: the linked folder
    /// with its repository's rules; `files/` with its own only, whatever the
    /// Home happens to sit in.
    pub fn private_in(root: &str, dir: &Path) -> Self {
        if root == "linked" { Self::load_with_repository(dir) } else { Self::load(dir) }
    }

    /// `private_in`, reading only the `.gitignore` files that reach `rel`, so
    /// one path costs no walk of the folder.
    pub fn private_for(root: &str, dir: &Path, rel: &str) -> Self {
        let mut gi = if root == "linked" { Self::load_above(dir) } else { GitIgnore::default() };
        let mut folder = String::new();
        for part in std::iter::once("").chain(rel.split('/').take(rel.split('/').count().saturating_sub(1))) {
            if !part.is_empty() {
                folder = if folder.is_empty() { part.to_string() } else { format!("{folder}/{part}") };
            }
            if let Ok(text) = fs::read_to_string(dir.join(&folder).join(".gitignore")) {
                gi.add(RuleFile { above: String::new(), folder: folder.clone(), text });
            }
        }
        gi
    }

    /// The rule files, to keep and read back with `from_files`.
    pub fn into_files(self) -> Vec<RuleFile> {
        self.sets.into_iter().map(|(f, _)| f).collect()
    }

    pub fn from_files(files: Vec<RuleFile>) -> Self {
        let mut gi = GitIgnore::default();
        files.into_iter().for_each(|f| gi.add(f));
        gi.all = gi.ignores_root();
        gi
    }

    /// `from_files`, keeping only the files whose rules reach `rel`.
    pub fn from_files_for(files: Vec<RuleFile>, rel: &str) -> Self {
        Self::from_files(files.into_iter().filter(|f| f.reaches(rel)).collect())
    }

    fn add(&mut self, file: RuleFile) {
        let rules = parse_rules(&file.text);
        self.sets.push((file, rules));
    }

    fn load_dir(&mut self, root: &Path, rel: &str) {
        let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
        if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
            self.add(RuleFile { above: String::new(), folder: rel.to_string(), text });
        }
        let Ok(rd) = fs::read_dir(&dir) else { return };
        for e in rd.flatten() {
            if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if name == ".git" || self.is_ignored(&child, true) {
                continue;
            }
            self.load_dir(root, &child);
        }
    }

    /// Whether `rel` (`/`-separated, relative to the root) is ignored. A path
    /// inside an ignored folder is ignored too.
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        if self.all || rel.split('/').any(|s| s == ".git") {
            return true;
        }
        // Check each ancestor folder first: git never re-includes a file
        // whose parent folder is excluded.
        let parts: Vec<&str> = rel.split('/').collect();
        for n in 1..parts.len() {
            if self.matches(&parts[..n].join("/"), true) {
                return true;
            }
        }
        self.matches(rel, is_dir)
    }

    /// The outermost ignored folder `rel` is in, or `rel` itself when it is
    /// an ignored folder; `""` when the whole root is ignored.
    pub fn ignored_folder<'a>(&self, rel: &'a str, is_dir: bool) -> Option<&'a str> {
        if self.all {
            return Some("");
        }
        let ends = rel.match_indices('/').map(|(i, _)| i).chain(is_dir.then_some(rel.len()));
        ends.map(|i| &rel[..i]).find(|f| f.rsplit('/').next() == Some(".git") || self.matches(f, true))
    }

    fn matches(&self, rel: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for (file, rules) in &self.sets {
            let full;
            let sub = if !file.above.is_empty() {
                full = format!("{}/{rel}", file.above);
                full.as_str()
            } else if file.folder.is_empty() {
                rel
            } else if let Some(s) = below(rel, &file.folder) {
                s
            } else {
                continue;
            };
            for r in rules {
                if r.dir_only && !is_dir {
                    continue;
                }
                if r.re.is_match(sub) {
                    ignored = !r.negate;
                }
            }
        }
        ignored
    }
}

/// One directory level for the Files panel (06 §2 `tree`): folders first,
/// ignored entries left out.
pub fn list_dir(ws: &WsPath, ignore: &GitIgnore) -> Result<Vec<(String, bool, u64)>, String> {
    let rd = fs::read_dir(&ws.abs).map_err(|e| format!("{}: {e}", ws.display()))?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = if ws.rel.is_empty() { name.clone() } else { format!("{}/{name}", ws.rel) };
        if ignore.is_ignored(&rel, ft.is_dir()) {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        out.push((name, ft.is_dir(), size));
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    Ok(out)
}

/// Files under a root, `.gitignore` applied, as `/` paths; at most `cap`.
pub fn walk_files(root: &Path, ignore: &GitIgnore, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if ignore.is_ignored(&child, ft.is_dir()) {
                continue;
            }
            if ft.is_dir() {
                stack.push((e.path(), child));
            } else {
                out.push(child);
                if out.len() >= cap {
                    return out;
                }
            }
        }
    }
    out
}

/// Fuzzy rank for the `@` picker: the file name starting with the query
/// beats the file name containing it, then the path containing it, then the
/// letters appearing in order. Shorter paths win ties.
pub fn fuzzy_score(path: &str, query: &str) -> Option<u32> {
    let (p, q) = (path.to_lowercase(), query.to_lowercase());
    if q.is_empty() {
        return Some(0);
    }
    let base = p.rsplit('/').next().unwrap_or(&p);
    let short = 99 - p.len().min(99) as u32;
    if base.starts_with(&q) {
        return Some(400 + short);
    }
    if base.contains(&q) {
        return Some(300 + short);
    }
    if p.contains(&q) {
        return Some(200 + short);
    }
    let mut chars = p.chars();
    q.chars().all(|c| chars.any(|x| x == c)).then_some(100 + short)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gi(text: &str) -> GitIgnore {
        GitIgnore::from_files(vec![RuleFile { above: String::new(), folder: String::new(), text: text.to_string() }])
    }

    #[test]
    fn fuzzy_prefers_file_names() {
        let a = fuzzy_score("src/agent/turn.rs", "turn").unwrap();
        let b = fuzzy_score("docs/turnover/readme.md", "turn").unwrap();
        let c = fuzzy_score("src/agent/stream.rs", "sar").unwrap();
        assert!(a > b && b > c, "{a} {b} {c}");
        assert!(fuzzy_score("src/main.rs", "zzz").is_none());
    }

    #[test]
    fn gitignore_basics() {
        let g = gi("target/\n*.log\n!keep.log\n/build\ndocs/**/*.tmp\n# comment\n");
        assert!(g.is_ignored("target", true));
        assert!(g.is_ignored("target/debug/x.exe", false));
        assert!(!g.is_ignored("src/target.rs", false), "dir-only rule");
        assert!(g.is_ignored("a/b/err.log", false));
        assert!(!g.is_ignored("keep.log", false), "negation");
        assert!(g.is_ignored("build", true));
        assert!(!g.is_ignored("src/build", true), "anchored to the root");
        assert!(g.is_ignored("docs/x/y/z.tmp", false));
        assert!(g.is_ignored("docs/z.tmp", false));
        assert!(g.is_ignored(".git/config", false));
    }

    #[test]
    fn nested_gitignore_is_relative_to_its_folder() {
        let g = GitIgnore::from_files(vec![RuleFile { above: String::new(), folder: "web".into(), text: "dist/\n/cache\n".into() }]);
        assert!(g.is_ignored("web/dist/app.js", false));
        assert!(g.is_ignored("web/cache", true));
        assert!(!g.is_ignored("dist/app.js", false));
        assert!(!g.is_ignored("web/src/cache", true));
    }
}
