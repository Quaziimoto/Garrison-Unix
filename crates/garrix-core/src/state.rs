// SPDX-License-Identifier: GPL-3.0-or-later
//! The one `State` every view reads, and the pure rules that turn raw results into a status.
use crate::checks::CheckResult;
use crate::config::{Config, Thresholds};
use crate::metrics::{self, Snapshot};
use serde::Serialize;
use std::collections::BTreeMap;

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Unknown,
    Warn,
    Down,
}

/// How fresh one source's data is. The TV marks a source stale past twice its interval.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceHealth {
    pub interval_secs: u64,
    pub last_ok: Option<u64>,
    pub last_attempt: Option<u64>,
    pub last_error: Option<String>,
}

impl SourceHealth {
    pub fn new(interval_secs: u64) -> Self {
        SourceHealth {
            interval_secs,
            last_ok: None,
            last_attempt: None,
            last_error: None,
        }
    }
    pub fn record(&mut self, at: u64, result: Result<(), String>) {
        self.last_attempt = Some(at);
        match result {
            Ok(()) => {
                self.last_ok = Some(at);
                self.last_error = None;
            }
            Err(e) => self.last_error = Some(e),
        }
    }
    pub fn is_stale(&self, now: u64) -> bool {
        match self.last_ok {
            None => true,
            Some(t) => now.saturating_sub(t) > self.interval_secs * 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiskUse {
    pub mount: String,
    pub used_pct: f32,
    pub size_kb: u64,
}

/// What the TV needs from a stats snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostMetrics {
    pub cpu_pct: Option<f32>,
    pub mem_pct: f32,
    pub load1: f32,
    pub nproc: u32,
    pub uptime_secs: u64,
    pub disks: Vec<DiskUse>,
    pub os_id: Option<String>,
}

impl HostMetrics {
    pub fn from_snapshot(prev: Option<&Snapshot>, s: &Snapshot) -> Self {
        let pct = |used: u64, total: u64| {
            if total == 0 {
                0.0
            } else {
                used as f32 * 100.0 / total as f32
            }
        };
        HostMetrics {
            cpu_pct: metrics::cpu_percent(prev.map(|p| &p.cpu), &s.cpu),
            mem_pct: pct(
                s.mem_total_kb.saturating_sub(s.mem_avail_kb),
                s.mem_total_kb,
            ),
            load1: s.load[0],
            nproc: s.nproc,
            uptime_secs: s.uptime_secs,
            disks: s
                .disks
                .iter()
                .map(|d| DiskUse {
                    mount: d.mount.clone(),
                    used_pct: pct(d.used_kb, d.size_kb),
                    size_kb: d.size_kb,
                })
                .collect(),
            os_id: s.os_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostState {
    pub name: String,
    pub address: String,
    pub status: Status,
    /// One line saying why, when not OK.
    pub reason: Option<String>,
    pub checks: Vec<CheckResult>,
    pub metrics: Option<HostMetrics>,
    /// Failed check rounds in a row (every check failed).
    pub failed_rounds: u32,
    pub down_since: Option<u64>,
    /// Recent CPU readings, oldest first, for the sparkline.
    pub cpu_history: Vec<f32>,
    #[serde(skip)]
    pub last_snapshot: Option<Snapshot>,
}

impl HostState {
    pub fn new(name: &str, address: &str) -> Self {
        HostState {
            name: name.into(),
            address: address.into(),
            status: Status::Unknown,
            reason: None,
            checks: Vec::new(),
            metrics: None,
            failed_rounds: 0,
            down_since: None,
            cpu_history: Vec::new(),
            last_snapshot: None,
        }
    }

    /// Fold in one round of checks.
    pub fn record_checks(&mut self, results: Vec<CheckResult>, now: u64) {
        let all_failed = !results.is_empty() && results.iter().all(|r| !r.ok);
        if all_failed {
            self.failed_rounds += 1;
        } else {
            self.failed_rounds = 0;
            self.down_since = None;
        }
        self.checks = results;
        if all_failed && self.down_since.is_none() && self.failed_rounds == 1 {
            self.down_since = Some(now);
        }
    }

    pub fn record_snapshot(&mut self, s: Snapshot) {
        let m = HostMetrics::from_snapshot(self.last_snapshot.as_ref(), &s);
        if let Some(c) = m.cpu_pct {
            push_capped(&mut self.cpu_history, c);
        }
        self.metrics = Some(m);
        self.last_snapshot = Some(s);
    }
}

/// A running journal follower reports in this often, so a dead one shows as stale.
pub const JOURNAL_HEARTBEAT_SECS: u64 = 30;

/// How many readings a sparkline keeps (15 min at the default 30 s).
pub const HISTORY_LEN: usize = 30;

pub fn push_capped(v: &mut Vec<f32>, x: f32) {
    v.push(x);
    if v.len() > HISTORY_LEN {
        v.drain(..v.len() - HISTORY_LEN);
    }
}

/// Status and reason for one host. Pure, so every rule is tested.
pub fn evaluate(h: &HostState, down_after: u32, t: &Thresholds) -> (Status, Option<String>) {
    if h.failed_rounds >= down_after {
        let why = h
            .checks
            .first()
            .and_then(|c| c.detail.clone())
            .unwrap_or_else(|| "no answer".into());
        return (Status::Down, Some(format!("unreachable: {why}")));
    }
    if h.checks.is_empty() && h.metrics.is_none() {
        return (Status::Unknown, None);
    }
    let mut warns = Vec::new();
    for c in h.checks.iter().filter(|c| !c.ok) {
        warns.push(format!(
            "{} failing{}",
            c.name,
            c.detail
                .as_deref()
                .map(|d| format!(" ({d})"))
                .unwrap_or_default()
        ));
    }
    if let Some(m) = &h.metrics {
        for d in &m.disks {
            if d.used_pct >= t.disk_warn_pct {
                warns.push(format!("disk {} at {:.0}%", d.mount, d.used_pct));
            }
        }
        if m.mem_pct >= t.mem_warn_pct {
            warns.push(format!("memory at {:.0}%", m.mem_pct));
        }
        if let Some(c) = m.cpu_pct.filter(|c| *c >= t.cpu_warn_pct) {
            warns.push(format!("CPU at {c:.0}%"));
        }
    }
    if warns.is_empty() {
        (Status::Ok, None)
    } else {
        (Status::Warn, Some(warns.join(", ")))
    }
}

/// Everything the TV and the API show.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub generated_at: u64,
    pub started_at: u64,
    pub version: &'static str,
    /// Fake data from `--demo`.
    pub demo: bool,
    /// Title, panels in order, scale, clock format: everything about how the wall looks.
    pub display: crate::config::Display,
    pub overall: Status,
    pub hosts: Vec<HostState>,
    /// Keyed by source, e.g. "checks:rhel" or "metrics:desk".
    pub sources: BTreeMap<String, SourceHealth>,
    /// Set while `garrix.toml` has a mistake; the last good config keeps running.
    pub config_error: Option<String>,
    /// So the page colours meters the same way `evaluate` decides warnings.
    pub thresholds: Thresholds,
    /// A host is down after this many failed rounds; the page shows "n of N failed".
    pub down_after: u32,
    pub errors: ErrorsView,
    /// One entry per configured team, in config order.
    pub sports: Vec<crate::sports::TeamView>,
    pub github: crate::github::GithubView,
    pub news: crate::news::NewsView,
    pub caretaker: CaretakerView,
}

/// What the wall shows of the caretaker's background work.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct CaretakerView {
    /// `[caretaker] enabled`.
    pub enabled: bool,
    /// Whether the model answered its last health check; `None` before the first.
    pub model_ok: Option<bool>,
    /// The host being looked into right now.
    pub investigating: Option<String>,
    /// True while Garrix waits to check a fix on that host, after the model is done.
    pub checking: bool,
    /// Suggestions and requests not yet marked done, newest first, at most 5.
    pub waiting: Vec<IncidentLine>,
    /// How many are waiting in all; `waiting` lists only the newest.
    pub waiting_total: u64,
    /// Recent suggestions and requests not in `waiting`, newest first, at most 5.
    pub recent: Vec<IncidentLine>,
    /// Incidents closed with nothing to do in the last 24 h.
    pub quiet_24h: u64,
    /// The last daily summary.
    pub daily: Option<String>,
}

/// One incident on the wall.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct IncidentLine {
    pub id: i64,
    pub host: String,
    pub outcome: String,
    /// When it closed (unix seconds).
    pub at: u64,
    /// The recap's first line, at most 160 characters.
    pub line: String,
}

/// The error groups the wall shows: new ones that repeated in the last 24 h.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct ErrorsView {
    pub active: Vec<crate::errors::store::Group>,
    /// All active groups, which can be more than `active` holds.
    pub active_count: u64,
}

impl State {
    pub fn new(cfg: &Config, demo: bool) -> Self {
        let now = now_unix();
        let mut s = State {
            generated_at: now,
            started_at: now,
            version: env!("CARGO_PKG_VERSION"),
            demo,
            display: cfg.display.clone(),
            overall: Status::Unknown,
            hosts: Vec::new(),
            sources: BTreeMap::new(),
            config_error: None,
            thresholds: cfg.thresholds.clone(),
            down_after: cfg.intervals.down_after,
            errors: ErrorsView::default(),
            sports: Vec::new(),
            github: Default::default(),
            news: Default::default(),
            caretaker: CaretakerView::default(),
        };
        s.apply_config(cfg);
        s
    }

    /// Match hosts to the config, keeping data for hosts that stay.
    pub fn apply_config(&mut self, cfg: &Config) {
        let old = std::mem::take(&mut self.hosts);
        self.hosts = cfg
            .hosts
            .iter()
            .map(|h| {
                old.iter()
                    .find(|o| o.name == h.name && o.address == h.address())
                    .cloned()
                    .unwrap_or_else(|| HostState::new(&h.name, h.address()))
            })
            .collect();
        let old_sources = std::mem::take(&mut self.sources);
        for h in &cfg.hosts {
            let mut add = |key: String, every: u64| {
                let s = old_sources
                    .get(&key)
                    .cloned()
                    .map(|mut s| {
                        s.interval_secs = every;
                        s
                    })
                    .unwrap_or_else(|| SourceHealth::new(every));
                self.sources.insert(key, s);
            };
            add(format!("checks:{}", h.name), cfg.intervals.checks_seconds);
            if h.metrics != crate::config::MetricsVia::None {
                add(format!("metrics:{}", h.name), cfg.intervals.metrics_seconds);
            }
        }
        for j in &cfg.errors.journals {
            let key = format!("errors:{j}");
            let s = old_sources
                .get(&key)
                .cloned()
                .unwrap_or_else(|| SourceHealth::new(JOURNAL_HEARTBEAT_SECS));
            self.sources.insert(key, s);
        }
        let poll = cfg.sports.poll_minutes * 60;
        for t in &cfg.sports.teams {
            let key = format!("sports:{}", t.name);
            let s = old_sources
                .get(&key)
                .cloned()
                .map(|mut s| {
                    s.interval_secs = poll;
                    s
                })
                .unwrap_or_else(|| SourceHealth::new(poll));
            self.sources.insert(key, s);
        }
        if !cfg.github.repos.is_empty() {
            let key = "github".to_string();
            let every = crate::collect::github::poll_secs(
                &cfg.github,
                crate::collect::github::token().is_some(),
            );
            let s = old_sources
                .get(&key)
                .cloned()
                .unwrap_or_else(|| SourceHealth::new(every));
            self.sources.insert(
                key,
                SourceHealth {
                    interval_secs: every,
                    ..s
                },
            );
        }
        if !cfg.news.feeds.is_empty() {
            let every = crate::collect::news::poll_secs(&cfg.news);
            let s = old_sources
                .get("news")
                .cloned()
                .unwrap_or_else(|| SourceHealth::new(every));
            self.sources.insert(
                "news".into(),
                SourceHealth {
                    interval_secs: every,
                    ..s
                },
            );
        }
        self.news.rotate_seconds = cfg.news.rotate_seconds;
        // housekeeping shows in the footer only when it fails
        let mut housekeeping = |key: &str, on: bool, every: u64| {
            if on {
                let s = old_sources
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| SourceHealth::new(every));
                self.sources.insert(
                    key.into(),
                    SourceHealth {
                        interval_secs: every,
                        ..s
                    },
                );
            }
        };
        housekeeping(
            "deadman",
            cfg.deadman.url.is_some(),
            cfg.deadman.every_seconds,
        );
        housekeeping(
            "backup",
            cfg.backup.dir.is_some(),
            crate::collect::maintenance::BACKUP_EVERY_SECS,
        );
        let old_sports = std::mem::take(&mut self.sports);
        self.sports = cfg
            .sports
            .teams
            .iter()
            .map(|t| {
                let mut v = old_sports
                    .iter()
                    .find(|v| v.name == t.name)
                    .cloned()
                    .unwrap_or_else(|| crate::sports::TeamView {
                        name: t.name.clone(),
                        short: t.name.clone(),
                        ..Default::default()
                    });
                // a label edited in settings shows at once, without waiting for a fetch
                v.label = t.wall_name();
                v
            })
            .collect();
        self.display = cfg.display.clone();
        self.thresholds = cfg.thresholds.clone();
        self.down_after = cfg.intervals.down_after;
        self.caretaker.enabled = cfg.caretaker.enabled;
        self.config_error = None;
        self.refresh(cfg);
    }

    /// Re-run `evaluate` on every host and the overall status.
    pub fn refresh(&mut self, cfg: &Config) {
        for h in &mut self.hosts {
            let (s, r) = evaluate(h, cfg.intervals.down_after, &cfg.thresholds);
            h.status = s;
            h.reason = r;
        }
        self.overall = overall(&self.hosts);
        self.generated_at = now_unix();
    }
}

/// The worst host status; unknown only while nothing has reported yet.
pub fn overall(hosts: &[HostState]) -> Status {
    let worst = hosts.iter().map(|h| h.status).max();
    match worst {
        None => Status::Unknown,
        Some(Status::Unknown) if hosts.iter().any(|h| h.status == Status::Ok) => Status::Ok,
        Some(s) => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(n: &str) -> CheckResult {
        CheckResult {
            name: n.into(),
            ok: true,
            latency_ms: Some(1.0),
            detail: None,
        }
    }
    fn bad(n: &str) -> CheckResult {
        CheckResult {
            name: n.into(),
            ok: false,
            latency_ms: None,
            detail: Some("refused".into()),
        }
    }
    fn t() -> Thresholds {
        Thresholds::default()
    }

    #[test]
    fn unknown_before_first_round() {
        let h = HostState::new("a", "a");
        assert_eq!(evaluate(&h, 3, &t()).0, Status::Unknown);
    }

    #[test]
    fn down_only_after_n_failed_rounds() {
        let mut h = HostState::new("a", "a");
        h.record_checks(vec![bad("ping")], 100);
        assert_eq!(evaluate(&h, 3, &t()).0, Status::Warn);
        h.record_checks(vec![bad("ping")], 120);
        assert_eq!(evaluate(&h, 3, &t()).0, Status::Warn);
        h.record_checks(vec![bad("ping")], 140);
        let (s, why) = evaluate(&h, 3, &t());
        assert_eq!(s, Status::Down);
        assert_eq!(why.as_deref(), Some("unreachable: refused"));
        assert_eq!(h.down_since, Some(100), "down since the first failure");
        h.record_checks(vec![ok("ping")], 160);
        assert_eq!(evaluate(&h, 3, &t()).0, Status::Ok);
        assert_eq!(h.down_since, None);
    }

    #[test]
    fn partial_failure_is_warn_not_down() {
        let mut h = HostState::new("a", "a");
        for at in 0..5 {
            h.record_checks(vec![ok("ping"), bad("tcp 443")], at);
        }
        let (s, why) = evaluate(&h, 3, &t());
        assert_eq!(s, Status::Warn);
        assert_eq!(why.as_deref(), Some("tcp 443 failing (refused)"));
    }

    #[test]
    fn thresholds_warn() {
        let mut h = HostState::new("a", "a");
        h.record_checks(vec![ok("ping")], 0);
        h.metrics = Some(HostMetrics {
            cpu_pct: Some(10.0),
            mem_pct: 95.0,
            load1: 0.1,
            nproc: 4,
            uptime_secs: 1,
            disks: vec![DiskUse {
                mount: "/".into(),
                used_pct: 91.0,
                size_kb: 1,
            }],
            os_id: None,
        });
        let (s, why) = evaluate(&h, 3, &t());
        assert_eq!(s, Status::Warn);
        assert_eq!(why.as_deref(), Some("disk / at 91%, memory at 95%"));
    }

    #[test]
    fn cpu_history_is_capped() {
        let mut v = Vec::new();
        for i in 0..(HISTORY_LEN + 5) {
            push_capped(&mut v, i as f32);
        }
        assert_eq!(v.len(), HISTORY_LEN);
        assert_eq!(v[0], 5.0);
    }

    #[test]
    fn staleness() {
        let mut s = SourceHealth::new(30);
        assert!(s.is_stale(1000));
        s.record(1000, Ok(()));
        assert!(!s.is_stale(1060));
        assert!(s.is_stale(1061));
        s.record(1070, Err("boom".into()));
        assert_eq!(s.last_ok, Some(1000));
        assert_eq!(s.last_error.as_deref(), Some("boom"));
    }

    #[test]
    fn overall_is_worst() {
        let mut a = HostState::new("a", "a");
        let mut b = HostState::new("b", "b");
        assert_eq!(overall(&[]), Status::Unknown);
        a.status = Status::Ok;
        assert_eq!(overall(&[a.clone(), b.clone()]), Status::Ok);
        b.status = Status::Down;
        assert_eq!(overall(&[a, b]), Status::Down);
    }

    #[test]
    fn apply_config_keeps_existing_host_data() {
        let cfg: Config =
            toml::from_str("[[host]]\nname = \"a\"\n[[host]]\nname = \"b\"\nmetrics = \"none\"\n")
                .unwrap();
        let mut s = State::new(&cfg, false);
        s.hosts[0].failed_rounds = 2;
        assert!(s.sources.contains_key("metrics:a"));
        assert!(!s.sources.contains_key("metrics:b"));
        let cfg2: Config = toml::from_str("[[host]]\nname = \"a\"\n").unwrap();
        s.apply_config(&cfg2);
        assert_eq!(s.hosts.len(), 1);
        assert_eq!(s.hosts[0].failed_rounds, 2);
    }

    #[test]
    fn caretaker_view_follows_enabled() {
        let on: Config = toml::from_str("[caretaker]\nenabled = true\n").unwrap();
        let mut s = State::new(&on, false);
        assert!(s.caretaker.enabled);
        assert_eq!(s.caretaker.model_ok, None);
        assert!(s.caretaker.waiting.is_empty());
        s.caretaker.model_ok = Some(true);
        s.apply_config(&Config::default());
        assert!(!s.caretaker.enabled);
        assert_eq!(s.caretaker.model_ok, Some(true), "the rest is kept");
    }
}
