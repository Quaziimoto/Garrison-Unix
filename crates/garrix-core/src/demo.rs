// SPDX-License-Identifier: GPL-3.0-or-later
//! `--demo`: made-up hosts with moving numbers, so the TV page can be worked on with no servers.
use crate::caretaker::runner::{SETTLE_SECS, follow_caretaker};
use crate::checks::CheckResult;
use crate::collect::Collectors;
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

fn demo_teams() -> Vec<crate::config::SportsTeam> {
    use crate::config::{SportsProvider::*, SportsTeam};
    let t = |name: &str, provider, id: &str, label: &str| SportsTeam {
        name: name.into(),
        provider,
        id: id.into(),
        leagues: vec!["demo/demo".into()],
        label: Some(label.into()),
    };
    vec![
        t("Cleveland Browns", Espn, "cle", "Browns"),
        t("Cleveland Cavaliers", Espn, "cle", "Cavs"),
        t("Cleveland Guardians", Espn, "cle", "Guardians"),
        t("Tottenham Hotspur", Espn, "367", "Spurs"),
        t("Team Spirit", Pandascore, "team-spirit", "Spirit"),
    ]
}

/// A busy sports evening: a live Cavs game, a Spurs result, Spirit in a few hours,
/// Browns on Sunday and the Guardians in the off-season.
fn demo_sports(now: u64) -> Vec<crate::sports::TeamView> {
    use crate::sports::{Game, GameState, Side, TeamView};
    let side =
        |name: &str, short: &str, ours: bool, score: Option<&str>, winner: Option<bool>| Side {
            name: name.into(),
            short: short.into(),
            logo_url: None,
            logo: None,
            score: score.map(str::to_string),
            winner,
            ours,
        };
    let hour = 3600;
    let game =
        |id: &str, comp: &str, start: u64, home: Side, away: Side, state, detail: Option<&str>| {
            Game {
                id: id.into(),
                competition: comp.into(),
                start,
                time_known: true,
                home,
                away,
                state,
                detail: detail.map(str::to_string),
            }
        };
    let view =
        |name: &str, short: &str, current: Option<Game>, next: Option<Game>, note: Option<&str>| {
            TeamView {
                name: name.into(),
                label: demo_teams()
                    .into_iter()
                    .find(|t| t.name == name)
                    .map(|t| t.wall_name())
                    .unwrap_or_default(),
                short: short.into(),
                logo: None,
                current,
                next,
                note: note.map(str::to_string),
            }
        };
    // round future starts to the hour so the demo reads like a real schedule
    let at = |h: u64| (now + h * hour) / hour * hour;
    vec![
        view(
            "Cleveland Browns",
            "CLE",
            None,
            Some(game(
                "d1",
                "NFL",
                at(4 * 24 + 6),
                side("Browns", "CLE", true, None, None),
                side("Bengals", "CIN", false, None, None),
                GameState::Scheduled,
                None,
            )),
            None,
        ),
        view(
            "Cleveland Cavaliers",
            "CLE",
            Some(game(
                "d2",
                "NBA",
                now - 5000,
                side("Cavaliers", "CLE", true, Some("88"), None),
                side("Pacers", "IND", false, Some("81"), None),
                GameState::Live,
                Some("Q3 - 4:12"),
            )),
            Some(game(
                "d3",
                "NBA",
                at(2 * 24),
                side("Celtics", "BOS", false, None, None),
                side("Cavaliers", "CLE", true, None, None),
                GameState::Scheduled,
                None,
            )),
            None,
        ),
        view(
            "Cleveland Guardians",
            "CLE",
            None,
            Some(Game {
                time_known: false,
                ..game(
                    "d4",
                    "MLB",
                    at(114 * 24),
                    side("Cubs", "CHC", false, None, None),
                    side("Guardians", "CLE", true, None, None),
                    GameState::Scheduled,
                    None,
                )
            }),
            None,
        ),
        view(
            "Tottenham Hotspur",
            "TOT",
            Some(game(
                "d5",
                "Premier League",
                now - 4 * hour,
                side("Spurs", "TOT", true, Some("2"), Some(true)),
                side("Fulham", "FUL", false, Some("1"), Some(false)),
                GameState::Final,
                Some("FT"),
            )),
            Some(game(
                "d6",
                "Premier League",
                at(3 * 24 + 1),
                side("Spurs", "TOT", true, None, None),
                side("Arsenal", "ARS", false, None, None),
                GameState::Scheduled,
                None,
            )),
            None,
        ),
        view(
            "Team Spirit",
            "Spirit",
            None,
            Some(game(
                "d7",
                "PGL Major Singapore 2026",
                at(3),
                side("Team Spirit", "Spirit", true, None, None),
                side("Natus Vincere", "NAVI", false, None, None),
                GameState::Scheduled,
                Some("Bo3"),
            )),
            None,
        ),
    ]
}

/// Three repos: one green, one with CI broken on main, one mid-run; PRs waiting on you.
fn demo_github(now: u64, sc: Scenario) -> crate::github::GithubView {
    use crate::github::{CiState, GithubView, PrSummary, PullRequest, RepoStatus, Workflow};
    let wf = |name: &str, state, title: &str, min_ago: u64, n: u64| Workflow {
        name: name.into(),
        state,
        title: title.into(),
        run_number: n,
        url: "https://github.com/".into(),
        updated_at: now.saturating_sub(min_ago * 60),
    };
    let repo = |name: &str, workflows: Vec<Workflow>| RepoStatus {
        repo: name.into(),
        branch: "main".into(),
        state: Some(crate::github::repo_state(&workflows)),
        workflows,
        error: None,
    };
    let broken = if sc == Scenario::Calm {
        CiState::Passing
    } else {
        CiState::Failing
    };
    GithubView {
        repos: vec![
            repo(
                "you/garrix",
                vec![wf(
                    "CI",
                    CiState::Passing,
                    "Sports panel: next games, live scores",
                    52,
                    41,
                )],
            ),
            repo(
                "you/labdeck",
                vec![
                    wf("CI", broken, "Retry Wake-on-LAN through a relay", 14, 88),
                    wf("Release", CiState::Passing, "v0.3.0", 3 * 1440, 6),
                ],
            ),
            repo(
                "you/home-hub",
                vec![wf(
                    "Tests",
                    CiState::Running,
                    "Cache weather for an hour",
                    2,
                    17,
                )],
            ),
        ],
        review_requested: Some(PrSummary {
            count: 2,
            oldest: Some(PullRequest {
                title: "Resume the journal from the saved cursor".into(),
                repo: "you/garrix".into(),
                number: 12,
                url: "https://github.com/".into(),
                created_at: now.saturating_sub(3 * 86400),
            }),
        }),
        mine: Some(PrSummary {
            count: 1,
            oldest: None,
        }),
        note: None,
    }
}

/// A plausible morning of headlines across the four topics.
fn demo_news(now: u64) -> crate::news::NewsView {
    use crate::config::Topic::*;
    let items = [
        (
            "Linux 7.5 to bring an in-kernel QUIC implementation",
            "Phoronix",
            Linux,
            25,
            vec!["LWN"],
        ),
        (
            "CISA adds two known exploited vulnerabilities to catalog",
            "CISA",
            Security,
            40,
            vec![],
        ),
        (
            "Open-weights model tops coding benchmark at a tenth of the cost",
            "The Verge AI",
            Ai,
            55,
            vec!["Hacker News"],
        ),
        (
            "COSMIC 1.12 desktop released with theme bundles",
            "9to5Linux",
            Linux,
            80,
            vec![],
        ),
        (
            "Docker sandbox bug could leak AI API keys via malicious updates",
            "BleepingComputer",
            Security,
            95,
            vec![],
        ),
        (
            "FAA root-cause analysis of nationwide ground stop",
            "Ars Technica",
            Tech,
            130,
            vec![],
        ),
        (
            "Ty 1.0: a fast Python type checker and language server",
            "Hacker News",
            Tech,
            170,
            vec![],
        ),
        (
            "Government systems in two states taken down after cyberattack",
            "The Record",
            Security,
            200,
            vec![],
        ),
        (
            "Debian expands its AI inference portal",
            "Phoronix",
            Linux,
            260,
            vec![],
        ),
        (
            "What the new encryption paper really means",
            "Ars Technica AI",
            Ai,
            300,
            vec![],
        ),
        (
            "Asymmetric cryptography is feeling the squeeze",
            "LWN",
            Linux,
            420,
            vec![],
        ),
        (
            "Ransomware negotiator charged with wire fraud",
            "Krebs on Security",
            Security,
            600,
            vec![],
        ),
    ];
    crate::news::NewsView {
        headlines: items
            .into_iter()
            .map(
                |(title, source, topic, min_ago, also)| crate::news::Headline {
                    title: title.into(),
                    link: "https://example.com/".into(),
                    source: source.into(),
                    topic,
                    published: now.saturating_sub(min_ago * 60),
                    also: also.into_iter().map(String::from).collect(),
                },
            )
            .collect(),
        rotate_seconds: 12,
        failing: Vec::new(),
    }
}

/// The demo host whose outpost the scripted caretaker looks at, and where the incident is.
fn web_host(sc: Scenario) -> &'static str {
    match sc {
        Scenario::Many => "server-05",
        _ => "rhel-server",
    }
}

/// When, in seconds since the demo started, something new goes wrong on the web host.
/// The caretaker learns what is normal for [`SETTLE_SECS`], so it must come later.
pub const NEW_TROUBLE_AT: f64 = SETTLE_SECS as f64 + 5.0;

pub fn config(mut base: Config, sc: Scenario) -> Config {
    base.caretaker.enabled = true;
    // the demo's outposts are canned, so its fixes change nothing real
    base.caretaker.fixes = true;
    if !base.display.panels.iter().any(|p| p == "caretaker") {
        let at = base
            .display
            .panels
            .iter()
            .position(|p| p == "errors")
            .map_or(base.display.panels.len(), |i| i + 1);
        base.display.panels.insert(at, "caretaker".into());
    }
    base.news.feeds = vec![crate::config::NewsFeed {
        name: "Demo".into(),
        url: "https://example.com/feed".into(),
        topic: Default::default(),
        include: vec![],
        exclude: vec![],
    }];
    base.github.repos = ["you/garrix", "you/labdeck", "you/home-hub"]
        .iter()
        .map(|n| crate::config::GithubRepo {
            name: n.to_string(),
            branch: None,
        })
        .collect();
    base.sports.teams = demo_teams();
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
            outpost: false,
        })
        .collect();
    if let Some(h) = base.hosts.iter_mut().find(|h| h.name == web_host(sc)) {
        h.outpost = true;
    }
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
    if hub
        .snapshot()
        .sports
        .iter()
        .all(|v| v.current.is_none() && v.next.is_none())
    {
        let views = demo_sports(now);
        hub.update(|s| s.sports = views);
    }
    if hub.snapshot().github.repos.is_empty() {
        let view = demo_github(now, sc);
        hub.update(|s| s.github = view);
    }
    if hub.snapshot().news.headlines.is_empty() {
        let view = demo_news(now);
        hub.update(|s| s.news = view);
    }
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
    if sc != Scenario::Calm && (NEW_TROUBLE_AT..NEW_TROUBLE_AT + 3.0).contains(&t) {
        // a few ticks long, so none is missed; repeats fold into the same error group
        hub.record_error(&err(
            web_host(sc),
            "nginx.service",
            Level::Error,
            "upstream timed out (110: Connection timed out) while reading response header from upstream",
            now,
        ));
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

/// Run the demo forever: the caretaker (once, as in a real run) and the made-up data.
pub async fn run(hub: Arc<Hub>, sc: Scenario) {
    // kept for the demo's whole life; dropped (and stopped) if this future is
    let _caretaker = Collectors(vec![tokio::spawn(follow_caretaker(hub.clone()))]);
    drive(hub, sc).await
}

/// Drive the demo data forever, every 2 s.
pub async fn drive(hub: Arc<Hub>, sc: Scenario) {
    let start = tokio::time::Instant::now();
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
        assert_eq!(
            s.github.repos[1].state,
            Some(crate::github::CiState::Failing)
        );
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
        assert_eq!(s.sports.len(), 5);
        assert!(
            s.sports[1]
                .current
                .as_ref()
                .is_some_and(|g| g.state == crate::sports::GameState::Live)
        );
        assert!(s.sources.contains_key("sports:Team Spirit"));
        assert_eq!(s.github.repos.len(), 3);
        assert_eq!(s.news.headlines.len(), 12);
        assert!(s.sources.contains_key("news"));
        assert!(s.sources.contains_key("github"));
        assert_eq!(s.hosts[0].cpu_history.len(), 2);
    }

    #[test]
    fn many_has_twelve() {
        assert_eq!(run_once(Scenario::Many).hosts.len(), 12);
    }

    /// The demo's scenario ticks and the caretaker runs, on paused time with a clock that
    /// follows it: with fixes off, one incident closes with a suggestion for the wall.
    #[tokio::test(start_paused = true)]
    async fn demo_produces_an_incident() {
        use crate::caretaker::queue::MERGE_SECS;
        use crate::caretaker::runner::{Runner, SETTLE_SECS};
        let sc = Scenario::Mixed;
        let mut cfg = config(Config::default(), sc);
        cfg.caretaker.fixes = false;
        let hub = Hub::new(cfg, true);
        let (unix0, t0) = (now_unix(), tokio::time::Instant::now());
        let runner = Runner::new(hub.clone()).clock(move || unix0 + t0.elapsed().as_secs());
        let a = tokio::spawn(runner.run());
        let b = tokio::spawn(drive(hub.clone(), sc));
        tokio::time::sleep(Duration::from_secs(SETTLE_SECS)).await;
        assert!(hub.store().incidents(0, 10).unwrap().is_empty());
        let limit = NEW_TROUBLE_AT as u64 + MERGE_SECS + 30;
        for _ in 0..limit {
            if !hub.snapshot().caretaker.waiting.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let s = hub.snapshot();
        assert!(!s.caretaker.waiting.is_empty(), "no incident by {limit} s");
        assert!(s.caretaker.waiting[0].line.starts_with("rhel-server: "));
        let all = hub.store().incidents(0, 10).unwrap();
        assert!(
            all.iter()
                .any(|i| i.state == crate::caretaker::records::IncidentState::Closed)
        );
        a.abort();
        b.abort();
    }

    /// With fixes on, the scripted caretaker restarts the failed unit the brief names, the
    /// check a minute later finds it active, and the incident closes `fixed`.
    #[tokio::test(start_paused = true)]
    async fn demo_runs_a_fixed_incident() {
        use crate::caretaker::queue::MERGE_SECS;
        use crate::caretaker::records::{IncidentState, Outcome};
        use crate::caretaker::runner::Runner;
        use crate::caretaker::verify::VERIFY_SECS;
        let sc = Scenario::Mixed;
        let hub = Hub::new(config(Config::default(), sc), true);
        assert!(hub.config().caretaker.fixes);
        let (unix0, t0) = (now_unix(), tokio::time::Instant::now());
        let runner = Runner::new(hub.clone()).clock(move || unix0 + t0.elapsed().as_secs());
        let a = tokio::spawn(runner.run());
        let b = tokio::spawn(drive(hub.clone(), sc));
        let limit = NEW_TROUBLE_AT as u64 + MERGE_SECS + VERIFY_SECS + 120;
        let mut fixed = None;
        for _ in 0..limit {
            fixed =
                hub.store().incidents(0, 10).unwrap().into_iter().find(|i| {
                    i.state == IncidentState::Closed && i.outcome == Some(Outcome::Fixed)
                });
            if fixed.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let all = hub.store().incidents(0, 10).unwrap();
        let inc = fixed.unwrap_or_else(|| panic!("no fixed incident by {limit} s: {all:?}"));
        assert_eq!(inc.host, "rhel-server");
        let acts = hub.store().actions_for(inc.id).unwrap();
        let tools: Vec<(&str, bool)> = acts.iter().map(|a| (a.tool.as_str(), a.ok)).collect();
        let restart = tools.iter().position(|t| *t == ("restart_unit", true));
        let check = tools.iter().rposition(|t| *t == ("unit_status", true));
        assert!(
            matches!((restart, check), (Some(r), Some(c)) if r < c),
            "{tools:?}"
        );
        assert!(acts[restart.unwrap()].args.contains("php-fpm"), "{acts:?}");
        a.abort();
        b.abort();
    }

    #[test]
    fn demo_turns_the_caretaker_on_for_the_demo_only() {
        let cfg = config(Config::default(), Scenario::Mixed);
        assert!(cfg.caretaker.enabled);
        assert!(!Config::default().caretaker.enabled);
        assert!(cfg.caretaker.fixes);
        assert!(!Config::default().caretaker.fixes);
        assert!(cfg.display.panels.iter().any(|p| p == "caretaker"));
        assert_eq!(cfg.hosts.iter().filter(|h| h.outpost).count(), 1);
        assert!(cfg.problems().is_empty(), "{:?}", cfg.problems());
    }

    #[test]
    fn scenario_names() {
        assert_eq!("calm".parse::<Scenario>(), Ok(Scenario::Calm));
        assert!("loud".parse::<Scenario>().is_err());
    }
}
