use super::*;
use axum::Extension;
use std::sync::Arc;

use crate::log_store::{LogStoreStatus, Store};

fn is_log_store_admin(state: &AppState, headers: &HeaderMap) -> bool {
    state.master_access_token.enabled
        && headers
            .get(&state.master_access_token.header_name)
            .and_then(|header| header.to_str().ok())
            .is_some_and(|credential| state.master_access_token.validate_token(credential))
}

pub(super) async fn log_store_status(
    State(state): State<AppState>,
    Extension(store): Extension<Option<Arc<Store>>>,
    headers: HeaderMap,
) -> Response {
    if !is_log_store_admin(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(store.map_or_else(LogStoreStatus::default, |store| store.status())).into_response()
}

pub(super) async fn verify_log_store(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_log_store_admin(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match Store::verify(&state.config.log_store).await {
        Ok(()) => Json(serde_json::json!({
            "connected": true,
            "migration_verified": state.config.log_store.enabled,
        })).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "Log store connection or migration verification failed" })),
        ).into_response(),
    }
}

pub(super) async fn read_log_bodies(
    State(state): State<AppState>,
    Extension(store): Extension<Option<Arc<Store>>>,
    Path(trace_id): Path<uuid::Uuid>,
    headers: HeaderMap,
) -> Response {
    if !is_log_store_admin(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(store) = store else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match store.read(trace_id).await {
        Ok(Some(parts)) => ([(header::CACHE_CONTROL, "no-store")], Json(parts)).into_response(),
        Ok(None) => ([(header::CACHE_CONTROL, "no-store")], StatusCode::NOT_FOUND).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
