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
pub use gateways::*;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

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

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: None,
            host: default_host(),
            port: default_port(),
            timeout: default_timeout(),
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
        if self.tokens.is_empty() {
            return false;
        }
        // Check if the provided token matches any configured token
        self.tokens.iter().any(|t| t == token)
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

/// Wire format supported by an upstream LLM provider
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFormat {
    /// OpenAI-compatible API (`/chat/completions`, `/embeddings`, `/models`)
    #[default]
    Openai,
    /// Anthropic Messages API (`/v1/messages`)
    Anthropic,
    /// Google Gemini API (`/v1beta/models/{model}:generateContent`)
    Gemini,
    /// Google Gemini Decision API (`/v1beta/decisions`)
    GeminiDecision,
    /// TypeSafe AI Jev System One structured decision API (`/v1/systemone`)
    Jev,
    /// Cloudflare Workers AI Clef structured decision models (`/accounts/{account_id}/ai/run/@cf/cloudflare/...`)
    CloudflareClef,
    /// Google Gemini Antigravity Agent Interactions API (`/v1beta/interactions`)
    GeminiInteractions,
}

/// Routing strategy across a virtual model's target deployments
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LlmRoutingStrategy {
    /// Ordered by `priority` ascending (lowest number = highest tier), falling back down the chain
    #[default]
    Priority,
    /// Rotate across healthy targets in round-robin order
    RoundRobin,
    /// Weighted random across healthy targets
    Weighted,
    /// Uniform random across healthy targets
    Random,
    /// Classifier-driven automatic routing across combos (LLM kind only)
    Auto,
    /// Decompose a chat request into parallel subtasks.
    Split,
}

/// Inline API key entry for an LLM provider
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderApiKeyConfig {
    /// Optional human-readable label (e.g., "team-a", "tier1-key")
    #[serde(default)]
    pub label: Option<String>,
    /// Literal API key or `$ENV_VAR` / `${ENV_VAR}` reference
    pub key: String,
    /// Optional account ID associated with this key (supports `$ENV_VAR` / `${ENV_VAR}`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Relative weight when `key_strategy = "weight"`
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Whether this key is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub limits: UpstreamKeyLimits,
}

/// Upstream LLM provider configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmProviderConfig {
    /// Upstream wire format
    #[serde(default)]
    pub format: ProviderFormat,
    /// Base URL (e.g., "https://api.openai.com/v1" or "https://api.anthropic.com")
    #[serde(default)]
    pub base_url: String,
    /// Optional default account ID (used when a key does not specify its own `account_id`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Single API key (optional if `api_keys` or `api_key_pool` is used, or keyless local server like Ollama)
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub api_key_limits: UpstreamKeyLimits,
    /// Multiple inline API keys for per-provider load balancing and failover
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Load-balancing strategy across `api_keys` (`round_robin`, `random`, `weight`)
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Reference to `[api_key_pools.<name>]` for key rotation
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Reference to `[oauth_pools.<name>]` (mutually exclusive with API keys / key pool)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Optional header name used when injecting `api_key` / `api_keys` (e.g. `"api-key"` for Azure OpenAI)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    /// Optional prefix applied before key value when injecting `auth_header` (e.g. `""` or `"Bearer "`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
    /// Extra headers added when calling this provider
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Gemini format over the Gemini CLI (Google Code Assist) transport; `account_id` is then an
    /// optional GCP project override. Set from gateway format `gemini_cli`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub code_assist: bool,
    /// Default upstream-native tools for OpenAI chat requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_tools: Vec<String>,
    /// Optional `Api-Revision` header for Gemini Interactions (`gemini_interactions`), e.g. `"2026-05-20"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<String>,
    /// Optional polling interval (ms) for background Gemini Interactions wrapper (default 3000)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    /// Optional max poll timeout (seconds) for background Gemini Interactions wrapper (default 900)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_poll_timeout_seconds: Option<u64>,
    /// Optional per-provider timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional human description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether provider is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Single upstream deployment target for a virtual model / combo
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmModelTarget {
    /// Provider key in `[llm.providers.<name>]`
    pub provider: String,
    /// Upstream model identifier sent to that provider
    pub model: String,
    /// Tier priority (1 = primary, 2 = secondary fallback, etc.)
    #[serde(default = "default_priority")]
    pub priority: u32,
    /// Weight for `weighted` routing strategy
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Estimated USD cost per 1M input/prompt tokens
    #[serde(default)]
    pub input_cost_per_million: f64,
    /// Estimated USD cost per 1M output/completion tokens
    #[serde(default)]
    pub output_cost_per_million: f64,
    /// Whether this target natively supports image/vision inputs
    #[serde(default = "default_enabled")]
    pub supports_vision: bool,
    /// Whether this target natively supports audio inputs
    #[serde(default)]
    pub supports_audio: bool,
    /// Whether this target accepts tool / function calling definitions
    #[serde(default = "default_enabled")]
    pub supports_tools: bool,
    /// Optional native tool override. An empty list disables provider defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tools: Option<Vec<String>>,
    /// Whether this target is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_priority() -> u32 {
    1
}

/// Virtual model / combo route configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmModelConfig {
    /// Public model ID exposed in `/v1/models` and matched by requests
    pub id: String,
    /// Optional model aliases that also resolve to this model
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Load-balancing / fallback strategy across `targets`
    #[serde(default)]
    pub strategy: LlmRoutingStrategy,
    /// Candidate upstream provider+model targets
    #[serde(default)]
    pub targets: Vec<LlmModelTarget>,
    /// Fallback/sidecar model to preprocess images when primary target lacks vision support
    #[serde(default)]
    pub vision_fallback_model: Option<String>,
    /// Fallback/sidecar model to preprocess audio when primary target lacks audio support
    #[serde(default)]
    pub audio_fallback_model: Option<String>,
    /// Optional custom system/extraction prompt for the vision bridge helper
    #[serde(default)]
    pub vision_bridge_prompt: Option<String>,
    /// Optional custom transcription/analysis prompt for the audio bridge helper
    #[serde(default)]
    pub audio_bridge_prompt: Option<String>,
    /// Cooldown override in seconds after a target failure
    #[serde(default)]
    pub cooldown_seconds: Option<u64>,
    /// Max fallback retries override for this model
    #[serde(default)]
    pub max_retries: Option<u32>,
    /// Combo-scoped auto-routing settings when `strategy == auto`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<crate::config::gateways::ComboAutoConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<crate::config::gateways::ComboSplitConfig>,
    /// Optional description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this virtual model is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_llm_path_prefix() -> String {
    "/v1".to_string()
}

fn default_llm_db_path() -> String {
    "./open-gateway.db".to_string()
}

fn default_llm_timeout() -> u64 {
    120
}

fn default_llm_cooldown() -> u64 {
    60
}

fn default_llm_max_retries() -> u32 {
    3
}

/// USD per million tokens for a resolved provider/model. Separate from client billing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PromptCachePricing {
    pub input_per_million: f64,
    pub cache_read_per_million: f64,
    #[serde(default)]
    pub cache_write_per_million: Option<f64>,
    #[serde(default)]
    pub cache_write_long_per_million: Option<f64>,
    pub output_per_million: f64,
}

/// Opt-in Gemini Decision 1 routing for the configured `auto` virtual model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoRoutingConfig {
    pub decision_provider: String,
    #[serde(default)]
    pub strategy: AutoRoutingStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AutoRoutingRule>,
    /// Existing virtual chat models to use in place of the corresponding inline tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strong_combo: Option<String>,
    #[serde(default = "default_auto_routing_threshold")]
    pub fast_threshold: f64,
    #[serde(default = "default_auto_routing_timeout")]
    pub timeout_ms: u64,
    /// Classify requests and report the result while serving the strong tier.
    #[serde(default)]
    pub shadow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoRoutingStrategy {
    #[default]
    Difficulty,
    CustomRules,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoRoutingRule {
    pub condition: String,
    pub combo: String,
}

impl AutoRoutingConfig {
    pub fn combo_for_tier(&self, priority: u32) -> Option<&str> {
        match priority {
            1 => self.strong_combo.as_deref(),
            2 => self.fast_combo.as_deref(),
            _ => None,
        }
    }
}

fn default_auto_routing_threshold() -> f64 {
    0.85
}

fn default_auto_routing_timeout() -> u64 {
    750
}

/// LLM Router module configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    /// Whether the LLM Router API endpoints are mounted
    #[serde(default)]
    pub enabled: bool,
    /// Mount prefix for OpenAI/Anthropic compatible endpoints (default: "/v1")
    #[serde(default = "default_llm_path_prefix")]
    pub path_prefix: String,
    /// SQLite database path for virtual keys and usage logs
    #[serde(default = "default_llm_db_path")]
    pub db_path: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_llm_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown in seconds for failing targets
    #[serde(default = "default_llm_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Default max fallback retries per request
    #[serde(default = "default_llm_max_retries")]
    pub default_max_retries: u32,
    /// Global default vision fallback helper model (`model_id` or `provider/model`)
    #[serde(default)]
    pub default_vision_fallback_model: Option<String>,
    /// Global default audio fallback helper model (`model_id` or `provider/model`)
    #[serde(default)]
    pub default_audio_fallback_model: Option<String>,
    /// Configured upstream LLM providers keyed by name
    #[serde(default)]
    pub providers: HashMap<String, LlmProviderConfig>,
    /// Optional upstream estimates keyed by the resolved `provider/model`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub prompt_cache_pricing: HashMap<String, PromptCachePricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_routing: Option<AutoRoutingConfig>,
    /// Configured virtual models / combo fallback chains
    #[serde(default)]
    pub models: Vec<LlmModelConfig>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path_prefix: default_llm_path_prefix(),
            db_path: default_llm_db_path(),
            default_timeout_seconds: default_llm_timeout(),
            default_cooldown_seconds: default_llm_cooldown(),
            default_max_retries: default_llm_max_retries(),
            default_vision_fallback_model: None,
            default_audio_fallback_model: None,
            providers: HashMap::new(),
            prompt_cache_pricing: HashMap::new(),
            auto_routing: None,
            models: Vec::new(),
        }
    }
}

impl LlmConfig {
    pub(crate) fn is_auto_chat_target(&self, provider: &str, model: &str) -> bool {
        let model_id = model.strip_prefix("models/").unwrap_or(model);
        !model_id.trim().is_empty()
            && model.trim() == model
            && self
                .providers
                .get(provider)
                .is_some_and(|provider| match provider.format {
                    ProviderFormat::Jev
                    | ProviderFormat::GeminiDecision
                    | ProviderFormat::CloudflareClef
                    | ProviderFormat::GeminiInteractions => false,
                    ProviderFormat::Gemini => {
                        !crate::llm::catalog::is_gemini_decision_model(model)
                            && !model_id.starts_with("gemini-embedding")
                            && !model_id.starts_with("text-embedding")
                    }
                    _ => true,
                })
    }

    fn has_auto_chat_combo(&self, id: &str) -> bool {
        id != "auto"
            && self.models.iter().any(|combo| {
                combo.id == id
                    && combo.targets.iter().any(|target| {
                        target.enabled && self.is_auto_chat_target(&target.provider, &target.model)
                    })
            })
    }

    /// Mount prefix without a trailing slash (e.g., "/v1")
    pub fn base_path(&self) -> String {
        self.path_prefix.trim_end_matches('/').to_string()
    }
}

fn default_mcp_path() -> String {
    "/mcp".to_string()
}

fn default_mcp_server_name() -> String {
    "open-gateway-mcp".to_string()
}

fn default_mcp_server_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn default_mcp_timeout() -> u64 {
    60
}

fn default_mcp_cooldown() -> u64 {
    60
}

fn default_mcp_auth_header() -> String {
    "Authorization".to_string()
}

fn default_mcp_auth_prefix() -> String {
    "Bearer ".to_string()
}

/// Upstream MCP server configuration for the MCP Gateway module
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Upstream MCP JSON-RPC HTTP/SSE endpoint URL
    pub url: String,
    /// Auth header name injected for this server (default: "Authorization")
    #[serde(default = "default_mcp_auth_header")]
    pub auth_header: String,
    /// Prefix prepended to the resolved key (default: "Bearer ")
    #[serde(default = "default_mcp_auth_prefix")]
    pub auth_prefix: String,
    /// Single API key (literal or `$ENV_VAR`)
    #[serde(default)]
    pub api_key: Option<String>,
    /// Inline multi-key list for load balancing & failover
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Selection strategy across `api_keys`
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Reference to `[api_key_pools.<name>]`
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Reference to `[oauth_pools.<name>]` (mutually exclusive with API keys / key pool)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Additional static HTTP headers forwarded upstream
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional tool prefix when aggregating (defaults to server key; `""` means no prefix)
    #[serde(default)]
    pub tool_prefix: Option<String>,
    /// Optional allow-list of upstream tool names (supports trailing `*` wildcard)
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Optional deny-list of upstream tool names (supports trailing `*` wildcard)
    #[serde(default)]
    pub denied_tools: Vec<String>,
    /// Optional per-server request timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional human-readable description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this MCP server is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Unified MCP Gateway module configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpGatewayConfig {
    /// Whether the unified MCP gateway endpoint is enabled
    #[serde(default)]
    pub enabled: bool,
    /// Endpoint path (default: "/mcp")
    #[serde(default = "default_mcp_path")]
    pub path: String,
    /// Server name returned in MCP `initialize` response
    #[serde(default = "default_mcp_server_name")]
    pub server_name: String,
    /// Server version returned in MCP `initialize` response
    #[serde(default = "default_mcp_server_version")]
    pub server_version: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_mcp_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown seconds for failing MCP keys
    #[serde(default = "default_mcp_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Configured upstream MCP servers keyed by server name
    #[serde(default)]
    pub servers: HashMap<String, McpServerConfig>,
}

impl Default for McpGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: default_mcp_path(),
            server_name: default_mcp_server_name(),
            server_version: default_mcp_server_version(),
            default_timeout_seconds: default_mcp_timeout(),
            default_cooldown_seconds: default_mcp_cooldown(),
            servers: HashMap::new(),
        }
    }
}

impl McpGatewayConfig {
    /// Mount path without a trailing slash (e.g., "/mcp")
    pub fn base_path(&self) -> String {
        self.path.trim_end_matches('/').to_string()
    }
}

/// Canonical task type exposed by the Task Gateway
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    TextToAudio,
    AudioToText,
    TextToImage,
    ImageToText,
    Embedding,
    Rerank,
    JevDecision,
    #[default]
    Custom,
}

/// Provider-specific adapter for a task target
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskAdapter {
    OpenaiTts,
    ElevenlabsTts,
    GeminiTts,
    EdgeTts,
    GoogleTts,
    OpenaiStt,
    GroqStt,
    DeepgramStt,
    GeminiStt,
    GcloudStt,
    GeminiLiveStt,
    GeminiLiveTranscribeStt,
    DeepgramLiveStt,
    OpenaiImage,
    GeminiImage,
    OpenaiEmbedding,
    GeminiEmbedding,
    CohereRerank,
    JinaRerank,
    DecisionRerank,
    JevSystemone,
    #[default]
    Template,
}

/// Output representation preference for task targets
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutputMode {
    #[default]
    Auto,
    Json,
    BinaryBase64,
    BinaryRaw,
}

/// Single upstream provider target & parameter mapping inside a Task Pipeline
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTargetConfig {
    /// Optional provider reference in `[llm.providers.<name>]`
    #[serde(default)]
    pub provider: Option<String>,
    /// Standalone base/full URL if `provider` is omitted
    #[serde(default)]
    pub url: Option<String>,
    /// Optional single API key for standalone target
    #[serde(default)]
    pub api_key: Option<String>,
    /// Optional inline multi-key list for standalone target
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Key load-balancing strategy for standalone `api_keys`
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Optional API key pool name for standalone target
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Optional OAuth pool name for standalone target
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Optional auth header override (defaults to Authorization)
    #[serde(default)]
    pub auth_header: Option<String>,
    /// Optional auth prefix override (defaults to `Bearer `)
    #[serde(default)]
    pub auth_prefix: Option<String>,
    /// Upstream protocol adapter
    #[serde(default)]
    pub adapter: TaskAdapter,
    /// Upstream model identifier
    #[serde(default)]
    pub model: String,
    /// Tier priority (1 = primary)
    #[serde(default = "default_priority")]
    pub priority: u32,
    /// Relative weight for weighted routing
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Optional HTTP method override (for `template` adapter; defaults to POST)
    #[serde(default)]
    pub method: Option<String>,
    /// Optional endpoint path appended to base URL (supports `{{...}}` placeholders)
    #[serde(default)]
    pub endpoint_path: Option<String>,
    /// Extra static HTTP headers sent to upstream
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Default/static upstream parameter overrides injected by adapter or `{{param.*}}`
    #[serde(default)]
    pub static_params: HashMap<String, serde_json::Value>,
    /// Per-field value translation map (e.g., `voice`: `{ "narrator": "alloy" }`)
    #[serde(default)]
    pub param_value_map: HashMap<String, HashMap<String, String>>,
    /// Declarative JSON request template (`adapter = "template"`)
    #[serde(default)]
    pub request_template: Option<serde_json::Value>,
    /// Output mapping: `canonical_field -> "dot.path"` (`adapter = "template"`)
    #[serde(default)]
    pub response_map: HashMap<String, String>,
    /// Output serialization mode
    #[serde(default)]
    pub output_mode: TaskOutputMode,
    /// Per-target timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Whether this target is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Configured canonical AI Task Pipeline
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPipelineConfig {
    /// Public task ID mounted at `/v1/tasks/{id}`
    pub id: String,
    /// Canonical task category
    #[serde(default)]
    pub task_type: TaskType,
    /// Optional human description
    #[serde(default)]
    pub description: Option<String>,
    /// Target selection strategy across `targets`
    #[serde(default)]
    pub strategy: LlmRoutingStrategy,
    /// Optional canonical JSON schema describing expected input fields
    #[serde(default)]
    pub input_schema: Option<serde_json::Value>,
    /// Optional canonical JSON schema describing normalized output fields
    #[serde(default)]
    pub output_schema: Option<serde_json::Value>,
    /// Upstream targets & parameter mappings
    #[serde(default)]
    pub targets: Vec<TaskTargetConfig>,
    /// Per-task failure cooldown override in seconds
    #[serde(default)]
    pub cooldown_seconds: Option<u64>,
    /// Max retries across targets
    #[serde(default)]
    pub max_retries: Option<u32>,
    /// Whether this task is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_tasks_path_prefix() -> String {
    "/v1/tasks".to_string()
}

/// Task-based Unified AI Gateway configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskGatewayConfig {
    /// Whether unified task endpoints are enabled
    #[serde(default)]
    pub enabled: bool,
    /// Mount prefix (default: "/v1/tasks")
    #[serde(default = "default_tasks_path_prefix")]
    pub path_prefix: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_llm_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown seconds for failing task targets
    #[serde(default = "default_llm_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Default max fallback retries per task call
    #[serde(default = "default_llm_max_retries")]
    pub default_max_retries: u32,
    /// Configured task pipelines
    #[serde(default)]
    pub pipelines: Vec<TaskPipelineConfig>,
}

impl Default for TaskGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path_prefix: default_tasks_path_prefix(),
            default_timeout_seconds: default_llm_timeout(),
            default_cooldown_seconds: default_llm_cooldown(),
            default_max_retries: default_llm_max_retries(),
            pipelines: Vec::new(),
        }
    }
}

impl TaskGatewayConfig {
    /// Mount prefix without a trailing slash (e.g., "/v1/tasks")
    pub fn base_path(&self) -> String {
        self.path_prefix.trim_end_matches('/').to_string()
    }
}

fn default_model_list_ttl_hours() -> u64 {
    24
}

fn default_capture_retention_days() -> u32 {
    7
}

fn default_capture_max_storage_mb() -> u64 {
    1024
}

fn default_capture_max_body_kb() -> usize {
    256
}

fn default_capture_queue_size() -> usize {
    1000
}

fn default_capture_sample_rate() -> f64 {
    1.0
}

fn default_capture_redact_headers() -> Vec<String> {
    vec![
        "authorization".to_string(),
        "x-api-key".to_string(),
        "api-key".to_string(),
        "x-goog-api-key".to_string(),
        "cookie".to_string(),
    ]
}

fn default_capture_redact_patterns() -> Vec<String> {
    vec!["email".to_string(), "phone".to_string(), "card".to_string()]
}

/// Rule matching which requests to capture when `[capture]` is enabled
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRuleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default = "default_capture_sample_rate")]
    pub sample_rate: f64,
    #[serde(default)]
    pub only_errors: bool,
    #[serde(default)]
    pub include_stream_chunks: bool,
    #[serde(default)]
    pub include_binary: bool,
}

impl Default for CaptureRuleConfig {
    fn default() -> Self {
        Self {
            gateway: None,
            combo: None,
            virtual_key: None,
            status: None,
            sample_rate: 1.0,
            only_errors: false,
            include_stream_chunks: false,
            include_binary: false,
        }
    }
}

/// Opt-in full request/response & upstream attempt capture settings (`[capture]`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub include_stream_chunks: bool,
    #[serde(default)]
    pub include_binary: bool,
    #[serde(default)]
    pub only_errors: bool,
    #[serde(default = "default_capture_retention_days")]
    pub retention_days: u32,
    #[serde(default = "default_capture_max_storage_mb")]
    pub max_storage_mb: u64,
    #[serde(default = "default_capture_max_body_kb")]
    pub max_body_kb: usize,
    #[serde(default = "default_capture_queue_size")]
    pub queue_size: usize,
    #[serde(default = "default_capture_redact_headers")]
    pub redact_headers: Vec<String>,
    #[serde(default)]
    pub redact_json_paths: Vec<String>,
    #[serde(default = "default_capture_redact_patterns")]
    pub redact_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<CaptureRuleConfig>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            include_stream_chunks: false,
            include_binary: false,
            only_errors: false,
            retention_days: default_capture_retention_days(),
            max_storage_mb: default_capture_max_storage_mb(),
            max_body_kb: default_capture_max_body_kb(),
            queue_size: default_capture_queue_size(),
            redact_headers: default_capture_redact_headers(),
            redact_json_paths: Vec::new(),
            redact_patterns: default_capture_redact_patterns(),
            rules: Vec::new(),
        }
    }
}

fn default_oauth_refresh_interval() -> u64 {
    30
}

fn default_oauth_inject_header() -> String {
    "Authorization".to_string()
}

fn default_oauth_inject_prefix() -> String {
    "Bearer ".to_string()
}

/// Global OAuth settings (`[oauth]`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthGlobalConfig {
    /// External base URL used to construct browser OAuth callback `redirect_uri` (`{public_base_url}{ui.path}/oauth/callback`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_base_url: Option<String>,
    /// Background proactive refresh check interval in seconds (default: 30)
    #[serde(default = "default_oauth_refresh_interval")]
    pub refresh_interval_seconds: u64,
}

impl Default for OAuthGlobalConfig {
    fn default() -> Self {
        Self {
            public_base_url: None,
            refresh_interval_seconds: default_oauth_refresh_interval(),
        }
    }
}

/// Supported OAuth 2.0 / OAuth 2.1 grant types for `[oauth_pools.<id>]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthGrantType {
    #[default]
    AuthorizationCode,
    McpDiscovery,
    ClientCredentials,
    GoogleServiceAccount,
    StaticToken,
}

impl OAuthGrantType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AuthorizationCode => "authorization_code",
            Self::McpDiscovery => "mcp_discovery",
            Self::ClientCredentials => "client_credentials",
            Self::GoogleServiceAccount => "google_service_account",
            Self::StaticToken => "static_token",
        }
    }

    pub fn requires_browser(&self) -> bool {
        matches!(self, Self::AuthorizationCode | Self::McpDiscovery)
    }
}

/// Strategy to select among active connections in an OAuth pool
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthPoolStrategy {
    #[default]
    Failover,
    RoundRobin,
    LeastUsed,
}

/// How an OAuth access token is injected into upstream HTTP requests
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthInjectConfig {
    #[serde(default = "default_oauth_inject_header")]
    pub header: String,
    #[serde(default = "default_oauth_inject_prefix")]
    pub prefix: String,
}

impl Default for OAuthInjectConfig {
    fn default() -> Self {
        Self {
            header: default_oauth_inject_header(),
            prefix: default_oauth_inject_prefix(),
        }
    }
}

/// Configuration for a single `[oauth_pools.<id>]` pool.
/// Secrets like access tokens / refresh tokens / private keys live encrypted in SQLite, never here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthPoolConfig {
    #[serde(default)]
    pub grant: OAuthGrantType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default)]
    pub strategy: OAuthPoolStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Per-pool redirect URI overriding `{oauth.public_base_url}{ui.path}/oauth/callback`.
    /// Needed for installed-app clients (e.g. Google desktop/CLI clients) that only accept
    /// loopback redirects: the user pastes the redirected URL back into the UI to finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub inject: OAuthInjectConfig,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl Default for OAuthPoolConfig {
    fn default() -> Self {
        Self {
            grant: OAuthGrantType::default(),
            preset: None,
            strategy: OAuthPoolStrategy::default(),
            client_id: None,
            client_secret: None,
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: None,
            redirect_uri: None,
            scopes: Vec::new(),
            inject: OAuthInjectConfig::default(),
            extra_headers: HashMap::new(),
            description: None,
            enabled: true,
        }
    }
}

fn default_live_max_sessions() -> u32 {
    64
}

fn default_live_max_sessions_per_key() -> u32 {
    16
}

fn default_live_setup_timeout_seconds() -> u64 {
    10
}

fn default_live_idle_timeout_seconds() -> u64 {
    300
}

fn default_live_max_frame_bytes() -> usize {
    4 * 1024 * 1024
}

fn default_live_queue_capacity() -> usize {
    128
}

/// Global settings for `live` WebSocket gateway groups (`[live]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveGatewayConfig {
    #[serde(default = "default_live_max_sessions")]
    pub max_sessions: u32,
    #[serde(default = "default_live_max_sessions_per_key")]
    pub max_sessions_per_key: u32,
    #[serde(default = "default_live_setup_timeout_seconds")]
    pub setup_timeout_seconds: u64,
    #[serde(default = "default_live_idle_timeout_seconds")]
    pub idle_timeout_seconds: u64,
    #[serde(default = "default_live_max_frame_bytes")]
    pub max_frame_bytes: usize,
    #[serde(default = "default_live_queue_capacity")]
    pub queue_capacity: usize,
}

impl Default for LiveGatewayConfig {
    fn default() -> Self {
        Self {
            max_sessions: default_live_max_sessions(),
            max_sessions_per_key: default_live_max_sessions_per_key(),
            setup_timeout_seconds: default_live_setup_timeout_seconds(),
            idle_timeout_seconds: default_live_idle_timeout_seconds(),
            max_frame_bytes: default_live_max_frame_bytes(),
            queue_capacity: default_live_queue_capacity(),
        }
    }
}

/// Retention of gateway-managed Responses conversations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponsesConfig {
    pub retention_days: u32,
}

impl Default for ResponsesConfig {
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
    /// Global OAuth settings (`[oauth]`)
    #[serde(default)]
    pub oauth: OAuthGlobalConfig,
    /// OAuth credential pools (`[oauth_pools.<id>]`)
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub oauth_pools: IndexMap<String, OAuthPoolConfig>,
    /// Global live realtime WebSocket gateway settings (`[live]`)
    #[serde(default)]
    pub live: LiveGatewayConfig,
    #[serde(default)]
    pub responses: ResponsesConfig,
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
            oauth: OAuthGlobalConfig::default(),
            oauth_pools: IndexMap::new(),
            live: LiveGatewayConfig::default(),
            responses: ResponsesConfig::default(),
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
        let mut config: GatewayConfig = toml::from_str(s)?;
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

    /// Validate an `oauth_pool` reference for mutual exclusivity and grant compatibility
    fn validate_oauth_pool_ref(
        &self,
        owner: &str,
        oauth_pool: Option<&str>,
        has_api_key: bool,
        has_api_keys: bool,
        has_api_key_pool: bool,
        allow_mcp_discovery: bool,
    ) -> anyhow::Result<()> {
        let Some(pool_id) = oauth_pool.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let Some(pool) = self.oauth_pools.get(pool_id) else {
            anyhow::bail!("{} references unknown OAuth pool '{}'", owner, pool_id);
        };
        if has_api_key || has_api_keys || has_api_key_pool {
            anyhow::bail!(
                "{} cannot combine 'oauth_pool' with api_key, api_keys, or api_key_pool",
                owner
            );
        }
        if !allow_mcp_discovery && pool.grant == OAuthGrantType::McpDiscovery {
            anyhow::bail!(
                "{} cannot use OAuth pool '{}' with grant 'mcp_discovery' (only MCP servers support mcp_discovery)",
                owner,
                pool_id
            );
        }
        Ok(())
    }

    /// Validate the configuration
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.responses.retention_days == 0 {
            anyhow::bail!("responses.retention_days must be greater than zero");
        }
        // Validate [oauth] and [oauth_pools]
        if let Some(ref base) = self.oauth.public_base_url {
            let trimmed = base.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
            {
                anyhow::bail!(
                    "oauth.public_base_url must start with http:// or https://, got '{}'",
                    base
                );
            }
        }
        for (pool_id, pool) in &self.oauth_pools {
            if pool_id.trim().is_empty() {
                anyhow::bail!("OAuth pool id cannot be empty");
            }
            if pool.inject.header.trim().is_empty() {
                anyhow::bail!("OAuth pool '{}' inject.header cannot be empty", pool_id);
            }
            for (label, maybe_url) in [
                ("authorize_url", &pool.authorize_url),
                ("token_url", &pool.token_url),
                ("revoke_url", &pool.revoke_url),
                ("userinfo_url", &pool.userinfo_url),
                ("resource", &pool.resource),
            ] {
                if let Some(raw) = maybe_url {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with("http://")
                        && !trimmed.starts_with("https://")
                    {
                        anyhow::bail!(
                            "OAuth pool '{}' {} must start with http:// or https://, got '{}'",
                            pool_id,
                            label,
                            raw
                        );
                    }
                }
            }
        }

        // Check that all routes reference valid API key pools / OAuth pools
        for route in &self.routes {
            for plugin in &route.plugins {
                plugin
                    .validate()
                    .map_err(|err| anyhow::anyhow!("Route '{}': {}", route.path, err))?;
            }
            if let Some(pool_name) = &route.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "Route '{}' references unknown API key pool '{}'",
                        route.path,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("Route '{}'", route.path),
                route.oauth_pool.as_deref(),
                false,
                false,
                route
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                false,
            )?;
        }

        // Check that all API key pools have at least one enabled key
        for (name, pool) in &self.api_key_pools {
            let enabled_keys: Vec<_> = pool.keys.iter().filter(|k| k.enabled).collect();
            if enabled_keys.is_empty() {
                anyhow::bail!("API key pool '{}' has no enabled keys", name);
            }
        }

        // Check that server references valid routes
        for route_ref in &self.server.routes {
            let route_exists = self.routes.iter().any(|r| {
                r.name.as_ref().map(|n| n == route_ref).unwrap_or(false) || r.path == *route_ref
            });
            if !route_exists {
                anyhow::bail!(
                    "Server '{}' references unknown route '{}'",
                    self.server
                        .name
                        .as_deref()
                        .unwrap_or(&format!("{}:{}", self.server.host, self.server.port)),
                    route_ref
                );
            }
        }

        // Validate capture configuration
        if self.capture.max_body_kb == 0 {
            anyhow::bail!("capture.max_body_kb must be >= 1");
        }
        if self.capture.queue_size == 0 {
            anyhow::bail!("capture.queue_size must be >= 1");
        }
        for (idx, rule) in self.capture.rules.iter().enumerate() {
            if !rule.sample_rate.is_finite() || !(0.0..=1.0).contains(&rule.sample_rate) {
                anyhow::bail!(
                    "capture.rules[{}].sample_rate must be between 0.0 and 1.0, got {}",
                    idx,
                    rule.sample_rate
                );
            }
        }
        for pat in &self.capture.redact_patterns {
            let trimmed = pat.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !matches!(trimmed, "email" | "phone" | "card") {
                if let Err(e) = regex::Regex::new(trimmed) {
                    anyhow::bail!(
                        "Invalid regex in capture.redact_patterns ('{}'): {}",
                        pat,
                        e
                    );
                }
            }
        }

        self.alerts.validate()?;

        // Validate master access token configuration
        self.budget.validate()?;
        if self.master_access_token.enabled && self.master_access_token.tokens.is_empty() {
            anyhow::bail!("Master access token guard is enabled but no tokens are configured");
        }

        // Validate web UI configuration
        if self.ui.enabled {
            let base = self.ui.base_path();
            if !self.ui.path.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "UI path must start with '/' and cannot be the root path, got '{}'",
                    self.ui.path
                );
            }
        }

        // Validate static file configuration
        for static_file in &self.static_files {
            if !static_file.enabled {
                continue;
            }
            if static_file.path.is_empty() || !static_file.path.starts_with('/') {
                anyhow::bail!(
                    "Static file path must start with '/' but got '{}'",
                    static_file.path
                );
            }
            if static_file.assets.trim().is_empty() {
                anyhow::bail!("Static file assets path cannot be empty");
            }
        }

        // Validate LLM router configuration
        if self.llm.enabled {
            let base = self.llm.base_path();
            if !self.llm.path_prefix.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "LLM path_prefix must start with '/' and cannot be the root path, got '{}'",
                    self.llm.path_prefix
                );
            }
        }

        for (name, pool) in &self.api_key_pools {
            if !pool.keys.iter().all(|key| key.limits.validate()) {
                anyhow::bail!("Invalid upstream quota for key pool '{}'", name);
            }
        }

        for (name, provider) in &self.llm.providers {
            if !provider.api_key_limits.validate()
                || !provider.api_keys.iter().all(|key| key.limits.validate())
            {
                anyhow::bail!("Invalid upstream key quota for provider '{}'", name);
            }
            let url = provider.base_url.trim();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                anyhow::bail!(
                    "LLM provider '{}' base_url must start with http:// or https://, got '{}'",
                    name,
                    provider.base_url
                );
            }
            if let Some(pool_name) = &provider.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "LLM provider '{}' references unknown API key pool '{}'",
                        name,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("LLM provider '{}'", name),
                provider.oauth_pool.as_deref(),
                provider
                    .api_key
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                !provider.api_keys.is_empty(),
                provider
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                false,
            )?;
            if !provider.api_keys.is_empty() {
                for (idx, k) in provider.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "LLM provider '{}' api_keys[{}] key cannot be empty",
                            name,
                            idx
                        );
                    }
                }
                if provider.enabled && !provider.api_keys.iter().any(|k| k.enabled) {
                    anyhow::bail!(
                        "LLM provider '{}' has api_keys configured but none are enabled",
                        name
                    );
                }
            }
        }

        for (target, pricing) in &self.llm.prompt_cache_pricing {
            let valid_target = target.split_once('/').is_some_and(|(provider, model)| {
                self.llm.providers.contains_key(provider) && !model.trim().is_empty()
            });
            let valid_prices = [
                Some(pricing.input_per_million),
                Some(pricing.cache_read_per_million),
                pricing.cache_write_per_million,
                pricing.cache_write_long_per_million,
                Some(pricing.output_per_million),
            ]
            .into_iter()
            .flatten()
            .all(|price| price.is_finite() && price >= 0.0);
            if !valid_target || !valid_prices {
                anyhow::bail!("Invalid prompt cache pricing for target '{}'", target);
            }
        }

        let mut seen_models = std::collections::HashSet::new();
        for model in &self.llm.models {
            let id = model.id.trim();
            if id.is_empty() {
                anyhow::bail!("LLM model id cannot be empty");
            }
            if !seen_models.insert(id.to_string()) {
                anyhow::bail!("Duplicate LLM model id '{}'", id);
            }
            for target in &model.targets {
                if !self.llm.providers.contains_key(&target.provider) {
                    anyhow::bail!(
                        "LLM model '{}' target references unknown provider '{}'",
                        model.id,
                        target.provider
                    );
                }
            }
        }

        if let Some(auto) = &self.llm.auto_routing {
            if !self
                .llm
                .providers
                .get(&auto.decision_provider)
                .is_some_and(|provider| {
                    matches!(
                        provider.format,
                        ProviderFormat::Gemini | ProviderFormat::GeminiDecision
                    )
                })
            {
                anyhow::bail!(
                    "LLM auto_routing.decision_provider must name a configured Gemini provider"
                );
            }
            if !(0.5..=1.0).contains(&auto.fast_threshold)
                || !(1..=10_000).contains(&auto.timeout_ms)
            {
                anyhow::bail!("LLM auto_routing requires fast_threshold in [0.5, 1.0] and timeout_ms in [1, 10000]");
            }
            let model = self
                .llm
                .models
                .iter()
                .find(|model| model.id == "auto")
                .ok_or_else(|| {
                    anyhow::anyhow!("LLM auto_routing requires a virtual model with id 'auto'")
                })?;
            if self.llm.models.iter().any(|other| {
                other.id != "auto" && other.aliases.iter().any(|alias| alias == "auto")
            }) {
                anyhow::bail!("LLM auto_routing reserves the model ID 'auto'");
            }
            if model.targets.iter().any(|target| {
                !matches!(target.priority, 1 | 2)
                    || !self
                        .llm
                        .is_auto_chat_target(&target.provider, &target.model)
            }) {
                anyhow::bail!("LLM auto model inline targets must be chat targets in tier 1 (strong) or tier 2 (fast)");
            }
            for (priority, tier) in [(1, "strong"), (2, "fast")] {
                if let Some(id) = auto.combo_for_tier(priority) {
                    if !self.llm.has_auto_chat_combo(id) {
                        anyhow::bail!("LLM auto_routing.{tier}_combo must name an existing chat combo other than 'auto'");
                    }
                } else if (priority == 1 || auto.strategy == AutoRoutingStrategy::Difficulty)
                    && !model
                        .targets
                        .iter()
                        .any(|target| target.priority == priority)
                {
                    anyhow::bail!("LLM auto model requires an inline chat target or a combo for the {tier} tier");
                }
            }
            if auto.strategy == AutoRoutingStrategy::CustomRules {
                if !(1..=20).contains(&auto.rules.len()) {
                    anyhow::bail!("LLM custom auto routing requires 1 to 20 rules");
                }
                for (index, rule) in auto.rules.iter().enumerate() {
                    if rule.condition.trim().is_empty()
                        || rule.condition.len() > 1024
                        || !self.llm.has_auto_chat_combo(&rule.combo)
                    {
                        anyhow::bail!("LLM auto routing rule {} requires a condition (up to 1024 bytes) and a chat combo other than 'auto'", index + 1);
                    }
                }
            }
        }

        // Validate MCP gateway configuration
        if self.mcp.enabled {
            let base = self.mcp.base_path();
            if !self.mcp.path.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "MCP path must start with '/' and cannot be root, got '{}'",
                    self.mcp.path
                );
            }
        }

        for (name, server) in &self.mcp.servers {
            let url = server.url.trim();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                anyhow::bail!(
                    "MCP server '{}' url must start with http:// or https://, got '{}'",
                    name,
                    server.url
                );
            }
            if let Some(pool_name) = &server.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "MCP server '{}' references unknown API key pool '{}'",
                        name,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("MCP server '{}'", name),
                server.oauth_pool.as_deref(),
                server
                    .api_key
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                !server.api_keys.is_empty(),
                server
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                true,
            )?;
            if !server.api_keys.is_empty() {
                for (idx, k) in server.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "MCP server '{}' api_keys[{}] key cannot be empty",
                            name,
                            idx
                        );
                    }
                }
                if server.enabled && !server.api_keys.iter().any(|k| k.enabled) {
                    anyhow::bail!(
                        "MCP server '{}' has api_keys configured but none are enabled",
                        name
                    );
                }
            }
        }

        // Validate Task gateway configuration
        if self.tasks.enabled {
            let base = self.tasks.base_path();
            if !self.tasks.path_prefix.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "Tasks path_prefix must start with '/' and cannot be root, got '{}'",
                    self.tasks.path_prefix
                );
            }
        }

        let mut seen_tasks = std::collections::HashSet::new();
        for pipeline in &self.tasks.pipelines {
            let id = pipeline.id.trim();
            if id.is_empty() {
                anyhow::bail!("Task pipeline id cannot be empty");
            }
            if !seen_tasks.insert(id.to_string()) {
                anyhow::bail!("Duplicate task pipeline id '{}'", id);
            }
            for (idx, target) in pipeline.targets.iter().enumerate() {
                if !target.api_keys.iter().all(|key| key.limits.validate()) {
                    anyhow::bail!(
                        "Invalid upstream key quota for task '{}' target[{}]",
                        pipeline.id,
                        idx
                    );
                }
                if let Some(ref prov) = target.provider {
                    if !self.llm.providers.contains_key(prov) {
                        anyhow::bail!(
                            "Task '{}' target[{}] references unknown LLM provider '{}'",
                            pipeline.id,
                            idx,
                            prov
                        );
                    }
                } else if let Some(ref url) = target.url {
                    let trimmed = url.trim();
                    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                        anyhow::bail!(
                            "Task '{}' target[{}] url must start with http:// or https://, got '{}'",
                            pipeline.id,
                            idx,
                            url
                        );
                    }
                } else {
                    anyhow::bail!(
                        "Task '{}' target[{}] must specify either 'provider' or 'url'",
                        pipeline.id,
                        idx
                    );
                }

                if let Some(ref pool_name) = target.api_key_pool {
                    if !self.api_key_pools.contains_key(pool_name) {
                        anyhow::bail!(
                            "Task '{}' target[{}] references unknown API key pool '{}'",
                            pipeline.id,
                            idx,
                            pool_name
                        );
                    }
                }
                self.validate_oauth_pool_ref(
                    &format!("Task '{}' target[{}]", pipeline.id, idx),
                    target.oauth_pool.as_deref(),
                    target
                        .api_key
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    !target.api_keys.is_empty(),
                    target
                        .api_key_pool
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    false,
                )?;
                for (k_idx, k) in target.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "Task '{}' target[{}] api_keys[{}] key cannot be empty",
                            pipeline.id,
                            idx,
                            k_idx
                        );
                    }
                }
            }
        }

        self.validate_gateways()?;

        Ok(())
    }

    fn validate_gateways(&self) -> anyhow::Result<()> {
        let mut used_paths: HashMap<String, String> = HashMap::new();
        if self.health.enabled {
            used_paths.insert(
                self.health.path.trim_end_matches('/').to_string(),
                "health".into(),
            );
        }
        if self.metrics.enabled {
            used_paths.insert(
                self.metrics.path.trim_end_matches('/').to_string(),
                "metrics".into(),
            );
        }
        if self.admin.enabled {
            used_paths.insert(
                self.admin.path.trim_end_matches('/').to_string(),
                "admin".into(),
            );
        }
        if self.ui.enabled {
            used_paths.insert(self.ui.base_path(), "ui".into());
        }
        if self.mcp.enabled {
            used_paths.insert(self.mcp.base_path(), "mcp".into());
        }
        for r in &self.routes {
            if r.enabled {
                let p = r
                    .path
                    .trim_end_matches('/')
                    .trim_end_matches("/*")
                    .to_string();
                if !p.is_empty() {
                    used_paths.insert(p, format!("route:{}", r.path));
                }
            }
        }

        for (group_id, group) in &self.gateways {
            let trimmed_id = group_id.trim();
            if trimmed_id.is_empty()
                || !trimmed_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                anyhow::bail!(
                    "Gateway group id '{}' must be non-empty and contain only ASCII letters, digits, '-' or '_'",
                    group_id
                );
            }

            let eff_path = group.effective_path(group_id);
            if !eff_path.starts_with('/') || eff_path == "/" {
                anyhow::bail!(
                    "Gateway '{}' path must start with '/' and cannot be root, got '{}'",
                    group_id,
                    eff_path
                );
            }
            if group.enabled {
                if let Some(conflict) =
                    used_paths.insert(eff_path.clone(), format!("gateway:{}", group_id))
                {
                    anyhow::bail!(
                        "Gateway '{}' path '{}' conflicts with '{}'",
                        group_id,
                        eff_path,
                        conflict
                    );
                }
            }

            if group.kind != GatewayKind::Llm && group.ingress.iter().any(|i| i == "anthropic") {
                anyhow::bail!(
                    "Gateway '{}' (kind '{}') cannot enable 'anthropic' ingress (allowed for 'llm' only)",
                    group_id,
                    group.kind.as_str()
                );
            }

            for (prov_name, prov) in &group.providers {
                if !prov.format.is_valid_for_kind(group.kind) {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' uses format '{}' which is not valid for kind '{}'",
                        group_id,
                        prov_name,
                        prov.format.as_str(),
                        group.kind.as_str()
                    );
                }
                if !prov.api_key_limits.validate()
                    || !prov.api_keys.iter().all(|k| k.limits.validate())
                {
                    anyhow::bail!(
                        "Invalid upstream key quota for gateway '{}' provider '{}'",
                        group_id,
                        prov_name
                    );
                }
                let url = prov.base_url.trim();
                if prov.format == GatewayProviderFormat::GeminiCli && prov.oauth_pool.is_none() {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' with format 'gemini_cli' requires oauth_pool (a Google OAuth pool)",
                        group_id,
                        prov_name
                    );
                }
                let allow_empty_url = (prov.format == GatewayProviderFormat::CloudflareClef
                    || prov.format == GatewayProviderFormat::GeminiCli
                    || prov.format == GatewayProviderFormat::Decision
                    || prov.format == GatewayProviderFormat::EdgeTts
                    || prov.format == GatewayProviderFormat::GoogleTts
                    || prov.format == GatewayProviderFormat::GeminiInteractions
                    || group.kind == GatewayKind::Live)
                    && url.is_empty();
                let valid_scheme = url.starts_with("http://")
                    || url.starts_with("https://")
                    || ((group.kind == GatewayKind::Live
                        || prov.format == GatewayProviderFormat::EdgeTts)
                        && (url.starts_with("ws://") || url.starts_with("wss://")));
                if !allow_empty_url && !valid_scheme {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' base_url must start with http:// or https://, got '{}'",
                        group_id,
                        prov_name,
                        prov.base_url
                    );
                }
                if let Some(pool_name) = &prov.api_key_pool {
                    if !self.api_key_pools.contains_key(pool_name) {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' references unknown API key pool '{}'",
                            group_id,
                            prov_name,
                            pool_name
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::CloudflareClef
                    && url.contains("/accounts/")
                {
                    let has_inline_acct = prov.api_keys.iter().any(|k| {
                        k.enabled
                            && k.account_id
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty())
                    });
                    let has_pool_acct = prov
                        .api_key_pool
                        .as_deref()
                        .and_then(|pool_name| self.api_key_pools.get(pool_name))
                        .is_some_and(|pool| {
                            pool.keys.iter().any(|k| {
                                k.enabled
                                    && k.account_id
                                        .as_deref()
                                        .is_some_and(|s| !s.trim().is_empty())
                            })
                        });
                    if has_inline_acct || has_pool_acct {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' has '/accounts/' in base_url while keys specify 'account_id' — embedding an account in base_url overrides per-key multi-account routing; use base_url = \"https://api.cloudflare.com/client/v4\" (or leave empty) instead",
                            group_id,
                            prov_name
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::CloudflareClef
                    && !url.contains("/accounts/")
                {
                    let provider_acct = prov
                        .account_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if !prov.api_keys.is_empty() {
                        for (k_idx, k) in prov.api_keys.iter().enumerate() {
                            if !k.enabled {
                                continue;
                            }
                            let has_acct = k
                                .account_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .or(provider_acct)
                                .is_some();
                            if !has_acct {
                                let label = k
                                    .label
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("key#{}", k_idx + 1));
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' key '{}' is missing 'account_id' (set on key or provider)",
                                    group_id,
                                    prov_name,
                                    label
                                );
                            }
                        }
                    } else if let Some(pool_name) = &prov.api_key_pool {
                        if let Some(pool) = self.api_key_pools.get(pool_name) {
                            for (k_idx, k) in pool.keys.iter().enumerate() {
                                if !k.enabled {
                                    continue;
                                }
                                let has_acct = k
                                    .account_id
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .or(provider_acct)
                                    .is_some();
                                if !has_acct {
                                    anyhow::bail!(
                                        "Gateway '{}' provider '{}' pool '{}' key #{} is missing 'account_id' (set on pool key or provider)",
                                        group_id,
                                        prov_name,
                                        pool_name,
                                        k_idx + 1
                                    );
                                }
                            }
                        }
                    } else if prov.enabled && provider_acct.is_none() {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' requires 'account_id' (or '/accounts/{{id}}' in base_url)",
                            group_id,
                            prov_name
                        );
                    }
                }
                self.validate_oauth_pool_ref(
                    &format!("Gateway '{}' provider '{}'", group_id, prov_name),
                    prov.oauth_pool.as_deref(),
                    prov.api_key
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    !prov.api_keys.is_empty(),
                    prov.api_key_pool
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    false,
                )?;
                for (k_idx, k) in prov.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' api_keys[{}] key cannot be empty",
                            group_id,
                            prov_name,
                            k_idx
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::Decision {
                    // Cycle safety: GatewayKind::Decision only calls upstream LLM/Decision providers
                    // and never routes back to GatewayKind::Rerank, so no loop is possible.
                    let resolved_dec = match prov
                        .decision_gateway
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(dec_id) => {
                            let Some(dec_gw) = self.gateways.get(dec_id) else {
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' references unknown decision_gateway '{}'",
                                    group_id,
                                    prov_name,
                                    dec_id
                                );
                            };
                            if dec_gw.kind != GatewayKind::Decision {
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' decision_gateway '{}' must have kind 'decision', got '{}'",
                                    group_id,
                                    prov_name,
                                    dec_id,
                                    dec_gw.kind.as_str()
                                );
                            }
                            dec_gw
                        }
                        None => self
                            .default_gateway_for_kind(GatewayKind::Decision)
                            .map(|(_, g)| g)
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Gateway '{}' provider '{}' requires a default 'decision' gateway (or set decision_gateway)",
                                    group_id,
                                    prov_name
                                )
                            })?,
                    };
                    let _ = resolved_dec;

                    if let Some(ref cfg) = prov.decision_rerank {
                        if cfg.concurrency == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.concurrency must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.max_documents == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.max_documents must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.max_doc_chars == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.max_doc_chars must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if !(1..=1000).contains(&cfg.batch_max_questions) {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.batch_max_questions must be in 1..=1000",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.batch_max_chars == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.batch_max_chars must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.instructions.trim().is_empty() {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.instructions cannot be empty",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.mode == DecisionRerankMode::Graded
                            && (cfg.levels.len() < 2
                                || cfg.levels.iter().any(|l| l.trim().is_empty()))
                        {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.levels must have at least 2 non-empty entries when mode = 'graded'",
                                group_id,
                                prov_name
                            );
                        }
                    }
                }
                if prov.enabled
                    && !prov.api_keys.is_empty()
                    && !prov.api_keys.iter().any(|k| k.enabled)
                {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' has api_keys configured but none are enabled",
                        group_id,
                        prov_name
                    );
                }
            }

            let mut seen_names = std::collections::HashSet::new();
            for combo in &group.combos {
                if let Some(tools) = &combo.mcp_tools {
                    use gateways::McpToolLoopConfig;
                    if group.kind != GatewayKind::Llm || combo.strategy == LlmRoutingStrategy::Split
                    {
                        anyhow::bail!("Gateway '{}' combo '{}' supports MCP tools only on non-Split LLM combos", group_id, combo.id);
                    }
                    if !(1..=McpToolLoopConfig::MAX_STEPS).contains(&tools.max_steps)
                        || !(1..=McpToolLoopConfig::MAX_STEP_TIMEOUT_SECONDS)
                            .contains(&tools.step_timeout_seconds)
                        || tools.servers.len() > McpToolLoopConfig::MAX_SERVERS
                        || tools
                            .servers
                            .iter()
                            .any(|server| !self.mcp.servers.contains_key(server))
                        || tools.tools.iter().any(|tool| tool.trim().is_empty())
                    {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' has invalid MCP tool loop settings",
                            group_id,
                            combo.id
                        );
                    }
                }

                let cid = combo.id.trim();
                if cid.is_empty() {
                    anyhow::bail!("Gateway '{}' combo id cannot be empty", group_id);
                }
                if !seen_names.insert(cid.to_string()) {
                    anyhow::bail!(
                        "Gateway '{}' has duplicate combo id/alias '{}'",
                        group_id,
                        cid
                    );
                }
                if let Some(cache) = &combo.cache {
                    let invalid = |reason: &str| {
                        anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' cache {reason}")
                    };
                    if group.kind != GatewayKind::Llm {
                        return Err(invalid("is supported only for LLM combos"));
                    }
                    if cache.ttl_secs == 0 || cache.ttl_secs > (i64::MAX as u64 / 1000) {
                        return Err(invalid("ttl_secs is out of range"));
                    }
                    if cache.max_entries == 0 {
                        return Err(invalid("max_entries must be positive"));
                    }
                    if !(0.0..=1.0).contains(&cache.similarity_threshold) {
                        return Err(invalid("similarity_threshold must be between 0 and 1"));
                    }
                    if cache.semantic {
                        let embedding = cache
                            .embedding_gateway
                            .as_deref()
                            .and_then(|id| self.gateways.get(id))
                            .filter(|group| group.kind == GatewayKind::Embedding && group.enabled)
                            .ok_or_else(|| invalid("requires an enabled embedding gateway"))?;
                        if !embedding.combos.iter().any(|combo| {
                            combo.enabled
                                && Some(combo.id.as_str()) == cache.embedding_combo.as_deref()
                        }) {
                            return Err(invalid(
                                "requires an enabled combo in the embedding gateway",
                            ));
                        }
                    }
                }
                for alias in &combo.aliases {
                    let a = alias.trim();
                    if a.is_empty() {
                        anyhow::bail!("Gateway '{}' combo '{}' has empty alias", group_id, cid);
                    }
                    if !seen_names.insert(a.to_string()) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' alias '{}' conflicts with another combo id or alias",
                            group_id,
                            cid,
                            a
                        );
                    }
                }
                for target in &combo.targets {
                    if !group.providers.contains_key(&target.provider) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' target references unknown provider '{}' (must belong to the same group)",
                            group_id,
                            combo.id,
                            target.provider
                        );
                    }
                    if target.max_concurrent_sessions == Some(0) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' target '{}/{}' max_concurrent_sessions must be >= 1",
                            group_id,
                            combo.id,
                            target.provider,
                            target.model
                        );
                    }
                    for cost_opt in [
                        target.audio_input_cost_per_million,
                        target.audio_output_cost_per_million,
                        target.video_input_cost_per_million,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !cost_opt.is_finite() || cost_opt < 0.0 {
                            anyhow::bail!(
                                "Gateway '{}' combo '{}' target '{}/{}' has invalid negative or non-finite modality cost",
                                group_id,
                                combo.id,
                                target.provider,
                                target.model
                            );
                        }
                    }
                    if let Some(prov) = group.providers.get(&target.provider) {
                        if prov.format == GatewayProviderFormat::Decision {
                            let target_model = target.model.trim();
                            let dec_gw = prov
                                .decision_gateway
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .and_then(|id| self.gateways.get(id))
                                .or_else(|| {
                                    self.default_gateway_for_kind(GatewayKind::Decision)
                                        .map(|(_, g)| g)
                                });
                            let found_combo = dec_gw.is_some_and(|dg| {
                                dg.combos.iter().any(|c| {
                                    c.id == target_model
                                        || c.aliases.iter().any(|a| a == target_model)
                                })
                            });
                            if target_model.is_empty() || !found_combo {
                                anyhow::bail!(
                                    "Gateway '{}' combo '{}' target '{}/{}' must match a combo or alias in the target decision gateway",
                                    group_id,
                                    combo.id,
                                    target.provider,
                                    target.model
                                );
                            }
                        }
                    }
                }

                if combo.strategy == LlmRoutingStrategy::Split {
                    anyhow::ensure!(
                        group.kind == GatewayKind::Llm,
                        "Gateway '{group_id}' combo '{cid}' uses split outside an LLM gateway"
                    );
                    let split = combo.split.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{group_id}' combo '{cid}' requires a [split] block"
                        )
                    })?;
                    anyhow::ensure!(
                        (1..=32).contains(&split.max_subtasks)
                            && (1..=32).contains(&split.max_parallel)
                            && (1..=3600).contains(&split.timeout_secs)
                            && split
                                .subtask_max_tokens
                                .is_none_or(|limit| (1..=1_000_000).contains(&limit)),
                        "Gateway '{group_id}' combo '{cid}' has invalid split limits"
                    );
                    let aggregator = match split.merge {
                        crate::config::gateways::SplitMerge::Aggregate => Some(split.aggregator.as_deref().ok_or_else(|| {
                            anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' split aggregate requires an aggregator")
                        })?),
                        crate::config::gateways::SplitMerge::Join => None,
                    };
                    for stage in [
                        Some(split.planner.as_str()),
                        Some(split.worker.as_str()),
                        aggregator,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        let stage_combo = group.combos.iter().find(|candidate| candidate.id == stage && candidate.enabled)
                            .ok_or_else(|| anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' split references unknown or disabled combo '{stage}'"))?;
                        anyhow::ensure!(
                            !matches!(stage_combo.strategy, LlmRoutingStrategy::Split | LlmRoutingStrategy::Auto),
                            "Gateway '{group_id}' combo '{cid}' split cannot reference split or auto combo '{stage}' (cycle prevention)"
                        );
                        anyhow::ensure!(
                            !stage_combo.targets.iter().any(|target| {
                                target.enabled && group.providers.get(&target.provider).is_some_and(|provider| {
                                    provider.enabled && (provider.format == GatewayProviderFormat::GeminiInteractions
                                        || crate::llm::interactions::is_antigravity_model(&target.model))
                                })
                            }),
                            "Gateway '{group_id}' combo '{cid}' split stage '{stage}' cannot use Antigravity targets"
                        );
                        anyhow::ensure!(
                            stage_combo.targets.iter().any(|target| target.enabled && group.providers.get(&target.provider).is_some_and(|provider| {
                                let format = provider.format.to_provider_format();
                                provider.enabled && matches!(format, ProviderFormat::Openai | ProviderFormat::Anthropic | ProviderFormat::Gemini)
                                    && !crate::llm::catalog::is_gemini_decision_model(&target.model)
                            })),
                            "Gateway '{group_id}' combo '{cid}' split stage '{stage}' requires an enabled chat target"
                        );
                    }
                }

                if combo.strategy == LlmRoutingStrategy::Auto {
                    if group.kind != GatewayKind::Llm {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' uses strategy 'auto', which is only allowed in 'llm' gateways",
                            group_id,
                            combo.id
                        );
                    }
                    let auto = combo.auto.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{}' combo '{}' has strategy 'auto' without an [auto] config block",
                            group_id,
                            combo.id
                        )
                    })?;
                    if !(0.5..=1.0).contains(&auto.fast_threshold)
                        || !(1..=10_000).contains(&auto.timeout_ms)
                    {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto requires fast_threshold in [0.5, 1.0] and timeout_ms in [1, 10000]",
                            group_id,
                            combo.id
                        );
                    }
                    let dec_gw = self.gateways.get(&auto.decision_gateway).ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{}' combo '{}' auto.decision_gateway '{}' does not exist",
                            group_id,
                            combo.id,
                            auto.decision_gateway
                        )
                    })?;
                    if dec_gw.kind != GatewayKind::Decision {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto.decision_gateway '{}' must have kind 'decision'",
                            group_id,
                            combo.id,
                            auto.decision_gateway
                        );
                    }
                    if !dec_gw.combos.iter().any(|c| c.id == auto.decision_combo) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto.decision_combo '{}' not found in decision gateway '{}'",
                            group_id,
                            combo.id,
                            auto.decision_combo,
                            auto.decision_gateway
                        );
                    }
                    for ref_combo in [auto.fast_combo.as_deref(), auto.strong_combo.as_deref()]
                        .into_iter()
                        .flatten()
                        .chain(auto.rules.iter().map(|r| r.combo.as_str()))
                    {
                        let target_combo = group.combos.iter().find(|c| c.id == ref_combo).ok_or_else(|| {
                            anyhow::anyhow!(
                                "Gateway '{}' combo '{}' auto references unknown combo '{}' in the same group",
                                group_id,
                                combo.id,
                                ref_combo
                            )
                        })?;
                        if matches!(
                            target_combo.strategy,
                            LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split
                        ) {
                            anyhow::bail!(
                                "Gateway '{}' combo '{}' auto cannot target an 'auto' or 'split' combo '{}' (cycle prevention)",
                                group_id,
                                combo.id,
                                ref_combo
                            );
                        }
                    }
                }
            }
        }
        Ok(())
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
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = GatewayConfig::default();
        assert_eq!(config.server.host, "0.0.0.0");
        assert_eq!(config.server.port, 8080);
        assert!(config.metrics.enabled);
        assert!(config.health.enabled);
    }

    #[test]
    fn test_parse_config() {
        let toml = r#"
[server]
host = "127.0.0.1"
port = 3000
timeout = 60

[metrics]
enabled = true
path = "/metrics"

[health]
enabled = true
path = "/health"

[[static_files]]
enabled = true
path = "/admin"
assets = "frontend/dist"
rewrite = true

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
strip_prefix = true
api_key_pool = "default"
description = "API route"

[api_key_pools.default]
strategy = "round_robin"
header_name = "X-API-Key"
keys = [
    { key = "key1", weight = 2, enabled = true },
    { key = "key2", weight = 1, enabled = true },
]
"#;

        let config = GatewayConfig::parse(toml).unwrap();
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 3000);
        assert_eq!(config.routes.len(), 1);
        assert_eq!(config.static_files.len(), 1);
        assert_eq!(config.static_files[0].path, "/admin");
        assert_eq!(config.routes[0].path, "/api/*");
        assert!(config.api_key_pools.contains_key("default"));
        assert_eq!(config.api_key_pools["default"].keys.len(), 2);
    }

    #[test]
    fn test_invalid_pool_reference() {
        let toml = r#"
[[routes]]
path = "/api/*"
target = "http://localhost:8081"
api_key_pool = "nonexistent"
"#;

        let result = GatewayConfig::parse(toml);
        assert!(result.is_err());
    }

    #[test]
    fn test_server_with_all_routes() {
        let toml = r#"
[server]
name = "main-server"
host = "0.0.0.0"
port = 8080
# No routes specified - should use all enabled routes

[[routes]]
path = "/api/v1/*"
target = "http://localhost:3001"

[[routes]]
path = "/api/v2/*"
target = "http://localhost:3002"
"#;

        let config = GatewayConfig::parse(toml).unwrap();
        let routes = config.routes_for_server(&config.server);
        assert_eq!(routes.len(), 2);
    }

    #[test]
    fn test_invalid_server_route_reference() {
        let toml = r#"
[server]
name = "main-server"
host = "0.0.0.0"
port = 8080
routes = ["nonexistent-route"]

[[routes]]
name = "api-v1"
path = "/api/v1/*"
target = "http://localhost:3001"
"#;

        let result = GatewayConfig::parse(toml);
        assert!(result.is_err());
    }

    #[test]
    fn test_master_access_token_default() {
        let config = GatewayConfig::default();
        assert!(!config.master_access_token.enabled);
        assert_eq!(config.master_access_token.header_name, "Authorization");
        assert!(config.master_access_token.tokens.is_empty());
    }

    #[test]
    fn test_master_access_token_parse() {
        let toml = r#"
[master_access_token]
enabled = true
header_name = "X-Gateway-Token"
tokens = ["token1", "token2"]

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
"#;

        let config = GatewayConfig::parse(toml).unwrap();
        assert!(config.master_access_token.enabled);
        assert_eq!(config.master_access_token.header_name, "X-Gateway-Token");
        assert_eq!(config.master_access_token.tokens.len(), 2);
        assert_eq!(config.master_access_token.tokens[0], "token1");
        assert_eq!(config.master_access_token.tokens[1], "token2");
    }

    #[test]
    fn test_master_access_token_validation() {
        let config = MasterAccessTokenConfig {
            enabled: true,
            header_name: "Authorization".to_string(),
            tokens: vec!["valid-token".to_string(), "another-valid-token".to_string()],
        };

        assert!(config.validate_token("valid-token"));
        assert!(config.validate_token("another-valid-token"));
        assert!(!config.validate_token("invalid-token"));
    }

    #[test]
    fn test_master_access_token_disabled_allows_all() {
        let config = MasterAccessTokenConfig {
            enabled: false,
            header_name: "Authorization".to_string(),
            tokens: vec!["valid-token".to_string()],
        };

        // When disabled, any token should be valid
        assert!(config.validate_token("any-token"));
        assert!(config.validate_token(""));
    }

    #[test]
    fn test_master_access_token_enabled_no_tokens_error() {
        let toml = r#"
[master_access_token]
enabled = true
tokens = []

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
"#;

        let result = GatewayConfig::parse(toml);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err
            .to_string()
            .contains("Master access token guard is enabled but no tokens are configured"));
    }

    #[test]
    fn test_master_access_token_defense_in_depth() {
        // Test that validate_token returns false when enabled but tokens are empty
        // This is a defense-in-depth check that should never happen in practice
        // because config validation catches this case
        let config = MasterAccessTokenConfig {
            enabled: true,
            header_name: "Authorization".to_string(),
            tokens: vec![], // Empty tokens - should deny access
        };

        // Should deny access even with any token
        assert!(!config.validate_token("any-token"));
        assert!(!config.validate_token(""));
    }

    #[test]
    fn test_ui_config_defaults_and_parse() {
        let config = GatewayConfig::default();
        assert!(!config.ui.enabled);
        assert_eq!(config.ui.path, "/_gateway");

        let config = GatewayConfig::parse(
            r#"
[ui]
enabled = true
path = "/console/"
"#,
        )
        .unwrap();
        assert!(config.ui.enabled);
        assert_eq!(config.ui.base_path(), "/console");
    }

    #[test]
    fn test_ui_config_rejects_root_path() {
        let result = GatewayConfig::parse(
            r#"
[ui]
enabled = true
path = "/"
"#,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_llm_config_parse_and_validate() {
        let toml = r#"
[llm]
enabled = true
path_prefix = "/v1/"
db_path = "./test.db"

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key_pool = "openai_pool"

[llm.providers.anthropic]
format = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "sk-ant-test"

[[llm.models]]
id = "smart-coding"
aliases = ["claude-sonnet", "gpt-4o"]
strategy = "priority"

[[llm.models.targets]]
provider = "anthropic"
model = "claude-3-5-sonnet-latest"
priority = 1
input_cost_per_million = 3.0
output_cost_per_million = 15.0

[[llm.models.targets]]
provider = "openai"
model = "gpt-4o"
priority = 2
input_cost_per_million = 2.5
output_cost_per_million = 10.0

[api_key_pools.openai_pool]
strategy = "round_robin"
keys = [{ key = "sk-1", weight = 1, enabled = true }]
"#;

        let config = GatewayConfig::parse(toml).unwrap();
        assert!(config.llm.enabled);
        assert_eq!(config.llm.base_path(), "/v1");
        assert_eq!(config.llm.providers.len(), 2);
        assert_eq!(config.llm.models.len(), 1);
        assert_eq!(config.llm.models[0].targets.len(), 2);
    }

    #[test]
    fn test_llm_config_rejects_unknown_provider_and_pool() {
        let bad_pool = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
api_key_pool = "missing_pool"
"#;
        assert!(GatewayConfig::parse(bad_pool).is_err());

        let bad_provider = r#"
[llm]
enabled = true

[[llm.models]]
id = "my-model"

[[llm.models.targets]]
provider = "missing_provider"
model = "gpt-4o"
"#;
        assert!(GatewayConfig::parse(bad_provider).is_err());

        let bad_prefix = r#"
[llm]
enabled = true
path_prefix = "/"
"#;
        assert!(GatewayConfig::parse(bad_prefix).is_err());
    }

    #[test]
    fn test_llm_provider_multi_keys_parse_and_validate() {
        let ok_toml = r#"
[llm]
enabled = true

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
key_strategy = "weight"
api_keys = [
    { label = "primary", key = "sk-key-1", weight = 3, enabled = true },
    { label = "backup", key = "$OPENAI_KEY_2", weight = 1, enabled = true },
]
"#;
        let cfg = GatewayConfig::parse(ok_toml).unwrap();
        assert_eq!(cfg.llm.providers["openai"].api_keys.len(), 2);
        assert_eq!(
            cfg.llm.providers["openai"].key_strategy,
            ApiKeyStrategy::Weight
        );

        let empty_key = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
api_keys = [{ key = "  ", weight = 1, enabled = true }]
"#;
        assert!(GatewayConfig::parse(empty_key).is_err());

        let all_disabled = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
enabled = true
api_keys = [{ key = "sk-1", weight = 1, enabled = false }]
"#;
        assert!(GatewayConfig::parse(all_disabled).is_err());
    }

    #[test]
    fn test_jev_multimodal_mcp_and_tasks_config_parse_and_validate() {
        let toml = r#"
[llm]
enabled = true
default_vision_fallback_model = "vision-helper"
default_audio_fallback_model = "audio-helper"

[llm.providers.typesafe]
format = "jev"
base_url = "https://api.typesafe.ai"
api_key = "jv_live_test"

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"

[[llm.models]]
id = "reasoning-combo"
vision_fallback_model = "vision-helper"
audio_fallback_model = "audio-helper"

[[llm.models.targets]]
provider = "openai"
model = "gpt-4o"
supports_vision = false
supports_audio = false

[mcp]
enabled = true
path = "/mcp"

[mcp.servers.github]
url = "https://mcp.example.com/mcp"
key_strategy = "round_robin"
api_keys = [
  { label = "k1", key = "ghp_1", weight = 1, enabled = true },
  { label = "k2", key = "ghp_2", weight = 2, enabled = true },
]
tool_prefix = "gh"
denied_tools = ["delete_*"]

[tasks]
enabled = true
path_prefix = "/v1/tasks"

[[tasks.pipelines]]
id = "tts"
task_type = "text_to_audio"
strategy = "priority"

[[tasks.pipelines.targets]]
provider = "openai"
adapter = "openai_tts"
model = "gpt-4o-mini-tts"
priority = 1
param_value_map = { voice = { narrator = "alloy" } }
"#;
        let cfg = GatewayConfig::parse(toml).unwrap();
        assert_eq!(cfg.llm.providers["typesafe"].format, ProviderFormat::Jev);
        assert!(!cfg.llm.models[0].targets[0].supports_vision);
        assert!(!cfg.llm.models[0].targets[0].supports_audio);
        assert!(cfg.mcp.enabled);
        assert_eq!(cfg.mcp.servers["github"].api_keys.len(), 2);
        assert!(cfg.tasks.enabled);
        assert_eq!(cfg.tasks.pipelines[0].task_type, TaskType::TextToAudio);

        let bad_mcp = r#"
[mcp]
enabled = true
[mcp.servers.bad]
url = "ftp://invalid"
"#;
        assert!(GatewayConfig::parse(bad_mcp).is_err());

        let bad_task = r#"
[tasks]
enabled = true
[[tasks.pipelines]]
id = "broken"
[[tasks.pipelines.targets]]
adapter = "template"
model = "m1"
"#;
        assert!(GatewayConfig::parse(bad_task).is_err());
    }
}
