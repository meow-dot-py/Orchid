use crate::library::workspace::{self, linked_read_only, GitIgnore, WsPath};
use crate::library::{get_meta, list_files as session_list_files, SessionMeta};
use crate::profile::config::load_config;
use crate::platform::paths::RuntimePaths;
use calamine::{open_workbook_auto, Reader};
use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;
use regex::Regex;
use serde_json::{json, Value};
use similar::TextDiff;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use zip::ZipArchive;

fn meta_of(paths: &RuntimePaths, session_id: &str) -> Result<SessionMeta, String> {
    get_meta(paths, session_id).map_err(|e| e.to_string())
}

/// Resolve a tool path in the session's workspace (spec 05 §6).
fn ws(paths: &RuntimePaths, session_id: &str, raw: &str) -> Result<(SessionMeta, WsPath), String> {
    let meta = meta_of(paths, session_id)?;
    let w = workspace::resolve(paths, &meta, raw, false)?;
    // `@/files/…` usually means the session folder, not a files/ folder
    // inside the linked one (seen live with Qwen3.5 9B).
    if w.root == "linked" && (w.rel == "files" || w.rel.starts_with("files/")) && !w.root_dir.join("files").exists() {
        return Err(format!(
            "{} is inside the linked folder, which has no files/ folder. Session files are written files/… (without @/).",
            w.display()
        ));
    }
    Ok((meta, w))
}

/// "File not found", naming the same path in the other root when it exists
/// there (models drop or add the @/ prefix; live test, 2026-12-10).
fn not_found(meta: &SessionMeta, w: &WsPath) -> String {
    if w.root == "files" && !w.rel.is_empty() {
        if let Some(dir) = workspace::linked_dir(meta) {
            if dir.join(&w.rel).is_file() {
                return format!("File not found: {}. There is @/{} in the linked folder: use that path.", w.display(), w.rel);
            }
        }
    }
    format!("File not found: {}", w.display())
}

/// A file error for the model: "open in another program" said plainly
/// (tell the user, or retry later), anything else as `what path: error`.
fn busy_or(e: &std::io::Error, shown: &str, what: &str) -> String {
    if crate::platform::in_use::is_in_use(e) {
        format!("{} Tell the user, or try again later.", crate::platform::in_use::message(shown))
    } else {
        format!("{what} {shown}: {e}")
    }
}

/// Refuse writes into a read-only linked folder.
fn check_writable(meta: &SessionMeta, w: &WsPath) -> Result<(), String> {
    if w.root == "linked" && linked_read_only(meta) {
        return Err(format!("{} is in the linked folder, which is read-only for this session.", w.display()));
    }
    Ok(())
}

/// Walk from `start` (a path inside the root), down to `max_depth` folder
/// levels below it, keeping files that pass `keep`. The cap counts kept files
/// only, so a filter can never be starved by files it would drop.
fn walk_filtered(
    root_dir: &Path,
    ignore: &GitIgnore,
    cap: usize,
    start: &str,
    max_depth: Option<usize>,
    keep: &dyn Fn(&str) -> bool,
) -> Vec<(String, std::path::PathBuf, u64)> {
    let mut out = Vec::new();
    let start = start.trim_matches('/');
    let base = if start.is_empty() { root_dir.to_path_buf() } else { root_dir.join(start) };
    let base_depth = if start.is_empty() { 0 } else { start.split('/').count() };
    let mut stack = vec![(base, start.to_string())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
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
                let depth = child.split('/').count() - base_depth;
                if max_depth.is_none_or(|m| depth <= m) {
                    stack.push((e.path(), child));
                }
            } else if keep(&child) {
                out.push((child, e.path(), e.metadata().map(|m| m.len()).unwrap_or(0)));
                if out.len() >= cap {
                    out.sort_by(|a, b| a.0.cmp(&b.0));
                    return out;
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Roots of the session as (prefix, dir, ignore rules).
fn roots(paths: &RuntimePaths, meta: &SessionMeta) -> Vec<(&'static str, std::path::PathBuf, GitIgnore)> {
    let mut v = Vec::new();
    if let Ok(w) = workspace::resolve(paths, meta, "files/", true) {
        v.push(("files", w.root_dir, GitIgnore::default()));
    }
    if let Some(dir) = workspace::linked_dir(meta) {
        let gi = GitIgnore::load(&dir);
        v.push(("@", dir, gi));
    }
    v
}

const LIST_CAP: usize = 400;

/// The `path` argument of list/search as a folder under the root: models
/// write the root itself many ways ("@", "files", ".", "@/./src", quoted).
fn norm_start(path: Option<&str>) -> String {
    let mut s = path.unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'' || c == '`').trim().replace('\\', "/");
    for root in ["@/", "files/"] {
        if let Some(rest) = s.strip_prefix(root) {
            s = rest.to_string();
            break;
        }
    }
    if s == "@" || s == "files" {
        s.clear();
    }
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    parts.join("/")
}

/// `start` as it is on disk: a link inside the root (or another way to
/// write a folder) is followed first, so the rules see the real place, and
/// one that leads out of the root is refused.
fn real_start(root_dir: &Path, start: &str) -> Result<String, String> {
    let Ok(real) = fs::canonicalize(root_dir.join(start)) else {
        // Not there: nothing to walk. A drive letter must not get that far.
        return if start.contains(':') { Err(format!("Path escapes the workspace: {start:?}")) } else { Ok(start.to_string()) };
    };
    let real = crate::platform::paths::strip_verbatim(&real);
    real.strip_prefix(root_dir).map(crate::platform::paths::to_slash_string).map_err(|_| format!("Path escapes the workspace: {start:?}"))
}

/// Names of git-ignored entries directly in `start` (at most 20).
fn ignored_here(root_dir: &std::path::Path, gi: &GitIgnore, start: &str) -> Vec<String> {
    let base = if start.is_empty() { root_dir.to_path_buf() } else { root_dir.join(start) };
    let Ok(rd) = fs::read_dir(&base) else { return Vec::new() };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let is_dir = e.file_type().ok()?.is_dir();
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if start.is_empty() { name.clone() } else { format!("{start}/{name}") };
            (name != ".git" && gi.is_ignored(&rel, is_dir)).then(|| if is_dir { format!("{name}/") } else { name })
        })
        .collect();
    names.sort();
    names.truncate(20);
    names
}

pub fn run_list_files(
    paths: &RuntimePaths,
    session_id: &str,
    root: Option<&str>,
    glob: Option<&str>,
    path: Option<&str>,
    max_depth: Option<usize>,
) -> Result<Value, String> {
    let meta = meta_of(paths, session_id)?;
    let glob_re = match glob.filter(|g| !g.trim().is_empty()) {
        Some(g) => Some(Regex::new(&format!("^(?:.*/)?{}$", workspace::glob_to_regex(g.trim()))).map_err(|e| format!("Bad glob: {e}"))?),
        None => None,
    };
    let want = |prefix: &str| match root {
        Some(r) if r.starts_with('@') || r == "linked" => prefix == "@",
        Some(r) if r.starts_with("files") => prefix == "files",
        _ => true,
    };
    let mut sections = Vec::new();
    for (prefix, dir, gi) in roots(paths, &meta).into_iter().filter(|(p, _, _)| want(p)) {
        let start = norm_start(path);
        let start = start.as_str();
        if start.split('/').any(|p| p == "..") {
            return Err("path can't go above the root".into());
        }
        let start = real_start(&dir, start)?;
        let start = start.as_str();
        if prefix == "files" && glob_re.is_none() && start.is_empty() && max_depth.is_none() {
            // files/ keeps its mention tiers (inline / pointer / image).
            let files = session_list_files(paths, session_id)?;
            let lines: Vec<String> = files
                .into_iter()
                .map(|f| {
                    let meta = f.lines.map(|ln| format!("{ln} lines")).unwrap_or_else(|| format!("{} bytes", f.size));
                    format!("- files/{} ({meta}, tier={})", f.name, f.tier)
                })
                .collect();
            sections.push(if lines.is_empty() { "files/ is empty.".to_string() } else { format!("files/:\n{}", lines.join("\n")) });
            continue;
        }
        // The glob filters while walking: the cap counts matches only.
        let keep = |rel: &str| glob_re.as_ref().is_none_or(|re| re.is_match(rel));
        let all = walk_filtered(&dir, &gi, LIST_CAP + 1, start, max_depth, &keep);
        // Ignored entries aren't walked, but the model may still be asked to
        // act on one (delete scratch.tmp): name the ones right here.
        let hidden = ignored_here(&dir, &gi, start);
        let matched: Vec<&(String, std::path::PathBuf, u64)> = all.iter().collect();
        let mut lines: Vec<String> = matched.iter().take(LIST_CAP).map(|(rel, _, size)| format!("- {prefix}/{rel} ({size} bytes)")).collect();
        if matched.len() > LIST_CAP {
            lines.push(format!("… more than {LIST_CAP}; narrow it with path, max_depth or a glob"));
        }
        let label = if prefix == "@" { "@/ (linked folder)" } else { "files/" };
        let mut section = if lines.is_empty() { format!("{label}: no matching files.") } else { format!("{label}:\n{}", lines.join("\n")) };
        if !hidden.is_empty() && glob_re.is_none() {
            section.push_str(&format!("\nHidden by .gitignore (still usable by path): {}", hidden.join(", ")));
        }
        sections.push(section);
    }
    if sections.is_empty() {
        return Err("No such root: use files/ or @/ (when a folder is linked).".into());
    }
    Ok(json!({ "output": sections.join("\n\n") }))
}

const SEARCH_MAX_MATCHES: usize = 200;
const SEARCH_MAX_FILE: u64 = 2 * 1024 * 1024;

/// Regex search across the workspace, respecting `.gitignore` (05 §9).
pub fn run_search_files(paths: &RuntimePaths, session_id: &str, pattern: &str, glob: Option<&str>) -> Result<Value, String> {
    run_search_files_opts(paths, session_id, pattern, &SearchOpts { glob, ..SearchOpts::default() })
}

fn extract_xml_paragraphs(xml_bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut reader = XmlReader::from_reader(xml_bytes);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut current_p = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = e.local_name();
                if name.as_ref() == b"p" {
                    in_p = true;
                    current_p.clear();
                } else if in_p && name.as_ref() == b"t" {
                    in_t = true;
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.local_name();
                if name.as_ref() == b"t" {
                    in_t = false;
                } else if name.as_ref() == b"p" {
                    in_p = false;
                    out.push(current_p.clone());
                    current_p.clear();
                }
            }
            Ok(Event::Text(ref e)) => {
                if in_p && in_t {
                    if let Ok(decoded) = e.unescape() {
                        current_p.push_str(&decoded);
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                if in_p && in_t {
                    current_p.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parse error: {e}")),
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

fn extract_document_lines(path: &Path, start: usize, end: usize) -> Result<Vec<String>, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();

    let mut collected = Vec::new();
    let push_line = |buf: &mut Vec<String>, idx: &mut usize, line: String| -> bool {
        *idx += 1;
        if *idx >= start && *idx <= end {
            buf.push(line);
        }
        *idx < end
    };

    let mut idx = 0usize;

    match ext.as_str() {
        ".pdf" => {
            let path_owned = path.to_path_buf();
            let pdf_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut doc = lopdf::Document::load(&path_owned)
                    .map_err(|e| format!("Failed to open PDF: {e}"))?;
                if doc.is_encrypted() {
                    let _ = doc.decrypt("");
                }
                let pages = doc.get_pages();
                let mut page_lines = Vec::new();
                for (i, (&page_num, _)) in pages.iter().enumerate() {
                    page_lines.push(format!("--- Page {} ---", i + 1));
                    match doc.extract_text(&[page_num]) {
                        Ok(txt) => {
                            for ln in txt.lines() {
                                page_lines.push(ln.to_string());
                            }
                        }
                        Err(e) => {
                            page_lines
                                .push(format!("[Page {} text extraction notice: {e}]", i + 1));
                        }
                    }
                }
                if page_lines.is_empty() {
                    page_lines.push("[PDF contains no extractable pages]".to_string());
                }
                Ok::<Vec<String>, String>(page_lines)
            }));
            let lines = match pdf_res {
                Ok(Ok(l)) => l,
                Ok(Err(msg)) => return Err(msg),
                Err(_) => {
                    return Err(
                        "Failed to parse PDF document (malformed or unsupported PDF structure)"
                            .to_string(),
                    )
                }
            };
            for ln in lines {
                if !push_line(&mut collected, &mut idx, ln) {
                    break;
                }
            }
        }
        ".xlsx" | ".xls" | ".ods" => {
            let mut wb =
                open_workbook_auto(path).map_err(|e| format!("Failed to open spreadsheet: {e}"))?;
            let names = wb.sheet_names();
            'sheets: for sheet_name in names {
                if !push_line(&mut collected, &mut idx, format!("### Sheet: {sheet_name}")) {
                    break 'sheets;
                }
                if let Ok(range) = wb.worksheet_range(&sheet_name) {
                    for row in range.rows() {
                        let has_val = row.iter().any(|c| !matches!(c, calamine::Data::Empty));
                        if has_val {
                            let joined = row
                                .iter()
                                .map(|c| {
                                    if matches!(c, calamine::Data::Empty) {
                                        String::new()
                                    } else {
                                        c.to_string()
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(" | ");
                            if !push_line(&mut collected, &mut idx, joined) {
                                break 'sheets;
                            }
                        }
                    }
                }
            }
        }
        ".docx" | ".pptx" => {
            let file = File::open(path).map_err(|e| format!("Failed opening archive: {e}"))?;
            let mut archive =
                ZipArchive::new(file).map_err(|e| format!("Invalid Office zip archive: {e}"))?;

            let slide_re = Regex::new(r"^ppt/slides/slide([0-9]+)\.xml$").unwrap();
            let entry_names: Vec<String> = if ext == ".docx" {
                vec!["word/document.xml".to_string()]
            } else {
                let mut slides: Vec<(usize, String)> = archive
                    .file_names()
                    .filter_map(|n| {
                        slide_re
                            .captures(n)
                            .and_then(|c| c[1].parse::<usize>().ok())
                            .map(|num| (num, n.to_string()))
                    })
                    .collect();
                slides.sort_by_key(|(num, _)| *num);
                slides.into_iter().map(|(_, n)| n).collect()
            };

            'entries: for (slide_idx, name) in entry_names.iter().enumerate() {
                if ext == ".pptx"
                    && !push_line(
                        &mut collected,
                        &mut idx,
                        format!("--- Slide {} ---", slide_idx + 1),
                    )
                {
                    break 'entries;
                }
                let mut entry = archive
                    .by_name(name)
                    .map_err(|e| format!("Missing {name} in archive: {e}"))?;
                let mut xml_bytes = Vec::new();
                entry
                    .read_to_end(&mut xml_bytes)
                    .map_err(|e| format!("Failed reading {name}: {e}"))?;
                for para in extract_xml_paragraphs(&xml_bytes)? {
                    if !push_line(&mut collected, &mut idx, para) {
                        break 'entries;
                    }
                }
            }
        }
        _ => {
            let file = File::open(path).map_err(|e| format!("Failed opening file: {e}"))?;
            let mut reader = BufReader::new(file);
            let mut raw_line = Vec::new();
            while reader.read_until(b'\n', &mut raw_line).unwrap_or(0) > 0 {
                let line_str = String::from_utf8_lossy(&raw_line)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                raw_line.clear();
                if !push_line(&mut collected, &mut idx, line_str) {
                    break;
                }
            }
        }
    }

    Ok(collected)
}

/// A NUL byte in the first 8 KB: not text (the same test search_files uses).
fn looks_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 8192];
    let n = File::open(path).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
    buf[..n].contains(&0)
}

/// Lines in a text file, counted without loading it whole.
fn count_text_lines(path: &Path) -> Option<usize> {
    use std::io::Read;
    let mut f = File::open(path).ok()?;
    let (mut buf, mut lines, mut last) = (vec![0u8; 64 * 1024], 0usize, b'\n');
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        lines += buf[..n].iter().filter(|b| **b == b'\n').count();
        last = buf[n - 1];
    }
    Some(if last == b'\n' { lines } else { lines + 1 })
}

pub fn run_read_file(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<Value, String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    let target = w.abs.clone();
    if !target.is_file() {
        return Err(not_found(&meta, &w));
    }
    let rel_path = w.display();
    let rel_path = rel_path.as_str();

    let start = start_line.max(1);
    let mut end = end_line.max(start);
    let max_lines = load_config(paths)
        .map(|c| c.limits.read_file_max_lines)
        .unwrap_or_default()
        .max(1);
    if end - start > max_lines {
        end = start + max_lines;
    }

    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let is_document = matches!(ext.as_str(), "pdf" | "docx" | "pptx" | "xlsx");
    let total_lines = if is_document { None } else { count_text_lines(&target) };
    if !is_document && looks_binary(&target) {
        let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let kind = if ext.is_empty() { "binary".to_string() } else { format!(".{ext}") };
        return Err(format!("{rel_path} is a binary file ({kind}, {size} bytes): read_file reads text and documents only."));
    }

    let slice_lines = extract_document_lines(&target, start, end)?;
    if slice_lines.is_empty() {
        return Ok(json!({ "output": format!("{rel_path} has no lines in the requested range.") }));
    }

    let numbered: Vec<String> = slice_lines
        .iter()
        .enumerate()
        .map(|(offset, ln)| {
            let clipped: String = ln.chars().take(11000).collect();
            format!("{}: {}", start + offset, clipped)
        })
        .collect();
    let last = start + slice_lines.len() - 1;
    let header = match total_lines {
        Some(total) => format!("[{rel_path} · lines {start}–{last} of {total}]"),
        None => format!("[{rel_path} · lines {start}–{last}]"),
    };
    Ok(json!({ "output": format!("{header}\n{}", numbered.join("\n")) }))
}

pub fn run_write_file(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    content: &str,
) -> Result<Value, String> {
    run_write_file_mode(paths, session_id, rel_path, content, false)
}

/// `append` adds to the end, creating the file when missing (05 §7).
pub fn run_write_file_mode(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    content: &str,
    append: bool,
) -> Result<Value, String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    check_writable(&meta, &w)?;
    if append && w.abs.is_file() {
        let mut bytes = fs::read(&w.abs).map_err(|e| format!("Failed reading {}: {e}", w.display()))?;
        bytes.extend_from_slice(content.as_bytes());
        write_bytes(&w, &bytes)?;
        let size = fs::metadata(&w.abs).map(|m| m.len()).unwrap_or(0);
        return Ok(json!({
            "output": format!("Appended {} lines to {} (now {size} bytes).", content.lines().count(), w.display()),
            "artifacts_changed": !content.is_empty(),
        }));
    }
    let same = fs::read(&w.abs).is_ok_and(|now| now == content.as_bytes());
    write_bytes(&w, content.as_bytes())?;
    let lines = content.lines().count();
    let size = fs::metadata(&w.abs).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "output": format!("Wrote {} ({lines} lines, {size} bytes).", w.display()),
        "artifacts_changed": !same,
    }))
}

pub fn compute_edit_patch(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    old_text: &str,
    new_text: &str,
) -> Result<(String, String), String> {
    compute_edits_patch(paths, session_id, rel_path, &[(old_text.to_string(), new_text.to_string())])
}

/// `text` with one replacement, or how many places match when it isn't one.
/// `read_file` doesn't show line endings, so CRLF and LF match each other. New
/// lines get the ending found around them; every other byte stays (05 §7).
fn replace_once(text: &str, old: &str, new: &str) -> Result<String, usize> {
    let lf = |s: &str| s.replace("\r\n", "\n");
    let (plain, old_lf, new_lf) = (lf(text), lf(old), lf(new));
    // Matches that overlap count too: two `}` lines fit twice in three.
    let step = old_lf.chars().next().map_or(1, char::len_utf8);
    let next = |from: usize| plain[from..].find(&old_lf).map(|i| from + i);
    let found: Vec<usize> = std::iter::successors(next(0), |at| next(at + step)).collect();
    let [at] = found[..] else { return Err(found.len()) };

    // What both texts share at the ends is left alone, whatever its endings.
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>| -> usize {
        a.zip(b).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum()
    };
    let head = same(&mut old_lf.chars(), &mut new_lf.chars());
    let (old_rest, new_rest) = (&old_lf[head..], &new_lf[head..]);
    let tail = same(&mut old_rest.chars().rev(), &mut new_rest.chars().rev());
    let (cut, put) = (old_rest.len() - tail, &new_rest[..new_rest.len() - tail]);

    // A place in `plain`, in `text`: one byte further for each CRLF before it.
    let in_text = |p: usize| p + text.match_indices("\r\n").enumerate().take_while(|(n, (i, _))| i - n < p).count();
    let (start, end) = (in_text(at + head), in_text(at + head + cut));
    let near = text[start..].find('\n').map(|i| start + i).or_else(|| text[..start].rfind('\n'));
    let put = match near {
        Some(i) if text[..i].ends_with('\r') => put.replace('\n', "\r\n"),
        Some(_) => put.to_string(),
        // No line in the file to go by: as the model wrote it.
        None => return Ok(text.replacen(old, new, 1)),
    };
    Ok(format!("{}{put}{}", &text[..start], &text[end..]))
}

/// Several replacements in order, each matching exactly once in the text as
/// it stands after the previous ones; all or nothing (05 §7).
pub fn compute_edits_patch(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    edits: &[(String, String)],
) -> Result<(String, String), String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    let target = w.abs.clone();
    if !target.is_file() {
        return Err(not_found(&meta, &w));
    }
    let bytes = fs::read(&target).map_err(|e| format!("Failed reading {rel_path}: {e}"))?;
    let original = String::from_utf8(bytes).map_err(|_| {
        format!("{rel_path} is not UTF-8 text: edit_file would damage its other characters, so nothing was changed. Change it with a script that reads and writes it in its own encoding.")
    })?;
    if edits.is_empty() {
        return Err("No edits given".into());
    }

    let mut updated = original.clone();
    for (n, (old_text, new_text)) in edits.iter().enumerate() {
        let which = if edits.len() > 1 { format!(" (edit {} of {})", n + 1, edits.len()) } else { String::new() };
        if old_text.is_empty() {
            return Err(format!("old_text cannot be empty when editing {rel_path}{which}"));
        }
        updated = replace_once(&updated, old_text, new_text).map_err(|matches| match matches {
            0 => format!("old_text not found in {rel_path}{which}; nothing was changed"),
            _ => format!("old_text matched {matches} times in {rel_path}{which}; provide more surrounding context. Nothing was changed"),
        })?;
    }
    let diff = TextDiff::from_lines(&original, &updated)
        .unified_diff()
        .header(&format!("a/{rel_path}"), &format!("b/{rel_path}"))
        .to_string();
    Ok((updated, diff.trim_end_matches('\n').to_string()))
}

/// `edits: [{old_text, new_text}]`, or the single `old_text`/`new_text`.
pub fn edits_from_args(args: &Value) -> Vec<(String, String)> {
    let one = |v: &Value| {
        (
            v.get("old_text").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            v.get("new_text").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        )
    };
    match args.get("edits").and_then(|e| e.as_array()) {
        Some(list) if !list.is_empty() => list.iter().map(one).collect(),
        _ => vec![one(args)],
    }
}

pub fn preview_edit_file(paths: &RuntimePaths, session_id: &str, args: &Value) -> Value {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    match compute_edits_patch(paths, session_id, path, &edits_from_args(args)) {
        Ok((_, diff_text)) => json!({ "kind": "diff", "path": path, "diff": diff_text }),
        Err(exc) => {
            json!({ "kind": "diff", "path": path, "diff": format!("@@ Validation error: {exc} @@") })
        }
    }
}

pub fn preview_write_file(args: &Value) -> Value {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let verb = if args.get("append").and_then(|v| v.as_bool()).unwrap_or(false) { "append to" } else { "write_file:" };
    let all_lines: Vec<&str> = content.lines().collect();
    let mut preview: Vec<String> = all_lines
        .iter()
        .take(40)
        .map(|ln| format!("+ {ln}"))
        .collect();
    if all_lines.len() > 40 {
        preview.push("... (truncated preview)".to_string());
    }
    json!({
        "kind": "diff",
        "path": path,
        "diff": format!("@@ {verb} {path} @@\n{}", preview.join("\n"))
    })
}

pub fn run_edit_file(
    paths: &RuntimePaths,
    session_id: &str,
    rel_path: &str,
    old_text: &str,
    new_text: &str,
) -> Result<Value, String> {
    run_edit_file_many(paths, session_id, rel_path, &[(old_text.to_string(), new_text.to_string())])
}

/// Apply `edits` (see `compute_edits_patch`) and write once.
pub fn run_edit_file_many(paths: &RuntimePaths, session_id: &str, rel_path: &str, edits: &[(String, String)]) -> Result<Value, String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    check_writable(&meta, &w)?;
    let (updated, diff) = compute_edits_patch(paths, session_id, rel_path, edits)?;
    if fs::read(&w.abs).is_ok_and(|now| now == updated.as_bytes()) {
        return Ok(json!({
            "output": format!("Nothing changed in {}: the new text is what it already says (line endings don't count).", w.display()),
            "artifacts_changed": false,
        }));
    }
    write_bytes(&w, updated.as_bytes())?;
    let what = if edits.len() > 1 { format!("{} edits", edits.len()) } else { "edit".to_string() };
    Ok(json!({
        "output": format!("Applied {what} to {}:\n{diff}", w.display()),
        "artifacts_changed": true,
    }))
}

fn write_bytes(w: &WsPath, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = w.abs.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating folders for {}: {e}", w.display()))?;
    }
    fs::write(&w.abs, bytes).map_err(|e| busy_or(&e, &w.display(), "Failed writing"))
}

/// The two ends of a move or copy, checked: the source is a file, the target
/// doesn't exist, and neither is in a read-only linked folder.
fn two_paths(paths: &RuntimePaths, session_id: &str, from: &str, to: &str, writes_source: bool) -> Result<(WsPath, WsPath), String> {
    let (meta, a) = ws(paths, session_id, from)?;
    let (_, b) = ws(paths, session_id, to)?;
    if !a.abs.is_file() {
        return Err(format!("{} is not a file (folders: use run_command).", a.display()));
    }
    if writes_source {
        check_writable(&meta, &a)?;
    }
    check_writable(&meta, &b)?;
    let same = a.abs.to_string_lossy().eq_ignore_ascii_case(&b.abs.to_string_lossy());
    if b.abs.exists() && !(same && writes_source) {
        return Err(format!("{} already exists; pick another name or delete it first.", b.display()));
    }
    if let Some(parent) = b.abs.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating folders for {}: {e}", b.display()))?;
    }
    Ok((a, b))
}

/// `delete_file`: one file; checkpointed by the turn, so Undo restores it.
pub fn run_delete_file(paths: &RuntimePaths, session_id: &str, rel_path: &str) -> Result<Value, String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    check_writable(&meta, &w)?;
    if w.abs.is_dir() {
        return Err(format!("{} is a folder; delete_file removes files only.", w.display()));
    }
    if !w.abs.is_file() {
        return Err(not_found(&meta, &w));
    }
    let size = fs::metadata(&w.abs).map(|m| m.len()).unwrap_or(0);
    fs::remove_file(&w.abs).map_err(|e| busy_or(&e, &w.display(), "Failed deleting"))?;
    Ok(json!({ "output": format!("Deleted {} ({size} bytes). Undo in the Changes panel brings it back.", w.display()), "artifacts_changed": true }))
}

/// `move_file`: rename or move a file, across `files/` and `@/` too.
pub fn run_move_file(paths: &RuntimePaths, session_id: &str, from: &str, to: &str) -> Result<Value, String> {
    let (a, b) = two_paths(paths, session_id, from, to, true)?;
    if let Err(e) = fs::rename(&a.abs, &b.abs) {
        // Open elsewhere: stop here (a copy would leave it in both places).
        if crate::platform::in_use::is_in_use(&e) {
            return Err(busy_or(&e, &a.display(), "Failed moving"));
        }
        // Another drive: copy, then remove.
        fs::copy(&a.abs, &b.abs).map_err(|e| busy_or(&e, &a.display(), "Failed moving"))?;
        fs::remove_file(&a.abs).map_err(|e| busy_or(&e, &a.display(), "Copied, but failed removing"))?;
    }
    Ok(json!({ "output": format!("Moved {} to {}.", a.display(), b.display()), "artifacts_changed": true }))
}

/// `copy_file`: byte-exact copy, binaries included.
pub fn run_copy_file(paths: &RuntimePaths, session_id: &str, from: &str, to: &str) -> Result<Value, String> {
    let (a, b) = two_paths(paths, session_id, from, to, false)?;
    let n = fs::copy(&a.abs, &b.abs).map_err(|e| format!("Failed copying {}: {e}", a.display()))?;
    Ok(json!({ "output": format!("Copied {} to {} ({n} bytes).", a.display(), b.display()), "artifacts_changed": true }))
}

/// Largest image `view_image` sends.
pub const VIEW_IMAGE_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// `view_image`: check the path and return `(display path, abs path, mime)`;
/// the turn loop attaches the pixels to the next round.
pub fn check_view_image(paths: &RuntimePaths, session_id: &str, rel_path: &str) -> Result<(String, std::path::PathBuf, &'static str), String> {
    let (meta, w) = ws(paths, session_id, rel_path)?;
    if !w.abs.is_file() {
        return Err(not_found(&meta, &w));
    }
    let ext = w.abs.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return Err(format!("{} is not an image view_image can show (png, jpg, webp, gif).", w.display())),
    };
    let size = fs::metadata(&w.abs).map(|m| m.len()).unwrap_or(0);
    if size > VIEW_IMAGE_MAX_BYTES {
        return Err(format!("{} is {size} bytes; view_image shows images up to 10 MB.", w.display()));
    }
    Ok((w.display(), w.abs, mime))
}

/// Options for `search_files` beyond the pattern (05 §7).
#[derive(Default)]
pub struct SearchOpts<'a> {
    pub glob: Option<&'a str>,
    pub root: Option<&'a str>,
    pub path: Option<&'a str>,
    pub case_insensitive: bool,
    /// Lines shown before and after each hit, 0–3.
    pub context: usize,
    /// Files to leave out, for a model that must not see them.
    pub closed: Option<&'a dyn Closed>,
}

/// Why a file (relative to its root) is left out, if it is.
pub type WhyClosed<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// Files `search_files` skips and names (05 §5.1).
pub trait Closed: Send + Sync {
    /// For the files of a root (`files` or `linked`): the line that says why
    /// a file was skipped, or `None`. `{n}`, `{files}` and `{names}` are
    /// filled in; files with the same line share it.
    fn in_root<'a>(&'a self, root: &'static str, dir: &Path) -> WhyClosed<'a>;
}

/// How many skipped files are named.
const CLOSED_NAMED: usize = 20;

/// The last line about files that were left out, by reason.
fn closed_note(closed: &BTreeMap<String, Vec<String>>) -> String {
    let mut room = CLOSED_NAMED;
    let mut out = String::new();
    for (why, files) in closed {
        let shown: Vec<String> = files.iter().take(room).map(|f| format!("`{f}`")).collect();
        room -= shown.len();
        let more = if shown.len() < files.len() { ", …" } else { "" };
        let s = if files.len() == 1 { "" } else { "s" };
        out.push('\n');
        out.push_str(&why.replace("{files}", &format!("file{s}")).replace("{n}", &files.len().to_string()).replace("{names}", &format!("{}{more}", shown.join(", "))));
    }
    out
}

const DOC_EXTS: [&str; 4] = ["pdf", "docx", "pptx", "xlsx"];

/// Regex search with scoping, case, context lines and document text.
pub fn run_search_files_opts(paths: &RuntimePaths, session_id: &str, pattern: &str, o: &SearchOpts) -> Result<Value, String> {
    let meta = meta_of(paths, session_id)?;
    let re = regex::RegexBuilder::new(pattern).case_insensitive(o.case_insensitive).build().map_err(|e| format!("Bad regex: {e}"))?;
    let glob_re = match o.glob.filter(|g| !g.trim().is_empty()) {
        Some(g) => Some(Regex::new(&format!("^(?:.*/)?{}$", workspace::glob_to_regex(g.trim()))).map_err(|e| format!("Bad glob: {e}"))?),
        None => None,
    };
    let want = |prefix: &str| match o.root {
        Some(r) if r.starts_with('@') || r == "linked" => prefix == "@",
        Some(r) if r.starts_with("files") => prefix == "files",
        _ => true,
    };
    let start = norm_start(o.path);
    let start = start.as_str();
    if start.split('/').any(|p| p == "..") {
        return Err("path can't go above the root".into());
    }
    let ctx_n = o.context.min(3);
    let keep = |rel: &str| glob_re.as_ref().is_none_or(|g| g.is_match(rel));
    let mut hits: Vec<String> = Vec::new();
    let mut matched = 0usize;
    let mut files_hit = 0;
    let mut left_out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    'roots: for (prefix, dir, gi) in roots(paths, &meta).into_iter().filter(|(p, _, _)| want(p)) {
        let start = real_start(&dir, start)?;
        let closed = o.closed.map(|c| c.in_root(if prefix == "@" { "linked" } else { "files" }, &dir));
        for (rel, abs, size) in walk_filtered(&dir, &gi, 20_000, &start, None, &keep) {
            if size > SEARCH_MAX_FILE {
                continue;
            }
            let ext = abs.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if let Some(why) = closed.as_ref().and_then(|c| c(&rel)) {
                // Only what this search would have read is worth a word.
                if DOC_EXTS.contains(&ext.as_str()) || !looks_binary(&abs) {
                    left_out.entry(why).or_default().push(format!("{prefix}/{rel}"));
                }
                continue;
            }
            let lines: Vec<String> = if DOC_EXTS.contains(&ext.as_str()) {
                match extract_document_lines(&abs, 1, 100_000) {
                    Ok(l) => l,
                    Err(_) => continue,
                }
            } else {
                let Ok(bytes) = fs::read(&abs) else { continue };
                if bytes.iter().take(8192).any(|b| *b == 0) {
                    continue; // binary
                }
                String::from_utf8_lossy(&bytes).lines().map(str::to_string).collect()
            };
            let mut any = false;
            let mut shown_to = 0usize; // lines already printed, so context doesn't repeat
            for (i, line) in lines.iter().enumerate() {
                if !re.is_match(line) {
                    continue;
                }
                any = true;
                matched += 1;
                let from = i.saturating_sub(ctx_n).max(shown_to);
                let to = (i + ctx_n + 1).min(lines.len());
                if ctx_n > 0 && from > shown_to && !hits.is_empty() {
                    hits.push("--".into());
                }
                for (k, l) in lines.iter().enumerate().take(to).skip(from) {
                    let clipped: String = l.trim_end().chars().take(200).collect();
                    let sep = if k == i { ':' } else { '-' };
                    hits.push(format!("{prefix}/{rel}{sep}{}{sep} {}", k + 1, clipped.trim_start()));
                }
                shown_to = to;
                if matched >= SEARCH_MAX_MATCHES {
                    hits.push(format!("… stopped at {SEARCH_MAX_MATCHES} matches; narrow the pattern, root, path or glob"));
                    break 'roots;
                }
            }
            files_hit += usize::from(any);
        }
    }
    let note = closed_note(&left_out);
    if matched == 0 {
        return Ok(json!({ "output": format!("No matches for /{pattern}/."), "note": note }));
    }
    Ok(json!({ "output": format!("{matched} matching lines in {files_hit} files:\n{}", hits.join("\n")), "note": note }))
}
