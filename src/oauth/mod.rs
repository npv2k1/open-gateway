//! OAuth Pool runtime manager: encrypted token storage, refresh scheduler, single-flight, failover.

pub mod crypto;
pub mod discovery;
pub mod jwt;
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

impl OAuthManager {
    pub fn new(
        config: &GatewayConfig,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
        live_logs: Arc<LiveLogHub>,
    ) -> Arc<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let mgr = Arc::new(Self {
            runtime: RwLock::new(OAuthRuntimeConfig {
                global: config.oauth.clone(),
                pools: config.oauth_pools.clone(),
                ui_base_path: config.ui.base_path(),
            }),
            storage,
            metrics,
            live_logs,
            client,
            fixed_key: RwLock::new(None),
            refresh_locks: Mutex::new(HashMap::new()),
            rr_counters: Mutex::new(HashMap::new()),
            pending_states: Mutex::new(HashMap::new()),
            scheduler_started: AtomicBool::new(false),
            alerts: RwLock::new(None),
        });
        mgr.sync_metrics();
        mgr
    }

    pub fn set_alerts(&self, alerts: Arc<crate::alerts::AlertManager>) {
        if let Ok(mut guard) = self.alerts.write() {
            *guard = Some(alerts);
        }
    }

    fn emit_refresh_alert(
        &self,
        row: &OAuthConnectionRow,
        status: crate::alerts::AlertStatus,
        message: String,
    ) {
        if let Ok(guard) = self.alerts.read() {
            if let Some(ref mgr) = *guard {
                mgr.emit(crate::alerts::AlertEventInput {
                    kind: crate::config::AlertRuleKind::OauthRefreshFailed,
                    status,
                    subject: format!("{}:{}", row.pool_id, row.id),
                    message,
                    details: serde_json::json!({
                        "pool": row.pool_id,
                        "connection_id": row.id,
                        "label": row.label,
                    }),
                    target_channels: None,
                    alert_key_scope: None,
                });
            }
        }
    }

    pub fn with_cipher_key(self: Arc<Self>, key: [u8; 32]) -> Arc<Self> {
        if let Ok(mut guard) = self.fixed_key.write() {
            *guard = Some(key);
        }
        self
    }

    pub fn update_config(&self, config: &GatewayConfig) {
        if let Ok(mut guard) = self.runtime.write() {
            guard.global = config.oauth.clone();
            guard.pools = config.oauth_pools.clone();
            guard.ui_base_path = config.ui.base_path();
        }
        self.sync_metrics();
    }

    pub fn cipher(&self) -> anyhow::Result<OAuthCipher> {
        if let Ok(guard) = self.fixed_key.read() {
            if let Some(key) = *guard {
                return OAuthCipher::from_key_bytes(key);
            }
        }
        OAuthCipher::from_env()
    }

    pub fn is_secret_key_configured(&self) -> bool {
        self.cipher().is_ok()
    }

    pub fn public_base_url(&self) -> Option<String> {
        self.runtime.read().ok().and_then(|r| {
            r.global
                .public_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches('/').to_string())
        })
    }

    pub fn redirect_uri(&self) -> Option<String> {
        let guard = self.runtime.read().ok()?;
        let base = guard
            .global
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .trim_end_matches('/');
        Some(format!("{}{}/oauth/callback", base, guard.ui_base_path))
    }

    /// Redirect URI for a pool: its own `redirect_uri` override, else the global callback URL.
    pub fn pool_redirect_uri(&self, pool: &OAuthPoolConfig) -> Option<String> {
        pool.redirect_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.redirect_uri())
    }

    pub fn get_pool(&self, pool_id: &str) -> Option<OAuthPoolConfig> {
        self.runtime
            .read()
            .ok()
            .and_then(|r| r.pools.get(pool_id).cloned())
    }

    fn connection_lock(&self, connection_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.refresh_locks.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(connection_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn sync_metrics(&self) {
        if let Ok(counts) = self.storage.count_oauth_connections_by_state() {
            self.metrics.sync_oauth_connection_counts(&counts);
        }
    }

    pub fn count_needs_reauth(&self) -> usize {
        self.storage.count_oauth_needs_reauth().unwrap_or(0)
    }

    pub fn list_pools_summary(&self, config: &GatewayConfig) -> Vec<OAuthPoolSummary> {
        let conns = self
            .storage
            .list_oauth_connections(None)
            .unwrap_or_default();
        config
            .oauth_pools
            .iter()
            .map(|(pool_id, pool_cfg)| {
                let pool_conns: Vec<&OAuthConnectionSummary> =
                    conns.iter().filter(|c| &c.pool_id == pool_id).collect();
                let mut used_by = Vec::new();
                for (name, p) in &config.llm.providers {
                    if p.oauth_pool.as_deref() == Some(pool_id.as_str()) {
                        used_by.push(OAuthPoolUsageRef {
                            kind: "provider".to_string(),
                            id: name.clone(),
                            gateway: None,
                            label: format!("LLM Provider: {}", name),
                        });
                    }
                }
                for (gw_id, gw) in &config.gateways {
                    for (prov_name, p) in &gw.providers {
                        if p.oauth_pool.as_deref() == Some(pool_id.as_str()) {
                            used_by.push(OAuthPoolUsageRef {
                                kind: "gateway_provider".to_string(),
                                id: prov_name.clone(),
                                gateway: Some(gw_id.clone()),
                                label: format!("Gateway {} / {}", gw_id, prov_name),
                            });
                        }
                    }
                }
                for (name, srv) in &config.mcp.servers {
                    if srv.oauth_pool.as_deref() == Some(pool_id.as_str()) {
                        used_by.push(OAuthPoolUsageRef {
                            kind: "mcp_server".to_string(),
                            id: name.clone(),
                            gateway: None,
                            label: format!("MCP Server: {}", name),
                        });
                    }
                }
                for r in &config.routes {
                    if r.oauth_pool.as_deref() == Some(pool_id.as_str()) {
                        used_by.push(OAuthPoolUsageRef {
                            kind: "route".to_string(),
                            id: r.path.clone(),
                            gateway: None,
                            label: format!("Route: {}", r.name.as_deref().unwrap_or(&r.path)),
                        });
                    }
                }
                for p in &config.tasks.pipelines {
                    for (idx, t) in p.targets.iter().enumerate() {
                        if t.oauth_pool.as_deref() == Some(pool_id.as_str()) {
                            used_by.push(OAuthPoolUsageRef {
                                kind: "task_target".to_string(),
                                id: format!("{}:{}", p.id, idx),
                                gateway: None,
                                label: format!("Task {} target #{}", p.id, idx + 1),
                            });
                        }
                    }
                }

                OAuthPoolSummary {
                    id: pool_id.clone(),
                    config: pool_cfg.clone(),
                    total_connections: pool_conns.len(),
                    active_connections: pool_conns
                        .iter()
                        .filter(|c| c.enabled && c.state == OAUTH_STATE_ACTIVE)
                        .count(),
                    expiring_connections: pool_conns
                        .iter()
                        .filter(|c| c.enabled && c.state == OAUTH_STATE_EXPIRING)
                        .count(),
                    needs_reauth_connections: pool_conns
                        .iter()
                        .filter(|c| c.enabled && c.state == OAUTH_STATE_NEEDS_REAUTH)
                        .count(),
                    error_connections: pool_conns
                        .iter()
                        .filter(|c| c.enabled && c.state == OAUTH_STATE_ERROR)
                        .count(),
                    redirect_uri: if pool_cfg.grant.requires_browser() {
                        self.pool_redirect_uri(pool_cfg)
                    } else {
                        None
                    },
                    used_by,
                }
            })
            .collect()
    }

    pub fn list_connections(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionSummary>> {
        self.storage.list_oauth_connections(pool_id)
    }

    pub fn list_audit(
        &self,
        pool_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<OAuthAuditEntry>> {
        self.storage.list_oauth_audit(pool_id, limit)
    }

    pub async fn create_connection(
        &self,
        pool_id: &str,
        req: CreateOAuthConnectionRequest,
        actor: &str,
    ) -> anyhow::Result<OAuthConnectionSummary> {
        let cipher = self.cipher()?;
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let now = now_unix();
        let ts = now_iso();
        let conn_id = format!("oa_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

        let (secret, scopes, subject, email, expires_at, metadata) = match pool.grant {
            OAuthGrantType::StaticToken => {
                let raw = req
                    .access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Static token connection requires access_token")
                    })?;
                let exp = req
                    .expires_at
                    .or_else(|| req.expires_in.map(|ttl| now + ttl));
                let sec = OAuthConnectionSecret {
                    access_token: raw.to_string(),
                    refresh_token: req.refresh_token.clone(),
                    token_type: Some("Bearer".to_string()),
                    ..Default::default()
                };
                (
                    sec,
                    req.scopes.unwrap_or_else(|| eff.scopes.clone()),
                    None,
                    None,
                    exp,
                    json!({ "grant": "static_token" }),
                )
            }
            OAuthGrantType::ClientCredentials => {
                let token_url = req
                    .token_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.token_url)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "OAuth pool '{}' requires token_url for client_credentials",
                            pool_id
                        )
                    })?;
                let client_id = req
                    .client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.client_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "OAuth pool '{}' requires client_id for client_credentials",
                            pool_id
                        )
                    })?;
                let client_secret = req
                    .client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.client_secret);

                let scopes = req.scopes.unwrap_or_else(|| eff.scopes.clone());
                let tok = self
                    .exchange_client_credentials(
                        &token_url,
                        &client_id,
                        client_secret.as_deref(),
                        &scopes,
                        eff.resource.as_deref(),
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;

                let access = tok.access_token.ok_or_else(|| {
                    anyhow::anyhow!("Token endpoint response missing access_token")
                })?;
                let exp = tok.expires_in.map(|ttl| now + ttl);
                let granted_scopes = parse_scope_response(tok.scope.as_deref(), &scopes);
                let sec = OAuthConnectionSecret {
                    access_token: access,
                    refresh_token: tok.refresh_token,
                    token_type: tok.token_type,
                    client_id: req.client_id,
                    client_secret: req.client_secret,
                    token_url: Some(token_url),
                    ..Default::default()
                };
                (
                    sec,
                    granted_scopes,
                    Some(client_id),
                    None,
                    exp,
                    json!({ "grant": "client_credentials" }),
                )
            }
            OAuthGrantType::GoogleServiceAccount => {
                let sa_raw = req
                    .service_account_json
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Google Service Account connection requires service_account_json"
                        )
                    })?;
                let creds = jwt::parse_service_account_json(sa_raw)?;
                let scopes = req.scopes.unwrap_or_else(|| eff.scopes.clone());
                let token_url = eff
                    .token_url
                    .or_else(|| creds.token_uri.clone())
                    .unwrap_or_else(|| jwt::DEFAULT_GOOGLE_TOKEN_URI.to_string());
                let assertion = jwt::build_service_account_jwt_assertion(
                    &creds,
                    &scopes,
                    Some(&token_url),
                    now,
                )?;
                let tok = self
                    .exchange_jwt_assertion(&token_url, &assertion)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;
                let access = tok.access_token.ok_or_else(|| {
                    anyhow::anyhow!("Google token endpoint response missing access_token")
                })?;
                let exp = tok.expires_in.map(|ttl| now + ttl);
                let sec = OAuthConnectionSecret {
                    access_token: access,
                    token_type: tok.token_type.or_else(|| Some("Bearer".to_string())),
                    service_account_json: Some(sa_raw.to_string()),
                    token_url: Some(token_url),
                    ..Default::default()
                };
                (
                    sec,
                    scopes,
                    Some(creds.client_email.clone()),
                    Some(creds.client_email.clone()),
                    exp,
                    json!({
                        "grant": "google_service_account",
                        "project_id": creds.project_id,
                    }),
                )
            }
            OAuthGrantType::AuthorizationCode | OAuthGrantType::McpDiscovery => {
                anyhow::bail!(
                    "OAuth pool '{}' uses '{}' grant; start browser authorization via POST /oauth/pools/{}/connect",
                    pool_id,
                    pool.grant.as_str(),
                    pool_id
                );
            }
        };

        let preview = mask_token_preview(&secret.access_token);
        let secret_json = serde_json::to_vec(&secret)?;
        let ciphertext = cipher.encrypt(&secret_json, &connection_aad(pool_id, &conn_id))?;
        let row = OAuthConnectionRow {
            id: conn_id.clone(),
            pool_id: pool_id.to_string(),
            owner: req.owner,
            label: req
                .label
                .or_else(|| email.clone())
                .or_else(|| subject.clone()),
            subject,
            email,
            scopes,
            state: OAUTH_STATE_ACTIVE.to_string(),
            enabled: true,
            token_preview: preview,
            secret_ciphertext: ciphertext,
            issued_at: Some(now),
            expires_at,
            last_refreshed_at: Some(now),
            last_used_at: None,
            use_count: 0,
            last_error: None,
            metadata,
            created_at: ts.clone(),
            updated_at: ts.clone(),
        };
        self.storage.upsert_oauth_connection(&row)?;
        let _ = self.storage.insert_oauth_audit(
            &ts,
            actor,
            "connect",
            pool_id,
            Some(&conn_id),
            Some(&format!("grant={}", pool.grant.as_str())),
        );
        self.sync_metrics();
        Ok(OAuthConnectionSummary::from(&row))
    }

    pub async fn acquire_pool_candidates(
        &self,
        pool_id: &str,
    ) -> anyhow::Result<Vec<ResolvedOAuthToken>> {
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        if !pool.enabled {
            anyhow::bail!("OAuth pool '{}' is disabled", pool_id);
        }
        let mut rows = self.storage.list_oauth_connection_rows(Some(pool_id))?;
        if rows.is_empty() && has_configured_client_credentials(&pool) {
            // Single-flight so concurrent first requests create one connection.
            let lock = self.connection_lock(&format!("auto:{pool_id}"));
            let _guard = lock.lock().await;
            if self
                .storage
                .list_oauth_connection_rows(Some(pool_id))?
                .is_empty()
            {
                self.create_connection(pool_id, CreateOAuthConnectionRequest::default(), "auto")
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("OAuth pool '{}' could not connect: {}", pool_id, e)
                    })?;
            }
            rows = self.storage.list_oauth_connection_rows(Some(pool_id))?;
        }
        let now = now_unix();

        let mut usable: Vec<(OAuthConnectionRow, OAuthConnectionSecret)> = Vec::new();
        for row in rows {
            if !row.enabled {
                continue;
            }
            if !matches!(
                row.state.as_str(),
                OAUTH_STATE_ACTIVE | OAUTH_STATE_EXPIRING | "refreshing"
            ) {
                continue;
            }
            let expired = row.expires_at.is_some_and(|e| e <= now);
            let proactive = should_proactively_refresh(&row, now);

            if (expired || proactive) && pool.grant != OAuthGrantType::StaticToken {
                match self
                    .refresh_connection_inner(&row.id, None, None, false)
                    .await
                {
                    Ok((updated_row, updated_sec)) => {
                        usable.push((updated_row, updated_sec));
                        continue;
                    }
                    Err(e) => {
                        if expired {
                            warn!(
                                "OAuth connection {} expired and refresh failed: {}",
                                row.id, e
                            );
                            continue;
                        }
                    }
                }
            } else if expired && pool.grant == OAuthGrantType::StaticToken {
                let _ = self.storage.update_oauth_connection_state(
                    &row.id,
                    OAUTH_STATE_ERROR,
                    Some("Static token expired"),
                    &now_iso(),
                );
                self.sync_metrics();
                continue;
            }

            let cipher = self.cipher()?;
            let plain = cipher.decrypt(
                &row.secret_ciphertext,
                &connection_aad(&row.pool_id, &row.id),
            )?;
            let sec: OAuthConnectionSecret = serde_json::from_slice(&plain)?;
            usable.push((row, sec));
        }

        if usable.is_empty() {
            anyhow::bail!("OAuth pool '{}' has no active connections", pool_id);
        }

        match pool.strategy {
            OAuthPoolStrategy::Failover => {
                // Keep created_at ASC order from storage
            }
            OAuthPoolStrategy::RoundRobin => {
                let offset = {
                    let mut rr = self.rr_counters.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = rr.entry(pool_id.to_string()).or_insert(0);
                    let cur = *entry % usable.len();
                    *entry = entry.wrapping_add(1);
                    cur
                };
                usable.rotate_left(offset);
            }
            OAuthPoolStrategy::LeastUsed => {
                usable.sort_by_key(|(r, _)| (r.use_count, r.last_used_at.unwrap_or(0)));
            }
        }

        let header_name = pool.inject.header.clone();
        let header_prefix = pool.inject.prefix.clone();
        let extra_headers = pool.extra_headers.clone();

        Ok(usable
            .into_iter()
            .map(|(row, sec)| ResolvedOAuthToken {
                label: short_conn_label(pool_id, &row.id, &row.token_preview),
                connection_id: row.id,
                pool_id: row.pool_id,
                access_token: sec.access_token,
                token_preview: row.token_preview,
                header_name: header_name.clone(),
                header_prefix: header_prefix.clone(),
                extra_headers: extra_headers.clone(),
            })
            .collect())
    }

    pub fn mark_connection_used(&self, connection_id: &str) {
        let _ = self
            .storage
            .record_oauth_connection_used(connection_id, now_unix());
    }

    pub async fn force_refresh_connection(
        &self,
        connection_id: &str,
        actor: Option<&str>,
        failed_token: Option<&str>,
    ) -> anyhow::Result<ResolvedOAuthToken> {
        let (row, sec) = self
            .refresh_connection_inner(connection_id, actor, failed_token, true)
            .await?;
        let pool = self
            .get_pool(&row.pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", row.pool_id))?;
        Ok(ResolvedOAuthToken {
            label: short_conn_label(&row.pool_id, &row.id, &row.token_preview),
            connection_id: row.id,
            pool_id: row.pool_id,
            access_token: sec.access_token,
            token_preview: row.token_preview,
            header_name: pool.inject.header,
            header_prefix: pool.inject.prefix,
            extra_headers: pool.extra_headers,
        })
    }

    async fn refresh_connection_inner(
        &self,
        connection_id: &str,
        actor: Option<&str>,
        failed_token: Option<&str>,
        force: bool,
    ) -> anyhow::Result<(OAuthConnectionRow, OAuthConnectionSecret)> {
        let lock = self.connection_lock(connection_id);
        let _guard = lock.lock().await;

        let mut row = self
            .storage
            .get_oauth_connection_row(connection_id)?
            .ok_or_else(|| anyhow::anyhow!("OAuth connection '{}' not found", connection_id))?;
        let pool = self
            .get_pool(&row.pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", row.pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let cipher = self.cipher()?;
        let plain = cipher.decrypt(
            &row.secret_ciphertext,
            &connection_aad(&row.pool_id, &row.id),
        )?;
        let mut secret: OAuthConnectionSecret = serde_json::from_slice(&plain)?;
        let now = now_unix();

        // Single-flight short-circuit: another concurrent caller already rotated the token!
        if let Some(prev) = failed_token {
            if secret.access_token != prev && row.state == OAUTH_STATE_ACTIVE {
                return Ok((row, secret));
            }
        } else if !force
            && row.state == OAUTH_STATE_ACTIVE
            && !should_proactively_refresh(&row, now)
        {
            return Ok((row, secret));
        }

        let res: Result<OAuthTokenEndpointResp, RefreshFailure> = match pool.grant {
            OAuthGrantType::StaticToken => {
                if row.expires_at.is_some_and(|e| e <= now) {
                    Err(RefreshFailure::InvalidGrant(
                        "Static token expired and cannot refresh".to_string(),
                    ))
                } else {
                    if row.expires_at.is_some_and(|e| e - now <= 300) {
                        let _ = self.storage.update_oauth_connection_state(
                            &row.id,
                            OAUTH_STATE_EXPIRING,
                            None,
                            &now_iso(),
                        );
                        self.sync_metrics();
                    }
                    return Ok((row, secret));
                }
            }
            OAuthGrantType::GoogleServiceAccount => {
                let sa_raw = secret
                    .service_account_json
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Stored service account credentials missing"))?;
                let creds = jwt::parse_service_account_json(sa_raw)?;
                let token_url = eff
                    .token_url
                    .or_else(|| secret.token_url.clone())
                    .or_else(|| creds.token_uri.clone())
                    .unwrap_or_else(|| jwt::DEFAULT_GOOGLE_TOKEN_URI.to_string());
                let scopes = if row.scopes.is_empty() {
                    eff.scopes.clone()
                } else {
                    row.scopes.clone()
                };
                let assertion = jwt::build_service_account_jwt_assertion(
                    &creds,
                    &scopes,
                    Some(&token_url),
                    now,
                )?;
                self.exchange_jwt_assertion(&token_url, &assertion).await
            }
            OAuthGrantType::ClientCredentials => {
                let token_url =
                    secret.token_url.clone().or(eff.token_url).ok_or_else(|| {
                        anyhow::anyhow!("Missing token_url for client_credentials")
                    })?;
                let client_id = resolve_opt_env(secret.client_id.clone().or(eff.client_id))
                    .ok_or_else(|| anyhow::anyhow!("Missing client_id for client_credentials"))?;
                let client_secret =
                    resolve_opt_env(secret.client_secret.clone().or(eff.client_secret));
                let scopes = if row.scopes.is_empty() {
                    eff.scopes.clone()
                } else {
                    row.scopes.clone()
                };
                self.exchange_client_credentials(
                    &token_url,
                    &client_id,
                    client_secret.as_deref(),
                    &scopes,
                    secret.resource.as_deref().or(eff.resource.as_deref()),
                )
                .await
            }
            OAuthGrantType::AuthorizationCode | OAuthGrantType::McpDiscovery => {
                let refresh_tok = match secret.refresh_token.clone() {
                    Some(rt) if !rt.trim().is_empty() => rt,
                    _ => {
                        return self.handle_invalid_grant(
                            &row,
                            "No refresh_token available; reconnect required",
                            actor,
                        );
                    }
                };
                let token_url = secret
                    .token_url
                    .clone()
                    .or(eff.token_url)
                    .ok_or_else(|| anyhow::anyhow!("Missing token_url for refresh"))?;
                let client_id = resolve_opt_env(secret.dcr_client_id.clone().or(eff.client_id));
                let client_secret =
                    resolve_opt_env(secret.dcr_client_secret.clone().or(eff.client_secret));
                self.exchange_refresh_token(
                    &token_url,
                    &refresh_tok,
                    client_id.as_deref(),
                    client_secret.as_deref(),
                    secret.resource.as_deref().or(eff.resource.as_deref()),
                )
                .await
            }
        };

        let ts = now_iso();
        match res {
            Ok(tok) => {
                let Some(access) = tok.access_token.filter(|s| !s.trim().is_empty()) else {
                    self.metrics.record_oauth_refresh(&row.pool_id, "error");
                    let msg = "Token endpoint succeeded without access_token".to_string();
                    let _ = self.storage.update_oauth_connection_state(
                        &row.id,
                        OAUTH_STATE_ERROR,
                        Some(&msg),
                        &ts,
                    );
                    self.sync_metrics();
                    self.emit_refresh_alert(&row, crate::alerts::AlertStatus::Firing, msg.clone());
                    anyhow::bail!(msg);
                };
                secret.access_token = access;
                if let Some(rt) = tok.refresh_token.filter(|s| !s.trim().is_empty()) {
                    secret.refresh_token = Some(rt);
                }
                if let Some(tt) = tok.token_type {
                    secret.token_type = Some(tt);
                }
                if let Some(id_tok) = tok.id_token {
                    secret.id_token = Some(id_tok);
                }

                row.token_preview = mask_token_preview(&secret.access_token);
                row.secret_ciphertext = cipher.encrypt(
                    &serde_json::to_vec(&secret)?,
                    &connection_aad(&row.pool_id, &row.id),
                )?;
                row.issued_at = Some(now);
                row.expires_at = tok.expires_in.map(|ttl| now + ttl);
                row.last_refreshed_at = Some(now);
                row.state = OAUTH_STATE_ACTIVE.to_string();
                row.last_error = None;
                row.updated_at = ts.clone();
                if let Some(ref sc) = tok.scope {
                    row.scopes = parse_scope_response(Some(sc), &row.scopes);
                }

                self.storage.upsert_oauth_connection(&row)?;
                self.metrics.record_oauth_refresh(&row.pool_id, "ok");
                self.sync_metrics();
                self.live_logs.emit(LiveLogEvent::OAuthRefreshed {
                    timestamp: ts.clone(),
                    pool: row.pool_id.clone(),
                    connection_id: row.id.clone(),
                    expires_in: tok.expires_in,
                });
                let _ = self.storage.insert_oauth_audit(
                    &ts,
                    actor.unwrap_or("scheduler"),
                    "refresh",
                    &row.pool_id,
                    Some(&row.id),
                    None,
                );
                self.emit_refresh_alert(
                    &row,
                    crate::alerts::AlertStatus::Resolved,
                    format!(
                        "OAuth connection '{}' refreshed successfully",
                        row.label.as_deref().unwrap_or(&row.id)
                    ),
                );
                Ok((row, secret))
            }
            Err(RefreshFailure::InvalidGrant(reason)) => {
                self.handle_invalid_grant(&row, &reason, actor)
            }
            Err(RefreshFailure::Transient(err)) => {
                let still_valid = row.expires_at.is_none_or(|e| e > now);
                let next_state = if still_valid {
                    OAUTH_STATE_EXPIRING
                } else {
                    OAUTH_STATE_ERROR
                };
                let _ = self.storage.update_oauth_connection_state(
                    &row.id,
                    next_state,
                    Some(&err),
                    &ts,
                );
                self.metrics.record_oauth_refresh(&row.pool_id, "error");
                self.sync_metrics();
                self.live_logs.emit(LiveLogEvent::OAuthRefreshFailed {
                    timestamp: ts.clone(),
                    pool: row.pool_id.clone(),
                    connection_id: row.id.clone(),
                    error: err.clone(),
                });
                self.emit_refresh_alert(
                    &row,
                    crate::alerts::AlertStatus::Firing,
                    format!(
                        "OAuth transient refresh error on pool '{}': {}",
                        row.pool_id, err
                    ),
                );
                let _ = self.storage.insert_oauth_audit(
                    &ts,
                    actor.unwrap_or("scheduler"),
                    "refresh_failed",
                    &row.pool_id,
                    Some(&row.id),
                    Some(&err),
                );
                anyhow::bail!("OAuth refresh failed for {}: {}", row.id, err)
            }
        }
    }

    fn handle_invalid_grant(
        &self,
        row: &OAuthConnectionRow,
        reason: &str,
        actor: Option<&str>,
    ) -> anyhow::Result<(OAuthConnectionRow, OAuthConnectionSecret)> {
        let ts = now_iso();
        let _ = self.storage.update_oauth_connection_state(
            &row.id,
            OAUTH_STATE_NEEDS_REAUTH,
            Some(reason),
            &ts,
        );
        self.metrics
            .record_oauth_refresh(&row.pool_id, "invalid_grant");
        self.sync_metrics();
        self.live_logs.emit(LiveLogEvent::OAuthNeedsReauth {
            timestamp: ts.clone(),
            pool: row.pool_id.clone(),
            connection_id: row.id.clone(),
            reason: reason.to_string(),
        });
        self.emit_refresh_alert(
            row,
            crate::alerts::AlertStatus::Firing,
            format!(
                "OAuth connection in pool '{}' requires re-auth: {}",
                row.pool_id, reason
            ),
        );
        let _ = self.storage.insert_oauth_audit(
            &ts,
            actor.unwrap_or("scheduler"),
            "needs_reauth",
            &row.pool_id,
            Some(&row.id),
            Some(reason),
        );
        anyhow::bail!(
            "OAuth connection {} requires re-authorization: {}",
            row.id,
            reason
        )
    }

    pub fn set_connection_enabled(
        &self,
        connection_id: &str,
        enabled: bool,
        actor: &str,
    ) -> anyhow::Result<bool> {
        let row = self.storage.get_oauth_connection_row(connection_id)?;
        let ts = now_iso();
        let updated = self
            .storage
            .set_oauth_connection_enabled(connection_id, enabled, &ts)?;
        if updated {
            if let Some(r) = row {
                let _ = self.storage.insert_oauth_audit(
                    &ts,
                    actor,
                    if enabled { "enable" } else { "disable" },
                    &r.pool_id,
                    Some(connection_id),
                    None,
                );
            }
            self.sync_metrics();
        }
        Ok(updated)
    }

    pub async fn delete_connection(
        &self,
        connection_id: &str,
        actor: &str,
    ) -> anyhow::Result<bool> {
        let row = self.storage.get_oauth_connection_row(connection_id)?;
        let ts = now_iso();
        if let Some(ref r) = row {
            // Best-effort RFC 7009 revoke if revoke_url is configured and cipher is available
            if let Some(pool) = self.get_pool(&r.pool_id) {
                let eff = resolve_effective_pool(&pool);
                if let Ok(cipher) = self.cipher() {
                    if let Ok(plain) =
                        cipher.decrypt(&r.secret_ciphertext, &connection_aad(&r.pool_id, &r.id))
                    {
                        if let Ok(sec) = serde_json::from_slice::<OAuthConnectionSecret>(&plain) {
                            let revoke_url = sec.revoke_url.or(eff.revoke_url);
                            if let Some(url) = revoke_url {
                                let token_to_revoke = sec.refresh_token.unwrap_or(sec.access_token);
                                let client_id =
                                    resolve_opt_env(sec.dcr_client_id.or(eff.client_id));
                                let client_secret =
                                    resolve_opt_env(sec.dcr_client_secret.or(eff.client_secret));
                                let mut params = vec![("token".to_string(), token_to_revoke)];
                                if let Some(cid) = client_id {
                                    params.push(("client_id".to_string(), cid));
                                }
                                if let Some(cs) = client_secret {
                                    params.push(("client_secret".to_string(), cs));
                                }
                                let _ = self.client.post(&url).form(&params).send().await;
                            }
                        }
                    }
                }
            }
        }
        let deleted = self.storage.delete_oauth_connection(connection_id)?;
        if deleted {
            if let Some(r) = row {
                let _ = self.storage.insert_oauth_audit(
                    &ts,
                    actor,
                    "revoke",
                    &r.pool_id,
                    Some(connection_id),
                    None,
                );
            }
            self.sync_metrics();
        }
        Ok(deleted)
    }

    pub async fn test_pool(&self, pool_id: &str) -> anyhow::Result<OAuthPoolTestResult> {
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let candidates = self.acquire_pool_candidates(pool_id).await?;
        let tok = candidates
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("No active OAuth connections in pool '{}'", pool_id))?;

        if pool.grant == OAuthGrantType::McpDiscovery {
            let mcp_url = eff.resource.clone().or_else(|| {
                let cipher = self.cipher().ok()?;
                let row = self
                    .storage
                    .get_oauth_connection_row(&tok.connection_id)
                    .ok()??;
                let plain = cipher
                    .decrypt(
                        &row.secret_ciphertext,
                        &connection_aad(&row.pool_id, &row.id),
                    )
                    .ok()?;
                let sec = serde_json::from_slice::<OAuthConnectionSecret>(&plain).ok()?;
                sec.resource
            });
            if let Some(mcp_url) = mcp_url {
                let rpc = json!({
                    "jsonrpc": "2.0",
                    "id": "oauth-test",
                    "method": "tools/list",
                    "params": {}
                });
                let mut req = self
                    .client
                    .post(&mcp_url)
                    .header("Accept", "application/json, text/event-stream")
                    .json(&rpc);
                req = tok.apply_to_reqwest(req);
                match req.send().await {
                    Ok(resp) => {
                        let st = resp.status().as_u16();
                        let ok = resp.status().is_success();
                        let body_txt = resp.text().await.unwrap_or_default();
                        let msg = if ok {
                            let count =
                                serde_json::from_str::<Value>(&body_txt).ok().and_then(|v| {
                                    v.get("result")?.get("tools")?.as_array().map(|a| a.len())
                                });
                            match count {
                                Some(n) => format!("MCP tools/list succeeded ({} tool(s))", n),
                                None => format!("MCP tools/list succeeded (HTTP {})", st),
                            }
                        } else {
                            format!("MCP tools/list returned HTTP {}", st)
                        };
                        return Ok(OAuthPoolTestResult {
                            ok,
                            pool_id: pool_id.to_string(),
                            connection_id: Some(tok.connection_id),
                            token_preview: Some(tok.token_preview),
                            status: Some(st),
                            message: msg,
                        });
                    }
                    Err(e) => {
                        return Ok(OAuthPoolTestResult {
                            ok: false,
                            pool_id: pool_id.to_string(),
                            connection_id: Some(tok.connection_id),
                            token_preview: Some(tok.token_preview),
                            status: None,
                            message: format!("MCP request failed: {}", e.without_url()),
                        });
                    }
                }
            }
        }

        if let Some(ref userinfo_url) = eff.userinfo_url {
            let mut req = self.client.get(userinfo_url);
            req = tok.apply_to_reqwest(req);
            match req.send().await {
                Ok(resp) => {
                    let st = resp.status().as_u16();
                    let ok = resp.status().is_success();
                    return Ok(OAuthPoolTestResult {
                        ok,
                        pool_id: pool_id.to_string(),
                        connection_id: Some(tok.connection_id),
                        token_preview: Some(tok.token_preview),
                        status: Some(st),
                        message: if ok {
                            format!("Userinfo check succeeded ({})", st)
                        } else {
                            format!("Userinfo check returned HTTP {}", st)
                        },
                    });
                }
                Err(e) => {
                    return Ok(OAuthPoolTestResult {
                        ok: false,
                        pool_id: pool_id.to_string(),
                        connection_id: Some(tok.connection_id),
                        token_preview: Some(tok.token_preview),
                        status: None,
                        message: format!("Userinfo request failed: {}", e.without_url()),
                    });
                }
            }
        }

        Ok(OAuthPoolTestResult {
            ok: true,
            pool_id: pool_id.to_string(),
            connection_id: Some(tok.connection_id),
            token_preview: Some(tok.token_preview),
            status: Some(200),
            message: "Active OAuth access token acquired cleanly".to_string(),
        })
    }

    pub async fn probe_mcp(&self, mcp_url: &str) -> McpOAuthProbeResult {
        discovery::probe_mcp_oauth(&self.client, mcp_url).await
    }

    /// Start browser PKCE S256 Authorization Code flow for `authorization_code` or `mcp_discovery` pools.
    pub async fn start_connect_flow(
        &self,
        pool_id: &str,
        actor: &str,
        custom_label: Option<String>,
    ) -> anyhow::Result<ConnectFlowResponse> {
        let _cipher = self.cipher()?;
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let redirect_uri = self.pool_redirect_uri(&pool).ok_or_else(|| {
            anyhow::anyhow!(
                "oauth.public_base_url (or the pool's redirect_uri) must be configured before connecting browser OAuth flows"
            )
        })?;

        let mut discovered: Option<McpOAuthProbeResult> = None;
        let (
            authorize_url,
            token_url,
            revoke_url,
            userinfo_url,
            client_id,
            client_secret,
            dcr_client_id,
            dcr_client_secret,
            resource,
            scopes,
        ) = match pool.grant {
            OAuthGrantType::AuthorizationCode => {
                let auth_u = eff.authorize_url.ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires authorize_url", pool_id)
                })?;
                let tok_u = eff.token_url.ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires token_url", pool_id)
                })?;
                let cid = resolve_opt_env(eff.client_id).ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires client_id", pool_id)
                })?;
                let csec = resolve_opt_env(eff.client_secret);
                (
                    auth_u,
                    tok_u,
                    eff.revoke_url,
                    eff.userinfo_url,
                    cid,
                    csec,
                    None,
                    None,
                    eff.resource,
                    eff.scopes,
                )
            }
            OAuthGrantType::McpDiscovery => {
                let mcp_url = eff.resource.clone().ok_or_else(|| {
                    anyhow::anyhow!(
                        "OAuth pool '{}' with grant=mcp_discovery requires resource URL",
                        pool_id
                    )
                })?;
                let mut auth_u = eff.authorize_url.clone();
                let mut tok_u = eff.token_url.clone();
                let mut rev_u = eff.revoke_url.clone();
                let mut ui_u = eff.userinfo_url.clone();
                let mut reg_u: Option<String> = None;
                let mut res_val = Some(mcp_url.clone());
                let mut scopes = eff.scopes.clone();

                if auth_u.is_none() || tok_u.is_none() {
                    let probe = discovery::probe_mcp_oauth(&self.client, &mcp_url).await;
                    if let Some(err) = probe.error.clone() {
                        if probe.authorization_endpoint.is_none() || probe.token_endpoint.is_none()
                        {
                            anyhow::bail!("MCP OAuth discovery failed for '{}': {}", mcp_url, err);
                        }
                    }
                    auth_u = auth_u.or_else(|| probe.authorization_endpoint.clone());
                    tok_u = tok_u.or_else(|| probe.token_endpoint.clone());
                    rev_u = rev_u.or_else(|| probe.revocation_endpoint.clone());
                    ui_u = ui_u.or_else(|| probe.userinfo_endpoint.clone());
                    reg_u = probe.registration_endpoint.clone();
                    if let Some(ref discovered_res) = probe.resource {
                        res_val = Some(discovered_res.clone());
                    }
                    if scopes.is_empty() && !probe.suggested_scopes.is_empty() {
                        scopes = probe.suggested_scopes.clone();
                    }
                    discovered = Some(probe);
                }

                let auth_u = auth_u.ok_or_else(|| {
                    anyhow::anyhow!("MCP discovery did not yield an authorization_endpoint")
                })?;
                let tok_u = tok_u.ok_or_else(|| {
                    anyhow::anyhow!("MCP discovery did not yield a token_endpoint")
                })?;

                let static_cid = resolve_opt_env(eff.client_id);
                let static_csec = resolve_opt_env(eff.client_secret);
                let (cid, csec, dcr_cid, dcr_csec) = if let Some(cid) = static_cid {
                    (cid, static_csec, None, None)
                } else if let Some(ref reg_ep) = reg_u {
                    let reg = discovery::register_dynamic_client(
                        &self.client,
                        reg_ep,
                        &redirect_uri,
                        &format!("open-gateway ({})", pool_id),
                        &scopes,
                    )
                    .await?;
                    (
                        reg.client_id.clone(),
                        reg.client_secret.clone(),
                        Some(reg.client_id),
                        reg.client_secret,
                    )
                } else {
                    anyhow::bail!(
                        "OAuth pool '{}' has no static client_id and MCP Authorization Server exposes no registration_endpoint (RFC 7591)",
                        pool_id
                    );
                };

                (
                    auth_u, tok_u, rev_u, ui_u, cid, csec, dcr_cid, dcr_csec, res_val, scopes,
                )
            }
            _ => {
                anyhow::bail!(
                    "OAuth pool '{}' uses '{}' grant and does not support browser Authorization Code connect flow",
                    pool_id,
                    pool.grant.as_str()
                );
            }
        };

        let (code_verifier, code_challenge) = generate_pkce_s256()?;
        let state = generate_random_b64url(24)?;
        let now = now_unix();
        let expires_in_secs = 600i64;

        let mut url = reqwest::Url::parse(&authorize_url)
            .map_err(|e| anyhow::anyhow!("Invalid authorize_url '{}': {}", authorize_url, e))?;
        // Google rejects repeated parameters, and the `google` preset URL already carries
        // access_type/prompt: only add the ones that are missing.
        let has_param = |name: &str| url.query_pairs().any(|(k, _)| k == name);
        let add_access_type = !has_param("access_type");
        let add_prompt = !has_param("prompt");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code");
            q.append_pair("client_id", &client_id);
            q.append_pair("redirect_uri", &redirect_uri);
            q.append_pair("state", &state);
            q.append_pair("code_challenge", &code_challenge);
            q.append_pair("code_challenge_method", "S256");
            if !scopes.is_empty() {
                q.append_pair("scope", &scopes.join(" "));
            }
            if let Some(ref res) = resource {
                q.append_pair("resource", res);
            }
            if authorize_url.contains("accounts.google.com") {
                if add_access_type {
                    q.append_pair("access_type", "offline");
                }
                if add_prompt {
                    q.append_pair("prompt", "consent");
                }
            }
        }

        let pending = PendingOAuthState {
            pool_id: pool_id.to_string(),
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            token_url,
            revoke_url,
            userinfo_url,
            client_id,
            client_secret,
            dcr_client_id,
            dcr_client_secret,
            resource,
            scopes,
            label: custom_label,
            actor: actor.to_string(),
            expires_at: now + expires_in_secs,
        };

        {
            let mut guard = self
                .pending_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, v| v.expires_at > now);
            guard.insert(state.clone(), pending);
        }

        Ok(ConnectFlowResponse {
            pool_id: pool_id.to_string(),
            authorize_url: url.to_string(),
            redirect_uri,
            state,
            expires_in_secs,
            discovered,
        })
    }

    /// Atomically consume a single-use OAuth state, exchange the code with PKCE verifier, and store the encrypted connection.
    pub async fn complete_callback(
        &self,
        code: &str,
        state: &str,
    ) -> anyhow::Result<CallbackResult> {
        let code = code.trim();
        let state = state.trim();
        if code.is_empty() {
            anyhow::bail!("Missing authorization code");
        }
        if state.is_empty() {
            anyhow::bail!("Missing OAuth state");
        }

        let now = now_unix();
        let pending = {
            let mut guard = self
                .pending_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|k, v| k == state || v.expires_at > now);
            guard.remove(state)
        };

        let Some(pending) = pending else {
            anyhow::bail!("Invalid or already used OAuth state");
        };
        if now > pending.expires_at {
            anyhow::bail!("OAuth state expired (10 minute window exceeded)");
        }

        let cipher = self.cipher()?;
        let mut form = vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), code.to_string()),
            ("redirect_uri".to_string(), pending.redirect_uri.clone()),
            ("client_id".to_string(), pending.client_id.clone()),
            ("code_verifier".to_string(), pending.code_verifier.clone()),
        ];
        if let Some(ref cs) = pending.client_secret {
            form.push(("client_secret".to_string(), cs.clone()));
        }
        if let Some(ref res) = pending.resource {
            form.push(("resource".to_string(), res.clone()));
        }

        let tok = self
            .post_token_form(&pending.token_url, &form)
            .await
            .map_err(|e| anyhow::anyhow!("Authorization code exchange failed: {}", e))?;

        let access = tok
            .access_token
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("Token endpoint response missing access_token"))?;
        let granted_scopes = parse_scope_response(tok.scope.as_deref(), &pending.scopes);
        let issued_at = now_unix();
        let exp = tok.expires_in.map(|ttl| issued_at + ttl);

        let mut account_label = pending.label.clone();
        let mut subject: Option<String> = None;
        let mut email: Option<String> = None;
        if let Some(ref ui_url) = pending.userinfo_url {
            if let Ok(resp) = self
                .client
                .get(ui_url)
                .bearer_auth(&access)
                .header("Accept", "application/json")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(info) = resp.json::<Value>().await {
                        email = info
                            .get("email")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        subject = info.get("sub").or_else(|| info.get("id")).and_then(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        });
                        if account_label.is_none() {
                            account_label = email
                                .clone()
                                .or_else(|| {
                                    info.get("login")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                })
                                .or_else(|| {
                                    info.get("name").and_then(Value::as_str).map(str::to_string)
                                })
                                .or_else(|| subject.clone());
                        }
                    }
                }
            }
        }

        let sec = OAuthConnectionSecret {
            access_token: access,
            refresh_token: tok.refresh_token,
            token_type: tok.token_type.or_else(|| Some("Bearer".to_string())),
            id_token: tok.id_token,
            dcr_client_id: pending.dcr_client_id,
            dcr_client_secret: pending.dcr_client_secret,
            client_id: Some(pending.client_id),
            client_secret: pending.client_secret,
            token_url: Some(pending.token_url),
            revoke_url: pending.revoke_url,
            resource: pending.resource.clone(),
            ..Default::default()
        };

        let preview = mask_token_preview(&sec.access_token);
        let conn_id = uuid::Uuid::new_v4().to_string();
        let ciphertext = cipher.encrypt(
            &serde_json::to_vec(&sec)?,
            &connection_aad(&pending.pool_id, &conn_id),
        )?;
        let ts = now_iso();
        let row = OAuthConnectionRow {
            id: conn_id.clone(),
            pool_id: pending.pool_id.clone(),
            owner: None,
            label: account_label,
            subject,
            email,
            scopes: granted_scopes,
            state: OAUTH_STATE_ACTIVE.to_string(),
            enabled: true,
            token_preview: preview,
            secret_ciphertext: ciphertext,
            issued_at: Some(issued_at),
            expires_at: exp,
            last_refreshed_at: Some(issued_at),
            last_used_at: None,
            use_count: 0,
            last_error: None,
            metadata: json!({
                "grant": if pending.resource.is_some() { "mcp_discovery_or_code" } else { "authorization_code" },
                "resource": pending.resource,
            }),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        };

        self.storage.upsert_oauth_connection(&row)?;
        let detail_str = json!({ "scopes": row.scopes, "resource": pending.resource }).to_string();
        let _ = self.storage.insert_oauth_audit(
            &ts,
            &pending.actor,
            "connect",
            &pending.pool_id,
            Some(&conn_id),
            Some(&detail_str),
        );
        self.sync_metrics();
        info!(
            "Connected OAuth account '{}' into pool '{}'",
            row.id, pending.pool_id
        );

        Ok(CallbackResult {
            ok: true,
            pool_id: pending.pool_id,
            connection: OAuthConnectionSummary::from(&row),
            message: "Connected".to_string(),
        })
    }

    pub fn start_background_refresh(self: &Arc<Self>) {
        if self.scheduler_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let mgr = self.clone();
        tokio::spawn(async move {
            info!("OAuth background token refresh scheduler started");
            loop {
                let interval_secs = mgr
                    .runtime
                    .read()
                    .map(|r| r.global.refresh_interval_seconds.max(5))
                    .unwrap_or(30);
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                if let Err(e) = mgr.run_refresh_tick().await {
                    debug!("OAuth refresh tick error: {}", e);
                }
            }
        });
    }

    pub async fn run_refresh_tick(&self) -> anyhow::Result<()> {
        let rows = self.storage.list_oauth_connection_rows(None)?;
        let now = now_unix();
        for row in rows {
            if !row.enabled {
                continue;
            }
            if !matches!(
                row.state.as_str(),
                OAUTH_STATE_ACTIVE | OAUTH_STATE_EXPIRING
            ) {
                continue;
            }
            if should_proactively_refresh(&row, now) {
                let _ = self
                    .refresh_connection_inner(&row.id, None, None, false)
                    .await;
            }
        }
        Ok(())
    }

    async fn exchange_client_credentials(
        &self,
        token_url: &str,
        client_id: &str,
        client_secret: Option<&str>,
        scopes: &[String],
        resource: Option<&str>,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let mut form = vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), client_id.to_string()),
        ];
        if let Some(sec) = client_secret {
            form.push(("client_secret".to_string(), sec.to_string()));
        }
        if !scopes.is_empty() {
            form.push(("scope".to_string(), scopes.join(" ")));
        }
        if let Some(res) = resource {
            form.push(("resource".to_string(), res.to_string()));
        }
        self.post_token_form(token_url, &form).await
    }

    async fn exchange_jwt_assertion(
        &self,
        token_url: &str,
        assertion: &str,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let form = vec![
            (
                "grant_type".to_string(),
                jwt::GOOGLE_JWT_GRANT_TYPE.to_string(),
            ),
            ("assertion".to_string(), assertion.to_string()),
        ];
        self.post_token_form(token_url, &form).await
    }

    async fn exchange_refresh_token(
        &self,
        token_url: &str,
        refresh_token: &str,
        client_id: Option<&str>,
        client_secret: Option<&str>,
        resource: Option<&str>,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
        ];
        if let Some(cid) = client_id {
            form.push(("client_id".to_string(), cid.to_string()));
        }
        if let Some(cs) = client_secret {
            form.push(("client_secret".to_string(), cs.to_string()));
        }
        if let Some(res) = resource {
            form.push(("resource".to_string(), res.to_string()));
        }
        self.post_token_form(token_url, &form).await
    }

    async fn post_token_form(
        &self,
        token_url: &str,
        form: &[(String, String)],
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let resp = self
            .client
            .post(token_url)
            .header("Accept", "application/json")
            .form(form)
            .send()
            .await
            .map_err(|e| RefreshFailure::Transient(e.without_url().to_string()))?;

        let status = resp.status();
        let body_text = resp
            .text()
            .await
            .map_err(|e| RefreshFailure::Transient(e.to_string()))?;

        if let Ok(parsed) = serde_json::from_str::<OAuthTokenEndpointResp>(&body_text) {
            if let Some(ref err_code) = parsed.error {
                let desc = parsed
                    .error_description
                    .as_deref()
                    .unwrap_or(err_code.as_str());
                let msg = format!("{}: {}", err_code, desc);
                if matches!(
                    err_code.as_str(),
                    "invalid_grant" | "unauthorized_client" | "invalid_client"
                ) {
                    return Err(RefreshFailure::InvalidGrant(msg));
                }
                return Err(RefreshFailure::Transient(msg));
            }
            if status.is_success() {
                return Ok(parsed);
            }
        }

        let preview: String = body_text.chars().take(180).collect();
        if status.as_u16() == 400 && body_text.contains("invalid_grant") {
            return Err(RefreshFailure::InvalidGrant(format!(
                "HTTP {}: invalid_grant",
                status.as_u16()
            )));
        }
        if matches!(status.as_u16(), 401 | 403) {
            return Err(RefreshFailure::InvalidGrant(format!(
                "HTTP {}: {}",
                status.as_u16(),
                preview
            )));
        }
        Err(RefreshFailure::Transient(format!(
            "Token endpoint returned HTTP {}: {}",
            status.as_u16(),
            preview
        )))
    }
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
