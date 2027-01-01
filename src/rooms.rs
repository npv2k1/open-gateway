//! Trusted Web control plane. Each room has one persistent virtual key for
//! accounting. Its raw secret is discarded; Web receives only short, purpose-bound grants.
use crate::pg::ops_a::ops_a;
use crate::storage::{CreateVirtualKeyRequest, UpdateVirtualKeyRequest, VirtualKeyRecord};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::hmac;
use serde_json::{json, Value};
use uuid::Uuid;

const PREFIX: &str = "sk-og-room-";
const TOKEN_TTL: i64 = 300;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/internal/rooms/:room_id", put(provision).delete(revoke))
        .route("/internal/rooms/:room_id/status", get(status))
        .route("/internal/rooms/:room_id/:grant", post(issue))
}

fn secret() -> Option<String> {
    std::env::var("VDAILY_ROOM_SERVICE_TOKEN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() >= 32)
}

fn authorize(headers: &HeaderMap) -> Result<String, StatusCode> {
    let expected = secret().ok_or(StatusCode::NOT_FOUND)?;
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !crate::auth::eq(&expected, supplied) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(expected)
}

fn model() -> Result<String, StatusCode> {
    std::env::var("VDAILY_ROOM_MODEL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "*")
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

pub(crate) fn is_policy(id: &str) -> bool {
    id.starts_with("vdaily-room-")
}

// A policy's model can be changed in Admin. The env default is only a seed.
pub(crate) fn policy_model(key: &VirtualKeyRecord) -> Option<&str> {
    match key.allowed_models.as_slice() {
        [model] if !model.trim().is_empty() && model != "*" => Some(model.as_str()),
        _ => None,
    }
}

fn policy_id(room: Uuid) -> String {
    format!("vdaily-room-{room}")
}

// A disabled record is also a tombstone: DELETE before PUT and delayed retries
// cannot reactivate it, reset its spend, or create a second budget.
async fn ensure_policy(
    state: &AppState,
    room: Uuid,
    enabled: bool,
) -> Result<VirtualKeyRecord, StatusCode> {
    let id = policy_id(room);
    let store = ops_a(&state.storage);
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    if let Some(key) = store.get_virtual_key(&id).await.map_err(|_| unavailable)? {
        return Ok(key);
    }
    let budget = if enabled {
        std::env::var("VDAILY_ROOM_BUDGET_USD")
            .unwrap_or_else(|_| "10".into())
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or(unavailable)?
    } else {
        0.0
    };
    let request = CreateVirtualKeyRequest {
        name: id.clone(),
        allowed_models: if enabled { vec![model()?] } else { vec![] },
        allowed_gateways: vec![],
        allowed_mcp_servers: vec![],
        capture: Some("never".into()),
        max_budget_usd: Some(budget),
        rpm_limit: Some(30),
        tpm_limit: Some(120_000),
        enabled,
        expires_at: None,
        metadata: Some(json!({ "room_id": room })),
    };
    // An insert conflict means another request won; re-read the authoritative
    // record in either case, failing closed on backend errors.
    let _ = store.create_room_policy(&id, request).await;
    store
        .get_virtual_key(&id)
        .await
        .map_err(|_| unavailable)?
        .ok_or(unavailable)
}

async fn provision(
    State(state): State<AppState>,
    Path(room): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    authorize(&headers)?;
    let key = ensure_policy(&state, room, true).await?;
    if !key.enabled {
        return Err(StatusCode::GONE);
    }
    Ok(Json(json!({ "policy_id": key.id })))
}

async fn revoke(
    State(state): State<AppState>,
    Path(room): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    authorize(&headers)?;
    let key = ensure_policy(&state, room, false).await?;
    if key.enabled {
        ops_a(&state.storage)
            .update_virtual_key(
                &key.id,
                UpdateVirtualKeyRequest {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    }
    Ok(Json(json!({ "policy_id": key.id, "deleted": true })))
}

async fn load_policy(state: &AppState, room: Uuid) -> Result<VirtualKeyRecord, StatusCode> {
    ops_a(&state.storage)
        .get_virtual_key(&policy_id(room))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)
}

async fn status(
    State(state): State<AppState>,
    Path(room): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    authorize(&headers)?;
    let key = load_policy(&state, room).await?;
    Ok(Json(json!({
        "policy_id": key.id,
        "enabled": key.enabled,
        "spend_usd": key.spend_usd,
        "budget_usd": key.max_budget_usd,
        "model": policy_model(&key),
    })))
}

async fn issue(
    State(state): State<AppState>,
    Path((room, grant)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), StatusCode> {
    let secret = authorize(&headers)?;
    let purpose = match grant.as_str() {
        "token" => "pdf",
        "agent-token" => "agent",
        "mcp-token" => "mcp",
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let key = load_policy(&state, room).await?;
    if !key.enabled {
        return Err(StatusCode::GONE);
    }
    let no_store = [(header::CACHE_CONTROL, "no-store")];
    if purpose == "mcp" && key.allowed_mcp_servers.is_empty() {
        return Ok((no_store, Json(json!({ "token": null }))));
    }
    let model = policy_model(&key).ok_or(StatusCode::FORBIDDEN)?;
    if key.max_budget_usd.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    let exp = chrono::Utc::now().timestamp() + TOKEN_TTL;
    let payload = format!("{PREFIX}{purpose}.{room}.{exp}");
    let mac = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(hmac::sign(&mac, payload.as_bytes()).as_ref());
    let token = format!("{payload}.{tag}");
    let response = if purpose == "mcp" {
        json!({ "token": token, "expires_at": exp })
    } else {
        json!({ "token": token, "model": model, "expires_at": exp })
    };
    Ok((no_store, Json(response)))
}

/// Only OpenAI chat and MCP recognize their own purpose-specific grants. Other routes see an
/// unknown sk-og- key and cannot consume a grant as a normal API credential.
pub(crate) fn room_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|t| t.starts_with(PREFIX))
}

pub(crate) fn verify(token: &str) -> Option<(&str, String)> {
    let (payload, tag) = token.rsplit_once('.')?;
    let (purpose, rest) = payload.strip_prefix(PREFIX)?.split_once('.')?;
    let (room, exp) = rest.split_once('.')?;
    let secret = secret()?;
    let mac = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::verify(&mac, payload.as_bytes(), &URL_SAFE_NO_PAD.decode(tag).ok()?).ok()?;
    if exp.parse::<i64>().ok()? <= chrono::Utc::now().timestamp() {
        return None;
    }
    Some((purpose, policy_id(Uuid::parse_str(room).ok()?)))
}
