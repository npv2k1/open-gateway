use crate::config::{preview, GatewayConfig, GatewayKind, LlmConfig, RouteAuth};
use crate::llm::types::AuthenticatedClient;
use crate::server::ReloadOutcome;
use crate::AppState;
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use tracing::info;

/// Health check handler
pub async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    let health = state.health.liveness();
    (
        if matches!(health.status, crate::health::HealthStatus::Healthy) {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(health),
    )
}

/// Metrics handler
pub async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    let output = state.metrics.prometheus_output();
    (StatusCode::OK, output)
}

// Serialize disk snapshots, saves and watcher reloads across inner-router swaps.
pub(crate) static CONFIG_UPDATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn current_config(state: &AppState) -> Result<GatewayConfig, Response> {
    match std::fs::read_to_string(&state.config_path) {
        Ok(contents) => GatewayConfig::parse(&contents).map_err(|_| {
            (StatusCode::CONFLICT, "The configuration on disk is invalid").into_response()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(state.config.clone()),
        Err(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to read configuration",
        )
            .into_response()),
    }
}

/// Compares an `If-Match` value with the current revision. Reverse proxies such as
/// Cloudflare turn strong ETags into weak ones (`W/"..."`) when they compress a
/// response, so the browser sends the weak form back. The opaque tag is what matters.
fn revision_matches(expected: &[u8], current: &str) -> bool {
    let expected = expected.trim_ascii();
    let expected = expected.strip_prefix(b"W/").unwrap_or(expected);
    expected == current.as_bytes()
}

/// The config store when configuration lives in PostgreSQL, `None` in file mode.
fn pg_store(state: &AppState) -> Option<std::sync::Arc<dyn crate::config::store::ConfigStore>> {
    state
        .config_store
        .clone()
        .filter(|store| store.kind() == crate::config::store::ConfigSourceKind::Postgres)
}

pub(crate) fn check_revision(headers: &HeaderMap, current: &GatewayConfig) -> Result<(), Response> {
    // In postgres mode the revision is a number checked atomically by `ConfigStore::apply`.
    if crate::pg::config_store::global()
        .is_some_and(|store| store.kind() == crate::config::store::ConfigSourceKind::Postgres)
    {
        return Ok(());
    }
    if let Some(expected) = headers.get(header::IF_MATCH) {
        if !revision_matches(expected.as_bytes(), &preview::revision(current)) {
            return Err((
                StatusCode::CONFLICT,
                "Configuration changed. Reload and review your edits.",
            )
                .into_response());
        }
    }
    Ok(())
}

pub async fn get_config_handler(State(state): State<AppState>) -> Response {
    if let Some(store) = pg_store(&state) {
        // Serve the stored snapshot (secret refs, key order preserved), never plaintext.
        return match store.latest_snapshot_text().await {
            Ok(Some((rev, snapshot))) => (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    ),
                    (
                        header::ETAG,
                        HeaderValue::from_str(&crate::pg::config_store::rev_etag(rev)).unwrap(),
                    ),
                ],
                snapshot,
            )
                .into_response(),
            Ok(None) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "No configuration revision stored",
            )
                .into_response(),
            Err(e) => {
                tracing::error!("Unable to read configuration snapshot: {e:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Unable to read configuration",
                )
                    .into_response()
            }
        };
    }
    let _guard = CONFIG_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    match current_config(&state) {
        Ok(config) => {
            let revision = HeaderValue::from_str(&preview::revision(&config)).unwrap();
            ([(header::ETAG, revision)], Json(config)).into_response()
        }
        Err(response) => response,
    }
}

pub async fn preview_config_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    candidate: Result<Json<GatewayConfig>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(mut candidate)) = candidate else {
        return (
            StatusCode::BAD_REQUEST,
            "Invalid configuration JSON or field type",
        )
            .into_response();
    };
    candidate.normalize_gateways();
    if let Err(e) = candidate.validate() {
        // Validation messages for upstream URLs can contain embedded credentials.
        let message = e.to_string();
        let safe = message
            .split(", got '")
            .next()
            .unwrap_or("Invalid configuration");
        return (StatusCode::BAD_REQUEST, safe.to_owned()).into_response();
    }
    if let Some(store) = pg_store(&state) {
        let (rev, snapshot) = match store.latest_snapshot_text().await {
            Ok(Some(latest)) => latest,
            _ => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Unable to read configuration",
                )
                    .into_response()
            }
        };
        if let Some(expected) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
            if !crate::pg::config_store::rev_matches(expected, rev) {
                return (
                    StatusCode::CONFLICT,
                    "Configuration changed. Reload and review your edits.",
                )
                    .into_response();
            }
        }
        let Ok(current) = serde_json::from_str::<GatewayConfig>(&snapshot) else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Stored configuration is invalid",
            )
                .into_response();
        };
        let mut result = preview::compare(&current, &candidate);
        result.revision = crate::pg::config_store::rev_etag(rev);
        return Json(result).into_response();
    }
    let _guard = CONFIG_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    let current = match current_config(&state) {
        Ok(config) => config,
        Err(response) => return response,
    };
    if let Err(response) = check_revision(&headers, &current) {
        return response;
    }
    Json(preview::compare(&current, &candidate)).into_response()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum RoutePreviewSource {
    Active,
    Draft,
}

#[derive(serde::Deserialize)]
pub struct RoutePreviewRequest {
    source: RoutePreviewSource,
    /// Unapplied configuration; required when `source` is `draft`
    #[serde(default)]
    config: Option<GatewayConfig>,
    request: crate::llm::route_preview::SampleRequest,
}

/// Explain how the router would treat a sample request under the running
/// configuration or an unapplied draft. Read-only: it never calls upstreams,
/// writes usage, advances round-robin counters or changes cooldowns.
pub async fn route_preview_handler(
    State(state): State<AppState>,
    body: Result<Json<RoutePreviewRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return (
            StatusCode::BAD_REQUEST,
            "Invalid route preview JSON or field type",
        )
            .into_response();
    };
    let draft = match (body.source, body.config) {
        (RoutePreviewSource::Active, _) => None,
        (RoutePreviewSource::Draft, None) => {
            return (StatusCode::BAD_REQUEST, "A draft preview needs a config").into_response()
        }
        (RoutePreviewSource::Draft, Some(mut config)) => {
            config.normalize_gateways();
            if let Err(e) = config.validate() {
                let message = e.to_string();
                let safe = message
                    .split(", got '")
                    .next()
                    .unwrap_or("Invalid configuration");
                return (StatusCode::BAD_REQUEST, safe.to_owned()).into_response();
            }
            Some(config)
        }
    };
    let requested_gw = body
        .request
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (source, scoped_llm, selector) = match &draft {
        Some(config) => {
            if let Some(gw_id) = requested_gw {
                let Some(grp) = config.gateways.get(gw_id) else {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("Unknown gateway group '{}'", gw_id),
                    )
                        .into_response();
                };
                (
                    "draft",
                    Some(LlmConfig::from_gateway_group(gw_id, grp, &config.llm)),
                    None,
                )
            } else if !config.gateways.is_empty() {
                if let Some((gw_id, grp)) = config.default_gateway_for_kind(GatewayKind::Llm) {
                    (
                        "draft",
                        Some(LlmConfig::from_gateway_group(gw_id, grp, &config.llm)),
                        None,
                    )
                } else {
                    ("draft", None, None)
                }
            } else {
                ("draft", None, None)
            }
        }
        None => {
            if let Some(gw_id) = requested_gw {
                let Some(rt) = state.gateways.get(gw_id) else {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("Unknown gateway group '{}'", gw_id),
                    )
                        .into_response();
                };
                (
                    "active",
                    Some(rt.llm.config().clone()),
                    Some(rt.llm.selector()),
                )
            } else if let Some(rt) = state.gateways.default_for_kind(GatewayKind::Llm) {
                (
                    "active",
                    Some(rt.llm.config().clone()),
                    Some(rt.llm.selector()),
                )
            } else {
                ("active", None, Some(state.llm.selector()))
            }
        }
    };
    let llm = match (&scoped_llm, &draft) {
        (Some(cfg), _) => cfg,
        (None, Some(config)) => &config.llm,
        (None, None) => state.llm.config(),
    };
    let selector = selector.unwrap_or_else(|| state.llm.selector());
    let cooling = |combo: Option<&str>, provider: &str, model: &str| {
        selector.is_combo_target_cooling_down(combo, provider, model)
    };
    match crate::llm::route_preview::preview(llm, source, &body.request, &cooling) {
        Ok(result) => Json(result).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, message).into_response(),
    }
}

/// Backup existing config file into `<parent>/backups/<name>.<UTC_TS>.bak` before overwriting.
fn backup_config_if_exists(path: &str) -> std::io::Result<()> {
    let src = std::path::Path::new(path);
    if !src.exists() {
        return Ok(());
    }
    let backup_dir = match src.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join("backups"),
        _ => std::path::PathBuf::from("backups"),
    };
    std::fs::create_dir_all(&backup_dir)?;
    let fname = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let dest = backup_dir.join(format!("{}.{}.bak", fname, ts));
    std::fs::copy(src, dest)?;
    Ok(())
}

/// Atomically write config file via temp file + rename in the same directory
fn atomic_write_file(path: &str, contents: &str) -> std::io::Result<()> {
    let target = std::path::Path::new(path);
    let tmp_name = format!(
        "{}.tmp.{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml"),
        std::process::id()
    );
    let tmp_path = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => std::path::PathBuf::from(tmp_name),
    };
    std::fs::write(&tmp_path, contents)?;
    if let Err(error) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }
    Ok(())
}

pub(crate) fn load_current_config(state: &AppState) -> Result<GatewayConfig, Response> {
    current_config(state)
}

pub(crate) async fn persist_and_apply_config(
    state: &AppState,
    headers: &HeaderMap,
    mut new_config: GatewayConfig,
) -> Response {
    if let Some(store) = pg_store(state) {
        let if_match = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok());
        return match store.apply(new_config, "ui", None, if_match).await {
            Ok(revision) => (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "mode": "postgres",
                    "revision": revision,
                    "message": "Configuration saved; nodes reload from the new revision"
                })),
            )
                .into_response(),
            Err(crate::config::store::ConfigStoreError::Conflict { .. }) => (
                StatusCode::CONFLICT,
                "Configuration changed. Reload and review your edits.",
            )
                .into_response(),
            Err(crate::config::store::ConfigStoreError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                format!("Invalid configuration: {message}"),
            )
                .into_response(),
            Err(crate::config::store::ConfigStoreError::Unsupported) => (
                StatusCode::CONFLICT,
                "This configuration source does not support saving",
            )
                .into_response(),
            Err(crate::config::store::ConfigStoreError::Other(e)) => {
                tracing::error!("Failed to save configuration: {e:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to save configuration",
                )
                    .into_response()
            }
        };
    }
    new_config.normalize_gateways();
    if let Err(e) = new_config.validate() {
        return (
            StatusCode::BAD_REQUEST,
            format!("Invalid configuration: {}", e),
        )
            .into_response();
    }

    let disk_config = new_config.to_canonical_for_save();
    let toml_string = match toml::to_string_pretty(&disk_config) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to serialize configuration: {}", e),
            )
                .into_response();
        }
    };

    let _guard = CONFIG_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    if headers.contains_key(header::IF_MATCH) {
        let current = match current_config(state) {
            Ok(config) => config,
            Err(response) => return response,
        };
        if let Err(response) = check_revision(headers, &current) {
            return response;
        }
    }
    if let Some(ref live) = state.live {
        match live.apply_config_locked(new_config, Some(&toml_string), || {
            backup_config_if_exists(&state.config_path)?;
            atomic_write_file(&state.config_path, &toml_string)
        }) {
            Ok(ReloadOutcome::HotSwapped) => {
                info!("Configuration updated via API and hot-swapped with zero downtime");
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "mode": "hot_swapped",
                        "message": "Configuration applied with zero downtime"
                    })),
                )
                    .into_response();
            }
            Ok(ReloadOutcome::ListenerRestartScheduled) => {
                info!(
                    "Configuration updated via API; listener restart scheduled for new host/port"
                );
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "mode": "listener_restart",
                        "message": "Configuration saved; restarting listener on new host/port"
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to apply configuration: {}", e),
                )
                    .into_response();
            }
        }
    }

    if let Err(e) = backup_config_if_exists(&state.config_path)
        .and_then(|()| atomic_write_file(&state.config_path, &toml_string))
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write configuration file: {}", e),
        )
            .into_response();
    }

    state.oauth.update_config(&new_config);
    info!("Configuration updated via API, triggering reload...");
    let _ = state.reload_tx.send(true);

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "mode": "reload_signaled",
            "message": "Configuration updated and reload triggered"
        })),
    )
        .into_response()
}

/// Update configuration with zero-downtime in-place router hot-swap
pub async fn update_config_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_config): Json<GatewayConfig>,
) -> impl IntoResponse {
    persist_and_apply_config(&state, &headers, new_config).await
}

/// Check the client credential of an `auth = "virtual_key"` route and remove it, so the upstream
/// never receives it.
fn authenticate_route(
    state: &AppState,
    headers: &mut HeaderMap,
) -> Result<(), (StatusCode, String)> {
    let master = &state.master_access_token;
    let client = state
        .llm
        .authenticate(headers, master)
        .map_err(|(status, _, message)| (status, message))?;
    let master_header = headers
        .get(&master.header_name)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| master.enabled && master.validate_token(v));
    if master_header {
        headers.remove(&master.header_name);
    }
    let in_client_header = match client {
        AuthenticatedClient::VirtualKey(_) => true,
        AuthenticatedClient::Master => !master_header,
        // Anonymous: the master token guard is off, but this route asked for a key
        AuthenticatedClient::Anonymous | AuthenticatedClient::Retail => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Invalid or missing API key".to_string(),
            ))
        }
    };
    if in_client_header {
        // Same precedence as `LlmRouter::authenticate`
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.trim().is_empty());
        headers.remove(if bearer { "authorization" } else { "x-api-key" });
    }
    Ok(())
}

/// Proxy handler - forwards requests to target services
pub async fn proxy_handler(
    State(state): State<AppState>,
    mut req: Request<Body>,
) -> impl IntoResponse {
    let start = std::time::Instant::now();
    let auth = state
        .proxy
        .find_route(req.uri().path(), req.method().as_str())
        .map(|route| route.auth);
    if auth == Some(RouteAuth::VirtualKey) {
        if let Err((status, message)) = authenticate_route(&state, req.headers_mut()) {
            state.metrics.record_request(
                req.method().as_str(),
                req.uri().path(),
                status.as_u16(),
                start.elapsed(),
            );
            return (status, message).into_response();
        }
    }
    match state.proxy.forward(req).await {
        Ok(response) => response.into_response(),
        Err((status, message)) => (status, message).into_response(),
    }
}

/// Master access token guard for the gateway's own endpoints. Reverse proxy routes are not
/// behind it: they authenticate as their `auth` setting and plugins say.
pub async fn master_access_token_guard(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // If guard is not enabled, pass through.
    // The web UI HTML/assets carry no data and are served without a token so the
    // browser can load them; the UI then sends the token on its API calls.
    // LLM endpoints handle their own authentication (supporting both Virtual API Keys
    // and the Master Access Token).
    let path = req.uri().path();
    if !state.master_access_token.enabled
        || (req.method() == axum::http::Method::GET && crate::ui::is_ui_asset(&state.config, path))
        || crate::ui::is_public_auth_path(&state.config, path)
        || crate::llm::is_llm_path(&state.config, path)
        || crate::gateways::is_gateway_path(&state.config, path)
        || crate::mcp::is_mcp_path(&state.config, path)
        || crate::mcp::oauth_server::is_oauth_path(&state.config, path)
        || crate::tasks::is_task_path(&state.config, path)
    {
        return next.run(req).await;
    }

    // Get the token from the configured header
    let token = req
        .headers()
        .get(&state.master_access_token.header_name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    // Validate the token
    if state.master_access_token.validate_token(token) {
        next.run(req).await
    } else {
        (StatusCode::UNAUTHORIZED, "Invalid or missing access token").into_response()
    }
}

#[cfg(test)]
mod revision_tests {
    use super::revision_matches;

    #[test]
    fn if_match_accepts_strong_and_proxy_weakened_etags() {
        let current = "\"abc123\"";
        assert!(revision_matches(b"\"abc123\"", current));
        assert!(revision_matches(b"W/\"abc123\"", current));
        assert!(revision_matches(b" W/\"abc123\" ", current));
        assert!(!revision_matches(b"W/\"other\"", current));
        assert!(!revision_matches(b"\"other\"", current));
    }
}
