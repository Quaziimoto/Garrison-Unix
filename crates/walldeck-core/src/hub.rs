// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared `State` and the one place it is changed. Collectors (`crate::collect`)
//! and the HTTP layer write through `Hub`; `/api/events` listens to its version.
use crate::config::Config;
use crate::errors::store::{Group, GroupState, Recorded, Store};
use crate::errors::{ErrorEvent, checkins};
use crate::state::{ErrorsView, State, now_unix};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Duration;
use tokio::sync::{Semaphore, watch};

/// Holds the state; every change bumps a version that `/api/events` listens to.
pub struct Hub {
    state: RwLock<State>,
    config: RwLock<Arc<Config>>,
    version: watch::Sender<u64>,
    /// Never held while taking `state`, so the two locks can't deadlock.
    store: Mutex<Store>,
    /// Where team logos are cached; unset means no logos (the page shows initials).
    logo_dir: OnceLock<PathBuf>,
    /// The walldeck.toml being run, for backups; unset in demo mode.
    config_path: OnceLock<PathBuf>,
    /// One conversation with the model at a time (chat and, later, incidents).
    model_gate: Arc<Semaphore>,
    /// How long a request waits for the model, in milliseconds.
    model_wait_ms: AtomicU64,
}

/// How long a request waits for its turn with the model, unless changed.
pub const MODEL_WAIT: Duration = Duration::from_secs(60);

/// How many error groups the wall gets; the count says if there are more.
pub const ERRORS_SHOWN: usize = 20;

/// Why a check-in was refused.
#[derive(Debug, PartialEq)]
pub enum CheckinError {
    UnknownJob,
    Store(String),
}

impl Hub {
    /// With an in-memory error store (demo and tests).
    pub fn new(cfg: Config, demo: bool) -> Arc<Hub> {
        Hub::with_store(cfg, demo, Store::in_memory())
    }

    pub fn with_store(cfg: Config, demo: bool, store: Store) -> Arc<Hub> {
        let (version, _) = watch::channel(0);
        let hub = Arc::new(Hub {
            state: RwLock::new(State::new(&cfg, demo)),
            config: RwLock::new(Arc::new(cfg)),
            version,
            store: Mutex::new(store),
            logo_dir: OnceLock::new(),
            config_path: OnceLock::new(),
            model_gate: Arc::new(Semaphore::new(1)),
            model_wait_ms: AtomicU64::new(MODEL_WAIT.as_millis() as u64),
        });
        hub.refresh_errors();
        hub
    }

    pub fn set_logo_dir(&self, dir: PathBuf) {
        let _ = self.logo_dir.set(dir);
    }

    pub fn logo_dir(&self) -> Option<&PathBuf> {
        self.logo_dir.get()
    }

    pub fn set_config_path(&self, p: PathBuf) {
        let _ = self.config_path.set(p);
    }

    pub fn config_path(&self) -> Option<&PathBuf> {
        self.config_path.get()
    }

    /// The one permit for talking to the model.
    pub fn model_gate(&self) -> Arc<Semaphore> {
        self.model_gate.clone()
    }

    /// How long a request waits for [`Hub::model_gate`] before giving up.
    pub fn model_wait(&self) -> Duration {
        Duration::from_millis(self.model_wait_ms.load(Ordering::Relaxed))
    }

    pub fn set_model_wait(&self, d: Duration) {
        let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        self.model_wait_ms.store(ms, Ordering::Relaxed);
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    /// Like [`Hub::store`] but never panics: a poisoned lock is used as is.
    /// For `Drop` paths.
    pub fn store_lenient(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Store one error and update the wall. `None` if the store failed (logged).
    pub fn record_error(&self, ev: &ErrorEvent) -> Option<Recorded> {
        let r = self.store().record(ev);
        match r {
            Ok(x) => {
                self.refresh_errors();
                Some(x)
            }
            Err(e) => {
                tracing::error!("error store: {e}");
                None
            }
        }
    }

    /// Re-read the active groups (also ages out ones quiet for 24 h).
    pub fn refresh_errors(&self) {
        let now = now_unix();
        let view = {
            let st = self.store();
            ErrorsView {
                active: st.active(now, ERRORS_SHOWN).unwrap_or_default(),
                active_count: st.count_active(now).unwrap_or(0),
            }
        };
        self.update(|s| s.errors = view);
    }

    /// Acknowledge, mute or unmute a group. False when there is no such group.
    pub fn set_group_state(&self, id: i64, state: GroupState) -> bool {
        let ok = self
            .store()
            .set_state(id, state, now_unix())
            .unwrap_or(false);
        if ok {
            self.refresh_errors();
        }
        ok
    }

    pub fn groups(&self, all: bool, limit: usize) -> Vec<Group> {
        let st = self.store();
        if all {
            st.all(limit).unwrap_or_default()
        } else {
            st.active(now_unix(), limit).unwrap_or_default()
        }
    }

    /// A job checked in. A failure report becomes an error at once.
    pub fn checkin(&self, name: &str, ok: bool, message: Option<&str>) -> Result<(), CheckinError> {
        let cfg = self.config();
        let job = cfg
            .checkins
            .iter()
            .find(|j| j.name == name)
            .ok_or(CheckinError::UnknownJob)?;
        let now = now_unix();
        self.store()
            .checkin(name, now, ok)
            .map_err(|e| CheckinError::Store(e.to_string()))?;
        if !ok {
            self.record_error(&checkins::failed(job, message, now));
        }
        Ok(())
    }

    pub fn snapshot(&self) -> State {
        self.state.read().unwrap().clone()
    }

    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    /// Change the state, re-evaluate statuses, and tell listeners.
    pub fn update(&self, f: impl FnOnce(&mut State)) {
        let cfg = self.config();
        {
            let mut s = self.state.write().unwrap();
            f(&mut s);
            s.refresh(&cfg);
        }
        self.version.send_modify(|v| *v += 1);
    }

    pub fn set_config(&self, cfg: Config) {
        *self.config.write().unwrap() = Arc::new(cfg.clone());
        self.update(|s| s.apply_config(&cfg));
    }

    pub fn set_config_error(&self, e: Option<String>) {
        self.update(|s| s.config_error = e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn checkins_and_failures() {
        let cfg: Config =
            toml::from_str("[[checkin]]\nname = \"backup\"\nevery_hours = 24\nhost = \"nas\"\n")
                .unwrap();
        let hub = Hub::new(cfg, false);
        assert_eq!(
            hub.checkin("nope", true, None),
            Err(CheckinError::UnknownJob)
        );
        hub.checkin("backup", true, None).unwrap();
        assert_eq!(hub.snapshot().errors.active_count, 0);
        hub.checkin("backup", false, Some("rsync exit 23")).unwrap();
        let s = hub.snapshot();
        assert_eq!(s.errors.active_count, 1);
        assert_eq!(s.errors.active[0].message, "backup failed: rsync exit 23");
        let id = s.errors.active[0].id;
        assert!(hub.set_group_state(id, GroupState::Seen));
        assert_eq!(hub.snapshot().errors.active_count, 0);
        assert_eq!(hub.groups(true, 10).len(), 1);
    }
}
