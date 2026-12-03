// SPDX-License-Identifier: GPL-3.0-or-later
//! Housekeeping: late check-ins, aging the wall's error list, pruning old groups, and
//! the daily backup.
use crate::errors::checkins;
use crate::hub::Hub;
use crate::state::now_unix;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const BACKUP_EVERY_SECS: u64 = 86_400;

/// Back up when the last one (remembered in the database, so restarts don't repeat it)
/// is a day old.
fn maybe_backup(hub: &Hub, cfg: &crate::config::Config, now: u64) {
    let Some(dir) = &cfg.backup.dir else { return };
    let last = hub
        .store()
        .meta("last_backup")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok());
    if last.is_some_and(|t| now.saturating_sub(t) < BACKUP_EVERY_SECS) {
        return;
    }
    let result = {
        let store = hub.store();
        crate::backup::run(&store, hub.config_path().map(|p| p.as_path()), dir, now)
            .and_then(|dest| crate::backup::prune(dir, cfg.backup.keep).map(|_| dest))
    };
    match &result {
        Ok(dest) => {
            tracing::info!("backup written to {}", dest.display());
            let _ = hub.store().set_meta("last_backup", &now.to_string());
        }
        Err(e) => tracing::warn!("backup failed: {e}"),
    }
    hub.update(|s| {
        if let Some(src) = s.sources.get_mut("backup") {
            src.record(now, result.map(|_| ()));
        }
    });
}

/// Every minute: late check-ins, aging the wall's error list, a backup when one is due;
/// every hour: pruning.
pub async fn run(hub: Arc<Hub>) {
    let mut raised: HashMap<String, u64> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    let mut last_prune = 0;
    loop {
        tick.tick().await;
        let cfg = hub.config();
        let now = now_unix();
        let started = hub.snapshot().started_at;
        for job in &cfg.checkins {
            let last = hub
                .store()
                .last_checkin(&job.name)
                .ok()
                .flatten()
                .map(|x| x.0);
            if checkins::should_raise(job, last, started, raised.get(&job.name).copied(), now) {
                raised.insert(job.name.clone(), now);
                hub.record_error(&checkins::missed(job, now));
            }
        }
        if now.saturating_sub(last_prune) >= 3600 {
            last_prune = now;
            match hub.store().prune(now, cfg.errors.retention_days) {
                Ok(n) if n > 0 => tracing::info!("pruned {n} old error groups"),
                Ok(_) => {}
                Err(e) => tracing::error!("prune: {e}"),
            }
            match hub
                .store()
                .prune_caretaker(now, crate::caretaker::records::KEEP_DAYS)
            {
                Ok(n) if n > 0 => tracing::info!("pruned {n} old caretaker records"),
                Ok(_) => {}
                Err(e) => tracing::error!("caretaker prune: {e}"),
            }
            // the wall's 24 h counts and 7-day lists age even when nothing happens
            hub.refresh_caretaker();
        }
        maybe_backup(&hub, &cfg, now);
        hub.refresh_errors();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn backup_runs_once_a_day_and_reports_failure() {
        let dir = std::env::temp_dir().join(format!("walldeck-maint-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg: Config = toml::from_str(&format!(
            "[backup]\ndir = \"{}\"\nkeep = 2\n",
            dir.display()
        ))
        .unwrap();
        let hub = Hub::new(cfg.clone(), false);
        let t0 = 1_800_000_000;
        maybe_backup(&hub, &cfg, t0);
        maybe_backup(&hub, &cfg, t0 + 3600); // same day: nothing
        maybe_backup(&hub, &cfg, t0 + 86_400);
        maybe_backup(&hub, &cfg, t0 + 2 * 86_400);
        let n = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(n, 2, "daily, and only `keep` of them");
        assert_eq!(hub.snapshot().sources["backup"].last_error, None);
        assert_eq!(
            hub.store().meta("last_backup").unwrap(),
            Some((t0 + 2 * 86_400).to_string())
        );

        // a dir that can't be made (a file is in the way) shows as a failed backup
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, "x").unwrap();
        let bad: Config =
            toml::from_str(&format!("[backup]\ndir = \"{}\"\n", blocked.display())).unwrap();
        let hub2 = Hub::new(bad.clone(), false);
        maybe_backup(&hub2, &bad, t0);
        assert!(
            hub2.snapshot().sources["backup"]
                .last_error
                .as_deref()
                .unwrap()
                .contains("can't create")
        );
    }
}
