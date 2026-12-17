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
        .route(&format!("{base}/api/hosts/:name/connect"), post(connect))
        .route(
            &format!("{base}/api/hosts/:name/secret"),
            put(save_secret).delete(clear_secret),
        );
    let endpoints = ollama_api::routes(endpoints, base);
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
    let ok = current == Status::Connected && tunnel.monitor.test_ollama().await;
    Json(json!({"status":current,"ollama_reachable":ok})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connect {
    config: ComputeHost,
    /// Omit to keep the stored credential when only non-SSH settings change.
    secret: Option<HostSecret>,
    /// Accept a changed SSH host key (after a reinstall) instead of failing.
    #[serde(default)]
    trust_new_key: bool,
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Add or update a host in one step: log in over SSH with the given credential,
/// pin the host key on first use, then save the host and its encrypted credential.
/// Nothing is saved unless the login succeeds.
async fn connect(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<Connect>,
) -> Response {
    let mut config = match load_current_config(&state) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut host = body.config;
    host.fingerprint = None;
    if let Err(e) = host.validate(&name) {
        return fail(StatusCode::BAD_REQUEST, e.to_string());
    }
    if !state.oauth.is_secret_key_configured() {
        return fail(
            StatusCode::BAD_REQUEST,
            "Set OPEN_GATEWAY_SECRET_KEY on the gateway before saving SSH credentials.",
        );
    }
    let previous = config.hosts.get(&name).cloned();
    let same_identity = previous.as_ref().is_some_and(|p| {
        p.host == host.host && p.port == host.port && p.user == host.user && p.auth == host.auth
    });
    let secret = match body.secret {
        Some(secret) => secret,
        None => match previous
            .as_ref()
            .filter(|_| same_identity)
            .and_then(|p| state.storage.host_secret(&name, p).ok().flatten())
        {
            Some(secret) => secret,
            None => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "Enter the SSH password or private key.",
                )
            }
        },
    };
    if !secret.matches(host.auth) {
        return fail(
            StatusCode::BAD_REQUEST,
            "Enter the SSH password or private key.",
        );
    }
    let address = format!("{}@{}:{}", host.user, host.host, host.port);
    // Keep the pinned key while the address is unchanged; pin on first use otherwise.
    host.fingerprint = previous
        .as_ref()
        .filter(|p| p.host == host.host && p.port == host.port && !body.trust_new_key)
        .and_then(|p| p.fingerprint.clone());
    let first_use = host.fingerprint.is_none();
    if first_use {
        match hosts::discover(&host).await {
            Some(pin) => host.fingerprint = Some(pin),
            None => {
                return fail(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "Could not reach SSH at {}:{}. Check the address, port and firewall.",
                        host.host, host.port
                    ),
                )
            }
        }
    }
    match hosts::verify(&host, secret.clone()).await {
        Ok(()) => {}
        Err(Status::AuthFailed) => {
            return fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("SSH login failed for {address}. Check the user and password or key."),
            )
        }
        Err(Status::InvalidSecret) => {
            return fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The private key could not be read. Check the key and passphrase.",
            )
        }
        Err(Status::FingerprintMismatch) => {
            let seen = hosts::discover(&host).await.unwrap_or_default();
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "The SSH host key changed since this host was added. If the server was reinstalled, confirm to trust the new key.",
                    "fingerprint": seen,
                    "key_changed": true,
                })),
            )
                .into_response();
        }
        Err(_) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                format!("Could not connect to SSH at {}:{}.", host.host, host.port),
            )
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        header::IF_MATCH,
        HeaderValue::from_str(&crate::config::preview::revision(&config)).unwrap(),
    );
    config.hosts.insert(name.clone(), host.clone());
    let applied = persist_and_apply_config(&state, &headers, config).await;
    if !applied.status().is_success() {
        return applied;
    }
    if state
        .storage
        .put_host_secret(&name, &host, &secret)
        .is_err()
    {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Host saved, but the credential could not be encrypted. Check OPEN_GATEWAY_SECRET_KEY.",
        );
    }
    if let Some(live) = &state.live {
        live.refresh_host(&name);
    }
    Json(json!({
        "fingerprint": host.fingerprint,
        "first_use": first_use,
    }))
    .into_response()
}
