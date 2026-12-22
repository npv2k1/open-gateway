use super::*;

/// Status payload for the web UI. Contains no API keys or tokens.
#[derive(Debug, Serialize)]
pub struct UiStatus {
    pub version: String,
    pub health: String,
    pub uptime_seconds: u64,
    /// Start time of this server instance; changes when the gateway reloads
    pub started_at: String,
    pub server: ServerInfo,
    pub endpoints: EndpointsInfo,
    pub routes: Vec<RouteInfo>,
    pub api_key_pools: Vec<PoolInfo>,
    pub static_files: Vec<StaticInfo>,
    pub metrics: DetailedMetrics,
    pub llm: LlmStatusSummary,
    pub mcp: McpStatusSummary,
    pub tasks: TasksStatusSummary,
    pub gateways: Vec<GatewayGroupStatus>,
    pub capturing: bool,
    pub active_capture_sessions: usize,
    pub oauth_needs_reauth: usize,
    pub oauth_secret_key_configured: bool,
    pub oauth_public_base_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GatewayGroupStatus {
    pub id: String,
    pub kind: crate::config::GatewayKind,
    pub path: String,
    pub enabled: bool,
    pub default: bool,
    pub providers_count: usize,
    pub combos_count: usize,
    pub requests_24h: u64,
    pub errors_24h: u64,
}

#[derive(Debug, Serialize)]
pub struct McpStatusSummary {
    pub enabled: bool,
    pub path: String,
    pub servers_count: usize,
    pub enabled_servers_count: usize,
}

#[derive(Debug, Serialize)]
pub struct TasksStatusSummary {
    pub enabled: bool,
    pub path_prefix: String,
    pub pipelines_count: usize,
    pub enabled_pipelines_count: usize,
}

#[derive(Debug, Serialize)]
pub struct LlmStatusSummary {
    pub enabled: bool,
    pub path_prefix: String,
    pub db_path: String,
    pub providers_count: usize,
    pub models_count: usize,
    pub active_cooldowns: usize,
    pub virtual_keys_count: usize,
    pub usage_24h: Option<UsageSummary>,
}

#[derive(Debug, Serialize)]
pub struct ServerInfo {
    pub name: Option<String>,
    pub host: String,
    pub port: u16,
    pub timeout: u64,
}

#[derive(Debug, Serialize)]
pub struct EndpointToggle {
    pub enabled: bool,
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct EndpointsInfo {
    pub health: EndpointToggle,
    pub metrics: EndpointToggle,
    pub admin: EndpointToggle,
    pub ui: EndpointToggle,
    pub master_access_token_enabled: bool,
    pub master_access_token_header: String,
}

#[derive(Debug, Serialize)]
pub struct RouteInfo {
    pub name: Option<String>,
    pub path: String,
    pub target: String,
    pub methods: Vec<String>,
    pub strip_prefix: bool,
    pub api_key_pool: Option<String>,
    pub oauth_pool: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    /// Whether the route is actually served by this server
    pub active: bool,
    pub protocol: ProtocolType,
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct PoolInfo {
    pub name: String,
    pub strategy: ApiKeyStrategy,
    pub keys_total: usize,
    pub keys_enabled: usize,
    /// "header:<name>" or "query:<name>"
    pub injection: String,
}

#[derive(Debug, Serialize)]
pub struct StaticInfo {
    pub enabled: bool,
    pub path: String,
    pub assets: String,
    pub rewrite: bool,
}

/// Build the UI status from the current state
pub fn build_status(state: &AppState) -> UiStatus {
    let config = &state.config;
    let health = state.health.liveness();
    let active: Vec<&crate::config::RouteConfig> = config.routes_for_server(&config.server);

    let routes = config
        .routes
        .iter()
        .map(|r| RouteInfo {
            name: r.name.clone(),
            path: r.path.clone(),
            target: r.target.clone(),
            methods: r.methods.clone(),
            strip_prefix: r.strip_prefix,
            api_key_pool: r.api_key_pool.clone(),
            oauth_pool: r.oauth_pool.clone(),
            description: r.description.clone(),
            enabled: r.enabled,
            active: active.iter().any(|a| std::ptr::eq(*a, r)),
            protocol: r.protocol,
            timeout_seconds: r.timeout_seconds,
        })
        .collect();

    let mut api_key_pools: Vec<PoolInfo> = config
        .api_key_pools
        .iter()
        .map(|(name, p)| PoolInfo {
            name: name.clone(),
            strategy: p.strategy.clone(),
            keys_total: p.keys.len(),
            keys_enabled: p.keys.iter().filter(|k| k.enabled).count(),
            injection: match &p.query_param_name {
                Some(q) => format!("query:{}", q),
                None => format!("header:{}", p.header_name),
            },
        })
        .collect();
    api_key_pools.sort_by(|a, b| a.name.cmp(&b.name));

    // TODO(pg-sync): build_status is synchronous.
    let virtual_keys_count =
        crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&state.storage).count_virtual_keys())
            .unwrap_or(0);
    let usage_24h = state.storage.get_usage_summary(24).ok();
    let gw_usage_24h = state
        .storage
        .get_gateway_usage_counts(24)
        .unwrap_or_default();
    let gateways = config
        .gateways
        .iter()
        .map(|(id, g)| {
            let (requests_24h, errors_24h) = gw_usage_24h.get(id).copied().unwrap_or((0, 0));
            GatewayGroupStatus {
                id: id.clone(),
                kind: g.kind,
                path: g.effective_path(id),
                enabled: g.enabled,
                default: g.default,
                providers_count: g.providers.len(),
                combos_count: g.combos.len(),
                requests_24h,
                errors_24h,
            }
        })
        .collect();

    UiStatus {
        version: health.version,
        health: health.status.to_string(),
        uptime_seconds: health.uptime_seconds,
        started_at: state.health.started_at(),
        server: ServerInfo {
            name: config.server.name.clone(),
            host: config.server.host.clone(),
            port: config.server.port,
            timeout: config.server.timeout,
        },
        endpoints: EndpointsInfo {
            health: EndpointToggle {
                enabled: config.health.enabled,
                path: config.health.path.clone(),
            },
            metrics: EndpointToggle {
                enabled: config.metrics.enabled,
                path: config.metrics.path.clone(),
            },
            admin: EndpointToggle {
                enabled: config.admin.enabled,
                path: config.admin.path.clone(),
            },
            ui: EndpointToggle {
                enabled: config.ui.enabled,
                path: config.ui.base_path(),
            },
            master_access_token_enabled: config.master_access_token.enabled,
            master_access_token_header: config.master_access_token.header_name.clone(),
        },
        routes,
        api_key_pools,
        static_files: config
            .static_files
            .iter()
            .map(|s| StaticInfo {
                enabled: s.enabled,
                path: s.path.clone(),
                assets: s.assets.clone(),
                rewrite: s.rewrite,
            })
            .collect(),
        metrics: state.metrics.detailed(),
        llm: LlmStatusSummary {
            enabled: config.llm.enabled,
            path_prefix: config.llm.base_path(),
            db_path: config.llm.db_path.clone(),
            providers_count: config.llm.providers.len(),
            models_count: config.llm.models.len(),
            active_cooldowns: state.llm.active_cooldown_count(),
            virtual_keys_count,
            usage_24h,
        },
        mcp: McpStatusSummary {
            enabled: config.mcp.enabled,
            path: config.mcp.base_path(),
            servers_count: config.mcp.servers.len(),
            enabled_servers_count: config.mcp.servers.values().filter(|s| s.enabled).count(),
        },
        tasks: TasksStatusSummary {
            enabled: config.tasks.enabled,
            path_prefix: config.tasks.base_path(),
            pipelines_count: config.tasks.pipelines.len(),
            enabled_pipelines_count: config.tasks.pipelines.iter().filter(|p| p.enabled).count(),
        },
        gateways,
        capturing: state.capture.is_capturing(),
        active_capture_sessions: state.capture.active_session_count(),
        oauth_needs_reauth: state.oauth.count_needs_reauth(),
        oauth_secret_key_configured: state.oauth.is_secret_key_configured(),
        oauth_public_base_url: state.oauth.public_base_url(),
    }
}

pub(super) async fn status_handler(State(state): State<AppState>) -> Response {
    let mut response = Json(build_status(&state)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
