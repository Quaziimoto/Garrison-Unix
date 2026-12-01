// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared `State`, the collectors that fill it, and config hot-reload.
use crate::checks;
use crate::config::{Config, MetricsVia};
use crate::metrics;
use crate::remote::{Target, run_batch};
use crate::state::{State, now_unix};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

/// Holds the state; every change bumps a version that `/api/events` listens to.
pub struct Hub {
    state: RwLock<State>,
    config: RwLock<Arc<Config>>,
    version: watch::Sender<u64>,
}

impl Hub {
    pub fn new(cfg: Config, demo: bool) -> Arc<Hub> {
        let (version, _) = watch::channel(0);
        Arc::new(Hub {
            state: RwLock::new(State::new(&cfg, demo)),
            config: RwLock::new(Arc::new(cfg)),
            version,
        })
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

/// The running collector tasks; dropping it stops them.
pub struct Collectors(Vec<JoinHandle<()>>);

impl Drop for Collectors {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

pub fn start_collectors(hub: &Arc<Hub>) -> Collectors {
    let cfg = hub.config();
    let client = checks::http_client();
    let mut tasks = Vec::new();
    for host in cfg.hosts.clone() {
        let (hub2, cfg2, client2, h) = (hub.clone(), cfg.clone(), client.clone(), host.clone());
        tasks.push(tokio::spawn(async move {
            let every = Duration::from_secs(cfg2.intervals.checks_seconds);
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let results = run_checks(&h, &client2, every).await;
                let now = now_unix();
                let errs: Vec<String> = results
                    .iter()
                    .filter(|r| !r.ok)
                    .map(|r| r.name.clone())
                    .collect();
                hub2.update(|s| {
                    if let Some(hs) = s.hosts.iter_mut().find(|x| x.name == h.name) {
                        hs.record_checks(results, now);
                    }
                    if let Some(src) = s.sources.get_mut(&format!("checks:{}", h.name)) {
                        // the source is healthy when the checks ran; failures are the host's problem
                        src.record(now, Ok(()));
                        src.last_error = (!errs.is_empty()).then(|| errs.join(", "));
                    }
                });
            }
        }));
        if host.metrics == MetricsVia::None {
            continue;
        }
        let (hub2, cfg2) = (hub.clone(), cfg.clone());
        tasks.push(tokio::spawn(async move {
            let target = Target::for_host(&host, &cfg2);
            let mut tick =
                tokio::time::interval(Duration::from_secs(cfg2.intervals.metrics_seconds));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let got = run_batch(&target, metrics::SNIPPET)
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|out| metrics::parse(&out).map_err(|e| e.to_string()));
                let now = now_unix();
                hub2.update(|s| {
                    let key = format!("metrics:{}", host.name);
                    let res = match got {
                        Ok(snap) => {
                            if let Some(hs) = s.hosts.iter_mut().find(|x| x.name == host.name) {
                                hs.record_snapshot(snap);
                            }
                            Ok(())
                        }
                        Err(e) => Err(e),
                    };
                    if let Some(src) = s.sources.get_mut(&key) {
                        src.record(now, res);
                    }
                });
            }
        }));
    }
    Collectors(tasks)
}

async fn run_checks(
    h: &crate::config::Host,
    client: &reqwest::Client,
    every: Duration,
) -> Vec<checks::CheckResult> {
    let timeout = every.min(Duration::from_secs(5));
    let addr = h.address().to_string();
    let mut set = JoinSet::new();
    let mut i = 0usize;
    if h.ping {
        let a = addr.clone();
        set.spawn(async move { (0, checks::ping(&a, timeout).await) });
        i += 1;
    }
    for &p in &h.tcp {
        let a = addr.clone();
        let n = i;
        set.spawn(async move { (n, checks::tcp(&a, p, timeout).await) });
        i += 1;
    }
    for u in &h.http {
        let (c, u, n) = (client.clone(), u.clone(), i);
        set.spawn(async move { (n, checks::http(&c, &u, timeout).await) });
        i += 1;
    }
    let mut out: Vec<(usize, checks::CheckResult)> = set.join_all().await;
    out.sort_by_key(|(n, _)| *n);
    out.into_iter().map(|(_, r)| r).collect()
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
    let mut collectors = start_collectors(&hub);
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
                collectors = start_collectors(&hub);
            }
            Some(Err(e)) => {
                tracing::warn!("config not reloaded: {e}");
                hub.set_config_error(Some(e.to_string()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn local_host_gets_checked_and_measured() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let cfg: Config = toml::from_str(&format!(
            "[[host]]\nname = \"me\"\naddress = \"127.0.0.1\"\nmetrics = \"local\"\nping = false\ntcp = [{port}]\n"
        ))
        .unwrap();
        let hub = Hub::new(cfg, false);
        let mut rx = hub.subscribe();
        let _c = start_collectors(&hub);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let s = hub.snapshot();
            let h = &s.hosts[0];
            if h.metrics.is_some() && !h.checks.is_empty() {
                assert_eq!(h.status, crate::state::Status::Ok, "{:?}", h.reason);
                assert!(s.sources["metrics:me"].last_ok.is_some());
                assert!(s.sources["checks:me"].last_ok.is_some());
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "collectors never reported"
            );
            let _ = tokio::time::timeout(Duration::from_secs(1), rx.changed()).await;
        }
    }
}
