//! Reasoning effort selected per session (wire: `off|low|med|high`).

use serde::{Deserialize, Serialize};
use std::fmt;

/// Unknown values read as `Med`, matching the previous string handling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum Effort {
    Off,
    Low,
    #[default]
    Med,
    High,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Med => "med",
            Self::High => "high",
        }
    }

    pub fn parse_lenient(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "low" => Self::Low,
            "high" => Self::High,
            _ => Self::Med,
        }
    }
}

impl From<&str> for Effort {
    fn from(raw: &str) -> Self {
        Self::parse_lenient(raw)
    }
}

impl From<String> for Effort {
    fn from(raw: String) -> Self {
        Self::parse_lenient(&raw)
    }
}

impl From<Effort> for &'static str {
    fn from(e: Effort) -> Self {
        e.as_str()
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
