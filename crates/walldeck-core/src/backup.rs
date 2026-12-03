// SPDX-License-Identifier: GPL-3.0-or-later
//! Daily backups: walldeck.toml and the error database, into dated folders, oldest pruned.
use crate::errors::store::Store;
use std::path::{Path, PathBuf};

pub const PREFIX: &str = "walldeck-";

/// "2026-12-01-0330" (UTC), so names sort by time.
pub fn stamp(unix: u64) -> String {
    let (y, m, d, hh, mm) = utc(unix);
    format!("{y:04}-{m:02}-{d:02}-{hh:02}{mm:02}")
}

/// Year, month, day, hour and minute (UTC) of a unix time.
pub fn utc(unix: u64) -> (i64, i64, i64, u64, u64) {
    let days = (unix / 86400) as i64;
    let secs = unix % 86400;
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, secs / 3600, secs % 3600 / 60)
}

/// Make `<dir>/walldeck-<stamp>/` with the config (if any) and a copy of the database.
pub fn run(store: &Store, config: Option<&Path>, dir: &Path, now: u64) -> Result<PathBuf, String> {
    let dest = dir.join(format!("{PREFIX}{}", stamp(now)));
    std::fs::create_dir_all(&dest).map_err(|e| format!("can't create {}: {e}", dest.display()))?;
    if let Some(cfg) = config.filter(|p| p.exists()) {
        std::fs::copy(cfg, dest.join("walldeck.toml"))
            .map_err(|e| format!("copying the config: {e}"))?;
    }
    let db = dest.join("errors.db");
    if db.exists() {
        // a second backup in the same minute: keep the first
        return Ok(dest);
    }
    store
        .backup_to(&db)
        .map_err(|e| format!("copying the error database: {e}"))?;
    Ok(dest)
}

/// Remove all but the newest `keep` backups. Only touches folders named `walldeck-…`.
pub fn prune(dir: &Path, keep: usize) -> Result<usize, String> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("can't read {}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(PREFIX))
        })
        .collect();
    found.sort();
    let extra = found.len().saturating_sub(keep);
    for p in &found[..extra] {
        std::fs::remove_dir_all(p).map_err(|e| format!("can't remove {}: {e}", p.display()))?;
    }
    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        assert_eq!(stamp(0), "1970-01-01-0000");
        assert_eq!(stamp(1_796_580_000), "2026-12-06-1800");
        assert_eq!(stamp(1_709_208_000 + 3_660), "2024-02-29-1301");
    }

    #[test]
    fn backup_and_prune_keep_the_newest_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("walldeck-backups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("live.toml");
        std::fs::write(&cfg, "[display]\ntitle = \"x\"\n").unwrap();
        std::fs::create_dir_all(dir.join("photos")).unwrap(); // someone else's folder
        let store = Store::in_memory();
        for day in 0..5u64 {
            let d = run(&store, Some(&cfg), &dir, 1_800_000_000 + day * 86400).unwrap();
            assert!(d.join("walldeck.toml").exists() && d.join("errors.db").exists());
        }
        assert_eq!(prune(&dir, 3).unwrap(), 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left.len(), 5, "3 backups + live.toml + photos: {left:?}");
        assert!(left.contains(&"photos".to_string()));
        assert!(left.contains(&format!("{PREFIX}{}", stamp(1_800_000_000 + 4 * 86400))));
        assert!(!left.contains(&format!("{PREFIX}{}", stamp(1_800_000_000))));
    }
}
