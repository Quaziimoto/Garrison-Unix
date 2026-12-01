// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared `State`, the collectors that fill it, and config hot-reload.
use crate::checks;
use crate::config::{Config, MetricsVia};
use crate::errors::store::{Group, GroupState, Recorded, Store};
use crate::errors::{ErrorEvent, checkins, journal};
use crate::metrics;
use crate::remote::{Target, run_batch};
use crate::state::{ErrorsView, State, now_unix};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

/// Holds the state; every change bumps a version that `/api/events` listens to.
pub struct Hub {
    state: RwLock<State>,
    config: RwLock<Arc<Config>>,
    version: watch::Sender<u64>,
    /// Never held while taking `state`, so the two locks can't deadlock.
    store: Mutex<Store>,
    /// Where team logos are cached; unset means no logos (the page shows initials).
    logo_dir: OnceLock<PathBuf>,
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

    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap()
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
    if !hub.snapshot().demo {
        for j in cfg.errors.journals.clone() {
            let dir = (j == "remote").then(|| cfg.errors.remote_dir.clone());
            tasks.push(tokio::spawn(follow_journal(
                hub.clone(),
                j,
                dir,
                "journalctl".into(),
            )));
        }
    }
    if !hub.snapshot().demo {
        for team in cfg.sports.teams.clone() {
            tasks.push(tokio::spawn(follow_team(hub.clone(), team)));
        }
    }
    tasks.push(tokio::spawn(maintenance(hub.clone())));
    Collectors(tasks)
}

fn sports_client() -> reqwest::Client {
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

async fn get_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<serde_json::Value, String> {
    let mut req = client.get(url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r = req
        .send()
        .await
        .map_err(|e| format!("can't reach {}: {e}", host_of(url)))?;
    match r.status().as_u16() {
        200..=299 => r
            .json()
            .await
            .map_err(|e| format!("bad JSON from {}: {e}", host_of(url))),
        401 | 403 if token.is_some() => Err("the token was refused".into()),
        code => Err(format!("{} answered HTTP {code}", host_of(url))),
    }
}

fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

/// Fetch one team's games and decide what to show. Err only when nothing could be read.
pub async fn fetch_team(
    client: &reqwest::Client,
    team: &crate::config::SportsTeam,
    sports: &crate::config::Sports,
    now: u64,
) -> Result<crate::sports::TeamView, String> {
    use crate::config::SportsProvider;
    use crate::sports::{TeamView, espn, pandascore, pick};
    let mut view = TeamView {
        name: team.name.clone(),
        short: team.name.clone(),
        ..Default::default()
    };
    let mut games = Vec::new();
    let mut team_logo = None;
    match team.provider {
        SportsProvider::Espn => {
            let mut last_err = None;
            let mut any_ok = false;
            for league in &team.leagues {
                for url in espn::urls(league, &team.id) {
                    match get_json(client, &url, None).await {
                        Ok(v) => {
                            any_ok = true;
                            if let Some((_, short, logo, _)) = espn::team_info(&v) {
                                view.short = short;
                                team_logo = team_logo.or(logo);
                            }
                            games.extend(espn::parse(&v, league));
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
            }
            if !any_ok {
                return Err(last_err.unwrap_or_else(|| "no leagues configured".into()));
            }
        }
        SportsProvider::Pandascore => {
            let Some(token) = std::env::var(pandascore::TOKEN_ENV)
                .ok()
                .filter(|t| !t.is_empty())
            else {
                view.note = Some(format!(
                    "Needs a free PandaScore token ({})",
                    pandascore::TOKEN_ENV
                ));
                return Ok(view);
            };
            for url in pandascore::urls(&sports.pandascore_game, &team.id) {
                let v = get_json(client, &url, Some(&token)).await?;
                games.extend(pandascore::parse(&v, &team.id));
            }
            if let Some(ours) = games.iter().map(|g| g.ours()).find(|s| s.ours) {
                view.short = ours.short.clone();
                team_logo = ours.logo_url.clone();
            }
        }
    }
    // the same game can come from two leagues or endpoints
    games.sort_by(|a, b| a.id.cmp(&b.id));
    games.dedup_by(|a, b| a.id == b.id);
    let (current, next) = pick(&games, now, sports.final_hours);
    if current.is_none() && next.is_none() {
        view.note = Some("No games scheduled".into());
    }
    view.current = current;
    view.next = next;
    view.logo = team_logo; // remote for now; swapped for the local copy below
    Ok(view)
}

/// Swap remote logo URLs for local cached copies (or drop them).
async fn localize_logos(
    client: &reqwest::Client,
    dir: Option<&PathBuf>,
    v: &mut crate::sports::TeamView,
) {
    async fn one(
        client: &reqwest::Client,
        dir: Option<&PathBuf>,
        url: Option<String>,
    ) -> Option<String> {
        crate::sports::logos::ensure(client, dir?, &url?).await
    }
    v.logo = one(client, dir, v.logo.take()).await;
    for g in [v.current.as_mut(), v.next.as_mut()].into_iter().flatten() {
        g.home.logo = one(client, dir, g.home.logo_url.clone()).await;
        g.away.logo = one(client, dir, g.away.logo_url.clone()).await;
    }
}

/// Poll one team forever: hourly normally, every minute around game time.
async fn follow_team(hub: Arc<Hub>, team: crate::config::SportsTeam) {
    let client = sports_client();
    let source = format!("sports:{}", team.name);
    loop {
        let cfg = hub.config();
        let s = &cfg.sports;
        let now = now_unix();
        let wait = match fetch_team(&client, &team, s, now).await {
            Ok(mut view) => {
                localize_logos(&client, hub.logo_dir(), &mut view).await;
                let wait =
                    crate::sports::next_poll(&view, now, s.poll_minutes * 60, s.live_seconds);
                hub.update(|st| {
                    if let Some(slot) = st.sports.iter_mut().find(|v| v.name == team.name) {
                        *slot = view;
                    }
                    if let Some(src) = st.sources.get_mut(&source) {
                        src.record(now, Ok(()));
                    }
                });
                wait
            }
            Err(e) => {
                tracing::warn!("sports {}: {e}", team.name);
                hub.update(|st| {
                    if let Some(src) = st.sources.get_mut(&source) {
                        src.record(now, Err(e));
                    }
                });
                (s.poll_minutes * 60).min(600)
            }
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Journal entries older than this are history, not news: a machine that starts uploading
/// sends its whole journal first, and that must not flood the wall.
pub const MAX_BACKLOG_SECS: u64 = 24 * 3600;

pub fn fresh_enough(at: u64, now: u64) -> bool {
    now.saturating_sub(at) <= MAX_BACKLOG_SECS
}

fn cursor_key(which: &str) -> String {
    format!("journal_cursor:{which}")
}

/// Follow one journal for as long as the collectors run, restarting `journalctl` if it dies.
pub async fn follow_journal(hub: Arc<Hub>, which: String, dir: Option<String>, program: String) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let source = format!("errors:{which}");
    let mark = |res: Result<(), String>| {
        hub.update(|s| {
            if let Some(src) = s.sources.get_mut(&source) {
                src.record(now_unix(), res);
            }
        })
    };
    loop {
        if let Some(d) = dir.as_deref().filter(|d| !std::path::Path::new(d).is_dir()) {
            mark(Err(format!(
                "{d} does not exist (is systemd-journal-remote set up?)"
            )));
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        }
        let cursor = hub.store().meta(&cursor_key(&which)).ok().flatten();
        let mut cmd = tokio::process::Command::new(&program);
        cmd.args(journal::journalctl_args(dir.as_deref(), cursor.as_deref()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                mark(Err(format!("can't run journalctl: {e}")));
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        tracing::info!("following the {which} journal");
        mark(Ok(()));
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut stderr = child.stderr.take().unwrap();
        let mut beat = tokio::time::interval(Duration::from_secs(5));
        let mut unsaved: Option<String> = None;
        let save = |hub: &Hub, c: &mut Option<String>| {
            if let Some(c) = c.take() {
                let _ = hub.store().set_meta(&cursor_key(&which), &c);
            }
        };
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        if let Some(entry) = journal::parse_line(&l) {
                            if let Some(ev) = entry.event.filter(|e| fresh_enough(e.at, now_unix())) {
                                hub.record_error(&ev);
                            }
                            if entry.cursor.is_some() {
                                unsaved = entry.cursor;
                            }
                        }
                    }
                    _ => break,
                },
                _ = beat.tick() => {
                    save(&hub, &mut unsaved);
                    mark(Ok(()));
                }
            }
        }
        save(&hub, &mut unsaved);
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err).await;
        let status = child.wait().await.ok();
        let why = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("journalctl stopped ({status:?})"));
        tracing::warn!("{which} journal: {why}");
        mark(Err(why));
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// Every minute: late check-ins, aging the wall's error list; every hour: pruning.
async fn maintenance(hub: Arc<Hub>) {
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

    async fn wait_for(hub: &Hub, what: &str, ok: impl Fn(&State) -> bool) -> State {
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

    #[tokio::test]
    async fn journal_lines_become_grouped_errors_and_cursor_is_saved() {
        let d = std::env::temp_dir().join(format!("walldeck-fakejournal-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let script = d.join("journalctl");
        let line = |msg: &str, cur: &str, pri: &str| {
            format!(
                r#"{{"MESSAGE":"{msg}","PRIORITY":"{pri}","_HOSTNAME":"rhel","_SYSTEMD_UNIT":"nginx.service","__REALTIME_TIMESTAMP":"{}000000","__CURSOR":"{cur}"}}"#,
                now_unix()
            )
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > {args}\ncat <<'EOF'\n{}\n{}\n{}\nEOF\nsleep 30\n",
                line("worker 1 died", "c1", "3"),
                line("worker 2 died", "c2", "3"),
                line("just info", "c3", "6"),
                args = d.join("args").display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let hub = Hub::new(Config::default(), false);
        let t = tokio::spawn(follow_journal(
            hub.clone(),
            "local".into(),
            None,
            script.display().to_string(),
        ));
        let s = wait_for(&hub, "an error group", |s| {
            s.errors.active_count == 1 && s.errors.active[0].count == 2
        })
        .await;
        assert_eq!(s.errors.active[0].template, "worker # died");
        assert_eq!(s.errors.active[0].host, "rhel");
        assert!(s.sources["errors:local"].last_ok.is_some());
        // the cursor is saved within a heartbeat (5 s)
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while hub.store().meta("journal_cursor:local").unwrap().as_deref() != Some("c3") {
            assert!(tokio::time::Instant::now() < deadline, "cursor never saved");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        t.abort();
        let args = std::fs::read_to_string(d.join("args")).unwrap();
        assert!(
            args.contains("--lines=0"),
            "first run starts from now: {args}"
        );
    }

    /// Hits ESPN for real: `cargo test -p walldeck-core live_espn -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "network"]
    async fn live_espn_teams() {
        let cfg: Config = toml::from_str(include_str!("../../../walldeck.example.toml")).unwrap();
        let client = sports_client();
        for t in cfg
            .sports
            .teams
            .iter()
            .filter(|t| t.provider == crate::config::SportsProvider::Espn)
        {
            let v = fetch_team(&client, t, &cfg.sports, now_unix())
                .await
                .unwrap();
            let show = |g: &Option<crate::sports::Game>| {
                g.as_ref().map(|g| {
                    format!(
                        "{} {} @ {} {:?} {:?} t={}",
                        g.competition, g.away.short, g.home.short, g.state, g.detail, g.start
                    )
                })
            };
            println!(
                "{} ({}): current={:?} next={:?} note={:?}",
                v.name,
                v.short,
                show(&v.current),
                show(&v.next),
                v.note
            );
            assert!(
                v.current.is_some() || v.next.is_some(),
                "{}: nothing found",
                t.name
            );
        }
    }

    #[test]
    fn old_journal_history_is_skipped() {
        assert!(fresh_enough(1000, 1000));
        assert!(fresh_enough(100_000 - MAX_BACKLOG_SECS, 100_000));
        assert!(!fresh_enough(0, MAX_BACKLOG_SECS + 1));
        assert!(
            fresh_enough(2000, 1000),
            "clock skew into the future is kept"
        );
    }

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
