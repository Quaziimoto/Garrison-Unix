// SPDX-License-Identifier: GPL-3.0-or-later
//! `--demo`: made-up hosts with moving numbers, so the TV page can be worked on with no servers.
use crate::checks::CheckResult;
use crate::config::{Config, Host, MetricsVia};
use crate::hub::Hub;
use crate::state::{DiskUse, HostMetrics, now_unix};
use std::sync::Arc;
use std::time::Duration;

/// (name, os) for the fake fleet. Order matches the TV's fixed tile order.
const FLEET: &[(&str, &str)] = &[
    ("pi-manager", "debian"),
    ("cachyos-desk", "cachyos"),
    ("rhel-server", "rhel"),
    ("media-box", "rhel"),
    ("backup-nas", "debian"),
];

pub fn config(mut base: Config) -> Config {
    base.hosts = FLEET
        .iter()
        .map(|(name, _)| Host {
            name: name.to_string(),
            address: Some(format!("{name}.lan")),
            metrics: MetricsVia::Local,
            ssh_user: None,
            ssh_port: None,
            ping: true,
            tcp: vec![22],
            http: Vec::new(),
        })
        .collect();
    base
}

fn wave(t: f64, period: f64, lo: f32, hi: f32) -> f32 {
    let x = ((t / period) * std::f64::consts::TAU).sin() as f32 * 0.5 + 0.5;
    lo + (hi - lo) * x
}

/// One demo tick: everyone fine except a warning on rhel-server and backup-nas down.
pub fn tick(hub: &Hub, t: f64) {
    let now = now_unix();
    hub.update(|s| {
        for (i, h) in s.hosts.iter_mut().enumerate() {
            let os = FLEET.get(i).map(|f| f.1.to_string());
            let down = h.name == "backup-nas";
            let ok = |n: &str| CheckResult {
                name: n.into(),
                ok: !down,
                latency_ms: (!down).then_some(0.4 + i as f64 * 0.3),
                detail: down.then(|| "Destination Host Unreachable".into()),
            };
            h.checks = vec![ok("ping"), ok("tcp 22")];
            if down {
                h.failed_rounds = h.failed_rounds.max(3);
                h.down_since.get_or_insert(now.saturating_sub(17 * 60));
                h.metrics = None;
            } else {
                let root = if h.name == "rhel-server" {
                    88.0
                } else {
                    wave(t, 900.0, 30.0, 60.0)
                };
                h.metrics = Some(HostMetrics {
                    cpu_pct: Some(wave(t + i as f64 * 7.0, 40.0, 3.0, 45.0)),
                    mem_pct: wave(t + i as f64 * 11.0, 300.0, 35.0, 70.0),
                    load1: wave(t, 60.0, 0.1, 2.0),
                    nproc: 8,
                    uptime_secs: 86_400 * (3 + i as u64) + t as u64,
                    disks: vec![DiskUse {
                        mount: "/".into(),
                        used_pct: root,
                        size_kb: 500_000_000,
                    }],
                    os_id: os,
                });
            }
        }
        let keys: Vec<String> = s.sources.keys().cloned().collect();
        for k in keys {
            let down = k.ends_with(":backup-nas") && k.starts_with("metrics:");
            let src = s.sources.get_mut(&k).unwrap();
            if down {
                src.record(now, Err("not responding: No route to host".into()));
            } else {
                src.record(now, Ok(()));
            }
        }
    });
}

/// Drive the demo forever, every 2 s.
pub async fn run(hub: Arc<Hub>) {
    let start = std::time::Instant::now();
    let mut every = tokio::time::interval(Duration::from_secs(2));
    loop {
        every.tick().await;
        tick(&hub, start.elapsed().as_secs_f64());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Status;

    #[test]
    fn demo_shows_ok_warn_and_down() {
        let hub = Hub::new(config(Config::default()), true);
        tick(&hub, 0.0);
        let s = hub.snapshot();
        let st = |n: &str| s.hosts.iter().find(|h| h.name == n).unwrap().status;
        assert_eq!(st("pi-manager"), Status::Ok);
        assert_eq!(st("rhel-server"), Status::Warn);
        assert_eq!(st("backup-nas"), Status::Down);
        assert_eq!(s.overall, Status::Down);
        assert!(s.demo);
    }
}
