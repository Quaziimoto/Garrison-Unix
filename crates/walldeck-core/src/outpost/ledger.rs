// SPDX-License-Identifier: GPL-3.0-or-later
//! The rate-limit ledger: per-machine limits on fixes, kept on disk under a file lock.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use super::protocol::{Refusal, Request};

/// Entries older than this are dropped whenever the ledger is written.
const KEEP_SECS: u64 = 24 * 3600;

/// At most `max` attempts per `window_secs` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub max: usize,
    pub window_secs: u64,
}

/// The ledger key and limit for a fix; `None` for read-only requests.
pub fn limit_for(req: &Request) -> Option<(String, Limit)> {
    const HOURLY_TWICE: Limit = Limit {
        max: 2,
        window_secs: 3600,
    };
    const SIX_HOURLY_ONCE: Limit = Limit {
        max: 1,
        window_secs: 21600,
    };
    match req {
        Request::RestartUnit { unit } => Some((format!("restart:{unit}"), HOURLY_TWICE)),
        Request::StartJob { unit } => Some((format!("start:{unit}"), HOURLY_TWICE)),
        Request::VacuumJournal => Some(("vacuum_journal".into(), SIX_HOURLY_ONCE)),
        Request::CleanPackageCache => Some(("clean_package_cache".into(), SIX_HOURLY_ONCE)),
        Request::Overview
        | Request::UnitStatus { .. }
        | Request::Logs { .. }
        | Request::TopProcesses
        | Request::DiskUsage { .. }
        | Request::CleanupEstimate => None,
    }
}

/// Record an attempt at `key` at time `now` (unix seconds), or refuse if the
/// limit is reached. The whole read-modify-write happens under an exclusive
/// `flock` on the ledger file, so concurrent outpost processes cannot race
/// past the limit. The attempt is recorded before the fix runs.
pub fn take(path: &Path, key: &str, limit: Limit, now: u64) -> Result<(), Refusal> {
    let broken =
        |why: &dyn std::fmt::Display| Refusal::LedgerBroken(format!("{}: {why}", path.display()));

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| broken(&e))?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| broken(&e))?;
    lock_exclusive(&file).map_err(|e| broken(&e))?;

    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|e| broken(&e))?;
    let mut ledger: BTreeMap<String, Vec<u64>> = if text.trim().is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_str(&text).map_err(|e| broken(&e))?
    };

    // A future entry (clock went backwards) counts as recent.
    let recent = |t: &u64| now.saturating_sub(*t) < limit.window_secs;
    let entries = ledger.get(key).map(Vec::as_slice).unwrap_or_default();
    if entries.iter().filter(|t| recent(t)).count() >= limit.max {
        let oldest = entries.iter().copied().filter(|t| recent(t)).min();
        let retry_after_secs = oldest
            .map(|t| t.saturating_add(limit.window_secs).saturating_sub(now))
            .unwrap_or(limit.window_secs);
        return Err(Refusal::RateLimited { retry_after_secs });
    }

    ledger.entry(key.to_owned()).or_default().push(now);
    for times in ledger.values_mut() {
        times.retain(|t| now.saturating_sub(*t) < KEEP_SECS);
    }
    ledger.retain(|_, times| !times.is_empty());

    let out = serde_json::to_string(&ledger).map_err(|e| broken(&e))?;
    file.set_len(0).map_err(|e| broken(&e))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| broken(&e))?;
    file.write_all(out.as_bytes()).map_err(|e| broken(&e))?;
    file.sync_all().map_err(|e| broken(&e))?;
    // The lock is released when `file` is dropped.
    Ok(())
}

/// Block until this open file description holds an exclusive `flock`.
fn lock_exclusive(file: &File) -> std::io::Result<()> {
    loop {
        // SAFETY: `flock` takes a plain fd and an int flag; the fd is valid
        // for the duration of the call because `file` is borrowed.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("outpost-ledger-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("ledger.json")
    }

    #[test]
    fn limits_per_key_and_window() {
        let p = tmp("window");
        let l = Limit {
            max: 2,
            window_secs: 3600,
        };
        assert!(take(&p, "restart:a.service", l, 1000).is_ok());
        assert!(take(&p, "restart:a.service", l, 1100).is_ok());
        assert_eq!(
            take(&p, "restart:a.service", l, 1200),
            Err(Refusal::RateLimited {
                retry_after_secs: 3400
            })
        );
        assert!(take(&p, "restart:b.service", l, 1200).is_ok());
        assert!(take(&p, "restart:a.service", l, 4600).is_ok()); // first entry aged out
    }

    #[test]
    fn clock_going_backwards_still_counts() {
        let p = tmp("clock");
        let l = Limit {
            max: 1,
            window_secs: 21600,
        };
        take(&p, "vacuum_journal", l, 50_000).unwrap();
        assert!(matches!(
            take(&p, "vacuum_journal", l, 10_000),
            Err(Refusal::RateLimited { .. })
        ));
    }

    #[test]
    fn garbled_ledger_refuses_and_is_kept() {
        let p = tmp("garbled");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{oops").unwrap();
        let l = Limit {
            max: 2,
            window_secs: 3600,
        };
        assert!(matches!(take(&p, "x", l, 1), Err(Refusal::LedgerBroken(_))));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{oops");
    }

    #[test]
    fn concurrent_restarts_respect_limit() {
        let p = tmp("race");
        let l = Limit {
            max: 2,
            window_secs: 3600,
        };
        let ok = std::thread::scope(|s| {
            (0..8)
                .map(|_| s.spawn(|| take(&p, "restart:a.service", l, 1000).is_ok()))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter(|ok| *ok)
                .count()
        });
        assert_eq!(ok, 2);
    }

    #[test]
    fn limits_match_spec() {
        let r = limit_for(&Request::RestartUnit {
            unit: "a.service".into(),
        })
        .unwrap();
        assert_eq!(
            (r.0.as_str(), r.1.max, r.1.window_secs),
            ("restart:a.service", 2, 3600)
        );
        assert_eq!(
            limit_for(&Request::VacuumJournal).unwrap().1.window_secs,
            21600
        );
        assert!(limit_for(&Request::Overview).is_none());
    }
}
