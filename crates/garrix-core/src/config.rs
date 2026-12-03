// SPDX-License-Identifier: GPL-3.0-or-later
//! `garrix.toml`: what to watch and how the wall looks.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PANELS: &[&str] = &["servers", "errors", "caretaker", "sports", "github", "news"];

/// The panels a fresh config shows: the caretaker panel is opt-in.
pub const DEFAULT_PANELS: &[&str] = &["servers", "errors", "sports", "github", "news"];

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub server: Server,
    pub display: Display,
    pub intervals: Intervals,
    pub thresholds: Thresholds,
    #[serde(rename = "host")]
    pub hosts: Vec<Host>,
    pub errors: Errors,
    #[serde(rename = "checkin")]
    pub checkins: Vec<Checkin>,
    pub sports: Sports,
    pub github: Github,
    pub news: News,
    pub deadman: Deadman,
    pub backup: Backup,
    pub caretaker: Caretaker,
}

/// The caretaker: the local model and its reach into other machines (see "Caretaker
/// model" and "Caretaker outposts" in the README).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Caretaker {
    /// Whether the chat with the local model is on.
    pub enabled: bool,
    /// Where llama-server listens.
    pub model_url: String,
    /// Most tool calls in one conversation.
    pub max_steps: u32,
    /// Longest one conversation may take.
    pub max_minutes: u32,
    /// The ssh key that reaches each machine's outpost (and nothing else).
    pub outpost_key: PathBuf,
    /// When the wall's daily summary is written, local time `HH:MM`.
    pub daily_recap: String,
    /// Whether the caretaker may apply safe fixes itself.
    pub fixes: bool,
}

impl Caretaker {
    /// `daily_recap` as hour and minute; `None` unless it is `HH:MM` on a 24-hour clock.
    pub fn daily_recap_hm(&self) -> Option<(u32, u32)> {
        let b = self.daily_recap.as_bytes();
        if b.len() != 5 || b[2] != b':' {
            return None;
        }
        let two = |x: &[u8]| -> Option<u32> {
            x.iter()
                .all(u8::is_ascii_digit)
                .then(|| x.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
        };
        let (h, m) = (two(&b[..2])?, two(&b[3..])?);
        (h < 24 && m < 60).then_some((h, m))
    }
}

impl Default for Caretaker {
    fn default() -> Self {
        Caretaker {
            enabled: false,
            model_url: "http://127.0.0.1:8081".into(),
            max_steps: 8,
            max_minutes: 5,
            outpost_key: PathBuf::from("/var/lib/garrix/caretaker_key"),
            daily_recap: "08:00".into(),
            fixes: false,
        }
    }
}

/// An outside check (healthchecks.io, Uptime Kuma push monitor) that Garrix pings, so
/// you hear about it somewhere else when the wall box itself dies.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Deadman {
    pub url: Option<String>,
    pub every_seconds: u64,
}

impl Default for Deadman {
    fn default() -> Self {
        Deadman {
            url: None,
            every_seconds: 60,
        }
    }
}

/// A daily copy of garrix.toml and the error database.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Backup {
    /// Where to put them, e.g. a mounted share. Unset turns backups off.
    pub dir: Option<PathBuf>,
    /// How many daily backups to keep.
    pub keep: usize,
}

impl Default for Backup {
    fn default() -> Self {
        Backup { dir: None, keep: 7 }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct News {
    pub poll_minutes: u64,
    /// Headlines older than this leave the wall.
    pub max_age_hours: u64,
    /// Newest headlines kept from each feed, so a busy feed can't crowd out the rest.
    pub per_feed: usize,
    /// The wall pages through the headlines, this many seconds per page.
    pub rotate_seconds: u64,
    #[serde(rename = "feed")]
    pub feeds: Vec<NewsFeed>,
}

impl Default for News {
    fn default() -> Self {
        News {
            poll_minutes: 20,
            max_age_hours: 48,
            per_feed: 6,
            rotate_seconds: 12,
            feeds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Topic {
    #[default]
    Tech,
    Ai,
    Linux,
    Security,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewsFeed {
    pub name: String,
    /// RSS or Atom.
    pub url: String,
    #[serde(default)]
    pub topic: Topic,
    /// Keep only headlines containing one of these (any case). Empty keeps everything.
    #[serde(default)]
    pub include: Vec<String>,
    /// Drop headlines containing any of these.
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Github {
    /// With GITHUB_TOKEN. Without one, Garrix waits at least 10 minutes between checks
    /// (GitHub allows 60 unauthenticated requests an hour, and even unchanged answers count).
    pub poll_seconds: u64,
    #[serde(rename = "repo")]
    pub repos: Vec<GithubRepo>,
}

impl Default for Github {
    fn default() -> Self {
        Github {
            poll_seconds: 120,
            repos: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GithubRepo {
    /// "owner/name".
    pub name: String,
    /// Default: the repo's default branch.
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sports {
    /// Normal polling, per team.
    pub poll_minutes: u64,
    /// Polling while a game is live or about to start.
    pub live_seconds: u64,
    /// How long a final score stays up after the game.
    pub final_hours: u64,
    /// PandaScore's game slug for Counter-Strike.
    pub pandascore_game: String,
    #[serde(rename = "team")]
    pub teams: Vec<SportsTeam>,
}

impl Default for Sports {
    fn default() -> Self {
        Sports {
            poll_minutes: 60,
            live_seconds: 60,
            final_hours: 12,
            pandascore_game: "csgo".into(),
            teams: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SportsProvider {
    /// ESPN's public API: NFL, NBA, MLB, NHL, soccer leagues.
    Espn,
    /// PandaScore (needs PANDASCORE_TOKEN): esports.
    Pandascore,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SportsTeam {
    pub name: String,
    pub provider: SportsProvider,
    /// ESPN: the team's id or abbreviation in its leagues ("cle", "367").
    /// PandaScore: the team's slug or numeric id ("team-spirit").
    pub id: String,
    /// ESPN league paths, e.g. ["football/nfl"] or ["soccer/eng.1", "soccer/uefa.champions"].
    #[serde(default)]
    pub leagues: Vec<String>,
    /// A shorter name for the wall ("Cavs"); default: `name`.
    #[serde(default)]
    pub label: Option<String>,
}

impl SportsTeam {
    pub fn wall_name(&self) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or(&self.name)
            .to_string()
    }
}

pub const JOURNALS: &[&str] = &["local", "remote"];

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Errors {
    /// Journals to follow: "local" (this machine) and/or "remote" (what other machines
    /// upload to systemd-journal-remote). Empty turns journal reading off.
    pub journals: Vec<String>,
    pub remote_dir: String,
    pub retention_days: u64,
    /// SQLite file. Default: $STATE_DIRECTORY/errors.db under systemd,
    /// else ~/.local/share/garrix/errors.db.
    pub db: Option<PathBuf>,
}

impl Default for Errors {
    fn default() -> Self {
        Errors {
            journals: vec!["local".into()],
            remote_dir: "/var/log/journal/remote".into(),
            retention_days: 30,
            db: None,
        }
    }
}

/// A job that must report in on time, e.g. a nightly backup.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkin {
    /// Used in the URL: POST /api/checkin/<name>.
    pub name: String,
    pub every_hours: f64,
    #[serde(default = "sixty")]
    pub grace_minutes: u64,
    /// Which machine the job runs on, for the wall. Default "garrix".
    #[serde(default)]
    pub host: Option<String>,
    /// The systemd unit that runs the job, so the caretaker can rerun it. Needs `host`
    /// to be a [[host]] with `outpost = true`.
    #[serde(default)]
    pub unit: Option<String>,
}

fn sixty() -> u64 {
    60
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    /// `127.0.0.1:8080` on a desk machine; `0.0.0.0:8080` on the Pi so the LAN can reach it.
    pub listen: String,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            listen: "127.0.0.1:8080".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Display {
    /// Which panels show, in order.
    pub panels: Vec<String>,
    pub title: String,
    /// Text and everything else, relative to the 1920×1080 design: 1.2 for a far couch.
    pub scale: f32,
    pub clock: ClockFormat,
    /// Share of the width the servers panel gets when other panels sit beside it, in %.
    pub servers_width: u8,
    /// Move the picture a few pixels every 10 minutes so nothing burns into the panel.
    pub pixel_shift: bool,
}

impl Default for Display {
    fn default() -> Self {
        Display {
            panels: DEFAULT_PANELS.iter().map(|s| s.to_string()).collect(),
            title: "Homelab".into(),
            scale: 1.0,
            clock: ClockFormat::H12,
            servers_width: 63,
            pixel_shift: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
pub enum ClockFormat {
    /// "7:05 PM"
    #[default]
    #[serde(rename = "12h")]
    H12,
    /// "19:05"
    #[serde(rename = "24h")]
    H24,
}

pub const SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.6..=1.6;
pub const SERVERS_WIDTH_RANGE: std::ops::RangeInclusive<u8> = 40..=80;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Intervals {
    pub checks_seconds: u64,
    pub metrics_seconds: u64,
    /// A host is down after this many failed check rounds in a row.
    pub down_after: u32,
    pub ssh_connect_timeout: u64,
    pub command_timeout_seconds: u64,
}

impl Default for Intervals {
    fn default() -> Self {
        Intervals {
            checks_seconds: 20,
            metrics_seconds: 30,
            down_after: 3,
            ssh_connect_timeout: 4,
            command_timeout_seconds: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Thresholds {
    pub disk_warn_pct: f32,
    pub mem_warn_pct: f32,
    pub cpu_warn_pct: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            disk_warn_pct: 85.0,
            mem_warn_pct: 90.0,
            cpu_warn_pct: 95.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MetricsVia {
    /// Run the stats snippet with `sh` on this machine.
    Local,
    /// Run it over `ssh` (key auth, BatchMode).
    #[default]
    Ssh,
    None,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    /// Hostname or IP; defaults to `name`.
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub metrics: MetricsVia,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default = "yes")]
    pub ping: bool,
    /// TCP ports that must accept a connection.
    #[serde(default)]
    pub tcp: Vec<u16>,
    /// URLs that must answer with a 2xx or 3xx status.
    #[serde(default)]
    pub http: Vec<String>,
    /// This machine runs a garrix outpost the caretaker may call.
    #[serde(default)]
    pub outpost: bool,
}

fn yes() -> bool {
    true
}

impl Host {
    pub fn address(&self) -> &str {
        self.address.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigError {
    pub path: PathBuf,
    pub message: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn parse(text: &str, path: &Path) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(text).map_err(|e| ConfigError {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        let problems = cfg.problems();
        if !problems.is_empty() {
            return Err(ConfigError {
                path: path.to_path_buf(),
                message: problems.join("; "),
            });
        }
        Ok(cfg)
    }

    /// A missing file is the default config, so a fresh install still starts.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(ConfigError {
                path: path.to_path_buf(),
                message: e.to_string(),
            }),
        }
    }

    /// Mistakes serde can't catch.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in &self.display.panels {
            if !PANELS.contains(&p.as_str()) {
                out.push(format!(
                    "unknown panel \"{p}\" (expected one of: {})",
                    PANELS.join(", ")
                ));
            }
        }
        if !SCALE_RANGE.contains(&self.display.scale) {
            out.push(format!(
                "display.scale must be between {} and {}",
                SCALE_RANGE.start(),
                SCALE_RANGE.end()
            ));
        }
        if !SERVERS_WIDTH_RANGE.contains(&self.display.servers_width) {
            out.push(format!(
                "display.servers_width must be between {} and {} (percent)",
                SERVERS_WIDTH_RANGE.start(),
                SERVERS_WIDTH_RANGE.end()
            ));
        }
        let mut panel_seen = std::collections::HashSet::new();
        for p in &self.display.panels {
            if !panel_seen.insert(p.as_str()) {
                out.push(format!("panel \"{p}\" is listed twice"));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for h in &self.hosts {
            if h.name.trim().is_empty() {
                out.push("a [[host]] has an empty name".into());
            } else if !seen.insert(h.name.as_str()) {
                out.push(format!("host \"{}\" is listed twice", h.name));
            }
            for u in &h.http {
                if !(u.starts_with("http://") || u.starts_with("https://")) {
                    out.push(format!(
                        "host \"{}\": http check \"{u}\" must start with http:// or https://",
                        h.name
                    ));
                }
            }
        }
        for j in &self.errors.journals {
            if !JOURNALS.contains(&j.as_str()) {
                out.push(format!(
                    "errors.journals: unknown journal \"{j}\" (expected local or remote)"
                ));
            }
        }
        let mut names = std::collections::HashSet::new();
        for c in &self.checkins {
            let ok_name = !c.name.is_empty()
                && c.name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
            if !ok_name {
                out.push(format!(
                    "checkin \"{}\": names may use only letters, digits, - _ and .",
                    c.name
                ));
            } else if !names.insert(c.name.as_str()) {
                out.push(format!("checkin \"{}\" is listed twice", c.name));
            }
            if c.every_hours <= 0.0 || !c.every_hours.is_finite() {
                out.push(format!(
                    "checkin \"{}\": every_hours must be above 0",
                    c.name
                ));
            }
            if let Some(unit) = &c.unit {
                if crate::outpost::protocol::unit_name(unit).is_err() {
                    out.push(format!(
                        "check-in \"{}\": unit \"{unit}\" is not a valid unit name",
                        c.name
                    ));
                }
                let on_outpost = c
                    .host
                    .as_deref()
                    .and_then(|name| self.hosts.iter().find(|h| h.name == name))
                    .is_some_and(|h| h.outpost);
                if !on_outpost {
                    out.push(format!(
                        "check-in \"{}\": unit needs host = a [[host]] with outpost = true",
                        c.name
                    ));
                }
            }
        }
        let mut team_names = std::collections::HashSet::new();
        for t in &self.sports.teams {
            if t.name.trim().is_empty() || t.id.trim().is_empty() {
                out.push("a [[sports.team]] needs a name and an id".into());
            } else if !team_names.insert(t.name.as_str()) {
                out.push(format!("sports team \"{}\" is listed twice", t.name));
            }
            if t.provider == SportsProvider::Espn {
                if t.leagues.is_empty() {
                    out.push(format!(
                        "sports team \"{}\": ESPN teams need leagues, e.g. [\"football/nfl\"]",
                        t.name
                    ));
                }
                for l in &t.leagues {
                    let ok = l.split('/').count() == 2
                        && l.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')
                        });
                    if !ok {
                        out.push(format!(
                            "sports team \"{}\": league \"{l}\" should look like football/nfl or soccer/eng.1",
                            t.name
                        ));
                    }
                }
            }
            if !t
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.'))
            {
                out.push(format!(
                    "sports team \"{}\": id \"{}\" has odd characters",
                    t.name, t.id
                ));
            }
        }
        let mut repos = std::collections::HashSet::new();
        for r in &self.github.repos {
            let ok = r.name.split('/').count() == 2
                && r.name.split('/').all(|p| {
                    !p.is_empty()
                        && p.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                });
            if !ok {
                out.push(format!(
                    "github repo \"{}\" should look like owner/name",
                    r.name
                ));
            } else if !repos.insert(r.name.as_str()) {
                out.push(format!("github repo \"{}\" is listed twice", r.name));
            }
            if let Some(b) = &r.branch
                && (b.is_empty()
                    || b.chars()
                        .any(|c| c.is_whitespace() || matches!(c, '?' | '&' | '#')))
            {
                out.push(format!(
                    "github repo \"{}\": branch \"{b}\" isn't a branch name",
                    r.name
                ));
            }
        }
        let mut feed_names = std::collections::HashSet::new();
        for f in &self.news.feeds {
            if f.name.trim().is_empty() {
                out.push("a news feed has no name".into());
            } else if !feed_names.insert(f.name.as_str()) {
                out.push(format!("news feed \"{}\" is listed twice", f.name));
            }
            if !(f.url.starts_with("http://") || f.url.starts_with("https://")) {
                out.push(format!(
                    "news feed \"{}\": url must start with http:// or https://",
                    f.name
                ));
            }
        }
        let n = &self.news;
        if n.poll_minutes < 5 {
            out.push("news.poll_minutes must be at least 5 (be kind to the sites)".into());
        }
        if n.per_feed == 0 || n.per_feed > 50 {
            out.push("news.per_feed must be between 1 and 50".into());
        }
        if !(5..=120).contains(&n.rotate_seconds) {
            out.push("news.rotate_seconds must be between 5 and 120".into());
        }
        if n.max_age_hours == 0 {
            out.push("news.max_age_hours must be at least 1".into());
        }
        if let Some(u) = &self.deadman.url
            && !(u.starts_with("http://") || u.starts_with("https://"))
        {
            out.push("deadman.url must start with http:// or https://".into());
        }
        if self.deadman.every_seconds < 30 {
            out.push("deadman.every_seconds must be at least 30".into());
        }
        if self.backup.keep == 0 || self.backup.keep > 365 {
            out.push("backup.keep must be between 1 and 365".into());
        }
        if self.github.poll_seconds < 60 {
            out.push("github.poll_seconds must be at least 60".into());
        }
        if self.sports.live_seconds < 15 || self.sports.poll_minutes < 5 {
            out.push("sports: live_seconds must be at least 15 and poll_minutes at least 5 (be kind to free APIs)".into());
        }
        if self.intervals.checks_seconds == 0 || self.intervals.metrics_seconds == 0 {
            out.push("intervals must be at least 1 second".into());
        }
        if self.intervals.down_after == 0 {
            out.push("intervals.down_after must be at least 1".into());
        }
        let ct = &self.caretaker;
        if !(1..=20).contains(&ct.max_steps) {
            out.push("caretaker.max_steps must be between 1 and 20".into());
        }
        if !(1..=30).contains(&ct.max_minutes) {
            out.push("caretaker.max_minutes must be between 1 and 30".into());
        }
        if !(ct.model_url.starts_with("http://") || ct.model_url.starts_with("https://")) {
            out.push("caretaker.model_url must start with http:// or https://".into());
        }
        if ct.daily_recap_hm().is_none() {
            out.push(r#"caretaker.daily_recap must be HH:MM (24-hour), like "08:00""#.into());
        }
        if self.server.listen.parse::<std::net::SocketAddr>().is_err() {
            out.push(format!(
                "server.listen \"{}\" is not an address like 127.0.0.1:8080",
                self.server.listen
            ));
        }
        out
    }
}

const SAVED_HEADER: &str = "\
# Garrix config, saved by the settings page (/settings).
# Hand edits are fine too: Garrix reloads this file when it changes. The version
# before the last save is kept next to it as garrix.toml.bak.
# Every option is explained in garrix.example.toml.

";

impl Config {
    /// The file the settings page writes. Comments from a hand-written file are not kept
    /// (the previous file is backed up instead).
    pub fn to_toml(&self) -> Result<String, String> {
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        Ok(format!("{SAVED_HEADER}{body}"))
    }

    /// Validate, back up the current file to `.bak`, then replace it atomically.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let err = |message: String| ConfigError {
            path: path.to_path_buf(),
            message,
        };
        let problems = self.problems();
        if !problems.is_empty() {
            return Err(err(problems.join("; ")));
        }
        let text = self.to_toml().map_err(err)?;
        // what gets written must load back as exactly this config
        let back = Config::parse(&text, path)?;
        if &back != self {
            return Err(err(
                "internal error: saved config would not load back the same".into(),
            ));
        }
        if path.exists() {
            let mut bak = path.as_os_str().to_owned();
            bak.push(".bak");
            std::fs::copy(path, PathBuf::from(bak)).map_err(|e| err(format!("backup: {e}")))?;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| err(e.to_string()))?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, text).map_err(|e| err(format!("can't write: {e}")))?;
        std::fs::rename(&tmp, path).map_err(|e| err(format!("can't replace: {e}")))?;
        Ok(())
    }
}

/// A first config for a fresh install: the example's panels, sports and news, with this
/// machine as the only server, so the wall works before anything else is set up.
pub fn starter(example: &Config, hostname: &str, listen: &str, receive_journals: bool) -> Config {
    let mut c = example.clone();
    c.server.listen = listen.to_string();
    c.hosts = vec![Host {
        name: hostname.to_string(),
        address: Some("127.0.0.1".into()),
        metrics: MetricsVia::Local,
        ssh_user: None,
        ssh_port: None,
        ping: true,
        tcp: Vec::new(),
        http: Vec::new(),
        outpost: false,
    }];
    c.errors.journals = if receive_journals {
        vec!["local".into(), "remote".into()]
    } else {
        vec!["local".into()]
    };
    c.errors.db = None;
    c.checkins.clear();
    c
}

/// This machine's short name, for the starter config.
pub fn this_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().split('.').next().unwrap_or("").to_lowercase())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this-machine".into())
}

/// `--config`, then `$GARRIX_CONFIG`, then `~/.config/garrix/garrix.toml`.
pub fn resolve_path(cli: Option<&Path>, env: Option<&str>, config_dir: Option<PathBuf>) -> PathBuf {
    if let Some(p) = cli {
        return p.to_path_buf();
    }
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        return PathBuf::from(e);
    }
    config_dir
        .unwrap_or_else(|| PathBuf::from("."))
        .join("garrix")
        .join("garrix.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(t: &str) -> Result<Config, ConfigError> {
        Config::parse(t, Path::new("test.toml"))
    }

    #[test]
    fn empty_file_is_default() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn hosts_parse_with_defaults() {
        let c = parse(
            r#"
            [[host]]
            name = "desk"
            metrics = "local"

            [[host]]
            name = "rhel"
            address = "192.168.1.20"
            ssh_user = "you"
            tcp = [22, 443]
            http = ["https://rhel.lan/"]
            "#,
        )
        .unwrap();
        assert_eq!(c.hosts.len(), 2);
        assert_eq!(c.hosts[0].metrics, MetricsVia::Local);
        assert!(c.hosts[0].ping);
        assert_eq!(c.hosts[0].address(), "desk");
        assert_eq!(c.hosts[1].metrics, MetricsVia::Ssh);
        assert_eq!(c.hosts[1].address(), "192.168.1.20");
        assert_eq!(c.hosts[1].tcp, vec![22, 443]);
    }

    #[test]
    fn unknown_key_is_an_error() {
        let e = parse("[server]\nlisten = \"127.0.0.1:1\"\nlisen = 3\n").unwrap_err();
        assert!(e.message.contains("lisen"), "{}", e.message);
    }

    #[test]
    fn problems_found() {
        let e = parse(
            r#"
            [display]
            panels = ["servers", "weather"]
            [[host]]
            name = "a"
            http = ["rhel.lan"]
            [[host]]
            name = "a"
            "#,
        )
        .unwrap_err();
        assert!(e.message.contains("unknown panel \"weather\""));
        assert!(e.message.contains("listed twice"));
        assert!(e.message.contains("must start with http"));
    }

    #[test]
    fn default_down_detection_is_under_90_seconds() {
        // the plan's promise: a downed host turns red within 90 s
        let i = Intervals::default();
        let check_timeout = 5;
        assert!(i.checks_seconds * u64::from(i.down_after) + check_timeout <= 90);
    }

    #[test]
    fn errors_and_checkins() {
        let c = parse(
            "[errors]\njournals = [\"local\", \"remote\"]\n[[checkin]]\nname = \"nightly-backup\"\nevery_hours = 24\nhost = \"nas\"\n",
        )
        .unwrap();
        assert_eq!(c.errors.journals, vec!["local", "remote"]);
        assert_eq!(c.errors.retention_days, 30);
        assert_eq!(c.checkins[0].grace_minutes, 60);
        let e = parse(
            "[errors]\njournals = [\"cloud\"]\n[[checkin]]\nname = \"a b\"\nevery_hours = 0\n",
        )
        .unwrap_err();
        assert!(e.message.contains("unknown journal \"cloud\""));
        assert!(e.message.contains("names may use only"));
        assert!(e.message.contains("every_hours must be above 0"));
    }

    #[test]
    fn checkin_unit_rules() {
        let hosts = "[[host]]\nname = \"rhel\"\noutpost = true\n[[host]]\nname = \"nas\"\n";
        let job = |unit: &str, host: &str| {
            format!("{hosts}[[checkin]]\nname = \"b\"\nevery_hours = 24\nunit = \"{unit}\"\n{host}")
        };
        let e = parse(&job("-x", "host = \"rhel\"\n")).unwrap_err();
        assert!(
            e.message
                .contains("check-in \"b\": unit \"-x\" is not a valid unit name"),
            "{}",
            e.message
        );
        let e = parse(&job("backup", "host = \"nas\"\n")).unwrap_err();
        assert!(
            e.message
                .contains("check-in \"b\": unit needs host = a [[host]] with outpost = true"),
            "{}",
            e.message
        );
        let e = parse(&job("backup", "")).unwrap_err();
        assert!(e.message.contains("outpost = true"), "{}", e.message);
        let e = parse(&job("backup", "host = \"ghost\"\n")).unwrap_err();
        assert!(e.message.contains("outpost = true"), "{}", e.message);
        let c = parse(&job("backup", "host = \"rhel\"\n")).unwrap();
        assert!(c.problems().is_empty());
        assert_eq!(c.checkins[0].unit.as_deref(), Some("backup"));
        assert!(c.hosts[0].outpost && !c.hosts[1].outpost);
        assert_eq!(
            c.caretaker.outpost_key,
            PathBuf::from("/var/lib/garrix/caretaker_key")
        );
        // new fields survive the settings page's save
        let back = Config::parse(&c.to_toml().unwrap(), Path::new("t")).unwrap();
        assert_eq!(back, c);
        assert!(parse("[caretaker]\noutpost_key = \"/k\"\n").is_ok());
        assert!(parse("[caretaker]\nkey = \"/k\"\n").is_err());
    }

    #[test]
    fn fixes_defaults_off() {
        assert!(
            !parse("[caretaker]\nenabled = true\n")
                .unwrap()
                .caretaker
                .fixes
        );
        assert!(
            parse("[caretaker]\nfixes = true\n")
                .unwrap()
                .caretaker
                .fixes
        );
    }

    #[test]
    fn caretaker_defaults_and_problems() {
        let c = parse("").unwrap().caretaker;
        assert!(!c.enabled);
        assert_eq!(c.model_url, "http://127.0.0.1:8081");
        assert_eq!((c.max_steps, c.max_minutes), (8, 5));
        assert_eq!(c.daily_recap, "08:00");
        let problems = |c: Caretaker| {
            Config {
                caretaker: c,
                ..Config::default()
            }
            .problems()
        };
        let base = Caretaker::default;
        assert_eq!(
            problems(Caretaker {
                max_steps: 0,
                ..base()
            }),
            vec!["caretaker.max_steps must be between 1 and 20"]
        );
        assert_eq!(
            problems(Caretaker {
                max_steps: 21,
                ..base()
            }),
            vec!["caretaker.max_steps must be between 1 and 20"]
        );
        assert_eq!(
            problems(Caretaker {
                max_minutes: 31,
                ..base()
            }),
            vec!["caretaker.max_minutes must be between 1 and 30"]
        );
        assert_eq!(
            problems(Caretaker {
                max_minutes: 0,
                ..base()
            }),
            vec!["caretaker.max_minutes must be between 1 and 30"]
        );
        assert_eq!(
            problems(Caretaker {
                model_url: "ftp://x".into(),
                ..base()
            }),
            vec!["caretaker.model_url must start with http:// or https://"]
        );
        for bad in ["8:00", "24:00", "08:60", "08-00", "0a:00", ""] {
            assert_eq!(
                problems(Caretaker {
                    daily_recap: bad.into(),
                    ..base()
                }),
                vec![r#"caretaker.daily_recap must be HH:MM (24-hour), like "08:00""#],
                "{bad:?}"
            );
        }
        for good in ["00:00", "23:59", "08:00"] {
            let c = Caretaker {
                daily_recap: good.into(),
                ..base()
            };
            assert!(problems(c.clone()).is_empty(), "{good}");
        }
        assert_eq!(
            Caretaker {
                daily_recap: "23:59".into(),
                ..base()
            }
            .daily_recap_hm(),
            Some((23, 59))
        );
        assert!(
            problems(Caretaker {
                max_steps: 20,
                max_minutes: 30,
                model_url: "https://m".into(),
                ..base()
            })
            .is_empty()
        );
        let example =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../garrix.example.toml");
        let ex = Config::load(&example).unwrap();
        assert!(ex.problems().is_empty());
        assert_eq!(ex.caretaker, Caretaker::default());
        // the new keys load and survive the settings page's save
        let c = parse(
            "[caretaker]\nenabled = true\nmodel_url = \"http://pi:8081\"\nmax_steps = 3\nmax_minutes = 2\ndaily_recap = \"21:30\"\n",
        )
        .unwrap();
        assert!(c.caretaker.enabled);
        assert_eq!(c.caretaker.daily_recap, "21:30");
        assert_eq!(c.caretaker.model_url, "http://pi:8081");
        let back = Config::parse(&c.to_toml().unwrap(), Path::new("t")).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn sports_teams() {
        let c = parse(
            r#"
            [[sports.team]]
            name = "Cleveland Browns"
            provider = "espn"
            id = "cle"
            leagues = ["football/nfl"]
            [[sports.team]]
            name = "Team Spirit"
            provider = "pandascore"
            id = "team-spirit"
            "#,
        )
        .unwrap();
        assert_eq!(c.sports.teams.len(), 2);
        assert_eq!(c.sports.teams[1].provider, SportsProvider::Pandascore);
        assert_eq!(c.sports.poll_minutes, 60);
        let e = parse(
            "[sports]\nlive_seconds = 1\n[[sports.team]]\nname = \"x\"\nprovider = \"espn\"\nid = \"cle\"\nleagues = [\"nfl\"]\n",
        )
        .unwrap_err();
        assert!(
            e.message.contains("should look like football/nfl"),
            "{}",
            e.message
        );
        assert!(e.message.contains("be kind"));
        let e = parse("[[sports.team]]\nname = \"x\"\nprovider = \"espn\"\nid = \"cle\"\n")
            .unwrap_err();
        assert!(e.message.contains("need leagues"));
    }

    #[test]
    fn save_round_trips_backs_up_and_refuses_bad_configs() {
        let dir = std::env::temp_dir().join(format!("garrix-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("garrix.toml");
        let example =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../garrix.example.toml");
        let mut cfg = Config::load(&example).unwrap();
        cfg.display.scale = 1.2;
        cfg.save(&p).unwrap();
        assert_eq!(
            Config::load(&p).unwrap(),
            cfg,
            "saved file loads back the same"
        );
        assert!(
            !dir.join("garrix.toml.bak").exists(),
            "nothing to back up the first time"
        );
        cfg.display.title = "Wall".into();
        cfg.save(&p).unwrap();
        let bak = Config::load(&dir.join("garrix.toml.bak")).unwrap();
        assert_eq!(bak.display.title, "Homelab", "previous version kept");
        let before = std::fs::read_to_string(&p).unwrap();
        cfg.display.servers_width = 5;
        assert!(cfg.save(&p).unwrap_err().message.contains("servers_width"));
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            before,
            "a bad config never touches the file"
        );
        assert!(before.starts_with("# Garrix config, saved by the settings page"));
    }

    #[test]
    fn starter_config_is_this_machine_plus_the_examples() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../garrix.example.toml");
        let ex = Config::load(&example).unwrap();
        let s = starter(&ex, "wallpi", "0.0.0.0:8080", true);
        assert_eq!(s.hosts.len(), 1);
        assert_eq!(
            (s.hosts[0].name.as_str(), s.hosts[0].metrics),
            ("wallpi", MetricsVia::Local)
        );
        assert_eq!(s.server.listen, "0.0.0.0:8080");
        assert_eq!(s.errors.journals, vec!["local", "remote"]);
        assert_eq!(
            s.sports.teams, ex.sports.teams,
            "keeps the example's teams and feeds"
        );
        assert!(!s.news.feeds.is_empty());
        assert!(s.problems().is_empty(), "{:?}", s.problems());
        assert!(!this_hostname().is_empty());
    }

    #[test]
    fn deadman_and_backup() {
        let c = parse(
            "[deadman]\nurl = \"https://hc-ping.com/abc\"\n[backup]\ndir = \"/mnt/nas/garrix\"\n",
        )
        .unwrap();
        assert_eq!(c.deadman.every_seconds, 60);
        assert_eq!(c.backup.keep, 7);
        assert!(c.display.pixel_shift);
        let e = parse("[deadman]\nurl = \"hc-ping.com\"\nevery_seconds = 5\n[backup]\nkeep = 0\n")
            .unwrap_err();
        assert!(e.message.contains("deadman.url"), "{}", e.message);
        assert!(e.message.contains("every_seconds"));
        assert!(e.message.contains("backup.keep"));
    }

    #[test]
    fn news_feeds() {
        let c = parse("[[news.feed]]\nname = \"CISA\"\nurl = \"https://www.cisa.gov/x.xml\"\ntopic = \"security\"\ninclude = [\"Known Exploited\"]\n").unwrap();
        assert_eq!(c.news.feeds[0].topic, Topic::Security);
        assert_eq!(c.news.per_feed, 6);
        let e = parse("[news]\nrotate_seconds = 1\n[[news.feed]]\nname = \"x\"\nurl = \"ftp://x\"\n[[news.feed]]\nname = \"x\"\nurl = \"https://x\"\n").unwrap_err();
        assert!(e.message.contains("rotate_seconds"), "{}", e.message);
        assert!(e.message.contains("must start with http"));
        assert!(e.message.contains("listed twice"));
        assert!(
            parse("[[news.feed]]\nname = \"x\"\nurl = \"https://x\"\ntopic = \"sports\"\n")
                .is_err()
        );
    }

    #[test]
    fn github_repos() {
        let c = parse("[[github.repo]]\nname = \"me/garrix\"\n[[github.repo]]\nname = \"me/labdeck\"\nbranch = \"dev\"\n").unwrap();
        assert_eq!(c.github.repos[1].branch.as_deref(), Some("dev"));
        assert_eq!(c.github.poll_seconds, 120);
        let e = parse("[github]\npoll_seconds = 5\n[[github.repo]]\nname = \"garrix\"\n[[github.repo]]\nname = \"me/x\"\nbranch = \"a b\"\n").unwrap_err();
        assert!(
            e.message.contains("should look like owner/name"),
            "{}",
            e.message
        );
        assert!(e.message.contains("isn't a branch name"));
        assert!(e.message.contains("at least 60"));
    }

    #[test]
    fn default_panels_leave_out_the_caretaker() {
        let d = Display::default();
        assert!(!d.panels.iter().any(|p| p == "caretaker"));
        assert!(PANELS.contains(&"caretaker"));
        assert!(parse("[display]\npanels = [\"servers\", \"caretaker\"]\n").is_ok());
    }

    #[test]
    fn display_options() {
        let c = parse("[display]\nscale = 1.25\nclock = \"24h\"\nservers_width = 55\n").unwrap();
        assert_eq!(c.display.clock, ClockFormat::H24);
        assert_eq!(c.display.scale, 1.25);
        let e =
            parse("[display]\nscale = 3.0\nservers_width = 95\npanels = [\"news\", \"news\"]\n")
                .unwrap_err();
        assert!(e.message.contains("display.scale"), "{}", e.message);
        assert!(e.message.contains("servers_width"));
        assert!(e.message.contains("listed twice"));
        assert!(parse("[display]\nclock = \"13h\"\n").is_err());
    }

    #[test]
    fn bad_listen_address() {
        assert!(parse("[server]\nlisten = \"pi:80\"\n").is_err());
    }

    #[test]
    fn missing_file_is_default() {
        let p = std::env::temp_dir().join("garrix-definitely-missing.toml");
        assert_eq!(Config::load(&p).unwrap(), Config::default());
    }

    #[test]
    fn resolve_order() {
        let home = Some(PathBuf::from("/h/.config"));
        assert_eq!(
            resolve_path(Some(Path::new("/x.toml")), Some("/e.toml"), home.clone()),
            PathBuf::from("/x.toml")
        );
        assert_eq!(
            resolve_path(None, Some("/e.toml"), home.clone()),
            PathBuf::from("/e.toml")
        );
        assert_eq!(
            resolve_path(None, Some(""), home),
            PathBuf::from("/h/.config/garrix/garrix.toml")
        );
    }

    #[test]
    fn example_configs_parse() {
        for f in ["garrix.example.toml", "garrix.dev.toml"] {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(f);
            Config::load(&p).unwrap_or_else(|e| panic!("{e}"));
            assert!(p.exists(), "{f} missing");
        }
    }
}
