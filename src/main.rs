//! Open Gateway - CLI Application
//!
//! A simple and fast API gateway service with:
//! - Route configuration via TOML
//! - API key pool management
//! - Prometheus metrics
//! - TUI monitoring
//! - Master access token guard for gateway protection
//! - Hot reload support when config file changes

use clap::Parser;
use open_gateway::cli::{
    generate_sample_config_with_providers, start_monitor, validate_config, Cli, Commands,
    ConfigCommand,
};
use open_gateway::mcp::sandbox_js::{worker_main, WORKER_ARG};
use open_gateway::server::{run_servers, watch_config_file, watch_config_store, SharedLiveGateway};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;
use tracing::{error, info, warn, Level};
use tracing_subscriber::FmtSubscriber;

fn main() -> anyhow::Result<()> {
    // MCP code mode starts this program again as its JavaScript sandbox.
    if std::env::args_os().nth(1).as_deref() == Some(WORKER_ARG.as_ref()) {
        worker_main();
    }
    run_cli()
}

#[tokio::main]
async fn run_cli() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Start { config, watch } => start_server(&config, watch).await?,
        Commands::Monitor { config } => start_monitor(&config).await?,
        Commands::Validate { config } => validate_config(&config)?,
        Commands::HashPassword => {
            eprintln!("Enter PIN or password, then press Enter:");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let hash = open_gateway::auth::hash_password(line.trim_end_matches(['\r', '\n']))?;
            println!("{hash}");
        }
        Commands::Init { output, providers } => {
            generate_sample_config_with_providers(&output, &providers)?
        }
        Commands::Config { action } => match action {
            ConfigCommand::Import { path, actor } => {
                open_gateway::pg::secrets::run_config_import(&path, &actor).await?
            }
            ConfigCommand::Export {
                out,
                reveal_secrets,
            } => {
                open_gateway::pg::secrets::run_config_export(out.as_deref(), reveal_secrets).await?
            }
        },
        Commands::Pg { action } => match action {
            open_gateway::cli::PgCommands::CopySqlite {
                path,
                tables,
                dry_run,
            } => open_gateway::pg::ops_b::copy_sqlite(&path, &tables, dry_run).await?,
        },
    }

    Ok(())
}

/// Start the gateway server with optional hot reload
async fn start_server(config_path: &str, watch_config: bool) -> anyhow::Result<()> {
    // Setup logging
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    // Create a channel for shutdown signaling and a shared slot for zero-downtime hot-swap
    let (shutdown_tx, _) = watch::channel(false);
    let live_slot: SharedLiveGateway = Arc::new(RwLock::new(None));

    // OG_CONFIG_SOURCE=postgres: config comes from PostgreSQL, not the TOML file.
    let pg_config = open_gateway::pg::config_store::postgres_source_requested();
    if pg_config {
        let store = open_gateway::pg::config_store::init_from_env(config_path).await?;
        info!("Config source: postgres (file watcher disabled)");
        let live_slot_for_store = live_slot.clone();
        tokio::spawn(async move {
            watch_config_store(store, live_slot_for_store).await;
        });
    }
    let watch_config = watch_config && !pg_config;

    // Start config file watcher if enabled
    let config_path_owned = config_path.to_string();
    let shutdown_tx_clone = shutdown_tx.clone();

    if watch_config {
        info!("Hot reload enabled - watching {} for changes", config_path);
        let config_path_for_watcher = config_path_owned.clone();
        let live_slot_for_watcher = live_slot.clone();
        tokio::spawn(async move {
            watch_config_file(
                &config_path_for_watcher,
                shutdown_tx_clone,
                live_slot_for_watcher,
            )
            .await;
        });
    }

    // Run server loop (only restarts listener on host/port change or error recovery)
    loop {
        let mut shutdown_rx = shutdown_tx.subscribe();

        match run_servers(
            &config_path_owned,
            shutdown_tx.clone(),
            shutdown_rx.clone(),
            live_slot.clone(),
        )
        .await
        {
            Ok(()) => {
                if let Ok(mut slot) = live_slot.write() {
                    *slot = None;
                }
                // Check if we got a shutdown signal (listener address changed)
                if *shutdown_rx.borrow() {
                    info!("Listener restarting with updated configuration...");
                    let _ = shutdown_tx.send(false);
                    continue;
                }
                break;
            }
            Err(e) => {
                if let Ok(mut slot) = live_slot.write() {
                    *slot = None;
                }
                error!("Server error: {}", e);
                if watch_config {
                    warn!("Waiting for config change to retry...");
                    // Wait for config change before retrying
                    loop {
                        if shutdown_rx.changed().await.is_err() {
                            return Err(e);
                        }
                        if *shutdown_rx.borrow() {
                            let _ = shutdown_tx.send(false);
                            break;
                        }
                    }
                    continue;
                }
                return Err(e);
            }
        }
    }

    Ok(())
}
