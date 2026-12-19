//! Session search (spec 05 §11): full text over titles, user and assistant
//! text and recaps. Each session's extracted text is cached in
//! `Runtime\index\<id>.json`, keyed by the sizes and times of its files, so
//! the cache can be wiped at any time and is rebuilt on the next search.

use super::{get_meta, list_sessions, read_messages, read_recap, MessageRecord, SessionSummary};
use crate::platform::paths::{read_json_file, write_json_atomic, RuntimePaths};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Doc {
    /// Message id, or `title` / `recap`.
    id: String,
    text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Index {
    stamp: String,
    docs: Vec<Doc>,
}

/// Sizes and modification times of what the index is built from.
fn stamp(folder: &std::path::Path) -> String {
    ["session.json", "messages.jsonl", "recap.md"]
        .iter()
        .map(|f| {
            fs::metadata(folder.join(f))
                .map(|m| {
                    let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
                    format!("{}:{t}", m.len())
                })
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn build(paths: &RuntimePaths, id: &str) -> Vec<Doc> {
    let mut docs = Vec::new();
    if let Ok(m) = get_meta(paths, id) {
        docs.push(Doc { id: "title".into(), text: m.title });
    }
    for r in read_messages(paths, id).unwrap_or_default() {
        match r {
            MessageRecord::User(u) => docs.push(Doc { id: u.id, text: u.text }),
            MessageRecord::Assistant(a) => {
                let text: Vec<&str> = a.rounds.iter().map(|r| r.content.as_str()).filter(|t| !t.trim().is_empty()).collect();
                if !text.is_empty() {
                    docs.push(Doc { id: a.id, text: text.join("\n") });
                }
            }
            MessageRecord::Marker(_) => {}
        }
    }
    let recap = read_recap(paths, id).unwrap_or_default();
    if !recap.trim().is_empty() {
        docs.push(Doc { id: "recap".into(), text: recap });
    }
    docs
}

fn load(paths: &RuntimePaths, s: &SessionSummary) -> Vec<Doc> {
    let folder = paths.sessions_dir().join(&s.folder);
    let folder = if folder.exists() { folder } else { std::path::PathBuf::from(&s.folder) };
    let st = stamp(&folder);
    let file = paths.index_dir().join(format!("{}.json", s.id));
    if let Ok(ix) = read_json_file::<Index>(&file) {
        if ix.stamp == st {
            return ix.docs;
        }
    }
    let docs = build(paths, &s.id);
    let _ = fs::create_dir_all(paths.index_dir());
    let _ = write_json_atomic(&file, &Index { stamp: st, docs: docs.clone() });
    // Deleted while it was being read: its text must not stay here.
    if super::locate(paths, &s.id).is_err() {
        forget(paths, &s.id);
    }
    docs
}

/// Delete a chat's cached text (03-storage §3.3).
pub fn forget(paths: &RuntimePaths, id: &str) {
    if super::ids::is_valid_id(id) {
        let _ = fs::remove_file(paths.index_dir().join(format!("{id}.json")));
    }
}

/// A short excerpt around the first hit.
fn snippet(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let at = lower.find(needle).unwrap_or(0);
    let chars: Vec<char> = text.chars().collect();
    let char_at = lower[..at].chars().count();
    let start = char_at.saturating_sub(60);
    let end = (char_at + needle.chars().count() + 80).min(chars.len());
    let mut s: String = chars[start..end].iter().collect::<String>().replace('\n', " ");
    if start > 0 {
        s = format!("…{s}");
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

/// Sessions whose text contains every word of `query` (case-insensitive),
/// newest first, each with up to 3 hits `{ message_id, snippet }`.
pub fn search(paths: &RuntimePaths, query: &str, limit: usize) -> Vec<Value> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for s in list_sessions(paths) {
        let docs = load(paths, &s);
        let all = docs.iter().map(|d| d.text.to_lowercase()).collect::<Vec<_>>().join("\n");
        if !words.iter().all(|w| all.contains(w.as_str())) {
            continue;
        }
        let hits: Vec<Value> = docs
            .iter()
            .filter_map(|d| {
                let low = d.text.to_lowercase();
                let w = words.iter().find(|w| low.contains(w.as_str()))?;
                Some(json!({ "message_id": d.id, "snippet": snippet(&d.text, w) }))
            })
            .take(3)
            .collect();
        let mut v = json!(s);
        v["hits"] = json!(hits);
        out.push(v);
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{create_session, delete_session, NewSession};

    /// A search that had listed the chat before it was deleted.
    #[test]
    fn a_search_that_overlaps_a_delete_leaves_no_index() {
        let t = tempfile::TempDir::new().unwrap();
        let paths = RuntimePaths::for_test(t.path(), false);
        paths.ensure_dirs().unwrap();
        crate::profile::presets::ensure_defaults_seeded(&paths).unwrap();
        let id = create_session(&paths, NewSession { title: Some("s"), preset: "general", model_id: None, ctx: None }).unwrap().id;
        let listed = list_sessions(&paths).remove(0);
        let file = paths.index_dir().join(format!("{id}.json"));
        load(&paths, &listed);
        assert!(file.exists());
        delete_session(&paths, &id).unwrap();
        assert!(!file.exists());
        load(&paths, &listed);
        assert!(!file.exists());
    }
}
