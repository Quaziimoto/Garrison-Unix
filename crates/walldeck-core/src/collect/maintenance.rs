// SPDX-License-Identifier: GPL-3.0-or-later
//! Housekeeping: late check-ins, aging the wall's error list, pruning old groups.
use crate::errors::checkins;
use crate::hub::Hub;
use crate::state::now_unix;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Every minute: late check-ins, aging the wall's error list; every hour: pruning.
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
        }
        hub.refresh_errors();
    }
}
