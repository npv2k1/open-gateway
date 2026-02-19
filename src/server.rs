use axum::{
    middleware,
    routing::{get, post},
    Router,
};
use notify::{RecursiveMode, Watcher};
use std::{collections::HashMap, path::Path};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};

use crate::api_key::create_selector;
use crate::config::GatewayConfig;
use crate::handlers::*;
use crate::health::HealthChecker;
use crate::metrics::GatewayMetrics;
use crate::proxy::ProxyService;
use crate::static_files::add_static_file_routes;
use crate::AppState;

/// Run all servers from configuration
pub async fn run_servers(
    config_path: &str,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // Load configuration
    let config = GatewayConfig::from_file(config_path)?;
    info!("Loaded configuration from {}", config_path);

    // Create API key selectors
    let api_key_selectors: HashMap<String, crate::api_key::SharedApiKeySelector> = config
        .api_key_pools
        .iter()
        .map(|(name, pool)| (name.clone(), create_selector(pool)))
        .collect();

    // Create shared metrics
    let metrics = Arc::new(GatewayMetrics::new());

    // Create shared health checker
    let health = Arc::new(HealthChecker::new());

    // Get the server to start
    let server = config.get_server();
    info!("Starting gateway server");
    info!("Routes configured: {}", config.routes.len());
    info!("API key pools configured: {}", config.api_key_pools.len());
    if config.master_access_token.enabled {
        info!(
            "Master access token guard enabled (header: {})",
            config.master_access_token.header_name
        );
    }

    // Get routes for this server
    let server_routes: Vec<_> = config
        .routes_for_server(server)
        .into_iter()
        .cloned()
        .collect();

    let proxy_routes = ProxyService::routes_from_config(&server_routes, &api_key_selectors);
    let request_timeout = Duration::from_secs(config.server.timeout);
    let proxy = Arc::new(ProxyService::new(
        proxy_routes,
        metrics.clone(),
        request_timeout,
    ));

    // Create app state for this server
    let state = AppState {
        proxy,
        metrics: metrics.clone(),
        health: health.clone(),
        master_access_token: config.master_access_token.clone(),
        config: config.clone(),
        config_path: config_path.to_string(),
        reload_tx: shutdown_tx.clone(),
    };

    // Build router with master access token guard middleware
    let mut app = Router::new()
        .route(&config.health.path, get(health_handler))
        .route(&config.metrics.path, get(metrics_handler));

    // Add admin routes if enabled
    if config.admin.enabled {
        app = app
            .route(&config.admin.path, get(get_config_handler))
            .route(&config.admin.path, post(update_config_handler));
    }

    // Add static file routes if enabled
    app = add_static_file_routes(app, &config.static_files);

    let app = app
        .fallback(proxy_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            master_access_token_guard,
        ))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    // Get server address
    let addr: SocketAddr = GatewayConfig::server_addr_for(server).parse()?;
    let server_name = server
        .name
        .clone()
        .unwrap_or_else(|| format!("{}:{}", server.host, server.port));

    info!(
        "Starting server '{}' on {} with {} route(s)",
        server_name,
        addr,
        server_routes.len()
    );

    if config.health.enabled {
        info!("  Health endpoint at {}", config.health.path);
    }
    if config.metrics.enabled {
        info!("  Metrics endpoint at {}", config.metrics.path);
    }

    // Run the server with graceful shutdown support
    let socket = tokio::net::TcpSocket::new_v4()?;
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    #[cfg(not(windows))]
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    let listener = socket.listen(1024)?;

    axum::serve(listener, app.into_make_service())
        .with_graceful_shutdown(async move {
            let mut rx = shutdown_rx;
            // Initial check in case it's already true
            if *rx.borrow() {
                return;
            }
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    break;
                }
            }
        })
        .await?;

    Ok(())
}

/// Watch config file for changes and trigger reload
pub async fn watch_config_file(config_path: &str, shutdown_tx: watch::Sender<bool>) {
    let path = Path::new(config_path);
    let parent_dir = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => Path::new("."),
    };
    let config_file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("")
        .to_string();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<notify::Event, notify::Error>>(10);

    let mut watcher = match notify::recommended_watcher(move |res| {
        // Use try_send to avoid blocking the file system event thread
        // If the channel is full, we drop the event (the next event will still trigger reload)
        let _ = tx.try_send(res);
    }) {
        Ok(w) => w,
        Err(e) => {
            error!("Failed to create file watcher: {}", e);
            return;
        }
    };

    if let Err(e) = watcher.watch(parent_dir, RecursiveMode::NonRecursive) {
        error!("Failed to watch config directory: {}", e);
        return;
    }

    info!("Watching {} for changes", config_path);

    let mut last_reload = Instant::now() - Duration::from_secs(1);

    while let Some(result) = rx.recv().await {
        match result {
            Ok(event) => {
                // Check if the event is for our config file
                let is_config_file = event.paths.iter().any(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n == config_file_name)
                        .unwrap_or(false)
                });

                if is_config_file {
                    match event.kind {
                        notify::EventKind::Modify(_) | notify::EventKind::Create(_) => {
                            if last_reload.elapsed() < Duration::from_millis(500) {
                                continue;
                            }
                            // Validate new config before triggering reload
                            match GatewayConfig::from_file(config_path) {
                                Ok(_) => {
                                    info!("Config file changed, triggering reload...");
                                    last_reload = Instant::now();
                                    let _ = shutdown_tx.send(true);
                                }
                                Err(e) => {
                                    warn!("Config file changed but invalid: {}", e);
                                    warn!("Keeping current configuration");
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => {
                error!("File watch error: {}", e);
            }
        }
    }
}
