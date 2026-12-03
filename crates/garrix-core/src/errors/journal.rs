// SPDX-License-Identifier: GPL-3.0-or-later
//! Following a journal with `journalctl -f -o json`: this machine's own, or the directory
//! `systemd-journal-remote` writes other machines' journals into.
use super::{ErrorEvent, Level};
use serde_json::Value;

/// A parsed journal line: the event to keep (if any) and the cursor to resume after.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub event: Option<ErrorEvent>,
    pub cursor: Option<String>,
}

/// MESSAGE can be a string, or an array of bytes when it isn't valid UTF-8.
fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => {
            let bytes: Vec<u8> = a
                .iter()
                .filter_map(|b| b.as_u64().map(|b| b as u8))
                .collect();
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => None,
    }
}

/// Where an entry came from, most specific first.
fn source(j: &Value) -> String {
    let get = |k: &str| j.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    if get("_TRANSPORT") == Some("kernel") {
        return "kernel".into();
    }
    get("_SYSTEMD_USER_UNIT")
        .or_else(|| get("UNIT").filter(|_| get("SYSLOG_IDENTIFIER") == Some("systemd")))
        .or_else(|| get("_SYSTEMD_UNIT").filter(|u| !u.starts_with("user@") && *u != "init.scope"))
        .or_else(|| get("SYSLOG_IDENTIFIER"))
        .or_else(|| get("_COMM"))
        .unwrap_or("unknown")
        .to_string()
}

/// Does this warning-level line still matter? systemd reports a unit failing at warning.
fn warning_worth_keeping(j: &Value, message: &str) -> bool {
    j.get("SYSLOG_IDENTIFIER").and_then(Value::as_str) == Some("systemd")
        && message.contains("Failed with result")
}

/// Parse one line of `journalctl -o json`. Keeps priority err (3) or worse, plus failed units.
pub fn parse_line(line: &str) -> Option<Entry> {
    let j: Value = serde_json::from_str(line).ok()?;
    let cursor = j
        .get("__CURSOR")
        .and_then(Value::as_str)
        .map(str::to_string);
    let priority: u8 = j
        .get("PRIORITY")
        .and_then(Value::as_str)
        .and_then(|p| p.parse().ok())
        .unwrap_or(6);
    let message = j.get("MESSAGE").and_then(text).unwrap_or_default();
    let keep = match Level::from_priority(priority) {
        Some(Level::Warning) => warning_worth_keeping(&j, &message),
        Some(_) => !message.trim().is_empty(),
        None => false,
    };
    let event = keep.then(|| ErrorEvent {
        host: j
            .get("_HOSTNAME")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        source: source(&j),
        level: Level::from_priority(priority).unwrap_or(Level::Error),
        message: message.trim().to_string(),
        at: j
            .get("__REALTIME_TIMESTAMP")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<u64>().ok())
            .map(|us| us / 1_000_000)
            .unwrap_or_else(crate::state::now_unix),
    });
    Some(Entry { event, cursor })
}

/// The `journalctl` arguments to follow `dir` (or the local journal), resuming after `cursor`
/// or, on a first run, starting from now.
pub fn journalctl_args(dir: Option<&str>, cursor: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = [
        "--follow",
        "--output=json",
        "--priority=warning",
        "--no-pager",
        "--quiet",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if let Some(d) = dir {
        a.push(format!("--directory={d}"));
    }
    match cursor {
        Some(c) => a.push(format!("--after-cursor={c}")),
        None => a.push("--lines=0".into()),
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(fields: &[(&str, &str)]) -> String {
        let m: serde_json::Map<String, Value> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
            .collect();
        Value::Object(m).to_string()
    }

    #[test]
    fn keeps_errors_with_source_and_time() {
        let l = line(&[
            ("MESSAGE", "connect() failed (111: Connection refused)"),
            ("PRIORITY", "3"),
            ("_HOSTNAME", "rhel-server"),
            ("_SYSTEMD_UNIT", "nginx.service"),
            ("SYSLOG_IDENTIFIER", "nginx"),
            ("__REALTIME_TIMESTAMP", "1800000000123456"),
            ("__CURSOR", "s=abc;i=1"),
        ]);
        let e = parse_line(&l).unwrap();
        assert_eq!(e.cursor.as_deref(), Some("s=abc;i=1"));
        let ev = e.event.unwrap();
        assert_eq!(ev.host, "rhel-server");
        assert_eq!(ev.source, "nginx.service");
        assert_eq!(ev.level, Level::Error);
        assert_eq!(ev.at, 1_800_000_000);
    }

    #[test]
    fn drops_quiet_lines_but_keeps_cursor() {
        let e = parse_line(&line(&[
            ("MESSAGE", "hi"),
            ("PRIORITY", "6"),
            ("__CURSOR", "c"),
        ]))
        .unwrap();
        assert_eq!(e.event, None);
        assert_eq!(e.cursor.as_deref(), Some("c"));
        let w = line(&[
            ("MESSAGE", "low disk-ish"),
            ("PRIORITY", "4"),
            ("SYSLOG_IDENTIFIER", "foo"),
        ]);
        assert_eq!(parse_line(&w).unwrap().event, None);
    }

    #[test]
    fn failed_unit_warning_is_kept_under_the_unit() {
        let l = line(&[
            ("MESSAGE", "backup.service: Failed with result 'exit-code'."),
            ("PRIORITY", "4"),
            ("SYSLOG_IDENTIFIER", "systemd"),
            ("_SYSTEMD_UNIT", "init.scope"),
            ("UNIT", "backup.service"),
            ("_HOSTNAME", "nas"),
        ]);
        let ev = parse_line(&l).unwrap().event.unwrap();
        assert_eq!(ev.level, Level::Warning);
        assert_eq!(ev.source, "backup.service");
    }

    #[test]
    fn kernel_and_user_units() {
        let k = line(&[
            ("MESSAGE", "Out of memory: Killed process 4321"),
            ("PRIORITY", "3"),
            ("_TRANSPORT", "kernel"),
        ]);
        assert_eq!(parse_line(&k).unwrap().event.unwrap().source, "kernel");
        let u = line(&[
            ("MESSAGE", "crash"),
            ("PRIORITY", "2"),
            ("_SYSTEMD_UNIT", "user@1000.service"),
            ("_SYSTEMD_USER_UNIT", "app.service"),
        ]);
        let ev = parse_line(&u).unwrap().event.unwrap();
        assert_eq!(ev.source, "app.service");
        assert_eq!(ev.level, Level::Critical);
    }

    #[test]
    fn byte_array_message() {
        let l = r#"{"MESSAGE":[104,105,255],"PRIORITY":"3","_HOSTNAME":"a"}"#;
        assert_eq!(parse_line(l).unwrap().event.unwrap().message, "hi\u{fffd}");
    }

    #[test]
    fn garbage_is_none() {
        assert_eq!(parse_line("not json"), None);
    }

    #[test]
    fn args() {
        let a = journalctl_args(Some("/var/log/journal/remote"), None);
        assert!(a.contains(&"--directory=/var/log/journal/remote".to_string()));
        assert!(a.contains(&"--lines=0".to_string()));
        let a = journalctl_args(None, Some("s=1"));
        assert!(a.contains(&"--after-cursor=s=1".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("--directory")));
    }
}
