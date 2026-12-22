use crate::oauth::*;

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

    pub(in crate::oauth) fn emit_refresh_alert(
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

    pub(in crate::oauth) fn connection_lock(
        &self,
        connection_id: &str,
    ) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.refresh_locks.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(connection_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn sync_metrics(&self) {
        if let Ok(counts) = crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).count_oauth_connections_by_state(),
        ) {
            self.metrics.sync_oauth_connection_counts(&counts);
        }
    }

    pub fn count_needs_reauth(&self) -> usize {
        crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&self.storage).count_oauth_needs_reauth())
            .unwrap_or(0)
    }

    pub fn list_pools_summary(&self, config: &GatewayConfig) -> Vec<OAuthPoolSummary> {
        let conns = crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).list_oauth_connections(None),
        )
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
}
