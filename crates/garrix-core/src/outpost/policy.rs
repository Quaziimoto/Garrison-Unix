// SPDX-License-Identifier: GPL-3.0-or-later
//! Local policy: which fixes this machine allows, on top of a built-in deny list.

use std::path::Path;

use serde::Deserialize;

use super::protocol::{Refusal, unit_name};

/// Units no policy can make restartable or startable.
/// The outpost checks the requested name, the unit's resolved `Id` and every one
/// of its `Names`, so an alias (`autovt@tty2` for `getty@tty2.service`) is caught too.
pub const BUILTIN_DENY: &[&str] = &[
    "sshd.service",
    "ssh.service",
    "networking.service",
    "NetworkManager*",
    "dhcpcd*",
    "wpa_supplicant*",
    "iwd.service",
    "connman*",
    "ssh.socket",
    "sshd.socket",
    "tailscaled*",
    "wg-quick@*",
    "ifup@*",
    "systemd-*",
    "dbus*",
    "garrix*",
    "getty@*",
    "serial-getty@*",
    "autovt@*",
    "user@*",
    "display-manager.service",
    "gdm.service",
    "gdm3.service",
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

/// True when this process runs as root (the outpost under sudo).
pub fn running_as_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

const NOT_ROOT_ONLY: &str = "must be owned by root and not writable by group or others";

/// A file or directory root may trust: owned by uid 0, no group or other write bit.
pub fn root_only(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

/// Whether `meta` passes [`root_only`]; the error names `path`.
fn check_root_only(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if root_only(meta.uid(), meta.mode()) {
        Ok(())
    } else {
        Err(format!("{}: {NOT_ROOT_ONLY}", path.display()))
    }
}

/// Read the policy. Run as root, the file and its directory must be root's alone
/// (see [`root_only`]), or nobody but root could have written what it allows.
pub fn load(path: &Path) -> Loaded {
    load_as(path, running_as_root())
}

fn load_as(path: &Path, as_root: bool) -> Loaded {
    let broken = |why: String| Loaded::Broken(format!("{}: {why}", path.display()));
    if as_root {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        match std::fs::metadata(parent) {
            Ok(m) => {
                if let Err(e) = check_root_only(parent, &m) {
                    return Loaded::Broken(e);
                }
            }
            // no directory, so no file either: defaults
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Loaded::Ok(Policy::default());
            }
            Err(e) => return Loaded::Broken(format!("{}: {e}", parent.display())),
        }
        // not following a symlink: a link's own mode is 0777, so one is refused
        match std::fs::symlink_metadata(path) {
            Ok(m) => {
                if let Err(e) = check_root_only(path, &m) {
                    return Loaded::Broken(e);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Loaded::Ok(Policy::default());
            }
            Err(e) => return broken(e.to_string()),
        }
    }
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
        if !unit.ends_with(".service") {
            return Err(Refusal::Denied(format!(
                "{unit} is not a .service unit; only services are restarted"
            )));
        }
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
            toml::from_str(r#"restart_allow = ["sshd.service", "garrix.service"]"#).unwrap();
        assert!(matches!(
            p.may_restart("sshd.service", true),
            Err(Refusal::Denied(_))
        ));
        assert!(matches!(
            p.may_restart("garrix-kiosk.service", true),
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
        for unit in [
            "networking.service",
            "NetworkManager-wait-online.service",
            "dhcpcd.service",
            "wpa_supplicant@wlan0.service",
            "iwd.service",
            "connman.service",
            "user@1000.service",
            "autovt@tty2.service",
            "gdm3.service",
        ] {
            assert!(p.denied(unit), "{unit}");
        }
    }

    #[test]
    fn denied_units_include_owner_additions() {
        let p = Policy::default();
        for unit in [
            "ssh.socket",
            "sshd.socket",
            "tailscaled.service",
            "wg-quick@wg0.service",
            "ifup@eth0.service",
        ] {
            assert!(p.denied(unit), "{unit}");
        }
    }

    #[test]
    fn restart_only_services() {
        let p = Policy::default();
        for unit in ["backup.timer", "data.mount"] {
            assert_eq!(
                p.may_restart(unit, true),
                Err(Refusal::Denied(format!(
                    "{unit} is not a .service unit; only services are restarted"
                )))
            );
        }
        assert!(p.may_restart("nginx.service", true).is_ok());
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
            matches!(load_as(&dir.join("none.toml"), false), Loaded::Ok(p) if p.fixes && p.journal_floor == "500M")
        );
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "fixes = maybe").unwrap();
        assert!(matches!(load_as(&bad, false), Loaded::Broken(m) if m.contains("bad.toml")));
        std::fs::write(&bad, r#"journal_floor = "lots""#).unwrap();
        assert!(matches!(load_as(&bad, false), Loaded::Broken(_)));
        std::fs::write(&bad, r#"deny = ["-x"]"#).unwrap();
        assert!(matches!(load_as(&bad, false), Loaded::Broken(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn suffixless_entries_normalize_and_matches_is_prefix_only() {
        let dir = std::env::temp_dir().join(format!("outpost-policy-n-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("p.toml");
        std::fs::write(&f, r#"restart_allow = ["nginx"]"#).unwrap();
        let Loaded::Ok(p) = load_as(&f, false) else {
            panic!("broken")
        };
        assert!(p.may_restart("nginx.service", false).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches("a*", "abc"));
        assert!(!matches("a*c", "abc"));
        assert!(!matches("abc", "abcd"));
        assert!(p.denied("sshd.service") && !p.denied("nginx.service"));
    }

    #[test]
    fn root_only_owner_and_mode() {
        assert!(root_only(0, 0o100644));
        assert!(root_only(0, 0o100600));
        assert!(root_only(0, 0o040755));
        assert!(!root_only(0, 0o100664), "group-writable file");
        assert!(!root_only(0, 0o100646), "other-writable file");
        assert!(!root_only(1000, 0o100644), "not root's");
        assert!(!root_only(0, 0o040775), "group-writable dir");
        assert!(!root_only(0, 0o041777), "world-writable dir, sticky or not");
    }

    #[test]
    fn as_root_refuses_files_root_does_not_own_alone() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return; // the files below would be root's and pass
        }
        let dir = std::env::temp_dir().join(format!("outpost-policy-r-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = dir.join("outpost.toml");
        // the directory is not root's: refused, file or no file, naming the directory
        let r = load_as(&f, true);
        assert!(
            matches!(&r, Loaded::Broken(m) if m.contains(NOT_ROOT_ONLY) && m.starts_with(&*dir.to_string_lossy())),
            "{r:?}"
        );
        std::fs::write(&f, "fixes = false").unwrap();
        assert!(matches!(load_as(&f, true), Loaded::Broken(_)));
        // the same file is fine when not checking (tests, a non-root caller)
        assert!(matches!(load_as(&f, false), Loaded::Ok(p) if !p.fixes));
        // no directory at all: defaults
        let gone = dir.join("nowhere").join("outpost.toml");
        assert!(matches!(load_as(&gone, true), Loaded::Ok(p) if p.fixes));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
