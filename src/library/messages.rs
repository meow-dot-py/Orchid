//! `messages.jsonl`: one record per line. Normal turns only append; rewind,
//! compaction and edit-and-resend rewrite the file atomically (spec 03 §5).

use super::sandbox::session_root;
use super::schema::MessageRecord;
use crate::platform::paths::{write_text_atomic, RuntimePaths};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const MESSAGES_FILE: &str = "messages.jsonl";

fn messages_path(paths: &RuntimePaths, session_id: &str) -> io::Result<PathBuf> {
    session_root(paths, session_id)
        .map(|r| r.join(MESSAGES_FILE))
        .map_err(|e| io::Error::new(io::ErrorKind::NotFound, e))
}

/// Parse records; lines that do not parse (a torn last line after a crash,
/// or a record type from a newer version) are skipped.
pub fn parse_records(text: &str) -> Vec<MessageRecord> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn read_messages(paths: &RuntimePaths, session_id: &str) -> io::Result<Vec<MessageRecord>> {
    let p = messages_path(paths, session_id)?;
    match fs::read_to_string(&p) {
        Ok(text) => Ok(parse_records(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub fn count_messages(folder: &Path) -> usize {
    fs::read_to_string(folder.join(MESSAGES_FILE))
        .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

/// Drop a torn trailing line (no final newline) left by a crash mid-append.
fn heal_tail(p: &Path) -> io::Result<()> {
    let Ok(bytes) = fs::read(p) else {
        return Ok(());
    };
    if bytes.is_empty() || bytes.ends_with(b"\n") {
        return Ok(());
    }
    let keep = bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
    let f = OpenOptions::new().write(true).open(p)?;
    f.set_len(keep as u64)?;
    f.sync_data()
}

pub fn append_message(
    paths: &RuntimePaths,
    session_id: &str,
    record: &MessageRecord,
) -> io::Result<()> {
    let p = messages_path(paths, session_id)?;
    heal_tail(&p)?;
    let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
    line.push('\n');
    let mut f = OpenOptions::new().create(true).append(true).open(&p)?;
    f.write_all(line.as_bytes())?;
    f.sync_data()
}

pub fn rewrite_messages(
    paths: &RuntimePaths,
    session_id: &str,
    records: &[MessageRecord],
) -> io::Result<()> {
    let p = messages_path(paths, session_id)?;
    let mut text = String::new();
    for r in records {
        text.push_str(&serde_json::to_string(r).map_err(io::Error::other)?);
        text.push('\n');
    }
    write_text_atomic(&p, &text)
}

/// Keep only the first `keep_count` records.
pub fn truncate_messages(
    paths: &RuntimePaths,
    session_id: &str,
    keep_count: usize,
) -> io::Result<Vec<MessageRecord>> {
    let mut records = read_messages(paths, session_id)?;
    records.truncate(keep_count);
    rewrite_messages(paths, session_id, &records)?;
    Ok(records)
}
