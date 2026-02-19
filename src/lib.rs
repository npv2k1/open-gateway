//! Open Gateway - A simple and fast API gateway service
//!
//! This is a gateway service that provides:
//! - Request routing to microservices
//! - API key pool management with multiple selection strategies
//! - Prometheus metrics
//! - Health checks
//! - TUI monitoring
//! - Master access token guard for gateway protection

pub mod api_key;
pub mod cli;
pub mod config;
pub mod handlers;
pub mod health;
pub mod metrics;
pub mod proxy;
pub mod server;
pub mod static_files;
pub mod tui;

pub use config::GatewayConfig;
pub use config::MasterAccessTokenConfig;

use std::sync::Arc;
use tokio::sync::watch;

/// Application state shared across handlers
#[derive(Clone)]
pub struct AppState {
    pub proxy: Arc<proxy::ProxyService>,
    pub metrics: Arc<metrics::GatewayMetrics>,
    pub health: Arc<health::HealthChecker>,
    pub master_access_token: MasterAccessTokenConfig,
    pub config: GatewayConfig,
    pub config_path: String,
    pub reload_tx: watch::Sender<bool>,
}

/// Application result type
pub type Result<T> = anyhow::Result<T>;
