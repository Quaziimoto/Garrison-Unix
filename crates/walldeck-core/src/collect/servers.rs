// SPDX-License-Identifier: GPL-3.0-or-later
//! Up/down checks and CPU/memory/disk for each `[[host]]`.
use crate::checks;
use crate::config::{Config, Host};
use crate::hub::Hub;
use crate::metrics;
use crate::remote::{Target, run_batch};
use crate::state::now_unix;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// Ping, TCP and HTTP checks for one host, every `checks_seconds`.
pub async fn follow_checks(hub: Arc<Hub>, h: Host, client: reqwest::Client) {
    let every = Duration::from_secs(hub.config().intervals.checks_seconds);
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let results = run_checks(&h, &client, every).await;
        let now = now_unix();
        let errs: Vec<String> = results
            .iter()
            .filter(|r| !r.ok)
            .map(|r| r.name.clone())
            .collect();
        hub.update(|s| {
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
}

/// The stats snippet over ssh (or locally) for one host, every `metrics_seconds`.
pub async fn follow_metrics(hub: Arc<Hub>, host: Host) {
    let cfg: Arc<Config> = hub.config();
    let target = Target::for_host(&host, &cfg);
    let mut tick = tokio::time::interval(Duration::from_secs(cfg.intervals.metrics_seconds));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let got = run_batch(&target, metrics::SNIPPET)
            .await
            .map_err(|e| e.to_string())
            .and_then(|out| metrics::parse(&out).map_err(|e| e.to_string()));
        let now = now_unix();
        hub.update(|s| {
            let res = got.map(|snap| {
                if let Some(hs) = s.hosts.iter_mut().find(|x| x.name == host.name) {
                    hs.record_snapshot(snap);
                }
            });
            if let Some(src) = s.sources.get_mut(&format!("metrics:{}", host.name)) {
                src.record(now, res);
            }
        });
    }
}

async fn run_checks(
    h: &Host,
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let _c = crate::collect::start(&hub);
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
