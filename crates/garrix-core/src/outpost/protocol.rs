// SPDX-License-Identifier: GPL-3.0-or-later
//! The outpost's request/response protocol and input validation.
//!
//! One JSON request in, one JSON response out. Everything that comes from the
//! wire is validated here before any other code sees it.
use std::fmt;

use serde::{Deserialize, Serialize};

/// Largest request the outpost will read, in bytes.
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Longest accepted unit name, in bytes.
const MAX_UNIT_BYTES: usize = 128;

/// Tool names, in the order of [`Request`]'s variants.
const TOOLS: [&str; 10] = [
    "overview",
    "unit_status",
    "logs",
    "top_processes",
    "disk_usage",
    "cleanup_estimate",
    "restart_unit",
    "vacuum_journal",
    "clean_package_cache",
    "start_job",
];

/// Tools that take no arguments at all.
const NO_ARG_TOOLS: [&str; 5] = [
    "overview",
    "top_processes",
    "cleanup_estimate",
    "vacuum_journal",
    "clean_package_cache",
];

/// One request from the Pi. The tool set is closed.
///
/// Serializes to what [`parse_request`] reads back: tools without arguments
/// have no `args` at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "tool",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Request {
    Overview,
    UnitStatus {
        unit: String,
    },
    Logs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<Priority>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_minutes: Option<u32>,
    },
    TopProcesses,
    DiskUsage {
        mount: String,
    },
    CleanupEstimate,
    RestartUnit {
        unit: String,
    },
    VacuumJournal,
    CleanPackageCache,
    StartJob {
        unit: String,
    },
}

/// Journal priority filter (journalctl `-p`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Err,
    Warning,
    Notice,
    Info,
}

impl Priority {
    /// The value to pass to `journalctl -p`.
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Err => "err",
            Priority::Warning => "warning",
            Priority::Notice => "notice",
            Priority::Info => "info",
        }
    }
}

impl Request {
    /// True for tools that change the machine.
    pub fn is_fix(&self) -> bool {
        matches!(
            self,
            Request::RestartUnit { .. }
                | Request::VacuumJournal
                | Request::CleanPackageCache
                | Request::StartJob { .. }
        )
    }

    /// The tool's wire name.
    pub fn name(&self) -> &'static str {
        match self {
            Request::Overview => "overview",
            Request::UnitStatus { .. } => "unit_status",
            Request::Logs { .. } => "logs",
            Request::TopProcesses => "top_processes",
            Request::DiskUsage { .. } => "disk_usage",
            Request::CleanupEstimate => "cleanup_estimate",
            Request::RestartUnit { .. } => "restart_unit",
            Request::VacuumJournal => "vacuum_journal",
            Request::CleanPackageCache => "clean_package_cache",
            Request::StartJob { .. } => "start_job",
        }
    }
}

/// Why a request was not carried out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Refusal {
    UnknownTool(String),
    BadRequest(String),
    Denied(String),
    FixesOff,
    RateLimited { retry_after_secs: u64 },
    PolicyBroken(String),
    LedgerBroken(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::UnknownTool(t) => write!(f, "The outpost has no tool called {t:?}."),
            Refusal::BadRequest(why) => write!(f, "The request was not valid: {why}."),
            Refusal::Denied(what) => write!(f, "This machine does not allow that: {what}."),
            Refusal::FixesOff => write!(f, "Fixes are switched off on this machine."),
            Refusal::RateLimited { retry_after_secs } => write!(
                f,
                "That was done too recently; try again in {retry_after_secs} seconds."
            ),
            Refusal::PolicyBroken(why) => {
                write!(
                    f,
                    "The local policy file is unusable, so nothing was done: {why}."
                )
            }
            Refusal::LedgerBroken(why) => {
                write!(
                    f,
                    "The local ledger is unusable, so nothing was done: {why}."
                )
            }
        }
    }
}

/// The one JSON document the outpost prints back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub version: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub refused: Option<Refusal>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

impl Response {
    fn base(ok: bool) -> Response {
        Response {
            version: env!("CARGO_PKG_VERSION").to_string(),
            ok,
            data: None,
            refused: None,
            error: None,
        }
    }

    /// A successful answer.
    pub fn data(v: serde_json::Value) -> Response {
        Response {
            data: Some(v),
            ..Response::base(true)
        }
    }

    /// A refusal.
    pub fn refused(r: Refusal) -> Response {
        Response {
            refused: Some(r),
            ..Response::base(false)
        }
    }

    /// A failure while carrying out a valid request.
    pub fn error(msg: impl Into<String>) -> Response {
        Response {
            error: Some(msg.into()),
            ..Response::base(false)
        }
    }
}

fn bad(why: impl Into<String>) -> Refusal {
    Refusal::BadRequest(why.into())
}

/// Validate a systemd unit name; adds `.service` when there is no `.`.
pub fn unit_name(raw: &str) -> Result<String, Refusal> {
    if raw.is_empty() || raw.len() > MAX_UNIT_BYTES {
        return Err(bad("unit name must be 1 to 128 bytes"));
    }
    if raw.starts_with('-') {
        return Err(bad("unit name must not start with '-'"));
    }
    let ok = raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b':' | b'-'));
    if !ok {
        return Err(bad("unit name has characters that are not allowed"));
    }
    if raw.contains('.') {
        Ok(raw.to_string())
    } else {
        Ok(format!("{raw}.service"))
    }
}

fn check_mount(mount: &str) -> Result<(), Refusal> {
    if !mount.starts_with('/') {
        return Err(bad("mount must be an absolute path"));
    }
    if mount.contains('\0') || mount.split('/').any(|seg| seg == "..") {
        return Err(bad("mount must not contain '..'"));
    }
    Ok(())
}

/// Parse and validate one request; unit names come back normalized.
pub fn parse_request(bytes: &[u8]) -> Result<Request, Refusal> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(bad("request is too large"));
    }
    let mut value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| bad(format!("not valid JSON ({e})")))?;
    let obj = value
        .as_object_mut()
        .ok_or_else(|| bad("request must be a JSON object"))?;
    let tool = match obj.get("tool") {
        Some(serde_json::Value::String(t)) => t.clone(),
        _ => return Err(bad("request needs a string \"tool\"")),
    };
    if !TOOLS.contains(&tool.as_str()) {
        return Err(Refusal::UnknownTool(tool));
    }
    // Missing, null or empty args mean "no args".
    let empty = match obj.get("args") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Object(m)) => m.is_empty(),
        _ => false,
    };
    if empty {
        if NO_ARG_TOOLS.contains(&tool.as_str()) {
            obj.remove("args");
        } else if tool == "logs" {
            obj.insert("args".into(), serde_json::json!({}));
        }
    }
    let mut req: Request =
        serde_json::from_value(value).map_err(|e| bad(format!("malformed request ({e})")))?;
    match &mut req {
        Request::UnitStatus { unit }
        | Request::RestartUnit { unit }
        | Request::StartJob { unit } => *unit = unit_name(unit)?,
        Request::Logs {
            unit,
            since_minutes,
            ..
        } => {
            if let Some(u) = unit {
                *u = unit_name(u)?;
            }
            if let Some(m) = since_minutes
                && !(1..=1440).contains(m)
            {
                return Err(bad("since_minutes must be 1 to 1440"));
            }
        }
        Request::DiskUsage { mount } => check_mount(mount)?,
        _ => {}
    }
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_names() {
        assert_eq!(unit_name("nginx").unwrap(), "nginx.service");
        assert_eq!(unit_name("backup.timer").unwrap(), "backup.timer");
        assert_eq!(unit_name("getty@tty1").unwrap(), "getty@tty1.service");
        for bad in [
            "",
            "-H",
            "--now",
            "../x",
            "a b",
            "a;b",
            "a/b",
            &"x".repeat(129),
        ] {
            assert!(
                matches!(unit_name(bad), Err(Refusal::BadRequest(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn parses_and_normalizes() {
        let r = parse_request(br#"{"tool":"restart_unit","args":{"unit":"nginx"}}"#).unwrap();
        assert_eq!(
            r,
            Request::RestartUnit {
                unit: "nginx.service".into()
            }
        );
        assert!(r.is_fix());
        assert_eq!(
            parse_request(br#"{"tool":"overview"}"#).unwrap(),
            Request::Overview
        );
    }

    #[test]
    fn refuses_unknown_and_malformed() {
        assert_eq!(
            parse_request(br#"{"tool":"reboot"}"#).unwrap_err(),
            Refusal::UnknownTool("reboot".into())
        );
        assert!(matches!(
            parse_request(b"not json"),
            Err(Refusal::BadRequest(_))
        ));
        assert!(matches!(
            parse_request(br#"{"tool":"logs","args":{"since_minutes":0}}"#),
            Err(Refusal::BadRequest(_))
        ));
        assert!(matches!(
            parse_request(br#"{"tool":"disk_usage","args":{"mount":"/var/../etc"}}"#),
            Err(Refusal::BadRequest(_))
        ));
        assert!(matches!(
            parse_request(br#"{"tool":"overview","args":{},"extra":1}"#),
            Err(Refusal::BadRequest(_))
        ));
        assert!(matches!(
            parse_request(&vec![b' '; MAX_REQUEST_BYTES + 1]),
            Err(Refusal::BadRequest(_))
        ));
    }

    #[test]
    fn response_carries_version() {
        let j = serde_json::to_value(Response::refused(Refusal::FixesOff)).unwrap();
        assert_eq!(j["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(j["ok"], false);
        assert_eq!(j["refused"]["kind"], "fixes_off");
    }

    #[test]
    fn empty_args_means_no_args() {
        for body in [
            &br#"{"tool":"overview","args":{}}"#[..],
            br#"{"tool":"overview","args":null}"#,
        ] {
            assert_eq!(parse_request(body).unwrap(), Request::Overview);
        }
        assert!(matches!(
            parse_request(br#"{"tool":"overview","args":{"x":1}}"#),
            Err(Refusal::BadRequest(_))
        ));
        assert!(matches!(
            parse_request(br#"{"tool":"logs"}"#),
            Ok(Request::Logs { unit: None, .. })
        ));
        assert!(matches!(
            parse_request(br#"{"tool":"restart_unit","args":{}}"#),
            Err(Refusal::BadRequest(_))
        ));
    }
}
