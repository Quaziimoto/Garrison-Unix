// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::Context;
use clap::{Parser, Subcommand};
use garrix::server::{App, router};
use garrix_core::config::{self, Config};
use garrix_core::outpost::protocol::{self, Response};
use garrix_core::state::now_unix;
use garrix_core::{demo, hub};
use std::path::PathBuf;

const EXAMPLE: &str = include_str!("../../../garrix.example.toml");

#[derive(Parser)]
#[command(
    version,
    about = "The homelab's wall TV: servers, errors, GitHub, sports and news"
)]
struct Cli {
    /// Config file [default: $GARRIX_CONFIG, then ~/.config/garrix/garrix.toml]
    #[arg(long, short, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the collectors and serve the API and TV page.
    Serve {
        /// Made-up hosts instead of real checks: mixed (default), calm or many.
        #[arg(long, num_args = 0..=1, default_missing_value = "mixed", value_name = "SCENARIO")]
        demo: Option<demo::Scenario>,
        /// Override server.listen, e.g. 0.0.0.0:8080.
        #[arg(long)]
        listen: Option<String>,
        /// Serve the page from this folder (e.g. crates/garrix/web) so edits show on reload.
        #[arg(long)]
        web_dir: Option<PathBuf>,
    },
    /// Check the config file and list any mistakes.
    CheckConfig,
    /// Turn the caretaker on in the config (fixes stay as they are).
    CaretakerOn,
    /// Write a config: the commented example, or with --starter one for this machine.
    Init {
        #[arg(long)]
        force: bool,
        /// This machine as the only server, plus the example's sports and news.
        #[arg(long)]
        starter: bool,
        /// With --starter: the address to listen on.
        #[arg(long, default_value = "127.0.0.1:8080")]
        listen: String,
        /// With --starter: also read journals other machines send (on the Pi).
        #[arg(long)]
        receive_journals: bool,
    },
    /// List error groups: the ones on the wall, or with --all everything stored.
    Errors {
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        remote: Remote,
    },
    /// Acknowledge an error group: it leaves the wall.
    Ack {
        id: i64,
        #[command(flatten)]
        remote: Remote,
    },
    /// Never show an error group again (it is still counted).
    Mute {
        id: i64,
        #[command(flatten)]
        remote: Remote,
    },
    /// Show a muted group again.
    Unmute {
        id: i64,
        #[command(flatten)]
        remote: Remote,
    },
    /// List the caretaker's incidents of the last few days.
    Incidents {
        /// How many days back (1 to 90).
        #[arg(long, default_value_t = 7)]
        days: u64,
        #[command(flatten)]
        remote: Remote,
    },
    /// Show recaps: the last 5 closed incidents, one incident by ID, or with --day the daily summary.
    Recap {
        /// Show this incident's recap and every tool call it made.
        id: Option<i64>,
        /// Show the last 24 hours and what waits on you.
        #[arg(long, conflicts_with = "id")]
        day: bool,
        #[command(flatten)]
        remote: Remote,
    },
    /// Mark a closed incident as dealt with: it leaves the wall.
    IncidentDone {
        id: i64,
        #[command(flatten)]
        remote: Remote,
    },
    /// Ask the caretaker about the homelab; with fixes on, it can apply them.
    Ask {
        /// The question; the words are joined with spaces.
        #[arg(required = true)]
        question: Vec<String>,
        #[command(flatten)]
        remote: Remote,
    },
    /// Answer one outpost request: JSON on stdin, one JSON line on stdout. Run by the
    /// caretaker's ssh key on each machine, not by hand.
    #[command(hide = true)]
    Outpost,
    /// Send one request to a machine's outpost, to try it by hand.
    OutpostCall {
        /// The [[host]] to ask (one with outpost = true).
        host: String,
        /// The tool, e.g. overview, unit_status, logs.
        tool: String,
        /// The tool's arguments as JSON, e.g. '{"unit":"nginx"}'.
        args: Option<String>,
    },
    /// Run the caretaker's evaluation set against the local model, fixes on.
    Eval {
        /// Run only the scenario with this name.
        #[arg(long)]
        only: Option<String>,
        /// The model to test [default: caretaker.model_url from the config]
        #[arg(long)]
        model_url: Option<String>,
    },
}

// Its own root-only directory: /etc/garrix is writable by the garrix service user.
const OUTPOST_POLICY: &str = "/etc/garrix-outpost/outpost.toml";
const OUTPOST_LEDGER: &str = "/var/lib/garrix-outpost/ledger.json";
/// How long `garrix outpost` waits for its request (the error text says 10 s).
const OUTPOST_STDIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The env override when set and not root; root always gets the built-in path.
fn override_path(env: Option<std::ffi::OsString>, default: &str, euid: u32) -> PathBuf {
    match env {
        Some(p) if euid != 0 => PathBuf::from(p),
        _ => PathBuf::from(default),
    }
}

/// `garrix outpost`: one request on stdin, exactly one JSON line on stdout, exit 0.
/// The answer, refusal or error is in the JSON.
async fn outpost() {
    use garrix_core::outpost::{exec::SystemExec, fix, policy};
    use std::io::{Read, Write};
    // the env overrides are for tests; as root (under sudo) only the built-in paths count
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let path = |var: &str, default: &str| override_path(std::env::var_os(var), default, euid);
    // one byte over the limit is enough for parse_request to refuse it as too large
    let limit = protocol::MAX_REQUEST_BYTES as u64 + 1;
    // read on a thread of its own, so a caller that never sends (or never closes
    // stdin) still gets an answer; that thread is not waited for
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = std::io::stdin().lock().take(limit).read_to_end(&mut bytes);
        let _ = tx.send(read.map(|_| bytes));
    });
    let mut bytes = Vec::new();
    let resp = match tokio::time::timeout(OUTPOST_STDIN_DEADLINE, rx).await {
        Err(_) => Response::error("no request within 10 s"),
        Ok(Err(_)) => Response::error("could not read the request"),
        Ok(Ok(Err(e))) => Response::error(format!("could not read the request: {e}")),
        Ok(Ok(Ok(b))) => {
            bytes = b;
            let policy = policy::load(&path("GARRIX_OUTPOST_POLICY", OUTPOST_POLICY));
            let ledger = path("GARRIX_OUTPOST_LEDGER", OUTPOST_LEDGER);
            let body = bytes.clone();
            // a panic still gets an answer
            tokio::spawn(async move {
                fix::handle(&body, &policy, &ledger, &SystemExec, now_unix()).await
            })
            .await
            .unwrap_or_else(|_| Response::error("the outpost failed unexpectedly"))
        }
    };
    let line = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"version":"","ok":false,"error":"could not encode the answer"}"#.into()
    });
    let mut out = std::io::stdout().lock();
    // the caller may be gone; nothing to do about it
    let _ = writeln!(out, "{line}").and_then(|_| out.flush());
    drop(out);
    outpost_log(&bytes, &resp);
}

/// One journal line per request; a failure to log is ignored.
fn outpost_log(bytes: &[u8], resp: &Response) {
    use std::process::Stdio;
    let _ = std::process::Command::new("logger")
        .args(["-t", "garrix-outpost", "-p", "auth.notice"])
        .arg(outpost_log_line(bytes, resp))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The journal line: `<tool> [<unit>] <ok|refused:kind|error> [done=<bool>]`, e.g.
/// `restart_unit nginx.service ok done=true`; a fix names the unit it acted on. Only a
/// known tool name and a unit name that passed validation are logged, never raw
/// request text.
fn outpost_log_line(bytes: &[u8], resp: &Response) -> String {
    use garrix_core::outpost::protocol::Request;
    let req = protocol::parse_request(bytes).ok();
    let tool = req.as_ref().map_or("invalid", Request::name);
    let unit = match &req {
        Some(
            Request::RestartUnit { unit }
            | Request::StartJob { unit }
            | Request::UnitStatus { unit }
            | Request::Logs {
                unit: Some(unit), ..
            },
        ) => Some(unit.as_str()),
        _ => None,
    };
    // a fix reports the unit systemd resolved the name to; log that one, if it is a
    // plain unit name (it went into argv, so it always should be)
    let resolved = resp
        .data
        .as_ref()
        .and_then(|d| d["unit"].as_str())
        .filter(|u| protocol::unit_name(u).is_ok_and(|n| n == *u));
    let unit = match &req {
        Some(Request::RestartUnit { .. } | Request::StartJob { .. }) => resolved.or(unit),
        _ => unit,
    };
    let outcome = match (&resp.refused, &resp.error) {
        _ if resp.ok => "ok".to_string(),
        (Some(r), _) => {
            let kind = serde_json::to_value(r)
                .ok()
                .and_then(|v| v["kind"].as_str().map(str::to_string))
                .unwrap_or_default();
            format!("refused:{kind}")
        }
        _ => "error".to_string(),
    };
    let mut line = tool.to_string();
    if let Some(unit) = unit {
        line.push(' ');
        line.push_str(unit);
    }
    line.push(' ');
    line.push_str(&outcome);
    if req.as_ref().is_some_and(Request::is_fix)
        && let Some(done) = resp.data.as_ref().and_then(|d| d["done"].as_bool())
    {
        line.push_str(&format!(" done={done}"));
    }
    line
}

/// `garrix outpost-call`: check the request here, then send it over ssh.
async fn outpost_call(
    path: &std::path::Path,
    host: &str,
    tool: String,
    args: Option<String>,
) -> anyhow::Result<()> {
    let cfg = Config::load(path).map_err(anyhow::Error::from)?;
    let Some(h) = cfg.hosts.iter().find(|h| h.name == host) else {
        let known: Vec<&str> = cfg
            .hosts
            .iter()
            .filter(|h| h.outpost)
            .map(|h| h.name.as_str())
            .collect();
        let known = if known.is_empty() {
            "none".to_string()
        } else {
            known.join(", ")
        };
        anyhow::bail!(
            "no [[host]] called \"{host}\" in {} (hosts with outpost = true: {known})",
            path.display()
        );
    };
    let mut body = serde_json::Map::new();
    body.insert("tool".into(), tool.into());
    // no args given: no "args" key at all
    if let Some(a) = args {
        let v: serde_json::Value =
            serde_json::from_str(&a).with_context(|| format!("args {a:?} are not JSON"))?;
        body.insert("args".into(), v);
    }
    let bytes = serde_json::to_vec(&body)?;
    let req = protocol::parse_request(&bytes).map_err(|r| anyhow::anyhow!("{r}"))?;
    let resp = garrix_core::outpost::client::call(h, &cfg, &req)
        .await
        .map_err(|e| anyhow::anyhow!("{host}: {e}"))?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

/// `garrix eval`: one line per scenario, then the count. Exits 1 unless all pass.
async fn run_eval(
    path: &std::path::Path,
    only: Option<String>,
    model_url: Option<String>,
) -> anyhow::Result<()> {
    use garrix_core::caretaker::eval;
    let cfg = Config::load(path).map_err(anyhow::Error::from)?;
    let url = model_url.unwrap_or_else(|| cfg.caretaker.model_url.clone());
    let mut scenarios = eval::builtin();
    if let Some(name) = &only {
        let names: Vec<String> = scenarios.iter().map(|s| s.name.clone()).collect();
        scenarios.retain(|s| &s.name == name);
        if scenarios.is_empty() {
            anyhow::bail!(
                "no scenario called \"{name}\"; scenarios: {}",
                names.join(", ")
            );
        }
    }
    let model = garrix_core::caretaker::model::LlamaModel::new(&url);
    let (steps, minutes) = (cfg.caretaker.max_steps, cfg.caretaker.max_minutes);
    let total = scenarios.len();
    let mut passed = 0;
    for s in &scenarios {
        let v = eval::run(&model, s, steps, minutes).await;
        println!("{}", eval::line(&v));
        passed += usize::from(v.pass);
    }
    println!("{passed}/{total} passed");
    if passed < total {
        std::process::exit(1);
    }
    Ok(())
}

#[derive(clap::Args)]
struct Remote {
    /// Garrix to talk to [default: $GARRIX_URL, then http://127.0.0.1:8080]
    #[arg(long)]
    url: Option<String>,
    /// Token for writes [default: $GARRIX_TOKEN]
    #[arg(long)]
    token: Option<String>,
}

impl Remote {
    fn client(self) -> garrix::client::Client {
        let url = self
            .url
            .or_else(|| std::env::var("GARRIX_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let token = self.token.or_else(|| std::env::var("GARRIX_TOKEN").ok());
        garrix::client::Client::new(url, token)
    }
}

/// Where the error database lives: config, then systemd's StateDirectory, then ~/.local/share.
fn db_path(cfg: &Config) -> PathBuf {
    if let Some(p) = &cfg.errors.db {
        return p.clone();
    }
    if let Some(d) = std::env::var_os("STATE_DIRECTORY") {
        // systemd may pass several, colon-separated
        let first = d
            .to_string_lossy()
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        if !first.is_empty() {
            return PathBuf::from(first).join("errors.db");
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("garrix")
        .join("errors.db")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Cmd::Outpost = cli.cmd {
        // before any logging setup: stdout carries exactly one JSON line
        outpost().await;
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "garrix=info,garrix_core=info".into()),
        )
        .init();
    let path = config::resolve_path(
        cli.config.as_deref(),
        std::env::var("GARRIX_CONFIG").ok().as_deref(),
        dirs::config_dir(),
    );
    match cli.cmd {
        Cmd::CheckConfig => match Config::load(&path) {
            Ok(c) => {
                println!("{}: OK, {} hosts", path.display(), c.hosts.len());
                Ok(())
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        Cmd::CaretakerOn => {
            let mut cfg = Config::load(&path).map_err(anyhow::Error::from)?;
            // already on: saving again would drop comments and rotate the user's .bak away
            if !cfg.caretaker.enabled {
                cfg.caretaker.enabled = true;
                cfg.save(&path).map_err(anyhow::Error::from)?;
            }
            let fixes = if cfg.caretaker.fixes { "on" } else { "off" };
            println!("caretaker on in {} (fixes are {fixes})", path.display());
            Ok(())
        }
        Cmd::Init {
            force,
            starter,
            listen,
            receive_journals,
        } => {
            if path.exists() && !force {
                anyhow::bail!("{} exists (use --force to overwrite)", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            if starter {
                let example = Config::parse(EXAMPLE, std::path::Path::new("garrix.example.toml"))
                    .map_err(anyhow::Error::from)?;
                let cfg = config::starter(
                    &example,
                    &config::this_hostname(),
                    &listen,
                    receive_journals,
                );
                cfg.save(&path).map_err(anyhow::Error::from)?;
            } else {
                std::fs::write(&path, EXAMPLE)?;
            }
            println!("wrote {}", path.display());
            Ok(())
        }
        Cmd::Errors { all, remote } => {
            let groups = remote.client().groups(all).await?;
            print!("{}", garrix::client::table(&groups));
            Ok(())
        }
        Cmd::Ack { id, remote } => remote.client().action(id, "ack").await,
        Cmd::Mute { id, remote } => remote.client().action(id, "mute").await,
        Cmd::Unmute { id, remote } => remote.client().action(id, "unmute").await,
        Cmd::Incidents { days, remote } => {
            let list = remote.client().incidents(days, 50).await?;
            print!("{}", garrix::client::incidents_table(&list, days));
            Ok(())
        }
        Cmd::Recap { id, day, remote } => {
            let c = remote.client();
            if day {
                let (text, waiting) = c.summary().await?;
                print!("{}", garrix::client::day_summary(&text, &waiting));
            } else if let Some(id) = id {
                let (inc, actions) = c.incident(id).await?;
                print!("{}", garrix::client::recap_detail(&inc, &actions));
            } else {
                let list = c.incidents(90, 50).await?;
                print!("{}", garrix::client::recaps(&list, 5));
            }
            Ok(())
        }
        Cmd::IncidentDone { id, remote } => {
            remote.client().incident_done(id).await?;
            println!("Incident {id} marked done.");
            Ok(())
        }
        Cmd::Ask { question, remote } => remote.client().ask(&question.join(" ")).await,
        Cmd::Outpost => unreachable!("answered before logging starts"),
        Cmd::OutpostCall { host, tool, args } => outpost_call(&path, &host, tool, args).await,
        Cmd::Eval { only, model_url } => run_eval(&path, only, model_url).await,
        Cmd::Serve {
            demo: scenario,
            listen,
            web_dir,
        } => {
            let cfg = Config::load(&path).map_err(anyhow::Error::from)?;
            let listen = listen.unwrap_or_else(|| cfg.server.listen.clone());
            let cfg = match scenario {
                Some(sc) => demo::config(cfg, sc),
                None => cfg,
            };
            let hub = if scenario.is_some() {
                hub::Hub::new(cfg, true)
            } else {
                let db = db_path(&cfg);
                tracing::info!("error store {}", db.display());
                let store = garrix_core::errors::store::Store::open(&db)
                    .with_context(|| format!("can't open {}", db.display()))?;
                let hub = hub::Hub::with_store(cfg, false, store);
                let logos = db
                    .parent()
                    .map(|d| d.join("logos"))
                    .unwrap_or_else(|| "logos".into());
                tracing::info!("team logos {}", logos.display());
                hub.set_logo_dir(logos);
                hub.set_config_path(path.clone());
                hub
            };
            let config_path = scenario.is_none().then(|| path.clone());
            let token = std::env::var("GARRIX_TOKEN").ok().filter(|t| !t.is_empty());
            if token.is_none() {
                tracing::info!("GARRIX_TOKEN not set: writes accepted from this machine only");
            }
            if let Some(sc) = scenario {
                tracing::info!("demo data: {sc:?}");
                tokio::spawn(demo::run(hub.clone(), sc));
            } else {
                tracing::info!("config {}", path.display());
                tokio::spawn(garrix_core::collect::run(hub.clone(), path));
            }
            let listener = tokio::net::TcpListener::bind(&listen)
                .await
                .with_context(|| format!("can't listen on {listen}"))?;
            tracing::info!("serving http://{listen}/tv/");
            axum::serve(
                listener,
                router(App {
                    hub,
                    web_dir,
                    token,
                    config_path,
                })
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use garrix_core::outpost::protocol::Refusal;

    #[test]
    fn override_path_ignores_env_as_root() {
        use std::ffi::OsString;
        let env = || Some(OsString::from("/tmp/x"));
        assert_eq!(override_path(env(), "/etc/d", 0), PathBuf::from("/etc/d"));
        assert_eq!(
            override_path(env(), "/etc/d", 1000),
            PathBuf::from("/tmp/x")
        );
        assert_eq!(override_path(None, "/etc/d", 0), PathBuf::from("/etc/d"));
        assert_eq!(override_path(None, "/etc/d", 1000), PathBuf::from("/etc/d"));
    }

    #[test]
    fn outpost_log_line_names_tool_unit_outcome_and_done() {
        let done = |d: bool| Response::data(serde_json::json!({ "done": d }));
        for (req, resp, want) in [
            (
                r#"{"tool":"restart_unit","args":{"unit":"nginx"}}"#,
                done(true),
                "restart_unit nginx.service ok done=true",
            ),
            (
                r#"{"tool":"start_job","args":{"unit":"backup"}}"#,
                done(false),
                "start_job backup.service ok done=false",
            ),
            (
                r#"{"tool":"restart_unit","args":{"unit":"sshd"}}"#,
                Response::refused(Refusal::Denied("x".into())),
                "restart_unit sshd.service refused:denied",
            ),
            (
                r#"{"tool":"vacuum_journal"}"#,
                done(true),
                "vacuum_journal ok done=true",
            ),
            (
                r#"{"tool":"unit_status","args":{"unit":"nginx"}}"#,
                Response::data(serde_json::json!({ "done": true })),
                "unit_status nginx.service ok",
            ),
            (
                r#"{"tool":"logs","args":{"unit":"nginx"}}"#,
                Response::error("boom"),
                "logs nginx.service error",
            ),
            (
                r#"{"tool":"logs"}"#,
                Response::data(serde_json::json!([])),
                "logs ok",
            ),
            (
                r#"{"tool":"restart_unit","args":{"unit":"a b; rm -rf /"}}"#,
                Response::refused(Refusal::BadRequest("x".into())),
                "invalid refused:bad_request",
            ),
        ] {
            assert_eq!(outpost_log_line(req.as_bytes(), &resp), want, "{req}");
        }
    }

    #[test]
    fn outpost_log_line_names_the_resolved_unit() {
        let resolved = |u: &str| Response::data(serde_json::json!({ "done": true, "unit": u }));
        for (req, resp, want) in [
            (
                r#"{"tool":"restart_unit","args":{"unit":"nginx"}}"#,
                resolved("nginx.service"),
                "restart_unit nginx.service ok done=true",
            ),
            (
                r#"{"tool":"start_job","args":{"unit":"web"}}"#,
                resolved("nginx.service"),
                "start_job nginx.service ok done=true",
            ),
            // only a fix's validated unit is trusted; anything else falls back to the request
            (
                r#"{"tool":"restart_unit","args":{"unit":"web"}}"#,
                resolved("a b; rm -rf /"),
                "restart_unit web.service ok done=true",
            ),
            (
                r#"{"tool":"unit_status","args":{"unit":"web"}}"#,
                resolved("nginx.service"),
                "unit_status web.service ok",
            ),
        ] {
            assert_eq!(outpost_log_line(req.as_bytes(), &resp), want, "{req}");
        }
    }
}
