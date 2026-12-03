// SPDX-License-Identifier: GPL-3.0-or-later
//! Errors from every machine: read, grouped, stored, shown.
//!
//! Records are kept structured (host, source, level, a normalised template, sample lines,
//! counts and times) so a model or script can read them later without re-parsing logs.
pub mod checkins;
pub mod journal;
pub mod normalize;
pub mod store;

use serde::{Deserialize, Serialize};

/// syslog priorities 0 to 4 as words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Critical,
    Error,
    Warning,
}

impl Level {
    /// 0 to 2 are critical, 3 error, 4 warning; anything quieter is not an error.
    pub fn from_priority(p: u8) -> Option<Level> {
        match p {
            0..=2 => Some(Level::Critical),
            3 => Some(Level::Error),
            4 => Some(Level::Warning),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Critical => "critical",
            Level::Error => "error",
            Level::Warning => "warning",
        }
    }

    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "critical" | "crit" => Some(Level::Critical),
            "error" | "err" => Some(Level::Error),
            "warning" | "warn" => Some(Level::Warning),
            _ => None,
        }
    }
}

/// One error, from any path (journal, ingest, check-in).
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorEvent {
    pub host: String,
    /// The unit, program or job it came from, e.g. "nginx.service", "kernel", "checkin:backup".
    pub source: String,
    pub level: Level,
    pub message: String,
    /// Unix seconds.
    pub at: u64,
}
