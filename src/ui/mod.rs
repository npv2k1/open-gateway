//! Built-in web UI & Dashboard Management API
//!
//! Serves the React + Vite + Tailwind Kong-style dashboard (embedded in the binary
//! from `web/dist` via `rust-embed`) and JSON management endpoints under `{ui.path}/api/*`.

mod agents;
mod arena;
mod auth_api;
mod captures;
mod config_api;
mod hosts_api;
mod llm_api;
mod log_store;
mod logs;
mod mcp_api;
mod oauth_api;
mod ollama_api;
mod ops;
mod response_cache;
mod secrets_api;
mod status;
mod tasks_api;
mod usage;
mod voices;
use agents::*;
use captures::*;
use llm_api::*;
use logs::*;
use mcp_api::*;
use oauth_api::*;
use ops::*;
pub use status::*;
use tasks_api::*;
use usage::*;
use voices::*;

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
    let app = hosts_api::routes(app, config, &base);
    let app = auth_api::routes(app, &base);
    let app = config_api::routes(app, &base);
    let app = secrets_api::routes(app, &base);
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
    .route(
        &format!("{}/api/key-pools/stats", base),
        get(key_pool_stats_handler),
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
        &format!("{}/api/mcp/logs", base),
        get(mcp_logs_handler).delete(mcp_logs_clear_handler),
    )
    .route(
        &format!("{}/api/mcp/logs/stats", base),
        get(mcp_logs_stats_handler),
    )
    .route(
        &format!("{}/api/mcp/workflows/test", base),
        post(mcp_workflow_test_handler),
    )
    .route(
        &format!("{}/api/mcp/workflows/suggestions", base),
        get(mcp_workflow_suggestions_handler),
    )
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
    .route(&format!("{}/api/logs/flow", base), get(flow_logs_handler))
    .route(
        &format!("{}/api/logs/timeline/:id", base),
        get(trace_timeline_handler),
    )
    .route(
        &format!("{}/api/logs/body/:trace_id", base),
        get(log_store::read_log_bodies),
    )
    .route(
        &format!("{}/api/log-store/status", base),
        get(log_store::log_store_status),
    )
    .route(
        &format!("{}/api/log-store/verify", base),
        post(log_store::verify_log_store),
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

pub use auth_api::is_public_auth_path;

/// Whether a request path is a UI page or static asset (served without the master token).
/// All `{ui.path}/api/*` routes except sign-in remain protected by the master access token guard.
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

#[cfg(test)]
mod tests;
