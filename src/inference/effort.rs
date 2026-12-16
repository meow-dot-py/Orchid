//! Dynamic reasoning effort per session and model (spec 04-inference §4,
//! decision 0042). Stores a trimmed lowercase string (e.g. `off`, `none`,
//! `minimal`, `low`, `med`, `medium`, `high`, `xhigh`, `max`, or any custom
//! model-specific level).

use serde::{Deserialize, Serialize};
use std::fmt;

/// Dynamic effort level string. Empty or whitespace-only values read as `"med"`
/// for backwards compatibility with older sessions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct Effort(String);

impl Default for Effort {
    fn default() -> Self {
        Self("med".to_string())
    }
}

impl Effort {
    pub fn new(raw: impl AsRef<str>) -> Self {
        let norm = raw.as_ref().trim().to_ascii_lowercase();
        if norm.is_empty() {
            Self::default()
        } else {
            Self(norm)
        }
    }

    pub fn parse_lenient(raw: &str) -> Self {
        Self::new(raw)
    }

    pub fn off() -> Self {
        Self("off".to_string())
    }

    pub fn low() -> Self {
        Self("low".to_string())
    }

    pub fn med() -> Self {
        Self("med".to_string())
    }

    pub fn high() -> Self {
        Self("high".to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when this effort level disables thinking (`off` or `none`).
    pub fn is_off(&self) -> bool {
        matches!(self.0.as_str(), "off" | "none")
    }

    /// Resolve this requested effort against a model's ordered `supported`
    /// levels using `policy` (`"nearest"` or `"default"`). Returns `None` when
    /// `supported` is empty (no effort control).
    pub fn resolve_for(&self, supported: &[String], policy: &str) -> Option<Effort> {
        if supported.is_empty() {
            return None;
        }
        // 1. Exact case-insensitive match.
        if let Some(exact) = supported.iter().find(|s| s.eq_ignore_ascii_case(&self.0)) {
            return Some(Effort::new(exact));
        }
        // 2. Known spelling alias (`off` <-> `none`, `med` <-> `medium`).
        if let Some(alias) = effort_alias(&self.0) {
            if let Some(hit) = supported.iter().find(|s| s.eq_ignore_ascii_case(alias)) {
                return Some(Effort::new(hit));
            }
        }
        let default_pick = || -> Effort {
            if let Some(m) = supported
                .iter()
                .find(|s| s.eq_ignore_ascii_case("med") || s.eq_ignore_ascii_case("medium"))
            {
                Effort::new(m)
            } else {
                Effort::new(&supported[supported.len() / 2])
            }
        };
        if policy.eq_ignore_ascii_case("default") {
            return Some(default_pick());
        }
        // 3. Nearest supported level along the known relative scale.
        let Some(target_rank) = effort_rank(&self.0) else {
            return Some(default_pick());
        };
        let best = supported
            .iter()
            .filter_map(|s| effort_rank(s).map(|r| (r, s)))
            .min_by_key(|(r, _)| (r.abs_diff(target_rank), *r));
        match best {
            Some((_, chosen)) => Some(Effort::new(chosen)),
            None => Some(default_pick()),
        }
    }
}

pub(crate) fn effort_alias(level: &str) -> Option<&'static str> {
    match level.trim().to_ascii_lowercase().as_str() {
        "off" => Some("none"),
        "none" => Some("off"),
        "med" => Some("medium"),
        "medium" => Some("med"),
        _ => None,
    }
}

pub(crate) fn effort_rank(level: &str) -> Option<i32> {
    match level.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => Some(0),
        "minimal" | "min" => Some(1),
        "low" => Some(2),
        "med" | "medium" => Some(3),
        "high" => Some(4),
        // A tie goes to the lower one, so `xhigh` never turns into `max`.
        "xhigh" => Some(5),
        "max" => Some(6),
        _ => None,
    }
}

impl AsRef<str> for Effort {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Effort {
    fn from(raw: &str) -> Self {
        Self::new(raw)
    }
}

impl From<String> for Effort {
    fn from(raw: String) -> Self {
        Self::new(raw)
    }
}

impl From<Effort> for String {
    fn from(e: Effort) -> Self {
        e.0
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_for_handles_exact_aliases_nearest_default_and_unknown_lists() {
        let inkling: Vec<String> = ["none", "minimal", "low", "medium", "high", "xhigh"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(Effort::off().resolve_for(&inkling, "nearest").unwrap().as_str(), "none");
        assert_eq!(Effort::med().resolve_for(&inkling, "nearest").unwrap().as_str(), "medium");
        assert_eq!(Effort::new("max").resolve_for(&inkling, "nearest").unwrap().as_str(), "xhigh");

        let kimi: Vec<String> = ["low", "high", "max"].into_iter().map(String::from).collect();
        // med (rank 3) ties between low (2) and high (4): breaks toward lower/safer (low).
        assert_eq!(Effort::med().resolve_for(&kimi, "nearest").unwrap().as_str(), "low");
        // off (rank 0) -> nearest is low (2).
        assert_eq!(Effort::off().resolve_for(&kimi, "nearest").unwrap().as_str(), "low");
        // xhigh sits between high and max: the cheaper one.
        assert_eq!(Effort::new("xhigh").resolve_for(&kimi, "nearest").unwrap().as_str(), "high");
        // default policy picks middle entry ("high").
        assert_eq!(Effort::off().resolve_for(&kimi, "default").unwrap().as_str(), "high");

        // Unknown-only free-text levels never panic or return None.
        let custom: Vec<String> = ["fast", "deep"].into_iter().map(String::from).collect();
        assert_eq!(Effort::med().resolve_for(&custom, "nearest").unwrap().as_str(), "deep");
        assert_eq!(Effort::new("fast").resolve_for(&custom, "nearest").unwrap().as_str(), "fast");

        // Empty list hides controls -> None.
        assert_eq!(Effort::med().resolve_for(&[], "nearest"), None);
    }
}
