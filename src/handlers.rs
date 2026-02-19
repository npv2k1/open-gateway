use crate::config::GatewayConfig;
use crate::AppState;
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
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

/// Get current configuration
pub async fn get_config_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.config)
}

/// Update configuration
pub async fn update_config_handler(
    State(state): State<AppState>,
    Json(new_config): Json<GatewayConfig>,
) -> impl IntoResponse {
    // Validate new config
    if let Err(e) = new_config.validate() {
        return (
            StatusCode::BAD_REQUEST,
            format!("Invalid configuration: {}", e),
        )
            .into_response();
    }

    // Save to file
    let toml_string = match toml::to_string_pretty(&new_config) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to serialize configuration: {}", e),
            )
                .into_response();
        }
    };

    if let Err(e) = std::fs::write(&state.config_path, toml_string) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write configuration file: {}", e),
        )
            .into_response();
    }

    info!("Configuration updated via API, triggering reload...");
    let _ = state.reload_tx.send(true);

    (StatusCode::OK, "Configuration updated and reload triggered").into_response()
}

/// Proxy handler - forwards requests to target services
pub async fn proxy_handler(State(state): State<AppState>, req: Request<Body>) -> impl IntoResponse {
    match state.proxy.forward(req).await {
        Ok(response) => response.into_response(),
        Err((status, message)) => (status, message).into_response(),
    }
}

/// Master access token guard middleware
pub async fn master_access_token_guard(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // If guard is not enabled, pass through
    if !state.master_access_token.enabled {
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
