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
        /// Made-up hosts instead of real checks, for working on the page anywhere.
        #[arg(long)]
        demo: bool,
        /// Override server.listen, e.g. 0.0.0.0:8080.
        #[arg(long)]
        listen: Option<String>,
        /// Serve the page from this folder (e.g. crates/walldeck/web) so edits show on reload.
        #[arg(long)]
        web_dir: Option<PathBuf>,
    },
    /// Check the config file and list any mistakes.
    CheckConfig,
    /// Write a commented example config.
    Init {
        #[arg(long)]
        force: bool,
    },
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
        Cmd::Init { force } => {
            if path.exists() && !force {
                anyhow::bail!("{} exists (use --force to overwrite)", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, EXAMPLE)?;
            println!("wrote {}", path.display());
            Ok(())
        }
        Cmd::Serve {
            demo: is_demo,
            listen,
            web_dir,
        } => {
            let cfg = Config::load(&path).map_err(anyhow::Error::from)?;
            let listen = listen.unwrap_or_else(|| cfg.server.listen.clone());
            let cfg = if is_demo { demo::config(cfg) } else { cfg };
            let hub = hub::Hub::new(cfg, is_demo);
            if is_demo {
                tokio::spawn(demo::run(hub.clone()));
            } else {
                tracing::info!("config {}", path.display());
                tokio::spawn(hub::run(hub.clone(), path));
            }
            let listener = tokio::net::TcpListener::bind(&listen)
                .await
                .with_context(|| format!("can't listen on {listen}"))?;
            tracing::info!("serving http://{listen}/tv/");
            axum::serve(listener, router(App { hub, web_dir }))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
            Ok(())
        }
    }
}
