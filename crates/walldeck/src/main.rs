// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::Context;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use walldeck::server::{App, router};
use walldeck_core::config::{self, Config};
use walldeck_core::{demo, hub};

const EXAMPLE: &str = include_str!("../../../walldeck.example.toml");

#[derive(Parser)]
#[command(
    version,
    about = "The homelab's wall TV: servers, errors, GitHub, sports and news"
)]
struct Cli {
    /// Config file [default: $WALLDECK_CONFIG, then ~/.config/walldeck/walldeck.toml]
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
        /// Serve the page from this folder (e.g. crates/walldeck/web) so edits show on reload.
        #[arg(long)]
        web_dir: Option<PathBuf>,
    },
    /// Check the config file and list any mistakes.
    CheckConfig,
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
}

#[derive(clap::Args)]
struct Remote {
    /// walldeck to talk to [default: $WALLDECK_URL, then http://127.0.0.1:8080]
    #[arg(long)]
    url: Option<String>,
    /// Token for writes [default: $WALLDECK_TOKEN]
    #[arg(long)]
    token: Option<String>,
}

impl Remote {
    fn client(self) -> walldeck::client::Client {
        let url = self
            .url
            .or_else(|| std::env::var("WALLDECK_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let token = self.token.or_else(|| std::env::var("WALLDECK_TOKEN").ok());
        walldeck::client::Client::new(url, token)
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
        .join("walldeck")
        .join("errors.db")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "walldeck=info,walldeck_core=info".into()),
        )
        .init();
    let cli = Cli::parse();
    let path = config::resolve_path(
        cli.config.as_deref(),
        std::env::var("WALLDECK_CONFIG").ok().as_deref(),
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
                let example = Config::parse(EXAMPLE, std::path::Path::new("walldeck.example.toml"))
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
            print!("{}", walldeck::client::table(&groups));
            Ok(())
        }
        Cmd::Ack { id, remote } => remote.client().action(id, "ack").await,
        Cmd::Mute { id, remote } => remote.client().action(id, "mute").await,
        Cmd::Unmute { id, remote } => remote.client().action(id, "unmute").await,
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
                let store = walldeck_core::errors::store::Store::open(&db)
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
            let token = std::env::var("WALLDECK_TOKEN")
                .ok()
                .filter(|t| !t.is_empty());
            if token.is_none() {
                tracing::info!("WALLDECK_TOKEN not set: writes accepted from this machine only");
            }
            if let Some(sc) = scenario {
                tracing::info!("demo data: {sc:?}");
                tokio::spawn(demo::run(hub.clone(), sc));
            } else {
                tracing::info!("config {}", path.display());
                tokio::spawn(walldeck_core::collect::run(hub.clone(), path));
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
