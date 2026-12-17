//! PIN/password sign-in for the web UI. `GET /api/auth` and `POST /api/auth/login`
//! are public (see `is_public_auth_path`); `POST /api/auth/hash` sits behind the
//! master access token guard like every other management API.

use super::*;
use crate::{auth, MasterAccessTokenConfig};
use serde_json::json;

pub(super) fn routes(app: Router<AppState>, base: &str) -> Router<AppState> {
    app.route(&format!("{base}/api/auth"), get(info))
        .route(&format!("{base}/api/auth/login"), post(login))
        .route(&format!("{base}/api/auth/hash"), post(hash))
}

/// Paths the master access token guard lets through without a token.
pub fn is_public_auth_path(config: &GatewayConfig, path: &str) -> bool {
    let base = config.ui.base_path();
    config.ui.enabled
        && path
            .strip_prefix(base.as_str())
            .is_some_and(|rest| rest == "/api/auth" || rest == "/api/auth/login")
}

fn password_enabled(master: &MasterAccessTokenConfig) -> bool {
    master.enabled && master.password_hash.is_some()
}

async fn info(State(state): State<AppState>) -> Json<serde_json::Value> {
    let master = &state.master_access_token;
    Json(json!({
        "guard_enabled": master.enabled,
        "password_enabled": password_enabled(master),
        "header_name": master.header_name,
    }))
}

#[derive(Deserialize)]
struct Password {
    password: String,
}

fn reject(status: StatusCode, message: String) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

// Attempts run one at a time so parallel guesses cannot slip past the failure
// limit, and only one Argon2 computation (~19 MiB) is in flight.
static LOGIN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn login(State(state): State<AppState>, Json(input): Json<Password>) -> Response {
    let master = state.master_access_token.clone();
    let Some(hash) = master.password_hash.clone().filter(|_| master.enabled) else {
        return reject(
            StatusCode::NOT_FOUND,
            "PIN/password sign-in is not configured".into(),
        );
    };
    let _turn = LOGIN.lock().await;
    if let Some(wait) = auth::locked_for() {
        return reject(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many failed attempts. Try again in {wait} seconds."),
        );
    }
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&hash, &input.password))
        .await
        .unwrap_or(false);
    if !ok {
        auth::record_failure();
        tracing::warn!("UI sign-in failed: wrong PIN or password");
        return reject(StatusCode::UNAUTHORIZED, "Wrong PIN or password".into());
    }
    match auth::issue_session(&master) {
        Some((token, expires_at)) => Json(json!({
            "token": token,
            "header_name": master.header_name,
            "expires_at": expires_at,
        }))
        .into_response(),
        None => reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not issue a session".into(),
        ),
    }
}

/// Hash a new PIN/password so the Settings page can put it in the config draft.
async fn hash(Json(input): Json<Password>) -> Response {
    match tokio::task::spawn_blocking(move || auth::hash_password(&input.password)).await {
        Ok(Ok(hash)) => Json(json!({ "password_hash": hash })).into_response(),
        Ok(Err(e)) => reject(StatusCode::BAD_REQUEST, e.to_string()),
        Err(_) => reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not hash password".into(),
        ),
    }
}
