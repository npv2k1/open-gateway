//! OAuth Pool runtime manager: encrypted token storage, refresh scheduler, single-flight, failover.

pub mod crypto;
pub mod discovery;
pub mod jwt;
mod manager;
pub mod presets;

use crate::config::{
    GatewayConfig, OAuthGlobalConfig, OAuthGrantType, OAuthPoolConfig, OAuthPoolStrategy,
};
use crate::live_logs::{LiveLogEvent, LiveLogHub};
use crate::metrics::GatewayMetrics;
use crate::storage::{
    OAuthAuditEntry, OAuthConnectionRow, OAuthConnectionSecret, OAuthConnectionSummary, Storage,
    OAUTH_STATE_ACTIVE, OAUTH_STATE_ERROR, OAUTH_STATE_EXPIRING, OAUTH_STATE_NEEDS_REAUTH,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tracing::{debug, info, warn};

pub use crypto::{connection_aad, mask_token_preview, OAuthCipher};
pub use discovery::McpOAuthProbeResult;
pub use presets::{builtin_oauth_presets, resolve_effective_pool, OAuthPresetInfo};

#[derive(Debug, Clone)]
pub struct OAuthRuntimeConfig {
    pub global: OAuthGlobalConfig,
    pub pools: IndexMap<String, OAuthPoolConfig>,
    pub ui_base_path: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedOAuthToken {
    pub connection_id: String,
    pub pool_id: String,
    pub access_token: String,
    pub token_preview: String,
    pub header_name: String,
    pub header_prefix: String,
    pub extra_headers: HashMap<String, String>,
    pub label: String,
}

impl ResolvedOAuthToken {
    pub fn apply_to_reqwest(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let val = format!("{}{}", self.header_prefix, self.access_token);
        req = req.header(self.header_name.as_str(), val);
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        req
    }

    pub fn formatted_header_value(&self) -> String {
        format!("{}{}", self.header_prefix, self.access_token)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreateOAuthConnectionRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub service_account_json: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub token_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthPoolUsageRef {
    pub kind: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthPoolSummary {
    pub id: String,
    pub config: OAuthPoolConfig,
    pub total_connections: usize,
    pub active_connections: usize,
    pub expiring_connections: usize,
    pub needs_reauth_connections: usize,
    pub error_connections: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    pub used_by: Vec<OAuthPoolUsageRef>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthPoolTestResult {
    pub ok: bool,
    pub pool_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectFlowResponse {
    pub pool_id: String,
    pub authorize_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub expires_in_secs: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovered: Option<McpOAuthProbeResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallbackResult {
    pub ok: bool,
    pub pool_id: String,
    pub connection: OAuthConnectionSummary,
    pub message: String,
}

#[derive(Debug, Clone)]
struct PendingOAuthState {
    pool_id: String,
    code_verifier: String,
    redirect_uri: String,
    token_url: String,
    revoke_url: Option<String>,
    userinfo_url: Option<String>,
    client_id: String,
    client_secret: Option<String>,
    dcr_client_id: Option<String>,
    dcr_client_secret: Option<String>,
    resource: Option<String>,
    scopes: Vec<String>,
    label: Option<String>,
    actor: String,
    expires_at: i64,
}

pub struct OAuthManager {
    runtime: RwLock<OAuthRuntimeConfig>,
    storage: Arc<Storage>,
    metrics: Arc<GatewayMetrics>,
    live_logs: Arc<LiveLogHub>,
    client: reqwest::Client,
    fixed_key: RwLock<Option<[u8; 32]>>,
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    rr_counters: Mutex<HashMap<String, usize>>,
    pending_states: Mutex<HashMap<String, PendingOAuthState>>,
    scheduler_started: AtomicBool,
    alerts: RwLock<Option<Arc<crate::alerts::AlertManager>>>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenEndpointResp {
    access_token: Option<String>,
    refresh_token: Option<String>,
    token_type: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
    id_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug)]
enum RefreshFailure {
    InvalidGrant(String),
    Transient(String),
}

impl std::error::Error for RefreshFailure {}

impl std::fmt::Display for RefreshFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidGrant(s) | Self::Transient(s) => f.write_str(s),
        }
    }
}

/// True when config alone is enough to mint a `client_credentials` token.
fn has_configured_client_credentials(pool: &OAuthPoolConfig) -> bool {
    if pool.grant != OAuthGrantType::ClientCredentials {
        return false;
    }
    let eff = resolve_effective_pool(pool);
    eff.token_url.is_some() && eff.client_id.is_some() && eff.client_secret.is_some()
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn short_conn_label(pool_id: &str, conn_id: &str, preview: &str) -> String {
    let suffix: String = conn_id
        .chars()
        .rev()
        .take(6)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if preview.is_empty() {
        format!("oauth:{}/{}", pool_id, suffix)
    } else {
        format!("oauth:{}/{} ({})", pool_id, suffix, preview)
    }
}

pub fn should_proactively_refresh(row: &OAuthConnectionRow, now: i64) -> bool {
    let Some(exp) = row.expires_at else {
        return false;
    };
    let remaining = exp - now;
    if remaining <= 300 {
        return true;
    }
    if let Some(issued) = row.issued_at {
        let lifetime = exp - issued;
        if lifetime > 0 && remaining * 5 < lifetime {
            return true;
        }
    }
    false
}

fn parse_scope_response(raw: Option<&str>, fallback: &[String]) -> Vec<String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback.to_vec();
    };
    s.split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn generate_random_b64url(num_bytes: usize) -> anyhow::Result<String> {
    use base64::{engine::general_purpose, Engine as _};
    use ring::rand::{SecureRandom, SystemRandom};
    let mut buf = vec![0u8; num_bytes];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| anyhow::anyhow!("RNG failure generating random token"))?;
    Ok(general_purpose::URL_SAFE_NO_PAD.encode(&buf))
}

pub fn generate_pkce_s256() -> anyhow::Result<(String, String)> {
    use base64::{engine::general_purpose, Engine as _};
    use ring::digest::{digest, SHA256};
    let verifier = generate_random_b64url(32)?;
    let sum = digest(&SHA256, verifier.as_bytes());
    let challenge = general_purpose::URL_SAFE_NO_PAD.encode(sum.as_ref());
    Ok((verifier, challenge))
}

fn resolve_opt_env(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| crate::llm::resolve_env_value(&s))
}
