//! Open Gateway - A simple and fast API gateway service
//!
//! This is a gateway service that provides:
//! - Request routing to microservices
//! - API key pool management with multiple selection strategies
//! - Prometheus metrics
//! - Health checks
//! - TUI monitoring
//! - Master access token guard for gateway protection
//! - Built-in web UI

// Design choices kept on purpose: axum handlers return `Response` as the error
// variant, router entry points carry many context parameters, and a few shared
// handles have nested generic types.
#![allow(
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

pub mod alerts;
pub mod api_key;
mod arena;
pub mod auth;
pub mod capture;
pub mod cli;
pub mod config;
pub mod doctor;
pub mod forecast;
pub mod gateways;
pub mod handlers;
pub mod health;
pub mod hosts;
pub mod live;
mod live_flow;
pub mod live_logs;
pub mod llm;
mod log_store;
pub mod mcp;
pub mod metrics;
pub mod oauth;
pub mod pg;
pub mod plugins;
pub mod proxy;
mod request_trace;
mod rooms;
pub mod sandbox;
pub mod server;
pub mod static_files;
pub mod storage;
pub mod tasks;
pub mod tui;
pub mod ui;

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
    pub storage: Arc<storage::Storage>,
    pub llm: Arc<llm::LlmRouter>,
    pub mcp: Arc<mcp::McpGateway>,
    pub tasks: Arc<tasks::TaskGateway>,
    pub gateways: Arc<gateways::GatewayRegistry>,
    pub live_logs: Arc<live_logs::LiveLogHub>,
    pub capture: Arc<capture::CaptureService>,
    pub oauth: Arc<oauth::OAuthManager>,
    pub alerts: Arc<alerts::AlertManager>,
    pub doctor: Arc<doctor::DoctorService>,
    pub live: Option<Arc<server::LiveGateway>>,
    /// Envelope-encrypted secret store; `Some` only when `OG_CONFIG_SOURCE=postgres`.
    pub secrets: Option<Arc<pg::secrets::PgSecrets>>,
    /// Set when config lives in a store such as PostgreSQL; `None` in file mode.
    pub config_store: Option<Arc<dyn config::store::ConfigStore>>,
    /// Postgres operational state (part B); `None` unless `OG_STORAGE_BACKEND=postgres`.
    pub ops_b: Option<Arc<pg::ops_b::PgOpsB>>,
    /// TimescaleDB logs backend (`OG_LOGS_BACKEND=timescale`); `None` keeps SQLite.
    pub pg_logs: Option<Arc<pg::logs::PgLogs>>,
}

/// Application result type
pub type Result<T> = anyhow::Result<T>;
