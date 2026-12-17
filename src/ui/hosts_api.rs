use super::*;
use crate::{
    config::ComputeHost,
    handlers::{load_current_config, persist_and_apply_config},
    hosts::{self, HostSecret, Status},
};
use serde_json::json;

pub(super) fn routes(
    app: Router<AppState>,
    config: &GatewayConfig,
    base: &str,
) -> Router<AppState> {
    // Guard these routes independently of the path exemptions in the global middleware.
    if !config.admin.enabled || !config.master_access_token.enabled {
        return app;
    }
    let endpoints = Router::new()
        .route(&format!("{base}/api/hosts"), get(list).post(create))
        .route(
            &format!("{base}/api/hosts/:name"),
            get(get_host).put(update).delete(remove),
        )
        .route(&format!("{base}/api/hosts/:name/metrics"), get(metrics))
        .route(&format!("{base}/api/hosts/:name/detect"), post(detect))
        .route(&format!("{base}/api/hosts/:name/test"), post(test))
        .route(
            &format!("{base}/api/hosts/:name/secret"),
            put(save_secret).delete(clear_secret),
        );
    app.merge(endpoints.route_layer(axum::middleware::from_fn_with_state(
        config.master_access_token.clone(),
        require_admin,
    )))
}

async fn require_admin(
    State(master): State<crate::MasterAccessTokenConfig>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let token = request
        .headers()
        .get(&master.header_name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if token.is_empty() || !master.validate_token(token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

fn status(state: &AppState, name: &str, host: &ComputeHost) -> Status {
    if host.fingerprint.is_none() {
        return Status::Unpinned;
    }
    state
        .llm
        .selector()
        .hosts
        .get(name)
        .map_or(Status::Disconnected, |t| t.status())
}

async fn list(State(state): State<AppState>) -> Response {
    let hosts: Vec<_> = state
        .config
        .hosts
        .iter()
        .map(|(name, host)| json!({"name":name,"config":host,"status":status(&state,name,host)}))
        .collect();
    Json(json!({"hosts":hosts, "revision":crate::config::preview::revision(&state.config), "secret_key_configured": state.oauth.is_secret_key_configured()}))
        .into_response()
}

async fn metrics(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(host) = state.config.hosts.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tunnel = state.llm.selector().hosts.get(&name);
    let history = match tunnel {
        Some(t) => t.history(&name).await.unwrap_or_default(),
        None => Vec::new(),
    };
    Json(json!({
        "status": status(&state, &name, host),
        "latest": tunnel.and_then(|t| t.monitor.latest()),
        "history": history
    }))
    .into_response()
}

async fn detect(State(state): State<AppState>, Path(name): Path<String>) -> StatusCode {
    if !state.config.hosts.contains_key(&name) {
        return StatusCode::NOT_FOUND;
    }
    let Some(tunnel) = state.llm.selector().hosts.ready(&name) else {
        return StatusCode::CONFLICT;
    };
    tunnel.monitor.request_detection();
    StatusCode::ACCEPTED
}

async fn get_host(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(host) = state.config.hosts.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(json!({"name":name,"config":host,"status":status(&state,&name,host)})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateHost {
    name: String,
    config: ComputeHost,
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateHost>,
) -> Response {
    change(&state, headers, body.name, Some(body.config), true).await
}

async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(host): Json<ComputeHost>,
) -> Response {
    change(&state, headers, name, Some(host), false).await
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    change(&state, headers, name, None, false).await
}

async fn change(
    state: &AppState,
    mut headers: HeaderMap,
    name: String,
    host: Option<ComputeHost>,
    create: bool,
) -> Response {
    let mut config = match load_current_config(state) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let existing = config.hosts.contains_key(&name);
    if existing && create {
        return StatusCode::CONFLICT.into_response();
    }
    if !existing && !create {
        return StatusCode::NOT_FOUND.into_response();
    }
    headers.entry(header::IF_MATCH).or_insert_with(|| {
        HeaderValue::from_str(&crate::config::preview::revision(&config)).unwrap()
    });
    let deleting = host.is_none();
    if let Some(host) = host {
        config.hosts.insert(name.clone(), host);
    } else {
        config.hosts.shift_remove(&name);
    }
    let result = persist_and_apply_config(state, &headers, config).await;
    if deleting && result.status().is_success() && state.storage.delete_host_secret(&name).is_err()
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Host removed but credential cleanup failed",
        )
            .into_response();
    }
    result
}

async fn save_secret(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Result<Json<HostSecret>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Some(host) = state.config.hosts.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(response) = crate::handlers::check_revision(&headers, &state.config) {
        return response;
    }
    if host.fingerprint.is_none() {
        return (StatusCode::CONFLICT, "Confirm the SSH fingerprint first").into_response();
    }
    let Ok(Json(secret)) = body else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !secret.matches(host.auth) {
        return (
            StatusCode::BAD_REQUEST,
            "Credential does not match the host authentication method",
        )
            .into_response();
    }
    if state.storage.put_host_secret(&name, host, &secret).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not encrypt or save credentials. Check OPEN_GATEWAY_SECRET_KEY.",
        )
            .into_response();
    }
    refresh(&state, &name)
}

async fn clear_secret(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = crate::handlers::check_revision(&headers, &state.config) {
        return response;
    }
    if state.storage.delete_host_secret(&name).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    refresh(&state, &name)
}

fn refresh(state: &AppState, name: &str) -> Response {
    if let Some(tunnel) = state.llm.selector().hosts.get(name) {
        tunnel.refresh();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn test(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(host) = state.config.hosts.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if host.fingerprint.is_none() {
        return match hosts::discover(host).await {
            Some(pin) => Json(json!({"status":"unpinned","fingerprint":pin})).into_response(),
            None => (StatusCode::BAD_GATEWAY, "SSH handshake failed").into_response(),
        };
    }
    let Some(tunnel) = state.llm.selector().hosts.get(&name) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut current = tunnel.status();
    if current != Status::Connected {
        current = tunnel.retry().await;
    }
    let ok = current == Status::Connected
        && tunnel
            .client
            .get(format!(
                "{}/api/version",
                tunnel.url.trim_end_matches("/v1")
            ))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .is_ok_and(|res| res.status().is_success());
    Json(json!({"status":current,"ollama_reachable":ok})).into_response()
}
