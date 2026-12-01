// SPDX-License-Identifier: GPL-3.0-or-later
//! `--demo`: made-up hosts with moving numbers, so the TV page can be worked on with no servers.
use crate::checks::CheckResult;
use crate::config::{Config, Host, MetricsVia};
use crate::errors::{ErrorEvent, Level};
use crate::hub::Hub;
use crate::state::{DiskUse, HostMetrics, now_unix, push_capped};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Everything fine: the screen as it should look most of the time.
    Calm,
    /// One warning, one host down, one host whose data went stale, one with failing SSH stats.
    Mixed,
    /// Twelve hosts, to check the grid at its fullest.
    Many,
}

impl std::str::FromStr for Scenario {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "calm" => Ok(Scenario::Calm),
            "mixed" => Ok(Scenario::Mixed),
            "many" => Ok(Scenario::Many),
            _ => Err(format!("unknown scenario \"{s}\" (calm, mixed or many)")),
        }
    }
}

const FLEET: &[&str] = &[
    "pi-manager",
    "cachyos-desk",
    "rhel-server",
    "media-box",
    "backup-nas",
];

fn names(sc: Scenario) -> Vec<String> {
    match sc {
        Scenario::Many => (1..=12).map(|i| format!("server-{i:02}")).collect(),
        _ => FLEET.iter().map(|s| s.to_string()).collect(),
    }
}

/// What a demo host is doing in this scenario.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Fine,
    DiskWarn,
    Down,
    /// Checks stopped reporting (a dead collector).
    Stale,
    /// Up, but SSH stats fail.
    NoStats,
}

fn role(sc: Scenario, name: &str) -> Role {
    match (sc, name) {
        (Scenario::Mixed, "rhel-server") | (Scenario::Many, "server-05") => Role::DiskWarn,
        (Scenario::Mixed, "backup-nas") | (Scenario::Many, "server-09") => Role::Down,
        (Scenario::Mixed, "media-box") => Role::Stale,
        (Scenario::Mixed, "cachyos-desk") => Role::NoStats,
        _ => Role::Fine,
    }
}

pub fn config(mut base: Config, sc: Scenario) -> Config {
    base.hosts = names(sc)
        .into_iter()
        .map(|name| Host {
            address: Some(format!("{name}.lan")),
            name,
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

fn err(host: &str, source: &str, level: Level, message: &str, at: u64) -> ErrorEvent {
    ErrorEvent {
        host: host.into(),
        source: source.into(),
        level,
        message: message.into(),
        at,
    }
}

/// Errors as they'd look after a rough morning: a crash loop, an OOM kill, a missed
/// backup and a failed unit.
fn seed_errors(hub: &Hub, sc: Scenario, now: u64) {
    let (web, nas, desk) = match sc {
        Scenario::Many => ("server-05", "server-09", "server-02"),
        _ => ("rhel-server", "backup-nas", "cachyos-desk"),
    };
    let m = |min: u64| now.saturating_sub(min * 60);
    for i in 0..36u64 {
        hub.store()
            .record(&err(
                web,
                "php-fpm.service",
                Level::Error,
                &format!(
                    "[pool www] child {} exited on signal 11 (SIGSEGV) after {}.{} seconds",
                    4100 + i,
                    i % 9,
                    i % 7
                ),
                m(40 - i),
            ))
            .ok();
    }
    hub.store()
        .record(&err(
            nas,
            "checkin:nightly-backup",
            Level::Error,
            "nightly-backup missed its check-in (expected every day)",
            m(130),
        ))
        .ok();
    for i in 0..2 {
        hub.store()
            .record(&err(
                desk,
                "backup.service",
                Level::Warning,
                "backup.service: Failed with result 'exit-code'.",
                m(12 + i),
            ))
            .ok();
    }
    hub.store()
        .record(&err(
            web,
            "kernel",
            Level::Critical,
            "Out of memory: Killed process 48211 (java) total-vm:8123456kB, anon-rss:6022112kB",
            m(3),
        ))
        .ok();
    hub.refresh_errors();
}

/// One demo tick at `t` seconds since start.
pub fn tick(hub: &Hub, sc: Scenario, t: f64) {
    let now = now_unix();
    if sc != Scenario::Calm {
        if hub.groups(true, 1).is_empty() {
            seed_errors(hub, sc, now);
        } else if (t as u64) % 20 < 2 {
            // the crash loop keeps going
            let web = if sc == Scenario::Many {
                "server-05"
            } else {
                "rhel-server"
            };
            hub.record_error(&err(
                web,
                "php-fpm.service",
                Level::Error,
                "[pool www] child 5123 exited on signal 11 (SIGSEGV) after 2.1 seconds",
                now,
            ));
        }
    }
    hub.update(|s| {
        for (i, h) in s.hosts.iter_mut().enumerate() {
            let r = role(sc, &h.name);
            if r == Role::Stale && h.metrics.is_some() {
                continue; // reported once, then went quiet
            }
            let down = r == Role::Down;
            let check = |n: &str| CheckResult {
                name: n.into(),
                ok: !down,
                latency_ms: (!down).then_some(0.4 + i as f64 * 0.3),
                detail: down.then(|| "Destination Host Unreachable".into()),
            };
            h.checks = vec![check("ping"), check("tcp 22")];
            if down {
                h.failed_rounds = h.failed_rounds.max(3);
                h.down_since.get_or_insert(now.saturating_sub(17 * 60));
                h.metrics = None;
                continue;
            }
            if r == Role::NoStats {
                h.metrics = None;
                continue;
            }
            let cpu = wave(t + i as f64 * 7.0, 40.0, 3.0, 45.0);
            push_capped(&mut h.cpu_history, cpu);
            let root = if r == Role::DiskWarn {
                88.0
            } else {
                wave(t + i as f64 * 50.0, 900.0, 30.0, 60.0)
            };
            h.metrics = Some(HostMetrics {
                cpu_pct: Some(cpu),
                mem_pct: wave(t + i as f64 * 11.0, 300.0, 35.0, 70.0),
                load1: wave(t, 60.0, 0.1, 2.0),
                nproc: 8,
                uptime_secs: 86_400 * (3 + i as u64) + t as u64,
                disks: vec![DiskUse {
                    mount: "/".into(),
                    used_pct: root,
                    size_kb: 500_000_000,
                }],
                os_id: Some(if i % 2 == 0 { "rhel" } else { "cachyos" }.into()),
            });
        }
        let started = s.started_at;
        for (key, src) in s.sources.iter_mut() {
            let host = key.split_once(':').map(|x| x.1).unwrap_or("");
            match role(sc, host) {
                // last good data 6 minutes before start, nothing since
                Role::Stale => {
                    if src.last_ok.is_none() {
                        src.record(started.saturating_sub(360), Ok(()));
                    }
                }
                Role::NoStats if key.starts_with("metrics:") => {
                    src.record(now, Err("SSH key not accepted".into()))
                }
                Role::Down if key.starts_with("metrics:") => {
                    src.record(now, Err("not responding: No route to host".into()))
                }
                _ => src.record(now, Ok(())),
            }
        }
    });
}

/// Drive the demo forever, every 2 s.
pub async fn run(hub: Arc<Hub>, sc: Scenario) {
    let start = std::time::Instant::now();
    let mut every = tokio::time::interval(Duration::from_secs(2));
    loop {
        every.tick().await;
        tick(&hub, sc, start.elapsed().as_secs_f64());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Status;

    fn run_once(sc: Scenario) -> crate::state::State {
        let hub = Hub::new(config(Config::default(), sc), true);
        tick(&hub, sc, 0.0);
        tick(&hub, sc, 2.0);
        hub.snapshot()
    }

    #[test]
    fn mixed_shows_every_kind_of_trouble() {
        let s = run_once(Scenario::Mixed);
        let st = |n: &str| s.hosts.iter().find(|h| h.name == n).unwrap().status;
        assert_eq!(st("pi-manager"), Status::Ok);
        assert_eq!(st("rhel-server"), Status::Warn);
        assert_eq!(st("backup-nas"), Status::Down);
        assert_eq!(s.overall, Status::Down);
        assert!(s.sources["checks:media-box"].is_stale(now_unix()));
        assert_eq!(
            s.sources["metrics:cachyos-desk"].last_error.as_deref(),
            Some("SSH key not accepted")
        );
        assert!(s.demo);
        assert_eq!(s.errors.active_count, 4);
        assert_eq!(s.errors.active[0].source, "kernel", "newest first");
        let crash = s
            .errors
            .active
            .iter()
            .find(|g| g.source == "php-fpm.service")
            .unwrap();
        assert!(crash.count >= 36, "the crash loop is one group");
    }

    #[test]
    fn calm_is_all_ok() {
        let s = run_once(Scenario::Calm);
        assert!(s.hosts.iter().all(|h| h.status == Status::Ok));
        assert_eq!(s.overall, Status::Ok);
        assert_eq!(s.errors.active_count, 0);
        assert_eq!(s.hosts[0].cpu_history.len(), 2);
    }

    #[test]
    fn many_has_twelve() {
        assert_eq!(run_once(Scenario::Many).hosts.len(), 12);
    }

    #[test]
    fn scenario_names() {
        assert_eq!("calm".parse::<Scenario>(), Ok(Scenario::Calm));
        assert!("loud".parse::<Scenario>().is_err());
    }
}
