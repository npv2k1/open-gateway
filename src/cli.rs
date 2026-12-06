use clap::{Parser, Subcommand};
use std::collections::HashMap;
use std::sync::Arc;

use crate::api_key::create_selector;
use crate::config::GatewayConfig;
use crate::health::HealthChecker;
use crate::metrics::GatewayMetrics;
use crate::proxy::ProxyService;
use crate::tui::MonitorApp;

/// Open Gateway - A simple and fast API gateway service
#[derive(Parser)]
#[command(name = "open-gateway")]
#[command(version, about = "A simple and fast API gateway service", long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Start the gateway server
    Start {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
        /// Watch config file for changes and hot reload
        #[arg(short, long, default_value = "false")]
        watch: bool,
    },
    /// Start the TUI monitor
    Monitor {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
    },
    /// Validate the configuration file
    Validate {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
    },
    /// Generate a sample configuration file
    Init {
        /// Output file path
        #[arg(short, long, default_value = "config.toml")]
        output: String,
    },
}

/// Start the TUI monitor
pub async fn start_monitor(config_path: &str) -> anyhow::Result<()> {
    // Load configuration
    let config = GatewayConfig::from_file(config_path)?;

    // Create API key selectors
    let api_key_selectors: HashMap<String, crate::api_key::SharedApiKeySelector> = config
        .api_key_pools
        .iter()
        .map(|(name, pool)| (name.clone(), create_selector(pool)))
        .collect();

    // Create metrics (for display, not connected to real server)
    let metrics = Arc::new(GatewayMetrics::new());

    // Create health checker
    let health = Arc::new(HealthChecker::new());

    // Create proxy routes for display
    let proxy_routes = ProxyService::routes_from_config(&config.routes, &api_key_selectors);

    // Run TUI
    let mut app = MonitorApp::new(config, metrics, health, proxy_routes);
    app.run().await?;

    Ok(())
}

/// Validate configuration file
pub fn validate_config(config_path: &str) -> anyhow::Result<()> {
    match GatewayConfig::from_file(config_path) {
        Ok(config) => {
            println!("✓ Configuration is valid!");
            println!();

            // Display server
            let server = config.get_server();
            let name = server
                .name
                .clone()
                .unwrap_or_else(|| format!("{}:{}", server.host, server.port));
            let route_count = config.routes_for_server(server).len();
            println!(
                "Server: {} ({}:{}) - {} route(s)",
                name, server.host, server.port, route_count
            );
            println!();

            println!("Routes: {}", config.routes.len());
            for route in &config.routes {
                let status = if route.enabled { "✓" } else { "✗" };
                let name = route
                    .name
                    .clone()
                    .map(|n| format!("[{}] ", n))
                    .unwrap_or_default();
                println!("  {} {}{} → {}", status, name, route.path, route.target);
            }
            println!();

            println!("API Key Pools: {}", config.api_key_pools.len());
            for (name, pool) in &config.api_key_pools {
                println!("  {} ({:?}, {} keys)", name, pool.strategy, pool.keys.len());
            }
            println!();

            println!(
                "Master Access Token Guard: {}",
                if config.master_access_token.enabled {
                    format!(
                        "enabled (header: {}, {} token(s))",
                        config.master_access_token.header_name,
                        config.master_access_token.tokens.len()
                    )
                } else {
                    "disabled".to_string()
                }
            );
            println!();

            println!(
                "LLM Router: {} (prefix: {}, {} provider(s), {} model(s), db: {})",
                if config.llm.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                config.llm.base_path(),
                config.llm.providers.len(),
                config.llm.models.len(),
                config.llm.db_path
            );
            for (name, provider) in &config.llm.providers {
                let status = if provider.enabled { "✓" } else { "✗" };
                println!(
                    "  {} [{}] ({:?}) → {}",
                    status, name, provider.format, provider.base_url
                );
            }
            for model in &config.llm.models {
                let status = if model.enabled { "✓" } else { "✗" };
                println!(
                    "  {} model '{}' ({:?}, {} target(s))",
                    status,
                    model.id,
                    model.strategy,
                    model.targets.len()
                );
            }
            if !config.gateways.is_empty() {
                println!();
                println!("Gateway Groups: {}", config.gateways.len());
                for (id, gw) in &config.gateways {
                    let status = if gw.enabled { "✓" } else { "✗" };
                    println!(
                        "  {} [{}] kind={:?}, path={}, {} provider(s), {} combo(s)",
                        status,
                        id,
                        gw.kind,
                        gw.effective_path(id),
                        gw.providers.len(),
                        gw.combos.len()
                    );
                }
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("✗ Configuration is invalid:");
            eprintln!("  {}", e);
            std::process::exit(1);
        }
    }
}

/// Generate sample configuration file
pub fn generate_sample_config(output_path: &str) -> anyhow::Result<()> {
    let sample_config = r#"# Open Gateway Configuration
# Features:
# - HTTP and HTTPS target support
# - Hot reload: use `--watch` flag to auto-reload on config changes

[server]
name = "api-gateway"
host = "0.0.0.0"
port = 8080
timeout = 30
# routes = ["api-v1", "api-v2"]  # Optional: Reference routes by name or path. If not set, all enabled routes are used.

[metrics]
enabled = true
path = "/metrics"

[health]
enabled = true
path = "/health"

# Admin API: read (GET) and replace (POST, JSON) the configuration.
# Required for editing from the web UI. Protect it with the master access token.
[admin]
enabled = false
path = "/admin/config"

# Built-in web UI (dashboard + config editor), served at `path`.
# The page itself loads without a token; its API calls send the master token you enter in the UI.
[ui]
enabled = false
path = "/_gateway"

# Master Access Token Guard Configuration
# When enabled, all requests must include a valid token in the specified header
# to access the gateway. This protects the gateway from unauthorized access.
# NOTE: This applies to ALL endpoints including /health and /metrics.
[master_access_token]
enabled = false  # Set to true to enable the guard
header_name = "Authorization"  # Header name to check for the token
tokens = [
    # "Bearer your-secret-token-1",
    # "Bearer your-secret-token-2",
]

# Route configurations
# Routes can have a `name` field to be referenced by servers
# Target can be HTTP or HTTPS URLs
[[routes]]
name = "api-v1"
path = "/api/v1/*"
target = "http://localhost:3001"  # HTTP target
strip_prefix = true
methods = ["GET", "POST", "PUT", "DELETE"]
api_key_pool = "default"
description = "api v1 routes"
enabled = true

[[routes]]
name = "api-v2"
path = "/api/v2/*"
target = "https://api.example.com"  # HTTPS target
strip_prefix = true
description = "api v2 routes (HTTPS)"
enabled = true

# API Key Pools
# API keys can be injected as headers (header_name) or query parameters (query_param_name)
[api_key_pools.default]
strategy = "round_robin"  # Options: round_robin, random, weight
header_name = "X-API-Key"  # Inject API key as header
keys = [
    { key = "api-key-1", weight = 1, enabled = true },
    { key = "api-key-2", weight = 2, enabled = true },
    { key = "api-key-3", weight = 1, enabled = true },
]

# Shared LLM storage & timeout defaults
[llm]
enabled = true
db_path = "./open-gateway.db"
default_timeout_seconds = 120
default_cooldown_seconds = 60
default_max_retries = 3

# Gateway Groups (all 7 kinds initialized enabled & empty; add providers/combos via UI or config)
[gateways.llm]
kind = "llm"
path = "/llm/v1"
ingress = ["openai", "anthropic"]
default = true
enabled = true
description = "Chat & multimodal LLM gateway"

[gateways.embedding]
kind = "embedding"
path = "/embedding/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Vector embeddings gateway"

[gateways.decision]
kind = "decision"
path = "/decision/v1"
ingress = ["openai", "gemini_decision"]
default = true
enabled = true
description = "Structured decision & routing classifier gateway"

[gateways.stt]
kind = "stt"
path = "/stt/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Speech-to-text transcription gateway"

[gateways.tts]
kind = "tts"
path = "/tts/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Text-to-speech synthesis gateway"

[gateways.image]
kind = "image"
path = "/image/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Image generation gateway"

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Document relevance reranking gateway"

[gateways.live]
kind = "live"
path = "/live/v1"
ingress = ["gemini_live"]
default = true
enabled = true
description = "Realtime bidirectional audio/video live gateway"

[gateways.live.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"
enabled = true

[[gateways.live.combos]]
id = "gemini-live"
strategy = "priority"
description = "Gemini 4 Live with Gemini 3.8 Live fallback"
enabled = true

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1
weight = 1
enabled = true

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-3.8-live"
priority = 2
weight = 1
enabled = true
"#;

    std::fs::write(output_path, sample_config)?;
    println!("Sample configuration written to {}", output_path);
    Ok(())
}
