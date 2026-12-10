//! Stable ids (ULIDs) and human-readable session folder names (spec 03 §3.1).

use chrono::{DateTime, Local, Utc};
use std::path::Path;
use uuid::Uuid;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 26-char ULID: 48-bit millisecond timestamp + 80 random bits, Crockford
/// base32. Lexicographic order follows creation time.
pub fn new_ulid() -> String {
    let ms = Utc::now().timestamp_millis().max(0) as u128;
    let rand = u128::from_be_bytes(*Uuid::new_v4().as_bytes()) & ((1u128 << 80) - 1);
    let mut v = (ms << 80) | rand;
    let mut out = [0u8; 26];
    for slot in out.iter_mut().rev() {
        *slot = CROCKFORD[(v & 31) as usize];
        v >>= 5;
    }
    String::from_utf8(out.to_vec()).expect("ascii")
}

/// A session id: a ULID, or (migrated sessions) a legacy slug.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `YYYY-MM-DD Title` with characters invalid on Windows replaced by `-`,
/// trimmed to 60 chars of title; `fallback` when the title is empty.
pub fn folder_base_name(created_at_utc: &str, title: &str, fallback: &str) -> String {
    let date = DateTime::parse_from_rfc3339(created_at_utc)
        .map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| Local::now().format("%Y-%m-%d").to_string());
    let mut clean: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '-'
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    clean = clean.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    if clean.chars().count() > 60 {
        clean = clean.chars().take(60).collect::<String>().trim_end().to_string();
    }
    if clean.is_empty() {
        clean = fallback.to_string();
    }
    format!("{date} {clean}")
}

/// First free folder name under `parent`: `base`, `base (2)`, `base (3)`…
pub fn unique_folder_name(parent: &Path, base: &str) -> String {
    if !parent.join(base).exists() {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|candidate| !parent.join(candidate).exists())
        .expect("unbounded range")
}
