// SPDX-License-Identifier: GPL-3.0-or-later
//! `walldeck.toml`: what to watch and how the wall looks.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PANELS: &[&str] = &["servers", "errors", "sports", "github", "news"];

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
    /// else ~/.local/share/walldeck/errors.db.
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
    /// Which machine the job runs on, for the wall. Default "walldeck".
    #[serde(default)]
    pub host: Option<String>,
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
}

impl Default for Display {
    fn default() -> Self {
        Display {
            panels: PANELS.iter().map(|s| s.to_string()).collect(),
            title: "Homelab".into(),
        }
    }
}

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
        if self.sports.live_seconds < 15 || self.sports.poll_minutes < 5 {
            out.push("sports: live_seconds must be at least 15 and poll_minutes at least 5 (be kind to free APIs)".into());
        }
        if self.intervals.checks_seconds == 0 || self.intervals.metrics_seconds == 0 {
            out.push("intervals must be at least 1 second".into());
        }
        if self.intervals.down_after == 0 {
            out.push("intervals.down_after must be at least 1".into());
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

/// `--config`, then `$WALLDECK_CONFIG`, then `~/.config/walldeck/walldeck.toml`.
pub fn resolve_path(cli: Option<&Path>, env: Option<&str>, config_dir: Option<PathBuf>) -> PathBuf {
    if let Some(p) = cli {
        return p.to_path_buf();
    }
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        return PathBuf::from(e);
    }
    config_dir
        .unwrap_or_else(|| PathBuf::from("."))
        .join("walldeck")
        .join("walldeck.toml")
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
    fn bad_listen_address() {
        assert!(parse("[server]\nlisten = \"pi:80\"\n").is_err());
    }

    #[test]
    fn missing_file_is_default() {
        let p = std::env::temp_dir().join("walldeck-definitely-missing.toml");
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
            PathBuf::from("/h/.config/walldeck/walldeck.toml")
        );
    }

    #[test]
    fn example_configs_parse() {
        for f in ["walldeck.example.toml", "walldeck.dev.toml"] {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(f);
            Config::load(&p).unwrap_or_else(|e| panic!("{e}"));
            assert!(p.exists(), "{f} missing");
        }
    }
}
