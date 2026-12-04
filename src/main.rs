use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use std::sync::Arc;

mod adapters;
mod catalog;
mod config;
mod model;
mod state_cache;
mod tui;

#[derive(Parser, Debug)]
#[command(
    name = "ai-token-dashboard",
    about = "TUI dashboard for AI CLI token usage"
)]
struct Cli {
    /// Path to config file (default: ~/.config/ai-token-dashboard/config.toml)
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Collect once, print table to stdout, and exit
    #[arg(long)]
    once: bool,

    /// Print current OpenCode model prices and Go usage caps, then exit
    #[arg(long)]
    models: bool,

    /// Print table on each refresh cycle without launching TUI
    #[arg(long)]
    no_tui: bool,

    /// Disable remote desktop collection over SSH
    #[arg(long)]
    no_remote: bool,

    /// Log level (error, warn, info, debug, trace)
    #[arg(long, default_value = "warn")]
    log_level: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_writer(move || -> Box<dyn std::io::Write> {
            if cli.once || cli.no_tui || cli.models {
                Box::new(std::io::stderr())
            } else {
                Box::new(std::io::sink())
            }
        })
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| cli.log_level.parse().unwrap_or_default()),
        )
        .init();

    if cli.models {
        let models = catalog::fetch_model_catalog().await?;
        print!("{}", catalog::render_model_catalog(&models));
        return Ok(());
    }

    let mut config = config::load(cli.config.as_deref())?;
    if cli.no_remote {
        config
            .apps
            .entry("desktop".to_string())
            .or_default()
            .enabled = false;
    }
    let registry = Arc::new(adapters::Registry::new());

    if cli.once {
        let (infos, eur_rate) = tokio::join!(
            registry.collect_all(&config, vec![], None),
            adapters::exchange_rate::eur_per_usd()
        );
        tui::ui::render_once_stdout(&infos, eur_rate);
        return Ok(());
    }

    if cli.no_tui {
        loop {
            let (infos, eur_rate) = tokio::join!(
                registry.collect_all(&config, vec![], None),
                adapters::exchange_rate::eur_per_usd()
            );
            tui::ui::render_once_stdout(&infos, eur_rate);
            println!();
            tokio::time::sleep(std::time::Duration::from_secs(config.refresh_seconds)).await;
        }
    }

    tui::run(config, registry).await
}
