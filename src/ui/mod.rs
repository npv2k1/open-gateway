//! Built-in web UI & Dashboard Management API
//!
//! Serves the React + Vite + Tailwind Kong-style dashboard (embedded in the binary
//! from `web/dist` via `rust-embed`) and JSON management endpoints under `{ui.path}/api/*`.

mod arena;
mod response_cache;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Redirect, Response,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use futures::Stream;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tracing::info;

use crate::capture::{export as capture_export, CreateCaptureSessionRequest};
use crate::config::{ApiKeyStrategy, GatewayConfig, ProtocolType};
use crate::live_logs::LiveLogFilter;
use crate::llm::types::{openai_error_response, AuthenticatedClient, IngressFormat};
use crate::metrics::DetailedMetrics;
use crate::storage::captures::CaptureFilter;
use crate::storage::{
    compute_combo_slo, resolve_slo_window, usage_logs_to_csv, CachedProviderModels, ComboDef,
    ComboSloQuery, ComboSloResponse, ComboSloThreshold, ComboSloThresholdInput,
    CreateVirtualKeyRequest, ProviderModelMeta, UpdateVirtualKeyRequest, UsageLogFilter,
    UsageQueryError, UsageSummary, UsageTimeSeriesFilter, DEFAULT_THRESHOLD_KEY, SLO_METHOD,
};
use crate::AppState;

#[derive(RustEmbed)]
#[folder = "web/dist"]
#[allow_missing = true]
struct WebAssets;

const BASE_SCRIPT_PLACEHOLDER: &str = "<!-- __OPEN_GATEWAY_BASE_SCRIPT__ -->";

const FALLBACK_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Open Gateway</title></head>
<body style="font-family:system-ui;padding:32px;max-width:680px;margin:auto">
<h2>Open Gateway UI bundle not built</h2>
<p>Run <code>cd apps/open-gateway/web && bun install && bun run build</code> then rebuild <code>cargo build</code>.</p>
</body></html>"#;

/// Add the web UI and management API routes to the router if enabled
pub fn add_ui_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.ui.enabled {
        return app;
    }

    let base = config.ui.base_path();
    info!("  Web UI at {}/", base);

    let redirect_target = format!("{}/", base);
    app.route(
        &base,
        get(move || async move { Redirect::permanent(&redirect_target) }),
    )
    .route(&format!("{}/", base), get(index_handler))
    .route(&format!("{}/api/status", base), get(status_handler))
    .route(
        &format!("{}/api/llm/native-tools", base),
        get(|| async { Json(crate::llm::native_tools::capabilities()) }),
    )
    .route(&format!("{}/api/llm/health", base), get(llm_health_handler))
    .route(
        &format!("{}/api/llm/provider-keys/health", base),
        get(llm_provider_keys_health_handler),
    )
    .route(
        &format!("{}/api/llm/provider-keys/quota/reset", base),
        post(llm_upstream_quota_reset_handler),
    )
    .route(
        &format!("{}/api/llm/catalog", base),
        get(llm_catalog_handler),
    )
    .route(
        &format!("{}/api/llm/catalog/env", base),
        get(llm_catalog_env_handler),
    )
    .route(
        &format!("{}/api/llm/cooldown/reset", base),
        post(llm_cooldown_reset_handler),
    )
    .route(
        &format!("{}/api/llm/providers/test", base),
        post(llm_provider_test_handler),
    )
    .route(
        &format!("{}/api/llm/providers/keys", base),
        get(llm_provider_probe_keys_handler),
    )
    .route(
        &format!("{}/api/llm/providers/test-keys", base),
        post(llm_provider_test_keys_handler),
    )
    .route(
        &format!("{}/api/llm/providers/discover", base),
        post(llm_provider_discover_handler),
    )
    .route(
        &format!("{}/api/llm/usage/summary", base),
        get(llm_usage_summary_handler),
    )
    .route(
        &format!("{}/api/llm/usage/timeseries", base),
        get(llm_usage_timeseries_handler),
    )
    .route(&format!("{}/api/llm/slo", base), get(llm_slo_handler))
    .route(&format!("{}/api/forecast", base), get(forecast_handler))
    .route(
        &format!("{}/api/llm/slo/thresholds", base),
        get(llm_slo_thresholds_handler),
    )
    .route(
        &format!("{}/api/llm/slo/thresholds/:combo", base),
        put(llm_slo_threshold_put_handler).delete(llm_slo_threshold_delete_handler),
    )
    .route(
        &format!("{}/api/cache/stats", base),
        get(response_cache::stats),
    )
    .route(
        &format!("{}/api/cache/entries", base),
        get(response_cache::entries),
    )
    .route(
        &format!("{}/api/cache/entries/:key", base),
        delete(response_cache::delete_entry),
    )
    .route(
        &format!("{}/api/cache/purge", base),
        post(response_cache::purge),
    )
    .route(
        &format!("{}/api/arena/runs", base),
        get(arena::list).post(arena::start),
    )
    .route(
        &format!("{}/api/arena/runs/:id", base),
        get(arena::detail).delete(arena::delete_run),
    )
    .route(
        &format!("{}/api/arena/runs/:id/cancel", base),
        post(arena::cancel),
    )
    .route(
        &format!("{}/api/agents/interactions", base),
        get(agents_list_interactions_handler),
    )
    .route(
        &format!("{}/api/agents/interactions/:id", base),
        get(agents_get_interaction_handler),
    )
    .route(
        &format!("{}/api/agents/interactions/:id/poll", base),
        post(agents_poll_interaction_handler),
    )
    .route(
        &format!("{}/api/agents/interactions/:id/cancel", base),
        post(agents_cancel_interaction_handler),
    )
    .route(&format!("{}/api/llm/logs", base), get(llm_logs_handler))
    .route(
        &format!("{}/api/llm/logs/export.csv", base),
        get(llm_logs_export_handler),
    )
    .route(
        &format!("{}/api/llm/logs/:request_id/attempts", base),
        get(llm_attempts_handler),
    )
    .route(
        &format!("{}/api/llm/keys", base),
        get(list_virtual_keys_handler).post(create_virtual_key_handler),
    )
    .route(
        &format!("{}/api/llm/keys/:id", base),
        put(update_virtual_key_handler).delete(delete_virtual_key_handler),
    )
    .route(
        &format!("{}/api/llm/keys/:id/reset-spend", base),
        post(reset_virtual_key_spend_handler),
    )
    .route(&format!("{}/api/mcp/tools", base), get(mcp_tools_handler))
    .route(
        &format!("{}/api/mcp/servers/inspect", base),
        post(mcp_server_inspect_handler),
    )
    .route(
        &format!("{}/api/mcp/keys/health", base),
        get(mcp_keys_health_handler),
    )
    .route(
        &format!("{}/api/mcp/keys/reset", base),
        post(mcp_keys_reset_handler),
    )
    .route(&format!("{}/api/mcp/call", base), post(mcp_call_handler))
    .route(
        &format!("{}/api/gateways/:gw/health", base),
        get(gw_health_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/provider-keys/health", base),
        get(gw_provider_keys_health_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/provider-keys/quota/reset", base),
        post(gw_upstream_quota_reset_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/cooldown/reset", base),
        post(gw_cooldown_reset_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/providers/test", base),
        post(gw_provider_test_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/providers/keys", base),
        get(gw_provider_probe_keys_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/providers/test-keys", base),
        post(gw_provider_test_keys_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/providers/discover", base),
        post(gw_provider_discover_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/providers/:provider/models", base),
        get(gw_provider_models_handler),
    )
    .route(
        &format!("{}/api/gateways/:gw/voices", base),
        get(gw_voices_handler),
    )
    .route(
        &format!("{}/api/logs/stream", base),
        get(logs_stream_handler),
    )
    .route(
        &format!("{}/api/tasks/health", base),
        get(tasks_health_handler),
    )
    .route(
        &format!("{}/api/tasks/presets", base),
        get(tasks_presets_handler),
    )
    .route(
        &format!("{}/api/tasks/cooldown/reset", base),
        post(tasks_cooldown_reset_handler),
    )
    .route(
        &format!("{}/api/captures", base),
        get(list_captures_handler).delete(delete_captures_handler),
    )
    .route(
        &format!("{}/api/captures/stats", base),
        get(capture_stats_handler),
    )
    .route(
        &format!("{}/api/captures/export", base),
        get(export_captures_jsonl_handler),
    )
    .route(
        &format!("{}/api/captures/sessions", base),
        get(list_capture_sessions_handler).post(create_capture_session_handler),
    )
    .route(
        &format!("{}/api/captures/sessions/:id", base),
        delete(delete_capture_session_handler),
    )
    .route(
        &format!("{}/api/captures/:id", base),
        get(get_capture_handler).delete(delete_capture_handler),
    )
    .route(
        &format!("{}/api/captures/:id/export", base),
        get(export_capture_handler),
    )
    .route(
        &format!("{}/api/captures/:id/replay", base),
        post(replay_capture_handler),
    )
    .route(
        &format!("{}/api/oauth/presets", base),
        get(oauth_presets_handler),
    )
    .route(
        &format!("{}/api/oauth/pools", base),
        get(list_oauth_pools_handler).post(create_oauth_pool_handler),
    )
    .route(
        &format!("{}/api/oauth/pools/:id", base),
        get(get_oauth_pool_handler)
            .put(update_oauth_pool_handler)
            .delete(delete_oauth_pool_handler),
    )
    .route(
        &format!("{}/api/oauth/pools/:id/connections", base),
        get(list_oauth_pool_connections_handler).post(create_oauth_connection_handler),
    )
    .route(
        &format!("{}/api/oauth/pools/:id/connect", base),
        post(connect_oauth_pool_handler),
    )
    .route(
        &format!("{}/api/oauth/probe-mcp", base),
        post(probe_mcp_oauth_handler),
    )
    .route(
        &format!("{}/oauth/callback", base),
        get(oauth_callback_handler),
    )
    .route(
        &format!("{}/api/oauth/connections/:cid/refresh", base),
        post(refresh_oauth_connection_handler),
    )
    .route(
        &format!("{}/api/oauth/connections/:cid/disable", base),
        post(disable_oauth_connection_handler),
    )
    .route(
        &format!("{}/api/oauth/connections/:cid", base),
        delete(delete_oauth_connection_handler),
    )
    .route(
        &format!("{}/api/oauth/pools/:id/test", base),
        post(test_oauth_pool_handler),
    )
    .route(
        &format!("{}/api/oauth/audit", base),
        get(oauth_audit_handler),
    )
    .route(
        &format!("{}/api/alerts/events", base),
        get(alerts_events_handler),
    )
    .route(
        &format!("{}/api/alerts/state", base),
        get(alerts_state_handler),
    )
    .route(
        &format!("{}/api/alerts/test", base),
        post(alerts_test_handler),
    )
    .route(
        &format!("{}/api/doctor/run", base),
        post(doctor_run_handler),
    )
    .route(
        &format!("{}/api/doctor/last", base),
        get(doctor_last_handler),
    )
    .route(&format!("{}/*path", base), get(asset_or_spa_handler))
}

/// Whether a request path is a UI page or static asset (served without the master token).
/// All `{ui.path}/api/*` routes remain protected by the master access token guard.
pub fn is_ui_asset(config: &GatewayConfig, path: &str) -> bool {
    if !config.ui.enabled {
        return false;
    }
    let base = config.ui.base_path();
    if path == base {
        return true;
    }
    let Some(rest) = path.strip_prefix(base.as_str()) else {
        return false;
    };
    if !rest.starts_with('/') {
        return false;
    }
    !rest.starts_with("/api/") && rest != "/api"
}

/// Render `index.html` with `window.__OPEN_GATEWAY_BASE__` injected
pub fn render_index(config: &GatewayConfig) -> String {
    let raw_html = WebAssets::get("index.html")
        .map(|f| String::from_utf8_lossy(&f.data).into_owned())
        .unwrap_or_else(|| FALLBACK_HTML.to_string());
    inject_base_script(&raw_html, config)
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn inject_base_script(html: &str, config: &GatewayConfig) -> String {
    let raw_base = config.ui.base_path();
    let escaped_base = escape_html_attr(&raw_base);
    // JSON string literal, with "</" escaped so it cannot close the <script> tag
    let base = serde_json::to_string(&raw_base)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace("</", "<\\/");
    let script = format!("<script>window.__OPEN_GATEWAY_BASE__ = {};</script>", base);
    let injected = format!("<base href=\"{}/\">{script}", escaped_base);

    if html.contains(BASE_SCRIPT_PLACEHOLDER) {
        html.replace(BASE_SCRIPT_PLACEHOLDER, &injected)
    } else if let Some(idx) = html.find("<head>") {
        let insert_at = idx + "<head>".len();
        let mut out = String::with_capacity(html.len() + injected.len());
        out.push_str(&html[..insert_at]);
        out.push_str(&injected);
        out.push_str(&html[insert_at..]);
        out
    } else if let Some(idx) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + injected.len());
        out.push_str(&html[..idx]);
        out.push_str(&injected);
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{}{}", injected, html)
    }
}

async fn index_handler(State(state): State<AppState>) -> Response {
    serve_index_html(&state.config)
}

async fn asset_or_spa_handler(
    State(state): State<AppState>,
    Path(rel_path): Path<String>,
) -> Response {
    let clean = rel_path.trim_start_matches('/');
    if clean.is_empty() || clean == "index.html" {
        return serve_index_html(&state.config);
    }

    if let Some(file) = WebAssets::get(clean) {
        let mime = mime_guess::from_path(clean).first_or_octet_stream();
        let mut resp = ([(header::CONTENT_TYPE, mime.to_string())], file.data).into_response();
        let headers = resp.headers_mut();
        if clean.starts_with("assets/") {
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
        }
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    // SPA client-side route fallback -> serve index.html
    serve_index_html(&state.config)
}

fn serve_index_html(config: &GatewayConfig) -> Response {
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        render_index(config),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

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

    let virtual_keys_count = state.storage.count_virtual_keys().unwrap_or(0);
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

async fn status_handler(State(state): State<AppState>) -> Response {
    let mut response = Json(build_status(&state)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn llm_health_handler(State(state): State<AppState>) -> Response {
    Json(state.llm.health_snapshot()).into_response()
}

async fn llm_provider_keys_health_handler(State(state): State<AppState>) -> Response {
    Json(state.llm.provider_key_health_snapshot()).into_response()
}

#[derive(Deserialize)]
struct UpstreamQuotaResetPayload {
    quota_id: String,
    counter: crate::storage::UpstreamCounter,
}

async fn llm_upstream_quota_reset_handler(
    State(state): State<AppState>,
    Json(payload): Json<UpstreamQuotaResetPayload>,
) -> Response {
    match state
        .llm
        .reset_provider_key_quota(&payload.quota_id, payload.counter)
    {
        Ok(true) => Json(serde_json::json!({"ok": true})).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Upstream key quota not found").into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to reset upstream key quota",
        )
            .into_response(),
    }
}

async fn llm_catalog_handler() -> Response {
    Json(crate::llm::catalog::builtin_provider_catalog()).into_response()
}

async fn llm_catalog_env_handler() -> Response {
    Json(crate::llm::catalog::detect_configured_env_vars()).into_response()
}

#[derive(Deserialize)]
struct CooldownResetPayload {
    provider: Option<String>,
    model: Option<String>,
}

async fn llm_cooldown_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<CooldownResetPayload>>,
) -> Response {
    if let Some(Json(p)) = payload {
        state
            .llm
            .reset_cooldown(p.provider.as_deref(), p.model.as_deref());
    } else {
        state.llm.reset_cooldown(None, None);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

#[derive(Deserialize)]
struct ProviderTestPayload {
    provider: String,
    #[serde(default)]
    provider_config: Option<crate::config::gateways::GatewayProviderConfig>,
    #[serde(default)]
    test_model: Option<String>,
}

async fn llm_provider_test_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    let res = state.llm.test_provider(&payload.provider).await;
    Json(res).into_response()
}

async fn llm_provider_probe_keys_handler(
    State(state): State<AppState>,
    Query(payload): Query<ProviderTestPayload>,
) -> Response {
    match state
        .llm
        .list_provider_probe_keys(&payload.provider, &state.config.api_key_pools)
    {
        Some(keys) => Json(keys).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider is absent from the active configuration",
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ProviderKeyTestPayload {
    provider: String,
    key_index: Option<usize>,
}

async fn llm_provider_test_keys_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderKeyTestPayload>,
) -> Response {
    match state
        .llm
        .test_provider_keys(
            &payload.provider,
            &state.config.api_key_pools,
            payload.key_index,
        )
        .await
    {
        Some(results) => Json(results).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider or key is absent from the active configuration",
        )
            .into_response(),
    }
}

async fn llm_provider_discover_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    let res = state.llm.discover_provider_models(&payload.provider).await;
    Json(res).into_response()
}

fn gateway_llm_or_404<'a>(
    state: &'a AppState,
    gw: &str,
) -> Result<&'a crate::llm::LlmRouter, Response> {
    state
        .gateways
        .llm_for(gw)
        .map(|arc| arc.as_ref())
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response())
}

async fn gw_health_handler(State(state): State<AppState>, Path(gw): Path<String>) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    Json(llm.health_snapshot()).into_response()
}

async fn gw_provider_keys_health_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    Json(llm.provider_key_health_snapshot()).into_response()
}

async fn gw_upstream_quota_reset_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<UpstreamQuotaResetPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm.reset_provider_key_quota(&payload.quota_id, payload.counter) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Upstream key quota not found").into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to reset upstream key quota",
        )
            .into_response(),
    }
}

async fn gw_cooldown_reset_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    payload: Option<Json<CooldownResetPayload>>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if let Some(Json(p)) = payload {
        llm.reset_cooldown(p.provider.as_deref(), p.model.as_deref());
    } else {
        llm.reset_cooldown(None, None);
    }
    if let Some(tasks) = state.gateways.tasks_for(&gw) {
        tasks.reset_cooldown(None);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

async fn gw_provider_test_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    if let Some(draft_cfg) = payload.provider_config {
        let llm = state.gateways.llm_for(&gw).unwrap_or(&state.llm);
        let res = llm
            .test_provider_config_with_model(
                &payload.provider,
                &draft_cfg.to_llm_provider(),
                payload.test_model.as_deref(),
            )
            .await;
        return Json(res).into_response();
    }
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let res = llm.test_provider(&payload.provider).await;
    Json(res).into_response()
}

async fn gw_provider_probe_keys_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Query(payload): Query<ProviderTestPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm.list_provider_probe_keys(&payload.provider, &state.config.api_key_pools) {
        Some(keys) => Json(keys).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider is absent from the active configuration",
        )
            .into_response(),
    }
}

async fn gw_provider_test_keys_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderKeyTestPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm
        .test_provider_keys(
            &payload.provider,
            &state.config.api_key_pools,
            payload.key_index,
        )
        .await
    {
        Some(results) => Json(results).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider or key is absent from the active configuration",
        )
            .into_response(),
    }
}

async fn gw_provider_discover_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    if let Some(draft_cfg) = payload.provider_config {
        let llm = state.gateways.llm_for(&gw).unwrap_or(&state.llm);
        let res = llm
            .discover_provider_models_config(&payload.provider, &draft_cfg.to_llm_provider())
            .await;
        return Json(res).into_response();
    }
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let res = llm.discover_provider_models(&payload.provider).await;
    Json(res).into_response()
}

fn parse_bool_query<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")))
}

#[derive(Deserialize)]
struct ProviderModelsQuery {
    #[serde(default, deserialize_with = "parse_bool_query")]
    refresh: Option<bool>,
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

fn catalog_meta_for_provider(provider: &str, base_url: &str) -> HashMap<String, ProviderModelMeta> {
    let mut map = HashMap::new();
    for entry in crate::llm::catalog::builtin_provider_catalog() {
        let base_match = !entry.base_url.is_empty()
            && !base_url.is_empty()
            && base_url
                .trim_end_matches('/')
                .eq_ignore_ascii_case(entry.base_url.trim_end_matches('/'));
        if entry.id == provider || base_match {
            for m in entry.models {
                let mut caps = Vec::new();
                if m.supports_tools {
                    caps.push("tools".to_string());
                }
                if m.supports_vision {
                    caps.push("vision".to_string());
                }
                if m.supports_audio {
                    caps.push("audio".to_string());
                }
                map.insert(
                    m.id.to_string(),
                    ProviderModelMeta {
                        context_window: Some(u64::from(m.context_window)),
                        max_output_tokens: None,
                        input_cost_per_million: Some(m.input_cost_per_million),
                        output_cost_per_million: Some(m.output_cost_per_million),
                        capabilities: caps,
                    },
                );
            }
            break;
        }
    }
    map
}

/// `GET {ui.path}/api/gateways/:gw/providers/:provider/models` — SQLite-cached model list with TTL background refresh.
async fn gw_provider_models_handler(
    State(state): State<AppState>,
    Path((gw, provider)): Path<(String, String)>,
    Query(q): Query<ProviderModelsQuery>,
) -> Response {
    let Some(llm_arc) = state.gateways.llm_for(&gw).cloned() else {
        return (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response();
    };
    let Some(prov_cfg) = llm_arc.config().providers.get(&provider) else {
        return (
            StatusCode::NOT_FOUND,
            format!("Provider '{}' not found in gateway '{}'", provider, gw),
        )
            .into_response();
    };

    let base_url = prov_cfg.base_url.clone();
    let base_url_hash = sha256_hex(base_url.trim());
    let ttl_secs = (state.config.model_list_ttl_hours.max(1) as i64) * 3600;
    let now = chrono::Utc::now().timestamp();
    let force_refresh = q.refresh.unwrap_or(false);

    let cached = state
        .storage
        .get_provider_models_cache(&gw, &provider)
        .ok()
        .flatten()
        .filter(|c| c.base_url_hash == base_url_hash);

    if let Some(ref entry) = cached {
        let stale = now.saturating_sub(entry.fetched_at) >= ttl_secs;
        if !force_refresh {
            if stale {
                let bg_llm = llm_arc.clone();
                let bg_storage = state.storage.clone();
                let bg_gw = gw.clone();
                let bg_prov = provider.clone();
                let bg_hash = base_url_hash.clone();
                tokio::spawn(async move {
                    let ts = chrono::Utc::now().timestamp();
                    match bg_llm.fetch_provider_models_live(&bg_prov).await {
                        Ok((models, metadata)) => {
                            let _ =
                                bg_storage.upsert_provider_models_cache(&CachedProviderModels {
                                    gateway: bg_gw,
                                    provider: bg_prov,
                                    base_url_hash: bg_hash,
                                    models,
                                    metadata,
                                    source: "live".to_string(),
                                    fetched_at: ts,
                                    error: None,
                                });
                        }
                        Err(err) => {
                            let _ =
                                bg_storage.set_provider_models_error(&bg_gw, &bg_prov, Some(&err));
                        }
                    }
                });
            }
            return Json(serde_json::json!({
                "gateway": entry.gateway,
                "provider": entry.provider,
                "models": entry.models,
                "metadata": entry.metadata,
                "source": entry.source,
                "fetched_at": entry.fetched_at,
                "stale": stale,
                "error": entry.error,
            }))
            .into_response();
        }
    }

    match llm_arc.fetch_provider_models_live(&provider).await {
        Ok((models, metadata)) => {
            let entry = CachedProviderModels {
                gateway: gw.clone(),
                provider: provider.clone(),
                base_url_hash,
                models,
                metadata,
                source: "live".to_string(),
                fetched_at: now,
                error: None,
            };
            let _ = state.storage.upsert_provider_models_cache(&entry);
            Json(serde_json::json!({
                "gateway": entry.gateway,
                "provider": entry.provider,
                "models": entry.models,
                "metadata": entry.metadata,
                "source": entry.source,
                "fetched_at": entry.fetched_at,
                "stale": false,
                "error": entry.error,
            }))
            .into_response()
        }
        Err(err) => {
            if let Some(old) = cached {
                let _ = state
                    .storage
                    .set_provider_models_error(&gw, &provider, Some(&err));
                Json(serde_json::json!({
                    "gateway": old.gateway,
                    "provider": old.provider,
                    "models": old.models,
                    "metadata": old.metadata,
                    "source": old.source,
                    "fetched_at": old.fetched_at,
                    "stale": true,
                    "error": err,
                }))
                .into_response()
            } else {
                let models = crate::llm::catalog::catalog_models_for_provider(&provider, &base_url);
                let metadata = catalog_meta_for_provider(&provider, &base_url);
                Json(serde_json::json!({
                    "gateway": gw,
                    "provider": provider,
                    "models": models,
                    "metadata": metadata,
                    "source": "catalog",
                    "fetched_at": 0,
                    "stale": true,
                    "error": err,
                }))
                .into_response()
            }
        }
    }
}

#[derive(Deserialize)]
struct VoicesQuery {
    combo: Option<String>,
    provider: Option<String>,
    #[serde(default, deserialize_with = "parse_bool_query")]
    refresh: Option<bool>,
}

/// `GET {ui.path}/api/gateways/:gw/voices` — fetch cached TTS voices for Edge, Google, OpenAI, or Gemini providers.
async fn gw_voices_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let Some(group) = state.config.gateways.get(&gw) else {
        return (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response();
    };

    let mut target_providers: Vec<String> = Vec::new();
    if let Some(ref p) = q.provider {
        if !p.trim().is_empty() {
            target_providers.push(p.trim().to_string());
        }
    } else if let Some(ref combo_id) = q.combo {
        if let Some(combo) = group
            .combos
            .iter()
            .find(|c| c.id == *combo_id || c.aliases.iter().any(|a| a == combo_id))
        {
            for t in combo.targets.iter().filter(|t| t.enabled) {
                if !target_providers.contains(&t.provider) {
                    target_providers.push(t.provider.clone());
                }
            }
        }
    }
    if target_providers.is_empty() {
        for (pname, pcfg) in &group.providers {
            if pcfg.enabled && !target_providers.contains(pname) {
                target_providers.push(pname.clone());
            }
        }
    }

    let refresh = q.refresh.unwrap_or(false);
    let client = reqwest::Client::new();
    let llm_arc = state.gateways.llm_for(&gw);
    let mut voices: Vec<crate::tasks::TtsVoiceInfo> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for pname in target_providers {
        let Some(prov) = group.providers.get(&pname) else {
            continue;
        };
        if !prov.enabled {
            continue;
        }
        match prov.format {
            crate::config::GatewayProviderFormat::EdgeTts => {
                match crate::tasks::edge_tts::fetch_edge_voices(
                    &client,
                    &pname,
                    &prov.base_url,
                    prov.chromium_version.as_deref(),
                    refresh,
                )
                .await
                {
                    Ok(list) => voices.extend(list),
                    Err(e) => {
                        warnings.push(format!("{pname}: {e}"));
                        for (vid, lang, gender) in [
                            ("en-US-AriaNeural", "en-US", "Female"),
                            ("en-US-GuyNeural", "en-US", "Male"),
                            ("vi-VN-HoaiMyNeural", "vi-VN", "Female"),
                            ("en-GB-SoniaNeural", "en-GB", "Female"),
                        ] {
                            voices.push(crate::tasks::TtsVoiceInfo {
                                id: vid.to_string(),
                                name: vid.to_string(),
                                language: lang.to_string(),
                                gender: Some(gender.to_string()),
                                provider: pname.clone(),
                                format: "edge_tts".to_string(),
                            });
                        }
                    }
                }
            }
            crate::config::GatewayProviderFormat::GoogleTts => {
                let first_key = llm_arc.as_ref().and_then(|llm| {
                    let llm_prov = prov.to_llm_provider();
                    llm.key_balancer()
                        .candidate_keys(&pname, &llm_prov, llm.api_key_selectors())
                        .into_iter()
                        .find(|k| k.secret.is_some())
                });
                match crate::tasks::google_tts::fetch_google_voices(
                    &client,
                    &pname,
                    &prov.base_url,
                    &prov.headers,
                    first_key.as_ref(),
                    refresh,
                )
                .await
                {
                    Ok(list) => voices.extend(list),
                    Err(e) => {
                        warnings.push(format!("{pname}: {e}"));
                        for (vid, lang) in [
                            ("en-US-Neural2-C", "en-US"),
                            ("vi-VN-Wavenet-A", "vi-VN"),
                            ("en-US-Standard-C", "en-US"),
                        ] {
                            voices.push(crate::tasks::TtsVoiceInfo {
                                id: vid.to_string(),
                                name: vid.to_string(),
                                language: lang.to_string(),
                                gender: None,
                                provider: pname.clone(),
                                format: "google_tts".to_string(),
                            });
                        }
                    }
                }
            }
            crate::config::GatewayProviderFormat::OpenaiTts
            | crate::config::GatewayProviderFormat::Openai => {
                for vid in [
                    "alloy", "echo", "fable", "onyx", "nova", "shimmer", "ash", "coral", "sage",
                ] {
                    voices.push(crate::tasks::TtsVoiceInfo {
                        id: vid.to_string(),
                        name: vid.to_string(),
                        language: "en-US".to_string(),
                        gender: None,
                        provider: pname.clone(),
                        format: prov.format.as_str().to_string(),
                    });
                }
            }
            crate::config::GatewayProviderFormat::GeminiTts
            | crate::config::GatewayProviderFormat::Gemini => {
                for vid in ["Kore", "Puck", "Charon", "Fenrir", "Aoede"] {
                    voices.push(crate::tasks::TtsVoiceInfo {
                        id: vid.to_string(),
                        name: vid.to_string(),
                        language: "en-US".to_string(),
                        gender: None,
                        provider: pname.clone(),
                        format: prov.format.as_str().to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Json(serde_json::json!({
        "gateway": gw,
        "voices": voices,
        "warnings": warnings,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct AgentInteractionsQuery {
    limit: Option<usize>,
    status: Option<String>,
    gateway: Option<String>,
}

async fn agents_list_interactions_handler(
    State(state): State<AppState>,
    Query(q): Query<AgentInteractionsQuery>,
) -> Response {
    let status = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let gateway = q
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match state
        .storage
        .list_agent_interactions(q.limit.unwrap_or(50), status, gateway)
    {
        Ok(interactions) => {
            Json(serde_json::json!({ "interactions": interactions })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed listing interactions: {e}"),
        )
            .into_response(),
    }
}

async fn agents_get_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.storage.get_agent_interaction(&id) {
        Ok(Some(rec)) => Json(rec).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn agents_poll_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let rec = match state.storage.get_agent_interaction(&id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response()
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let llm = state
        .gateways
        .llm_for(&rec.gateway)
        .map(|arc| arc.as_ref())
        .unwrap_or(state.llm.as_ref());
    match crate::llm::interactions::poll_interaction_by_id(llm, &id).await {
        Ok((updated, upstream)) => {
            Json(serde_json::json!({ "interaction": updated, "upstream": upstream }))
                .into_response()
        }
        Err((sc, msg)) => (sc, msg).into_response(),
    }
}

async fn agents_cancel_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let rec = match state.storage.get_agent_interaction(&id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response()
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let llm = state
        .gateways
        .llm_for(&rec.gateway)
        .map(|arc| arc.as_ref())
        .unwrap_or(state.llm.as_ref());
    match crate::llm::interactions::cancel_interaction_by_id(llm, &id).await {
        Ok((updated, upstream)) => {
            Json(serde_json::json!({ "interaction": updated, "upstream": upstream }))
                .into_response()
        }
        Err((sc, msg)) => (sc, msg).into_response(),
    }
}

#[derive(Deserialize)]
struct LiveLogsStreamQuery {
    gateway: Option<String>,
    combo: Option<String>,
    provider: Option<String>,
    status: Option<String>,
    #[serde(default, deserialize_with = "parse_bool_query")]
    errors_only: Option<bool>,
    event: Option<String>,
}

/// `GET {ui.path}/api/logs/stream` — SSE stream of realtime redacted request lifecycle events.
async fn logs_stream_handler(
    State(state): State<AppState>,
    Query(q): Query<LiveLogsStreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let filter = LiveLogFilter {
        gateway: q.gateway.filter(|s| !s.trim().is_empty()),
        combo: q.combo.filter(|s| !s.trim().is_empty()),
        provider: q.provider.filter(|s| !s.trim().is_empty()),
        status: q.status.filter(|s| !s.trim().is_empty()),
        errors_only: q.errors_only.unwrap_or(false),
        event: q.event.filter(|s| !s.trim().is_empty()),
    };
    let mut rx = state.live_logs.subscribe();
    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(256);

    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if !filter.matches(&ev) {
                        continue;
                    }
                    let ev_name = ev.event_name();
                    if let Ok(data) = serde_json::to_string(&ev) {
                        let sse_ev = Event::default().event(ev_name).data(data);
                        if tx.send(Ok(sse_ev)).await.is_err() {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    let payload = serde_json::json!({ "dropped": dropped }).to_string();
                    let sse_ev = Event::default().event("lagged").data(payload);
                    if tx.send(Ok(sse_ev)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    Sse::new(ReceiverStream::new(stream_rx)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    )
}

#[derive(Deserialize)]
struct SummaryQuery {
    hours: Option<u32>,
}

async fn llm_usage_summary_handler(
    State(state): State<AppState>,
    Query(q): Query<SummaryQuery>,
) -> Response {
    match state.storage.get_usage_summary(q.hours.unwrap_or(24)) {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn llm_usage_timeseries_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageTimeSeriesFilter>,
) -> Response {
    match state.storage.get_usage_timeseries(&filter) {
        Ok(series) => Json(series).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn llm_logs_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageLogFilter>,
) -> Response {
    match state.storage.query_usage_logs(&filter) {
        Ok(page) => Json(page).into_response(),
        Err(e) => usage_query_error_response(e),
    }
}

fn combo_defs(config: &GatewayConfig, gateway: Option<&str>) -> Vec<ComboDef> {
    if !config.gateways.is_empty() {
        return config
            .gateways
            .iter()
            .filter(|(id, _)| gateway.is_none_or(|g| g == id.as_str()))
            .flat_map(|(_, group)| {
                group.combos.iter().map(|c| ComboDef {
                    id: c.id.clone(),
                    aliases: c.aliases.clone(),
                })
            })
            .collect();
    }
    config
        .llm
        .models
        .iter()
        .map(|m| ComboDef {
            id: m.id.clone(),
            aliases: m.aliases.clone(),
        })
        .collect()
}

/// `GET {ui.path}/api/llm/slo` — success rate, p95 latency and sample count per combo,
/// judged against the saved thresholds. See `storage::combo_slo` for the measurement rules.
async fn llm_slo_handler(
    State(state): State<AppState>,
    Query(q): Query<ComboSloQuery>,
) -> Response {
    let (from, to) = match resolve_slo_window(&q) {
        Ok(window) => window,
        Err(e) => return usage_query_error_response(e),
    };
    let gw_filter = q
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut combos = combo_defs(&state.config, gw_filter.as_deref());
    if let Some(only) = q.combo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        combos.retain(|c| c.id == only);
        if combos.is_empty() {
            return (StatusCode::NOT_FOUND, format!("Unknown combo '{}'", only)).into_response();
        }
    }
    let models: Vec<String> = combos
        .iter()
        .flat_map(|c| std::iter::once(c.id.clone()).chain(c.aliases.iter().cloned()))
        .collect();
    let storage = state.storage.clone();
    let (window_from, window_to) = (from.clone(), to.clone());
    let loaded = tokio::task::spawn_blocking(move || {
        let samples =
            storage.combo_slo_samples(&window_from, &window_to, &models, gw_filter.as_deref())?;
        let thresholds = storage.list_combo_slo_thresholds()?;
        Ok::<_, UsageQueryError>((samples, thresholds))
    })
    .await;
    let (samples, thresholds) = match loaded {
        Ok(Ok(data)) => data,
        Ok(Err(e)) => return usage_query_error_response(e),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let default_threshold = thresholds
        .iter()
        .find(|t| t.combo == DEFAULT_THRESHOLD_KEY)
        .cloned()
        .unwrap_or_else(ComboSloThreshold::builtin_default);
    Json(ComboSloResponse {
        from,
        to,
        method: SLO_METHOD,
        default_threshold,
        combos: compute_combo_slo(&samples, &combos, &thresholds),
    })
    .into_response()
}

/// `GET {ui.path}/api/llm/slo/thresholds` — the default (`*`) and per-combo thresholds.
async fn llm_slo_thresholds_handler(State(state): State<AppState>) -> Response {
    match state.storage.list_combo_slo_thresholds() {
        Ok(rows) => {
            let default = rows
                .iter()
                .find(|t| t.combo == DEFAULT_THRESHOLD_KEY)
                .cloned()
                .unwrap_or_else(ComboSloThreshold::builtin_default);
            let combos: Vec<_> = rows
                .into_iter()
                .filter(|t| t.combo != DEFAULT_THRESHOLD_KEY)
                .collect();
            Json(serde_json::json!({ "default": default, "combos": combos })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `PUT {ui.path}/api/llm/slo/thresholds/:combo` — save a threshold; `*` is the default.
async fn llm_slo_threshold_put_handler(
    State(state): State<AppState>,
    Path(combo): Path<String>,
    Json(input): Json<ComboSloThresholdInput>,
) -> Response {
    let threshold = ComboSloThreshold {
        combo: combo.trim().to_string(),
        success_target_pct: input.success_target_pct,
        p95_target_ms: input.p95_target_ms,
        min_samples: input.min_samples,
        updated_at: None,
    };
    if let Err(message) = threshold.validate() {
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    match state.storage.upsert_combo_slo_threshold(&threshold) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `DELETE {ui.path}/api/llm/slo/thresholds/:combo` — drop an override (or reset the default).
async fn llm_slo_threshold_delete_handler(
    State(state): State<AppState>,
    Path(combo): Path<String>,
) -> Response {
    match state.storage.delete_combo_slo_threshold(combo.trim()) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "No saved threshold for this combo").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn usage_query_error_response(e: UsageQueryError) -> Response {
    let status = match e {
        UsageQueryError::InvalidFilter(_) => StatusCode::BAD_REQUEST,
        UsageQueryError::TooManyRows(_) => StatusCode::PAYLOAD_TOO_LARGE,
        UsageQueryError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, e.to_string()).into_response()
}

/// `GET {ui.path}/api/llm/logs/export.csv` — every usage log matching the same
/// filters as `/api/llm/logs` (plus `from`/`to` UTC bounds), ignoring pagination.
async fn llm_logs_export_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageLogFilter>,
) -> Response {
    let storage = state.storage.clone();
    let rows = match tokio::task::spawn_blocking(move || storage.export_usage_logs(&filter)).await {
        Ok(Ok(rows)) => rows,
        Ok(Err(e)) => return usage_query_error_response(e),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // UTF-8 BOM so spreadsheet apps detect the encoding of non-ASCII model names.
    let body = format!("\u{feff}{}", usage_logs_to_csv(&rows));
    let filename = format!(
        "llm-usage-{}.csv",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", filename),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

async fn llm_attempts_handler(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Response {
    match state.storage.query_provider_attempts(&request_id) {
        Ok(attempts) => Json(serde_json::json!({ "attempts": attempts })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_virtual_keys_handler(State(state): State<AppState>) -> Response {
    match state.storage.list_virtual_keys() {
        Ok(keys) => Json(keys).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn create_virtual_key_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateVirtualKeyRequest>,
) -> Response {
    match state.storage.create_virtual_key(req) {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn update_virtual_key_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateVirtualKeyRequest>,
) -> Response {
    match state.storage.update_virtual_key(&id, req) {
        Ok(Some(updated)) => Json(updated).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn reset_virtual_key_spend_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.storage.reset_virtual_key_spend(&id) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn delete_virtual_key_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.storage.delete_virtual_key(&id) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn mcp_tools_handler(State(state): State<AppState>) -> Response {
    Json(state.mcp.aggregated_tools_snapshot().await).into_response()
}

async fn mcp_keys_health_handler(State(state): State<AppState>) -> Response {
    Json(state.mcp.key_health_snapshot()).into_response()
}

#[derive(Deserialize)]
struct McpResetPayload {
    server: Option<String>,
}

async fn mcp_keys_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<McpResetPayload>>,
) -> Response {
    state
        .mcp
        .reset_key_cooldown(payload.as_ref().and_then(|p| p.0.server.as_deref()));
    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct McpInspectPayload {
    server: String,
    #[serde(default)]
    config: Option<crate::config::McpServerConfig>,
}

async fn mcp_server_inspect_handler(
    State(state): State<AppState>,
    Json(payload): Json<McpInspectPayload>,
) -> Response {
    Json(
        state
            .mcp
            .inspect_server(&payload.server, payload.config)
            .await,
    )
    .into_response()
}

#[derive(Deserialize)]
struct McpCallPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    original_tool: Option<String>,
    #[serde(default)]
    config: Option<crate::config::McpServerConfig>,
    #[serde(default)]
    arguments: serde_json::Value,
}

async fn mcp_call_handler(
    State(state): State<AppState>,
    Json(payload): Json<McpCallPayload>,
) -> Response {
    let args = if payload.arguments.is_null() {
        serde_json::json!({})
    } else {
        payload.arguments
    };
    let result = match (payload.server, payload.original_tool) {
        (Some(srv), Some(orig)) if !srv.is_empty() && !orig.is_empty() => {
            state
                .mcp
                .call_tool_on_server(&srv, &orig, args, payload.config)
                .await
        }
        _ => state.mcp.call_tool_direct(&payload.name, args).await,
    };
    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

async fn tasks_health_handler(State(state): State<AppState>) -> Response {
    Json(state.tasks.health_snapshot()).into_response()
}

async fn tasks_presets_handler() -> Response {
    Json(crate::tasks::builtin_task_presets()).into_response()
}

#[derive(Deserialize)]
struct TaskResetPayload {
    task_id: Option<String>,
}

async fn tasks_cooldown_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<TaskResetPayload>>,
) -> Response {
    state
        .tasks
        .reset_cooldown(payload.as_ref().and_then(|p| p.0.task_id.as_deref()));
    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct CaptureExportQuery {
    format: Option<String>,
}

#[derive(Deserialize)]
struct CaptureReplayQuery {
    target: Option<String>,
    n: Option<u32>,
}

fn infer_base_url(headers: &HeaderMap, fallback_port: u16) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http");
    match host {
        Some(h) => format!("{}://{}", proto, h),
        None => format!("http://127.0.0.1:{}", fallback_port),
    }
}

async fn capture_stats_handler(State(state): State<AppState>) -> Response {
    let cfg = state.capture.config();
    let (total_count, storage_bytes) = state.storage.capture_storage_stats().unwrap_or((0, 0));
    Json(serde_json::json!({
        "enabled": cfg.enabled,
        "include_stream_chunks": cfg.include_stream_chunks,
        "include_binary": cfg.include_binary,
        "only_errors": cfg.only_errors,
        "retention_days": cfg.retention_days,
        "max_storage_mb": cfg.max_storage_mb,
        "max_body_kb": cfg.max_body_kb,
        "queue_size": cfg.queue_size,
        "storage_bytes": storage_bytes,
        "total_count": total_count,
        "active_sessions": state.capture.active_session_count(),
    }))
    .into_response()
}

async fn list_captures_handler(
    State(state): State<AppState>,
    Query(filter): Query<CaptureFilter>,
) -> Response {
    match state.storage.list_captures(&filter) {
        Ok(page) => Json(page).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_captures_handler(
    State(state): State<AppState>,
    Query(filter): Query<CaptureFilter>,
) -> Response {
    match state.storage.delete_captures_filtered(&filter) {
        Ok(deleted) => {
            if let Ok(bytes) = state.storage.capture_storage_bytes() {
                state.metrics.set_capture_storage_bytes(bytes);
            }
            Json(serde_json::json!({ "ok": true, "deleted": deleted })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn export_captures_jsonl_handler(
    State(state): State<AppState>,
    Query(mut filter): Query<CaptureFilter>,
) -> Response {
    let limit = filter.limit.unwrap_or(100).clamp(1, 200);
    filter.limit = Some(limit);
    let page = match state.storage.list_captures(&filter) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let mut details = Vec::with_capacity(page.items.len());
    for item in page.items {
        if let Ok(Some(d)) = state.storage.get_capture(&item.id) {
            details.push(d);
        }
    }
    let body = capture_export::export_jsonl(&details);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn list_capture_sessions_handler(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({ "sessions": state.capture.list_sessions() })).into_response()
}

async fn create_capture_session_handler(
    State(state): State<AppState>,
    Json(payload): Json<CreateCaptureSessionRequest>,
) -> Response {
    match state.capture.create_session(payload) {
        Ok(session) => (StatusCode::CREATED, Json(session)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_capture_session_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if state.capture.delete_session(&id) {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture session not found" })),
        )
            .into_response()
    }
}

async fn get_capture_handler(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.storage.get_capture(&id) {
        Ok(Some(detail)) => Json(detail).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_capture_handler(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.storage.delete_capture(&id) {
        Ok(true) => {
            if let Ok(bytes) = state.storage.capture_storage_bytes() {
                state.metrics.set_capture_storage_bytes(bytes);
            }
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn export_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<CaptureExportQuery>,
    headers: HeaderMap,
) -> Response {
    let detail = match state.storage.get_capture(&id) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Capture not found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let base_url = infer_base_url(&headers, state.config.server.port);
    let fmt = q
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase();
    match fmt.as_str() {
        "json" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            capture_export::export_json(&detail),
        )
            .into_response(),
        "curl" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            capture_export::export_curl(&detail, &base_url),
        )
            .into_response(),
        "har" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            serde_json::to_string_pretty(&capture_export::export_har(&detail, &base_url))
                .unwrap_or_else(|_| "{}".to_string()),
        )
            .into_response(),
        other => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Unsupported export format '{}'; expected json, curl, or har", other)
            })),
        )
            .into_response(),
    }
}

async fn replay_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<CaptureReplayQuery>,
    headers: HeaderMap,
) -> Response {
    let detail = match state.storage.get_capture(&id) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Capture not found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let llm = state
        .gateways
        .llm_for(&detail.summary.gateway)
        .unwrap_or(&state.llm);
    let target = q
        .target
        .as_deref()
        .unwrap_or("combo")
        .trim()
        .to_ascii_lowercase();

    if target == "attempt" {
        let attempt_no = q.n.unwrap_or(1);
        let Some(part) = detail
            .parts
            .iter()
            .find(|p| p.kind == "attempt_request" && p.attempt_no == attempt_no)
        else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": format!("attempt_request #{} not found in capture", attempt_no)
                })),
            )
                .into_response();
        };
        if part.truncated {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "Captured attempt request body was truncated and cannot be replayed directly"
                })),
            )
                .into_response();
        }
        let provider = part.provider.as_deref().unwrap_or("");
        let model = part.model.as_deref().unwrap_or("");
        let ingress_path = detail
            .parts
            .iter()
            .find(|p| p.kind == "ingress_request")
            .and_then(|p| p.model.as_deref())
            .unwrap_or("/v1/chat/completions");
        match llm
            .replay_provider_attempt(provider, model, ingress_path, part.body.as_bytes())
            .await
        {
            Ok((status, body, latency_ms)) => {
                let body_json: Option<serde_json::Value> = serde_json::from_str(&body).ok();
                return Json(serde_json::json!({
                    "target": "attempt",
                    "attempt_no": attempt_no,
                    "status": status,
                    "provider": provider,
                    "model": model,
                    "latency_ms": latency_ms,
                    "body": body,
                    "body_json": body_json,
                }))
                .into_response();
            }
            Err((status, msg)) => {
                return (status, Json(serde_json::json!({ "error": msg }))).into_response();
            }
        }
    }

    if target != "combo" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Unsupported replay target '{}'; expected combo or attempt", target)
            })),
        )
            .into_response();
    }

    let Some(ingress_part) = detail.parts.iter().find(|p| p.kind == "ingress_request") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Captured request has no ingress_request part" })),
        )
            .into_response();
    };
    if ingress_part.truncated {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Captured ingress request body was truncated and cannot be replayed directly"
            })),
        )
            .into_response();
    }
    let body_json: serde_json::Value = match serde_json::from_str(&ingress_part.body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Captured ingress body is not valid JSON: {}", e)
                })),
            )
                .into_response();
        }
    };

    let mut replay_headers = HeaderMap::new();
    replay_headers.insert(
        HeaderName::from_static("x-og-replay"),
        HeaderValue::from_static("1"),
    );
    if headers
        .get("x-og-capture")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        replay_headers.insert(
            HeaderName::from_static("x-og-capture"),
            HeaderValue::from_static("1"),
        );
    }
    if state.master_access_token.enabled {
        if let Some(tok) = state.master_access_token.tokens.first() {
            if let Ok(name) =
                HeaderName::from_bytes(state.master_access_token.header_name.as_bytes())
            {
                let val_str = if name == header::AUTHORIZATION
                    && !tok.to_ascii_lowercase().starts_with("bearer ")
                {
                    format!("Bearer {}", tok)
                } else {
                    tok.clone()
                };
                if let Ok(val) = HeaderValue::from_str(&val_str) {
                    replay_headers.insert(name, val);
                }
            }
        }
    }

    let started = std::time::Instant::now();
    let ingress_path = ingress_part.model.as_deref().unwrap_or("");
    let (resp_status, resp_body) = if ingress_path.contains("/decisions") {
        match llm
            .execute_decision_internal_with_path(
                AuthenticatedClient::Master,
                body_json,
                None,
                None,
                Some(&replay_headers),
                Some(ingress_path),
            )
            .await
        {
            Ok(v) => (
                200u16,
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            ),
            Err((status, err_type, msg, _)) => {
                let err_resp = openai_error_response(status, err_type, &msg);
                let st = err_resp.status().as_u16();
                let bytes = axum::body::to_bytes(err_resp.into_body(), 10 * 1024 * 1024)
                    .await
                    .unwrap_or_default();
                (st, String::from_utf8_lossy(&bytes).into_owned())
            }
        }
    } else {
        let mut payload = body_json;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("stream".to_string(), serde_json::json!(false));
        }
        let resp = if ingress_path
            .split('?')
            .next()
            .is_some_and(|path| path.ends_with("/responses"))
        {
            crate::llm::responses::replay(
                state.clone(),
                &detail.summary.gateway,
                ingress_path,
                replay_headers,
                payload,
            )
            .await
        } else if ingress_path.contains("/embeddings") {
            llm.execute_embeddings_with_path(
                Some(ingress_path),
                &replay_headers,
                &state.master_access_token,
                payload,
            )
            .await
        } else if ingress_path.contains("/v1/tasks/")
            || ingress_path.contains("/audio/transcriptions")
            || ingress_path.contains("/audio/speech")
            || ingress_path.contains("/images/generations")
            || ingress_path.contains("/rerank")
        {
            let tasks = state
                .gateways
                .tasks_for(&detail.summary.gateway)
                .unwrap_or(&state.tasks);
            let body_bytes =
                axum::body::Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
            if ingress_path.contains("/audio/transcriptions") {
                crate::tasks::execute_transcription_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/audio/speech") {
                crate::tasks::execute_speech_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/images/generations") {
                crate::tasks::execute_images_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/rerank") {
                crate::tasks::execute_rerank_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else {
                tasks
                    .execute_task_with_path(
                        &detail.summary.combo,
                        Some(ingress_path),
                        &replay_headers,
                        &state,
                        payload,
                        false,
                    )
                    .await
            }
        } else {
            llm.execute_chat_with_path(
                IngressFormat::OpenAi,
                Some(ingress_path),
                &replay_headers,
                &state.master_access_token,
                payload,
            )
            .await
        };
        let st = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024)
            .await
            .unwrap_or_default();
        (st, String::from_utf8_lossy(&bytes).into_owned())
    };
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let body_json_out: Option<serde_json::Value> = serde_json::from_str(&resp_body).ok();
    Json(serde_json::json!({
        "target": "combo",
        "status": resp_status,
        "gateway": detail.summary.gateway,
        "combo": detail.summary.combo,
        "latency_ms": latency_ms,
        "body": resp_body,
        "body_json": body_json_out,
    }))
    .into_response()
}

// =========================================================================
// OAuth Pools & Connections Management APIs
// =========================================================================

fn sanitize_pool_summary(
    mut summary: crate::oauth::OAuthPoolSummary,
) -> crate::oauth::OAuthPoolSummary {
    if let Some(ref sec) = summary.config.client_secret {
        if !sec.trim().starts_with('$') {
            summary.config.client_secret = Some(crate::oauth::mask_token_preview(sec));
        }
    }
    summary
}

async fn oauth_presets_handler() -> Response {
    Json(serde_json::json!({
        "presets": crate::oauth::builtin_oauth_presets(),
    }))
    .into_response()
}

async fn list_oauth_pools_handler(State(state): State<AppState>) -> Response {
    let pools: Vec<_> = state
        .oauth
        .list_pools_summary(&state.config)
        .into_iter()
        .map(sanitize_pool_summary)
        .collect();
    Json(serde_json::json!({
        "pools": pools,
        "secret_key_configured": state.oauth.is_secret_key_configured(),
        "public_base_url": state.oauth.public_base_url(),
        "redirect_uri": state.oauth.redirect_uri(),
    }))
    .into_response()
}

async fn get_oauth_pool_handler(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let summary = state
        .oauth
        .list_pools_summary(&state.config)
        .into_iter()
        .find(|p| p.id == id);
    let Some(summary) = summary else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    };
    let connections = state.oauth.list_connections(Some(&id)).unwrap_or_default();
    let audit = state.oauth.list_audit(Some(&id), 50).unwrap_or_default();
    // The pool's own redirect_uri override wins over the global callback URL.
    let redirect_uri = summary
        .redirect_uri
        .clone()
        .or_else(|| state.oauth.redirect_uri());
    Json(serde_json::json!({
        "pool": sanitize_pool_summary(summary),
        "connections": connections,
        "audit": audit,
        "secret_key_configured": state.oauth.is_secret_key_configured(),
        "public_base_url": state.oauth.public_base_url(),
        "redirect_uri": redirect_uri,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct UpsertOAuthPoolBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(flatten)]
    pool: crate::config::OAuthPoolConfig,
}

async fn create_oauth_pool_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpsertOAuthPoolBody>,
) -> Response {
    let pool_id = body
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(pool_id) = pool_id else {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Missing non-empty 'id' for new OAuth pool",
        );
    };
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if cfg.oauth_pools.contains_key(&pool_id) {
        return openai_error_response(
            StatusCode::CONFLICT,
            "conflict",
            &format!("OAuth pool '{}' already exists", pool_id),
        );
    }
    cfg.oauth_pools.insert(pool_id.clone(), body.pool);
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

async fn update_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<crate::config::OAuthPoolConfig>,
) -> Response {
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !cfg.oauth_pools.contains_key(&id) {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    }
    cfg.oauth_pools.insert(id, body);
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

async fn delete_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if cfg.oauth_pools.shift_remove(&id).is_none() {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    }
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

async fn list_oauth_pool_connections_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.oauth.list_connections(Some(&id)) {
        Ok(connections) => Json(serde_json::json!({ "connections": connections })).into_response(),
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

async fn create_oauth_connection_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<crate::oauth::CreateOAuthConnectionRequest>,
) -> Response {
    match state.oauth.create_connection(&id, body, "admin").await {
        Ok(conn) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "connection": conn })),
        )
            .into_response(),
        Err(e) => openai_error_response(StatusCode::BAD_REQUEST, "oauth_error", &e.to_string()),
    }
}

async fn refresh_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
) -> Response {
    match state
        .oauth
        .force_refresh_connection(&cid, Some("admin"), None)
        .await
    {
        Ok(tok) => Json(serde_json::json!({
            "ok": true,
            "connection_id": tok.connection_id,
            "token_preview": tok.token_preview,
        }))
        .into_response(),
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            "oauth_refresh_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize, Default)]
struct DisableOAuthConnectionBody {
    #[serde(default)]
    enabled: bool,
}

async fn disable_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
    body: Option<Json<DisableOAuthConnectionBody>>,
) -> Response {
    let enabled = body.map(|b| b.enabled).unwrap_or(false);
    match state.oauth.set_connection_enabled(&cid, enabled, "admin") {
        Ok(true) => Json(serde_json::json!({ "ok": true, "enabled": enabled })).into_response(),
        Ok(false) => {
            openai_error_response(StatusCode::NOT_FOUND, "not_found", "Connection not found")
        }
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

async fn delete_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
) -> Response {
    match state.oauth.delete_connection(&cid, "admin").await {
        Ok(true) => Json(serde_json::json!({ "ok": true, "deleted": true })).into_response(),
        Ok(false) => {
            openai_error_response(StatusCode::NOT_FOUND, "not_found", "Connection not found")
        }
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

async fn test_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.oauth.test_pool(&id).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => Json(crate::oauth::OAuthPoolTestResult {
            ok: false,
            pool_id: id,
            connection_id: None,
            token_preview: None,
            status: None,
            message: e.to_string(),
        })
        .into_response(),
    }
}

#[derive(Deserialize)]
struct OAuthAuditQuery {
    pool_id: Option<String>,
    limit: Option<usize>,
}

async fn oauth_audit_handler(
    State(state): State<AppState>,
    Query(q): Query<OAuthAuditQuery>,
) -> Response {
    match state
        .oauth
        .list_audit(q.pool_id.as_deref(), q.limit.unwrap_or(100))
    {
        Ok(entries) => Json(serde_json::json!({ "entries": entries })).into_response(),
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize, Default)]
struct ConnectOAuthBody {
    label: Option<String>,
}

async fn connect_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<ConnectOAuthBody>>,
) -> Response {
    let label = body.and_then(|b| b.0.label);
    match state.oauth.start_connect_flow(&id, "admin", label).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => openai_error_response(
            StatusCode::BAD_REQUEST,
            "oauth_connect_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize)]
struct ProbeMcpBody {
    url: String,
}

async fn probe_mcp_oauth_handler(
    State(state): State<AppState>,
    Json(body): Json<ProbeMcpBody>,
) -> Response {
    let res = state.oauth.probe_mcp(&body.url).await;
    Json(res).into_response()
}

#[derive(Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// JSON string literal safe to embed inside an inline `<script>`.
fn js_string_literal(value: &str) -> String {
    serde_json::Value::from(value)
        .to_string()
        .replace('<', "\\u003c")
}

async fn oauth_callback_handler(
    State(state): State<AppState>,
    Query(q): Query<OAuthCallbackQuery>,
) -> Response {
    let render = |status: StatusCode, ok: bool, title: &str, msg: &str, pool_id: Option<&str>| {
        let safe_title = escape_html_attr(title);
        let safe_msg = escape_html_attr(msg);
        let notify_script = if ok {
            let pool_js = js_string_literal(pool_id.unwrap_or_default());
            format!(
                "<script>try{{if(window.opener){{window.opener.postMessage({{type:'og-oauth-connected',poolId:{}}},window.location.origin);}}}}catch(e){{}}</script>",
                pool_js
            )
        } else {
            String::new()
        };
        let html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font-family:system-ui,-apple-system,sans-serif;background:#0f172a;color:#e2e8f0;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}}.card{{background:#111827;border:1px solid {};border-radius:12px;padding:24px 28px;max-width:440px;text-align:center}}h1{{font-size:18px;margin:0 0 8px}}p{{font-size:13px;color:#94a3b8;margin:0}}</style></head><body><div class=\"card\"><h1>{}</h1><p>{}</p></div>{}</body></html>",
            safe_title,
            if ok { "#059669" } else { "#dc2626" },
            safe_title,
            safe_msg,
            notify_script,
        );
        (status, axum::response::Html(html)).into_response()
    };

    if let Some(err) = q.error.filter(|s| !s.trim().is_empty()) {
        let desc = q.error_description.unwrap_or_else(|| err.clone());
        return render(
            StatusCode::BAD_REQUEST,
            false,
            "OAuth Authorization Failed",
            &desc,
            None,
        );
    }

    let code = q.code.as_deref().unwrap_or("");
    let state_param = q.state.as_deref().unwrap_or("");
    match state.oauth.complete_callback(code, state_param).await {
        Ok(res) => render(
            StatusCode::OK,
            true,
            "Connected — có thể đóng tab này",
            &format!(
                "OAuth account connected to pool \"{}\". You may close this window.",
                res.pool_id
            ),
            Some(&res.pool_id),
        ),
        Err(e) => render(
            StatusCode::BAD_REQUEST,
            false,
            "OAuth Callback Error",
            &e.to_string(),
            None,
        ),
    }
}

#[derive(Debug, Deserialize)]
struct AlertsEventsQuery {
    #[serde(default)]
    limit: Option<u32>,
}

async fn alerts_events_handler(
    State(state): State<AppState>,
    Query(q): Query<AlertsEventsQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    match state.storage.list_alert_events(limit) {
        Ok(events) => Json(serde_json::json!({ "events": events })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn alerts_state_handler(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({
        "enabled": state.alerts.is_enabled(),
        "firing": state.alerts.firing_state(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct AlertTestBody {
    channel: String,
    #[serde(default)]
    alerts: Option<crate::config::AlertsConfig>,
}

async fn alerts_test_handler(
    State(state): State<AppState>,
    Json(body): Json<AlertTestBody>,
) -> Response {
    if let Some(ref override_cfg) = body.alerts {
        if let Err(e) = override_cfg.validate() {
            return (StatusCode::BAD_REQUEST, e.to_string()).into_response();
        }
    }
    match state
        .alerts
        .send_test(&body.channel, body.alerts.as_ref())
        .await
    {
        Ok(res) => Json(res).into_response(),
        Err((status, msg)) => (status, msg).into_response(),
    }
}

async fn doctor_run_handler(
    State(state): State<AppState>,
    payload: Option<Json<crate::doctor::DoctorRunRequest>>,
) -> impl IntoResponse {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let report = state.doctor.run(&state, req).await;
    Json(report)
}

async fn doctor_last_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.doctor.last_report())
}

#[derive(Deserialize)]
struct ForecastQuery {
    month: Option<String>,
}

async fn forecast_handler(
    State(state): State<AppState>,
    Query(q): Query<ForecastQuery>,
) -> Response {
    match crate::forecast::compute_forecast(
        &state.storage,
        &state.config.budget,
        q.month.as_deref(),
    ) {
        Ok(report) => Json(report).into_response(),
        Err(msg) => openai_error_response(StatusCode::BAD_REQUEST, "invalid_request_error", &msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_config(path: &str) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        config.ui.enabled = true;
        config.ui.path = path.to_string();
        config
    }

    #[test]
    fn js_string_literal_cannot_leave_script_or_string() {
        let out = js_string_literal("a'\"</script>");
        assert_eq!(
            serde_json::from_str::<String>(&out).unwrap(),
            "a'\"</script>"
        );
        assert!(!out.contains('<'));
    }

    #[test]
    fn test_is_ui_asset() {
        let config = ui_config("/_gateway");
        assert!(is_ui_asset(&config, "/_gateway"));
        assert!(is_ui_asset(&config, "/_gateway/"));
        assert!(is_ui_asset(&config, "/_gateway/providers"));
        assert!(is_ui_asset(&config, "/_gateway/models/x"));
        assert!(is_ui_asset(&config, "/_gateway/llm/models"));
        assert!(is_ui_asset(&config, "/_gateway/assets/app.js"));
        assert!(!is_ui_asset(&config, "/_gateway/api/status"));
        assert!(!is_ui_asset(&config, "/_gateway/api/llm/keys"));
        assert!(!is_ui_asset(&config, "/_gatewayx"));
        assert!(!is_ui_asset(&config, "/other"));

        let disabled = GatewayConfig::default();
        assert!(!is_ui_asset(&disabled, "/_gateway/"));
    }

    #[test]
    fn test_inject_base_script() {
        let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head><body></body></html>";
        let html = inject_base_script(tpl, &ui_config("/console/"));
        assert!(html.contains("<base href=\"/console/\">"));
        assert!(html.contains("window.__OPEN_GATEWAY_BASE__ = \"/console\";"));
        assert!(!html.contains(BASE_SCRIPT_PLACEHOLDER));
    }

    #[test]
    fn test_inject_base_tag_default_and_root() {
        let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head><body></body></html>";
        let default_html = inject_base_script(tpl, &ui_config("/_gateway"));
        assert!(default_html.contains("<base href=\"/_gateway/\">"));
        assert!(default_html.contains("window.__OPEN_GATEWAY_BASE__ = \"/_gateway\";"));

        let nested_html = inject_base_script(tpl, &ui_config("/custom/ui/"));
        assert!(nested_html.contains("<base href=\"/custom/ui/\">"));
        assert!(nested_html.contains("window.__OPEN_GATEWAY_BASE__ = \"/custom/ui\";"));

        let root_html = inject_base_script(tpl, &ui_config("/"));
        assert!(root_html.contains("<base href=\"/\">"));
        assert!(root_html.contains("window.__OPEN_GATEWAY_BASE__ = \"\";"));
    }

    #[test]
    fn test_inject_base_tag_precedes_relative_assets() {
        let with_placeholder = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --><script type=\"module\" src=\"./assets/index.js\"></script></head></html>";
        let html1 = inject_base_script(with_placeholder, &ui_config("/_gateway"));
        let base_pos1 = html1.find("<base href=\"/_gateway/\">").unwrap();
        let asset_pos1 = html1.find("src=\"./assets/index.js\"").unwrap();
        assert!(base_pos1 < asset_pos1);

        let without_placeholder =
            "<html><head><script type=\"module\" src=\"./assets/index.js\"></script></head></html>";
        let html2 = inject_base_script(without_placeholder, &ui_config("/_gateway"));
        let base_pos2 = html2.find("<base href=\"/_gateway/\">").unwrap();
        let asset_pos2 = html2.find("src=\"./assets/index.js\"").unwrap();
        assert!(base_pos2 < asset_pos2);
    }

    #[test]
    fn test_inject_base_script_escapes_script_close() {
        let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head></html>";
        let html = inject_base_script(tpl, &ui_config("/x\"</script><script>alert(1)"));
        assert!(!html.contains("/x\"</script>"));
        assert!(html.contains("&quot;&lt;/script&gt;&lt;script&gt;alert(1)/\">"));
    }
}
