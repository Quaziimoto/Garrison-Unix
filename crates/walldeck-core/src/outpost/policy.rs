// SPDX-License-Identifier: GPL-3.0-or-later
//! Local policy: which fixes this machine allows, on top of a built-in deny list.

use std::path::Path;

use serde::Deserialize;

use super::protocol::{Refusal, unit_name};

/// Units no policy can make restartable or startable.
pub const BUILTIN_DENY: &[&str] = &[
    "sshd.service",
    "ssh.service",
    "NetworkManager.service",
    "systemd-*",
    "dbus*",
    "walldeck*",
    "getty@*",
    "serial-getty@*",
    "display-manager.service",
    "gdm.service",
    "sddm.service",
    "lightdm.service",
];

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Policy {
    pub fixes: bool,
    pub deny: Vec<String>,
    pub restart_allow: Vec<String>,
    pub start_allow: Vec<String>,
    pub journal_floor: String,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            fixes: true,
            deny: Vec::new(),
            restart_allow: Vec::new(),
            start_allow: Vec::new(),
            journal_floor: "500M".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    Ok(Policy),
    Broken(String),
}

/// Exact match, or a trailing `*` as a prefix match. Nothing else.
pub fn matches(pattern: &str, unit: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => unit.starts_with(prefix),
        None => pattern == unit,
    }
}

/// Normalize one list entry: patterns keep their `*` and get no suffix.
fn normalize_entry(entry: &str) -> Result<String, String> {
    let checked = match entry.strip_suffix('*') {
        Some(prefix) => unit_name(prefix).map(|_| entry.to_string()),
        None => unit_name(entry),
    };
    checked.map_err(|e| format!("bad unit entry {entry:?}: {e:?}"))
}

fn normalize_list(list: &[String]) -> Result<Vec<String>, String> {
    list.iter().map(|e| normalize_entry(e)).collect()
}

fn valid_floor(s: &str) -> bool {
    match s.strip_suffix(['K', 'M', 'G']) {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

pub fn load(path: &Path) -> Loaded {
    let broken = |why: String| Loaded::Broken(format!("{}: {why}", path.display()));
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Ok(Policy::default()),
        Err(e) => return broken(e.to_string()),
    };
    let mut p: Policy = match toml::from_str(&text) {
        Ok(p) => p,
        Err(e) => return broken(e.to_string()),
    };
    if !valid_floor(&p.journal_floor) {
        return broken(format!(
            "journal_floor {:?} must look like 500M (digits then K, M or G)",
            p.journal_floor
        ));
    }
    for list in [&mut p.deny, &mut p.restart_allow, &mut p.start_allow] {
        match normalize_list(list) {
            Ok(n) => *list = n,
            Err(e) => return broken(e),
        }
    }
    Loaded::Ok(p)
}

impl Policy {
    /// True when the built-in list or the local deny list covers this unit.
    pub fn denied(&self, unit: &str) -> bool {
        BUILTIN_DENY.iter().any(|p| matches(p, unit)) || self.deny.iter().any(|p| matches(p, unit))
    }

    fn gate(&self, unit: &str) -> Result<(), Refusal> {
        if !self.fixes {
            return Err(Refusal::FixesOff);
        }
        if self.denied(unit) {
            return Err(Refusal::Denied(format!(
                "{unit} is on the deny list for this machine"
            )));
        }
        Ok(())
    }

    pub fn may_restart(&self, unit: &str, currently_failed: bool) -> Result<(), Refusal> {
        self.gate(unit)?;
        if currently_failed || self.restart_allow.iter().any(|p| matches(p, unit)) {
            Ok(())
        } else {
            Err(Refusal::Denied(format!(
                "{unit} is running and not listed in restart_allow, so it is not restarted"
            )))
        }
    }

    pub fn may_start(&self, unit: &str) -> Result<(), Refusal> {
        self.gate(unit)?;
        if self.start_allow.iter().any(|p| matches(p, unit)) {
            Ok(())
        } else {
            Err(Refusal::Denied(format!(
                "{unit} is not listed in start_allow"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outpost::protocol::Refusal;

    #[test]
    fn builtin_deny_cannot_be_lifted() {
        let p: Policy =
            toml::from_str(r#"restart_allow = ["sshd.service", "walldeck.service"]"#).unwrap();
        assert!(matches!(
            p.may_restart("sshd.service", true),
            Err(Refusal::Denied(_))
        ));
        assert!(matches!(
            p.may_restart("walldeck-kiosk.service", true),
            Err(Refusal::Denied(_))
        ));
        assert!(matches!(
            p.may_restart("systemd-journald.service", true),
            Err(Refusal::Denied(_))
        ));
        assert!(matches!(
            p.may_restart("getty@tty1.service", true),
            Err(Refusal::Denied(_))
        ));
    }

    #[test]
    fn restart_rules() {
        let p: Policy = toml::from_str(
            r#"restart_allow = ["nginx.service"]
deny = ["postgresql*"]"#,
        )
        .unwrap();
        assert!(p.may_restart("nginx.service", false).is_ok());
        assert!(p.may_restart("jellyfin.service", true).is_ok());
        assert!(p.may_restart("jellyfin.service", false).is_err());
        assert!(p.may_restart("postgresql@16.service", true).is_err());
    }

    #[test]
    fn fixes_off_wins() {
        let p: Policy = toml::from_str("fixes = false").unwrap();
        assert_eq!(p.may_restart("nginx.service", true), Err(Refusal::FixesOff));
    }

    #[test]
    fn start_needs_listing() {
        let p: Policy = toml::from_str(r#"start_allow = ["nightly-backup.service"]"#).unwrap();
        assert!(p.may_start("nightly-backup.service").is_ok());
        assert!(p.may_start("other.service").is_err());
    }

    #[test]
    fn load_missing_and_broken() {
        let dir = std::env::temp_dir().join(format!("outpost-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            matches!(load(&dir.join("none.toml")), Loaded::Ok(p) if p.fixes && p.journal_floor == "500M")
        );
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "fixes = maybe").unwrap();
        assert!(matches!(load(&bad), Loaded::Broken(m) if m.contains("bad.toml")));
        std::fs::write(&bad, r#"journal_floor = "lots""#).unwrap();
        assert!(matches!(load(&bad), Loaded::Broken(_)));
        std::fs::write(&bad, r#"deny = ["-x"]"#).unwrap();
        assert!(matches!(load(&bad), Loaded::Broken(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn suffixless_entries_normalize_and_matches_is_prefix_only() {
        let dir = std::env::temp_dir().join(format!("outpost-policy-n-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("p.toml");
        std::fs::write(&f, r#"restart_allow = ["nginx"]"#).unwrap();
        let Loaded::Ok(p) = load(&f) else {
            panic!("broken")
        };
        assert!(p.may_restart("nginx.service", false).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches("a*", "abc"));
        assert!(!matches("a*c", "abc"));
        assert!(!matches("abc", "abcd"));
        assert!(p.denied("sshd.service") && !p.denied("nginx.service"));
    }
}
