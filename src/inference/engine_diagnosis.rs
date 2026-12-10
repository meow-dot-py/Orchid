//! Why a llama-server load failed (spec 04-inference §2.3, decision 0033):
//! the log since the launch and the exit code, matched against
//! `defaults/engine-diagnostics.json`, give a cause and the fixes that can
//! help this load.

use crate::profile::defaults;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// The context a fix may not go below (`lower_context`).
pub const MIN_CONTEXT: u32 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnosis {
    pub id: String,
    pub title: String,
    pub message: String,
    /// `fit`, `lower_context`, `cpu`, `update_engine`.
    pub fixes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Cause {
    id: String,
    title: String,
    message: String,
    #[serde(default)]
    patterns: Vec<String>,
    #[serde(default)]
    exit_codes: Vec<i64>,
    #[serde(default)]
    fixes: Vec<String>,
}

fn causes() -> &'static [Cause] {
    static C: OnceLock<Vec<Cause>> = OnceLock::new();
    C.get_or_init(|| {
        let v: serde_json::Value = serde_json::from_str(&defaults::text("engine-diagnostics.json")).unwrap_or_default();
        serde_json::from_value(v["causes"].clone()).unwrap_or_default()
    })
}

/// What the failed load was, to leave out fixes that can't help it.
#[derive(Debug, Clone, Copy)]
pub struct Attempt {
    /// The engine understands `--fit`.
    pub fit_supported: bool,
    /// This load already used it.
    pub used_fit: bool,
    pub on_cpu: bool,
    pub ctx: u32,
}

/// The first cause whose patterns appear in `log` (case-insensitive) or
/// whose exit codes include `exit_code`.
pub fn diagnose(log: &[String], exit_code: Option<i64>, attempt: Attempt) -> Option<Diagnosis> {
    let text = log.join("\n").to_lowercase();
    let cause = causes().iter().find(|c| {
        exit_code.is_some_and(|code| c.exit_codes.contains(&code))
            || c.patterns.iter().any(|p| !p.is_empty() && text.contains(&p.to_lowercase()))
    })?;
    let fixes = cause
        .fixes
        .iter()
        .filter(|f| match f.as_str() {
            "fit" => attempt.fit_supported && !attempt.used_fit && !attempt.on_cpu,
            "lower_context" => attempt.ctx > MIN_CONTEXT,
            "cpu" => !attempt.on_cpu,
            _ => true,
        })
        .cloned()
        .collect();
    Some(Diagnosis { id: cause.id.clone(), title: cause.title.clone(), message: cause.message.clone(), fixes })
}

/// Half of `ctx`, not below [`MIN_CONTEXT`].
pub fn lowered_context(ctx: u32) -> u32 {
    (ctx / 2).max(MIN_CONTEXT)
}
