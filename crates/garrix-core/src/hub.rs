// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared `State` and the one place it is changed. Collectors (`crate::collect`)
//! and the HTTP layer write through `Hub`; `/api/events` listens to its version.
use crate::caretaker::records::{Incident, IncidentState, Outcome};
use crate::config::Config;
use crate::errors::store::{Group, GroupState, Recorded, Store};
use crate::errors::{ErrorEvent, checkins};
use crate::state::{ErrorsView, IncidentLine, State, now_unix};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

/// Holds the state; every change bumps a version that `/api/events` listens to.
pub struct Hub {
    state: RwLock<State>,
    config: RwLock<Arc<Config>>,
    version: watch::Sender<u64>,
    /// Never held while taking `state`, so the two locks can't deadlock.
    store: Mutex<Store>,
    /// Where team logos are cached; unset means no logos (the page shows initials).
    logo_dir: OnceLock<PathBuf>,
    /// The garrix.toml being run, for backups; unset in demo mode.
    config_path: OnceLock<PathBuf>,
    /// One conversation with the model at a time (chat and, later, incidents).
    model_gate: Arc<Semaphore>,
    /// How long a request waits for the model, in milliseconds.
    model_wait_ms: AtomicU64,
    /// Chats waiting for [`Hub::model_gate`]; background work waits while any are.
    foreground: Arc<AtomicUsize>,
}

/// Counts one chat waiting for the model while it lives. See [`Hub::foreground`].
pub struct Foreground(Arc<AtomicUsize>);

impl Drop for Foreground {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How often background work looks again for its turn with the model.
const BACKGROUND_POLL: Duration = Duration::from_millis(500);

/// How long a request waits for its turn with the model, unless changed.
pub const MODEL_WAIT: Duration = Duration::from_secs(120);

/// The longest one background (incident) turn may hold the model: 10 s under
/// [`MODEL_WAIT`], so a chat that waits behind it still gets its turn.
pub const BACKGROUND_TURN: Duration = Duration::from_secs(MODEL_WAIT.as_secs() - 10);

/// The meta key of the last daily summary.
pub const DAILY_KEY: &str = "caretaker_daily";
/// The wall lists incidents from this many days.
pub const CARETAKER_DAYS: u64 = 7;
/// Most incidents in each of the wall's caretaker lists.
const CARETAKER_LINES: usize = 5;
/// Incidents looked through for `recent`.
const CARETAKER_SCAN: usize = 200;
/// Most characters of an incident's line on the wall.
const LINE_CHARS: usize = 160;

/// An incident as the wall's one-line entry (also used by the summary API).
pub fn incident_line(i: &Incident) -> IncidentLine {
    let first = i
        .recap
        .as_deref()
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let line = match first.char_indices().nth(LINE_CHARS) {
        None => first.to_string(),
        Some(_) => {
            let mut s: String = first.chars().take(LINE_CHARS - 1).collect();
            s.push('…');
            s
        }
    };
    IncidentLine {
        id: i.id,
        host: i.host.clone(),
        outcome: i.outcome.map(Outcome::as_str).unwrap_or("").to_string(),
        at: i.closed_at.unwrap_or(i.opened_at),
        line,
    }
}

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
            foreground: Arc::new(AtomicUsize::new(0)),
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

    /// Hold this while a chat waits for [`Hub::model_gate`]: background work lets it go first.
    pub fn foreground(&self) -> Foreground {
        self.foreground.fetch_add(1, Ordering::SeqCst);
        Foreground(self.foreground.clone())
    }

    /// The model permit for background work: only while no chat is waiting for it.
    /// Looks every 500 ms, so a waiting chat always gets the model first.
    pub async fn background_permit(&self) -> OwnedSemaphorePermit {
        loop {
            if self.foreground.load(Ordering::SeqCst) == 0
                && let Ok(p) = self.model_gate.clone().try_acquire_owned()
            {
                // a chat that began waiting just now still goes first
                if self.foreground.load(Ordering::SeqCst) == 0 {
                    return p;
                }
            }
            tokio::time::sleep(BACKGROUND_POLL).await;
        }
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

    /// Rebuild the wall's caretaker view from the store: what waits on the owner, recent
    /// suggestions already marked done, the quiet count and the daily summary. Keeps `enabled`, `model_ok`
    /// and `investigating`.
    pub fn refresh_caretaker(&self) {
        let now = now_unix();
        let week = now.saturating_sub(CARETAKER_DAYS * 86400);
        let (waiting, waiting_total, recent, quiet, daily) = {
            let st = self.store();
            let all_waiting = st.waiting_on_owner(week).unwrap_or_default();
            let waiting: Vec<IncidentLine> = all_waiting
                .iter()
                .take(CARETAKER_LINES)
                .map(incident_line)
                .collect();
            let recent: Vec<IncidentLine> = st
                .incidents(week, CARETAKER_SCAN)
                .unwrap_or_default()
                .iter()
                .filter(|i| {
                    i.state == IncidentState::Closed
                        && matches!(
                            i.outcome,
                            Some(Outcome::Recommend | Outcome::NeedsYou | Outcome::Fixed)
                        )
                        && !all_waiting.iter().any(|w| w.id == i.id)
                })
                .take(CARETAKER_LINES)
                .map(incident_line)
                .collect();
            let quiet = st
                .outcome_counts(now.saturating_sub(86400))
                .unwrap_or_default()
                .get(Outcome::NoAction.as_str())
                .copied()
                .unwrap_or(0);
            let daily = st.meta(DAILY_KEY).ok().flatten();
            (waiting, all_waiting.len() as u64, recent, quiet, daily)
        };
        self.update(|s| {
            let v = &mut s.caretaker;
            v.waiting = waiting;
            v.waiting_total = waiting_total;
            v.recent = recent;
            v.quiet_24h = quiet;
            v.daily = daily;
        });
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

    #[tokio::test(start_paused = true)]
    async fn chat_gets_the_model_between_incident_turns() {
        use tokio::time::{Instant, sleep};
        let hub = Hub::new(Config::default(), false);
        let turns = Arc::new(AtomicUsize::new(0));
        let bg = {
            let (hub, turns) = (hub.clone(), turns.clone());
            tokio::spawn(async move {
                loop {
                    let p = hub.background_permit().await;
                    turns.fetch_add(1, Ordering::SeqCst);
                    sleep(Duration::from_millis(200)).await;
                    drop(p);
                }
            })
        };
        sleep(Duration::from_millis(50)).await;
        assert_eq!(
            turns.load(Ordering::SeqCst),
            1,
            "a background turn is running"
        );
        let asked = Instant::now();
        let fg = hub.foreground();
        let permit = hub.model_gate().acquire_owned().await.unwrap();
        assert!(
            asked.elapsed() <= Duration::from_millis(400),
            "{:?}",
            asked.elapsed()
        );
        let seen = turns.load(Ordering::SeqCst);
        // the chat ends, but it is still counted as waiting: background stays out
        sleep(Duration::from_millis(300)).await;
        drop(permit);
        sleep(Duration::from_secs(2)).await;
        assert_eq!(
            turns.load(Ordering::SeqCst),
            seen,
            "no turn while a chat waits"
        );
        drop(fg);
        sleep(Duration::from_millis(600)).await;
        assert!(
            turns.load(Ordering::SeqCst) > seen,
            "background goes on afterwards"
        );
        bg.abort();
    }

    #[tokio::test]
    async fn caretaker_view_from_the_store() {
        use crate::caretaker::records::Outcome;
        let hub = Hub::new(Config::default(), false);
        let now = now_unix();
        let long = "x".repeat(300);
        let ids: Vec<i64> = {
            let mut st = hub.store();
            let mut close = |host: &str, ago: u64, o: Outcome, recap: &str| {
                let id = st.open_incident(host, "t", now - ago).unwrap();
                st.close_incident(id, now - ago + 1, o, "d", None, recap)
                    .unwrap();
                id
            };
            let ids = vec![
                close(
                    "a",
                    100,
                    Outcome::Recommend,
                    &format!("a: suggestion — {long}\nSeen: t"),
                ),
                close("b", 200, Outcome::NeedsYou, "b: needs you — d\nSeen: t"),
                close("c", 300, Outcome::NoAction, "c: nothing to do — d"),
                close("d", 400, Outcome::Recommend, "d: suggestion — done one"),
                close("e", 8 * 86400, Outcome::NeedsYou, "e: too old"),
                close("f", 2 * 86400, Outcome::NoAction, "f: old quiet"),
            ];
            st.mark_done(ids[3], now).unwrap();
            st.set_meta("caretaker_daily", "Last 24 h: nothing came up.")
                .unwrap();
            ids
        };
        hub.refresh_caretaker();
        let v = hub.snapshot().caretaker;
        let w: Vec<i64> = v.waiting.iter().map(|l| l.id).collect();
        assert_eq!(w, [ids[0], ids[1]]);
        assert_eq!(v.waiting[0].line.chars().count(), 160);
        assert!(v.waiting[0].line.starts_with("a: suggestion — x"));
        assert_eq!(v.waiting[1].line, "b: needs you — d");
        assert_eq!(v.waiting[1].outcome, "needs_you");
        assert_eq!(v.waiting[1].host, "b");
        assert_eq!(v.waiting[1].at, now - 199);
        let r: Vec<i64> = v.recent.iter().map(|l| l.id).collect();
        assert_eq!(r, [ids[3]]);
        // more waiting than the wall lists: the rest still are not "recent"
        {
            let mut st = hub.store();
            for k in 0..5 {
                let id = st.open_incident("g", "t", now - 1000 - k).unwrap();
                st.close_incident(id, now - 999 - k, Outcome::NeedsYou, "d", None, "g: r")
                    .unwrap();
            }
        }
        hub.refresh_caretaker();
        let v = hub.snapshot().caretaker;
        assert_eq!(v.waiting.len(), 5);
        assert_eq!(v.waiting_total, 7, "the wall still knows how many");
        let r: Vec<i64> = v.recent.iter().map(|l| l.id).collect();
        assert_eq!(r, [ids[3]], "only incidents marked done");
        assert_eq!(v.quiet_24h, 1);
        assert_eq!(v.daily.as_deref(), Some("Last 24 h: nothing came up."));
    }
}
