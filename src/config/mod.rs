//! Configuration module for the gateway service
//!
//! This module handles loading and parsing configuration from TOML files.

pub mod alerts;
pub mod budget;
pub mod gateways;
pub mod migration;
pub(crate) mod preview;

pub use alerts::*;
pub use budget::*;
mod capture;
mod hosts;
pub use hosts::*;
mod live;
mod llm;
mod mcp;
mod oauth;
pub mod secret_ref;
pub mod store;
mod task;
mod validation;
pub use capture::*;
mod log_store;
pub use gateways::*;
use indexmap::IndexMap;
pub use live::*;
pub use llm::*;
pub use log_store::LogStoreConfig;
pub use mcp::*;
pub use oauth::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
pub use task::*;

/// API key selection strategy
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyStrategy {
    /// Round-robin selection
    #[default]
    RoundRobin,
    /// Random selection
    Random,
    /// Weighted selection based on configured weights
    Weight,
}

/// Optional admission limits for an upstream LLM credential.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct UpstreamKeyLimits {
    pub rpm: Option<u64>,
    pub rpd: Option<u64>,
    pub tpm: Option<u64>,
    #[serde(default)]
    pub tpd: Option<u64>,
    #[serde(default)]
    pub ash: Option<u64>,
    #[serde(default)]
    pub asd: Option<u64>,
    pub max_tokens: Option<u64>,
    pub max_budget_usd: Option<f64>,
}

impl UpstreamKeyLimits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn validate(self) -> bool {
        [
            self.rpm,
            self.rpd,
            self.tpm,
            self.tpd,
            self.ash,
            self.asd,
            self.max_tokens,
        ]
        .into_iter()
        .flatten()
        .all(|limit| limit <= 9_007_199_254_740_991)
            && self
                .max_budget_usd
                .is_none_or(|limit| limit.is_finite() && limit >= 0.0)
    }
}

/// API key configuration with optional weight
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyConfig {
    /// The API key value
    pub key: String,
    /// Optional account ID associated with this key (e.g. Cloudflare account ID)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Weight for weighted selection (default: 1)
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Whether the key is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub limits: UpstreamKeyLimits,
}

fn default_weight() -> u32 {
    1
}

fn default_enabled() -> bool {
    true
}

/// API key pool configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApiKeyPool {
    /// List of API keys
    #[serde(default)]
    pub keys: Vec<ApiKeyConfig>,
    /// Selection strategy
    #[serde(default)]
    pub strategy: ApiKeyStrategy,
    /// Header name to inject the API key (optional, used when injecting as header)
    #[serde(default = "default_header_name")]
    pub header_name: String,
    /// Query parameter name to inject the API key (optional, used when injecting as query param)
    #[serde(default)]
    pub query_param_name: Option<String>,
}

fn default_header_name() -> String {
    "Authorization".to_string()
}

/// Protocol type for the route
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolType {
    /// Standard HTTP/REST protocol
    #[default]
    Http,
    /// Model Context Protocol (MCP) with SSE streaming
    Mcp,
}

/// Client authentication the gateway performs before proxying a route
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RouteAuth {
    /// Forward every request; the upstream authenticates its clients
    #[default]
    None,
    /// Require a virtual API key or the master access token
    VirtualKey,
}

impl RouteAuth {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// Route configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteConfig {
    /// Ordered access plugins for this proxy route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<crate::plugins::PluginConfig>,
    /// Route name (optional, for referencing from servers)
    #[serde(default)]
    pub name: Option<String>,
    /// Path pattern to match (e.g., "/api/v1/*")
    pub path: String,
    /// Target URL to forward requests to
    pub target: String,
    /// Optional methods to match (if empty, all methods are matched)
    #[serde(default)]
    pub methods: Vec<String>,
    /// Whether to strip the matched prefix from the path
    #[serde(default)]
    pub strip_prefix: bool,
    /// API key pool name to use for this route
    pub api_key_pool: Option<String>,
    /// OAuth pool name to use for this route (mutually exclusive with `api_key_pool`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Additional headers to add to the request
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Route description
    pub description: Option<String>,
    /// Whether the route is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Protocol type for this route
    #[serde(default)]
    pub protocol: ProtocolType,
    /// Client authentication at the gateway (default: none)
    #[serde(default, skip_serializing_if = "RouteAuth::is_none")]
    pub auth: RouteAuth,
    /// Route-specific timeout in seconds (overrides server timeout if set)
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// Server configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Server name (optional, for display purposes)
    #[serde(default)]
    pub name: Option<String>,
    /// Host to bind to
    #[serde(default = "default_host")]
    pub host: String,
    /// Port to bind to
    #[serde(default = "default_port")]
    pub port: u16,
    /// Request timeout in seconds
    #[serde(default = "default_timeout")]
    pub timeout: u64,
    /// Largest request body in MB for the LLM, task, MCP, admin and dashboard endpoints
    /// (default: 32). Sandbox endpoints keep their own limits and proxy routes have none.
    #[serde(default = "default_max_body_mb")]
    pub max_body_mb: usize,
    /// Routes associated with this server (optional, if not set uses global routes)
    #[serde(default)]
    pub routes: Vec<String>,
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}

fn default_port() -> u16 {
    8080
}

fn default_timeout() -> u64 {
    30
}

fn default_max_body_mb() -> usize {
    32
}

impl ServerConfig {
    /// Request body limit in bytes
    pub fn max_body_bytes(&self) -> usize {
        self.max_body_mb.saturating_mul(1024 * 1024)
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: None,
            host: default_host(),
            port: default_port(),
            timeout: default_timeout(),
            max_body_mb: default_max_body_mb(),
            routes: vec![],
        }
    }
}

/// Metrics configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsConfig {
    /// Whether metrics are enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Path to expose metrics
    #[serde(default = "default_metrics_path")]
    pub path: String,
}

fn default_metrics_path() -> String {
    "/metrics".to_string()
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: default_metrics_path(),
        }
    }
}

/// Health check configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthConfig {
    /// Whether health check is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Path for health check endpoint
    #[serde(default = "default_health_path")]
    pub path: String,
}

fn default_health_path() -> String {
    "/health".to_string()
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: default_health_path(),
        }
    }
}

/// Master access token guard configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasterAccessTokenConfig {
    /// Whether the master access token guard is enabled
    #[serde(default)]
    pub enabled: bool,
    /// Header name to check for the access token
    #[serde(default = "default_master_token_header_name")]
    pub header_name: String,
    /// List of valid tokens (any one of these tokens will be accepted)
    #[serde(default)]
    pub tokens: Vec<String>,
    /// Argon2id hash of a PIN or password for signing in to the web UI
    /// (generate with `open-gateway hash-password`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
}

fn default_master_token_header_name() -> String {
    "Authorization".to_string()
}

impl Default for MasterAccessTokenConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            header_name: default_master_token_header_name(),
            tokens: vec![],
            password_hash: None,
        }
    }
}

impl MasterAccessTokenConfig {
    /// Validate an incoming token against the configured tokens
    /// Returns true if access should be allowed, false otherwise
    pub fn validate_token(&self, token: &str) -> bool {
        // If guard is not enabled, allow all access
        if !self.enabled {
            return true;
        }
        // Defense in depth: if enabled but no tokens configured, deny access
        // (This case should be caught by config validation, but handle it safely)
        if self.tokens.is_empty() && self.password_hash.is_none() {
            return false;
        }
        // Check if the provided token matches any configured token, or is a
        // session issued by a PIN/password sign-in
        self.tokens.iter().any(|t| crate::auth::eq(t, token))
            || crate::auth::verify_session(self, token)
    }
}

/// Admin API configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminConfig {
    /// Whether admin API is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Path for admin API (e.g., "/admin/config")
    #[serde(default = "default_admin_path")]
    pub path: String,
}

fn default_admin_path() -> String {
    "/admin/config".to_string()
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: default_admin_path(),
        }
    }
}

/// Built-in web UI configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// Whether the built-in web UI is enabled
    #[serde(default)]
    pub enabled: bool,
    /// URL path to serve the UI at (e.g., "/_gateway")
    #[serde(default = "default_ui_path")]
    pub path: String,
}

fn default_ui_path() -> String {
    "/_gateway".to_string()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: default_ui_path(),
        }
    }
}

impl UiConfig {
    /// Mount path without a trailing slash (e.g., "/_gateway")
    pub fn base_path(&self) -> String {
        self.path.trim_end_matches('/').to_string()
    }
}

/// Static files configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaticFilesConfig {
    /// Whether static files are enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// URL path to serve (e.g., "/admin")
    pub path: String,
    /// Assets directory to serve from
    pub assets: String,
    /// Rewrite missing paths to index.html for SPA
    #[serde(default)]
    pub rewrite: bool,
}

/// Retention for request trace metadata in the LLM SQLite database.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TracingConfig {
    pub retention_days: u32,
}

impl Default for TracingConfig {
    fn default() -> Self {
        Self { retention_days: 30 }
    }
}

/// Main gateway configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// Server configuration
    #[serde(default)]
    pub server: ServerConfig,
    /// Metrics configuration
    #[serde(default)]
    pub metrics: MetricsConfig,
    /// Health check configuration
    #[serde(default)]
    pub health: HealthConfig,
    /// Admin API configuration
    #[serde(default)]
    pub admin: AdminConfig,
    /// Master access token guard configuration
    #[serde(default)]
    pub master_access_token: MasterAccessTokenConfig,
    /// Built-in web UI configuration
    #[serde(default)]
    pub ui: UiConfig,
    /// Static files configuration
    #[serde(default)]
    pub static_files: Vec<StaticFilesConfig>,
    /// Route configurations
    #[serde(default)]
    pub routes: Vec<RouteConfig>,
    /// API key pools
    #[serde(default)]
    pub api_key_pools: HashMap<String, ApiKeyPool>,
    /// Gateway Groups keyed by group ID (`[gateways.<id>]`)
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub gateways: IndexMap<String, GatewayGroupConfig>,
    /// Model list cache TTL in hours (default: 24)
    #[serde(default = "default_model_list_ttl_hours")]
    pub model_list_ttl_hours: u64,
    /// Non-fatal warnings recorded during legacy config migration
    #[serde(skip)]
    pub migration_warnings: Vec<String>,
    /// LLM Model Router configuration (global settings + legacy fallback)
    #[serde(default)]
    pub llm: LlmConfig,
    /// MCP Gateway module configuration
    #[serde(default)]
    pub mcp: McpGatewayConfig,
    /// Task-based Gateway module configuration (legacy fallback)
    #[serde(default)]
    pub tasks: TaskGatewayConfig,
    /// Opt-in request/response capture log configuration (`[capture]`)
    #[serde(default)]
    pub capture: CaptureConfig,
    #[serde(default)]
    pub log_store: LogStoreConfig,
    /// Global OAuth settings (`[oauth]`)
    #[serde(default)]
    pub oauth: OAuthGlobalConfig,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub hosts: IndexMap<String, ComputeHost>,
    /// OAuth credential pools (`[oauth_pools.<id>]`)
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub oauth_pools: IndexMap<String, OAuthPoolConfig>,
    /// Global live realtime WebSocket gateway settings (`[live]`)
    #[serde(default)]
    pub live: LiveGatewayConfig,
    #[serde(default)]
    pub responses: ResponsesConfig,
    #[serde(default)]
    pub tracing: TracingConfig,
    /// Alerts & notifications configuration (`[alerts]`)
    #[serde(default)]
    pub alerts: AlertsConfig,
    /// Monthly budget targets (`[budget]`)
    #[serde(default, skip_serializing_if = "BudgetConfig::is_empty")]
    pub budget: BudgetConfig,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            metrics: MetricsConfig::default(),
            health: HealthConfig::default(),
            admin: AdminConfig::default(),
            master_access_token: MasterAccessTokenConfig::default(),
            ui: UiConfig::default(),
            static_files: Vec::new(),
            routes: Vec::new(),
            api_key_pools: HashMap::new(),
            gateways: IndexMap::new(),
            model_list_ttl_hours: default_model_list_ttl_hours(),
            migration_warnings: Vec::new(),
            llm: LlmConfig::default(),
            mcp: McpGatewayConfig::default(),
            tasks: TaskGatewayConfig::default(),
            capture: CaptureConfig::default(),
            log_store: LogStoreConfig::default(),
            oauth: OAuthGlobalConfig::default(),
            hosts: IndexMap::new(),
            oauth_pools: IndexMap::new(),
            live: LiveGatewayConfig::default(),
            responses: ResponsesConfig::default(),
            tracing: TracingConfig::default(),
            alerts: AlertsConfig::default(),
            budget: BudgetConfig::default(),
        }
    }
}

impl GatewayConfig {
    /// Load configuration from a TOML file
    pub fn from_file<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let contents = fs::read_to_string(path)?;
        Self::parse(&contents)
    }

    /// Load configuration from a TOML string
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let mut config: GatewayConfig = toml::from_str(s).map_err(|error: toml::de::Error| {
            // A rejected inline credential must never be echoed in startup/reload logs.
            if error.message().contains("unknown field") && s.contains("hosts") {
                anyhow::anyhow!(
                    "Unknown configuration field. Store SSH credentials via the admin API"
                )
            } else {
                anyhow::Error::new(error)
            }
        })?;
        config.normalize_gateways();
        for w in &config.migration_warnings {
            tracing::warn!("Config migration: {}", w);
        }
        config.validate()?;
        Ok(config)
    }

    /// Find the default enabled gateway group for a given kind.
    pub fn default_gateway_for_kind(
        &self,
        kind: GatewayKind,
    ) -> Option<(&str, &GatewayGroupConfig)> {
        self.gateways
            .iter()
            .find(|(_, g)| g.enabled && g.kind == kind && g.default)
            .or_else(|| {
                self.gateways
                    .iter()
                    .find(|(_, g)| g.enabled && g.kind == kind)
            })
            .map(|(id, g)| (id.as_str(), g))
    }

    /// Get server address
    pub fn server_addr(&self) -> String {
        format!("{}:{}", self.server.host, self.server.port)
    }

    /// Get enabled routes
    pub fn enabled_routes(&self) -> Vec<&RouteConfig> {
        self.routes.iter().filter(|r| r.enabled).collect()
    }

    /// Get the configured server
    pub fn get_server(&self) -> &ServerConfig {
        &self.server
    }

    /// Get routes for a specific server
    /// If the server has no routes specified, returns all enabled routes
    pub fn routes_for_server(&self, server: &ServerConfig) -> Vec<&RouteConfig> {
        if server.routes.is_empty() {
            // No specific routes - use all enabled routes
            self.enabled_routes()
        } else {
            // Filter routes by the server's route references
            self.routes
                .iter()
                .filter(|r| {
                    r.enabled
                        && server.routes.iter().any(|route_ref| {
                            r.name.as_ref().map(|n| n == route_ref).unwrap_or(false)
                                || r.path == *route_ref
                        })
                })
                .collect()
        }
    }

    /// Get server address for a specific server
    pub fn server_addr_for(server: &ServerConfig) -> String {
        format!("{}:{}", server.host, server.port)
    }
}

#[cfg(test)]
mod tests;
