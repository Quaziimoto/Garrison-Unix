// SPDX-License-Identifier: GPL-3.0-or-later
//! The rate-limit ledger: per-machine limits on fixes, kept on disk under a file lock.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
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
/// limit is reached. The attempt is recorded before the fix runs.
///
/// The whole read-decide-write happens under an exclusive `flock` on a sibling
/// `<ledger>.lock`, so concurrent outpost processes cannot race past the limit.
/// The new ledger is written to a temp file in the same directory, synced and
/// renamed over the old one, so a crash or a full disk never leaves a short or
/// empty ledger behind (which would reset the limits). Anything unexpected
/// (a garbled file, a symlink, a directory or FIFO in its place, a failed write)
/// is [`Refusal::LedgerBroken`] and the old file is kept as it was.
pub fn take(path: &Path, key: &str, limit: Limit, now: u64) -> Result<(), Refusal> {
    let broken = |why: &dyn std::fmt::Display| {
        Refusal::LedgerBroken(format!(
            "{}: {why}; delete {} to reset the rate limits",
            path.display(),
            path.display()
        ))
    };
    let dir = match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(d) => d,
        None => Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| broken(&"the ledger path has no file name"))?
        .to_string_lossy()
        .into_owned();
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| broken(&e))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(dir.join(format!("{name}.lock")))
        .map_err(|e| broken(&e))?;
    lock_exclusive(&lock).map_err(|e| broken(&e))?;

    let mut ledger = read_ledger(path).map_err(|e| broken(&e))?;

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
    replace(dir, &name, path, out.as_bytes()).map_err(|e| broken(&e))?;
    // The lock is released when `lock` is dropped.
    Ok(())
}

type Entries = BTreeMap<String, Vec<u64>>;

/// The ledger as it is on disk; a missing file is an empty ledger.
///
/// Opened with `O_NOFOLLOW` (a symlink fails) and `O_NONBLOCK` (a FIFO opens
/// at once instead of waiting for a writer); then anything that is not a
/// regular file is refused, checked on the open descriptor itself.
fn read_ledger(path: &Path) -> std::io::Result<Entries> {
    use std::io::{Error, ErrorKind};
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Entries::new()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.file_type().is_file() {
        return Err(Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    if text.trim().is_empty() {
        return Ok(Entries::new());
    }
    serde_json::from_str(&text).map_err(|e| Error::new(ErrorKind::InvalidData, e))
}

/// Write `bytes` to a new temp file next to `path`, sync it, rename it over
/// `path`, then sync the directory. On any failure `path` is left as it was.
fn replace(dir: &Path, name: &str, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    let written = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true) // O_CREAT | O_EXCL
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    File::open(dir)?.sync_all()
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
        let r = take(&p, "x", l, 1);
        assert!(
            matches!(&r, Err(Refusal::LedgerBroken(m))
                if m.ends_with(&format!("delete {} to reset the rate limits", p.display()))),
            "{r:?}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{oops");
    }

    #[test]
    fn written_through_a_temp_file_with_a_separate_lock() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp("files");
        let l = Limit {
            max: 2,
            window_secs: 3600,
        };
        take(&p, "x", l, 1).unwrap();
        take(&p, "x", l, 2).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), r#"{"x":[1,2]}"#);
        let mode = |f: &Path| std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(&p.with_file_name("ledger.json.lock")), 0o600);
        let mut left: Vec<String> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["ledger.json", "ledger.json.lock"],
            "no temp files left"
        );
    }

    /// Checked on the opened descriptor: the FIFO is opened with `O_NONBLOCK`,
    /// so it neither hangs waiting for a writer nor counts as an empty ledger.
    #[test]
    fn directory_fifo_or_symlink_in_its_place_is_broken() {
        let l = Limit {
            max: 2,
            window_secs: 3600,
        };
        let dir_case = tmp("is-dir");
        std::fs::create_dir_all(&dir_case).unwrap();
        let fifo_case = tmp("is-fifo");
        std::fs::create_dir_all(fifo_case.parent().unwrap()).unwrap();
        let c = std::ffi::CString::new(fifo_case.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path and a plain mode.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let link_case = tmp("is-link");
        std::fs::create_dir_all(link_case.parent().unwrap()).unwrap();
        let target = link_case.with_file_name("elsewhere.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &link_case).unwrap();
        for p in [&dir_case, &fifo_case, &link_case] {
            let (tx, rx) = std::sync::mpsc::channel();
            let q = p.clone();
            std::thread::spawn(move || tx.send(take(&q, "x", l, 1)).unwrap());
            let r = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("{} hung", p.display()));
            assert!(
                matches!(r, Err(Refusal::LedgerBroken(_))),
                "{}: {r:?}",
                p.display()
            );
            assert!(std::fs::symlink_metadata(p).is_ok(), "left in place");
        }
        assert!(dir_case.is_dir());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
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
