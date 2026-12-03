// SPDX-License-Identifier: GPL-3.0-or-later
//! The background tasks that fill the `State`, one module per kind of source. Every
//! collector is an `async fn follow_*(hub, item)` loop: fetch, then `hub.update`, then wait.
mod deadman;
pub mod github;
mod journal;
pub mod maintenance;
pub mod news;
mod servers;
mod sports;

pub use journal::{MAX_BACKLOG_SECS, follow_journal, fresh_enough};
pub use sports::fetch_team;

use crate::config::{Config, MetricsVia};
use crate::hub::Hub;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::task::JoinHandle;

/// The running collector tasks; dropping it stops them.
pub struct Collectors(Vec<JoinHandle<()>>);

impl Drop for Collectors {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

/// HTTP client for third-party APIs (sports, GitHub): identifies walldeck, never hangs.
fn api_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!(
            "walldeck/",
            env!("CARGO_PKG_VERSION"),
            " (self-hosted wall dashboard)"
        ))
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

pub fn start(hub: &Arc<Hub>) -> Collectors {
    let cfg = hub.config();
    let demo = hub.snapshot().demo;
    let client = crate::checks::http_client();
    let mut tasks = Vec::new();
    for host in cfg.hosts.clone() {
        tasks.push(tokio::spawn(servers::follow_checks(
            hub.clone(),
            host.clone(),
            client.clone(),
        )));
        if host.metrics != MetricsVia::None {
            tasks.push(tokio::spawn(servers::follow_metrics(hub.clone(), host)));
        }
    }
    // demo mode fills errors and sports itself
    if !demo {
        for j in cfg.errors.journals.clone() {
            let dir = (j == "remote").then(|| cfg.errors.remote_dir.clone());
            tasks.push(tokio::spawn(follow_journal(
                hub.clone(),
                j,
                dir,
                "journalctl".into(),
            )));
        }
        for team in cfg.sports.teams.clone() {
            tasks.push(tokio::spawn(sports::follow_team(hub.clone(), team)));
        }
        if !cfg.github.repos.is_empty() {
            tasks.push(tokio::spawn(github::follow_github(hub.clone())));
        }
        if !cfg.news.feeds.is_empty() {
            tasks.push(tokio::spawn(news::follow_news(hub.clone())));
        }
        if let Some(url) = cfg.deadman.url.clone() {
            tasks.push(tokio::spawn(deadman::follow_deadman(hub.clone(), url)));
        }
        // the caretaker looks into real problems only, never demo data
        if cfg.caretaker.enabled {
            tasks.push(tokio::spawn(crate::caretaker::runner::follow_caretaker(
                hub.clone(),
            )));
        }
    }
    if !cfg.caretaker.enabled {
        // turned off: nothing will finish what was queued or running
        let closed = hub
            .store()
            .interrupt_open(crate::state::now_unix())
            .unwrap_or_else(|e| {
                tracing::error!("caretaker: could not close unfinished incidents: {e}");
                0
            });
        if closed > 0 {
            tracing::info!("caretaker: off, closed {closed} unfinished incidents");
        }
        hub.refresh_caretaker();
    }
    tasks.push(tokio::spawn(maintenance::run(hub.clone())));
    Collectors(tasks)
}

/// Notices when the config file changes. From labdeck's `src/reload.rs`.
pub struct Watcher {
    path: PathBuf,
    last: Option<(SystemTime, u64)>,
}

impl Watcher {
    pub fn new(path: PathBuf) -> Watcher {
        let last = stamp(&path);
        Watcher { path, last }
    }

    /// `Some` only when the file changed (or appeared/disappeared) since the last call.
    pub fn poll(&mut self) -> Option<Result<Config, crate::config::ConfigError>> {
        let now = stamp(&self.path);
        if now == self.last {
            return None;
        }
        self.last = now;
        Some(Config::load(&self.path))
    }
}

fn stamp(path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Run collectors and reload them whenever `path` changes. Never returns.
pub async fn run(hub: Arc<Hub>, path: PathBuf) {
    let mut collectors = start(&hub);
    let mut watcher = Watcher::new(path);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        match watcher.poll() {
            None => {}
            Some(Ok(cfg)) => {
                tracing::info!("config changed, reloading ({} hosts)", cfg.hosts.len());
                drop(collectors);
                hub.set_config(cfg);
                collectors = start(&hub);
            }
            Some(Err(e)) => {
                tracing::warn!("config not reloaded: {e}");
                hub.set_config_error(Some(e.to_string()));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::state::State;

    #[test]
    fn watcher_reports_changes_once() {
        let d = std::env::temp_dir().join(format!("walldeck-watch-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("walldeck.toml");
        std::fs::write(&p, "").unwrap();
        let mut w = Watcher::new(p.clone());
        assert!(w.poll().is_none());
        std::fs::write(&p, "[[host]]\nname = \"a\"\n").unwrap();
        assert_eq!(w.poll().unwrap().unwrap().hosts.len(), 1);
        assert!(w.poll().is_none());
        std::fs::write(&p, "[[host]]\nnam = \"a\"\n").unwrap();
        assert!(w.poll().unwrap().is_err());
    }

    #[tokio::test]
    async fn caretaker_off_closes_running_incidents() {
        use crate::caretaker::records::{IncidentState, Outcome};
        let hub = Hub::new(Config::default(), true);
        let id = {
            let mut st = hub.store();
            let id = st.open_incident("nas", "nas is warn: x", 10).unwrap();
            st.start_incident(id, 11).unwrap();
            id
        };
        let c = start(&hub);
        let inc = hub.store().incident(id).unwrap().unwrap();
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some("not finished: walldeck restarted or its config changed")
        );
        drop(c);
    }

    pub(crate) async fn wait_for(hub: &Hub, what: &str, ok: impl Fn(&State) -> bool) -> State {
        let mut rx = hub.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let s = hub.snapshot();
            if ok(&s) {
                return s;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            let _ = tokio::time::timeout(Duration::from_millis(500), rx.changed()).await;
        }
    }
}
