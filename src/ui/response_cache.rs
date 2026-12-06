use crate::config::GatewayKind;
use crate::storage::response_cache::CacheStats;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

const CACHE_ERROR: (StatusCode, &str) = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Response cache storage unavailable",
);

pub(super) async fn stats(State(state): State<AppState>) -> Response {
    let Ok(mut rows) = state.storage.response_cache_stats() else {
        return CACHE_ERROR.into_response();
    };
    for (gateway, group) in &state.config.gateways {
        if group.kind != GatewayKind::Llm || !group.enabled {
            continue;
        }
        for combo in &group.combos {
            if combo.enabled
                && combo.cache.as_ref().is_some_and(|cache| cache.enabled)
                && !rows
                    .iter()
                    .any(|row| row.gateway == *gateway && row.combo == combo.id)
            {
                rows.push(CacheStats {
                    gateway: gateway.clone(),
                    combo: combo.id.clone(),
                    entries: 0,
                    totals: Default::default(),
                    last_24h: Default::default(),
                });
            }
        }
    }
    rows.sort_by(|a, b| (&a.gateway, &a.combo).cmp(&(&b.gateway, &b.combo)));
    Json(json!({"combos": rows})).into_response()
}

#[derive(Deserialize)]
pub(super) struct EntryQuery {
    gateway: Option<String>,
    combo: Option<String>,
    q: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn entries(
    State(state): State<AppState>,
    Query(query): Query<EntryQuery>,
) -> Response {
    match state.storage.response_cache_entries(
        query.gateway.as_deref(),
        query.combo.as_deref(),
        query.q.as_deref(),
        query.limit.unwrap_or(50),
    ) {
        Ok(entries) => Json(json!({"entries": entries})).into_response(),
        Err(_) => CACHE_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct PurgeInput {
    gateway: Option<String>,
    combo: Option<String>,
}

#[derive(Serialize)]
struct Deleted {
    deleted: usize,
}

pub(super) async fn purge(
    State(state): State<AppState>,
    Json(query): Json<PurgeInput>,
) -> Response {
    match state
        .storage
        .purge_response_cache(query.gateway.as_deref(), query.combo.as_deref())
    {
        Ok(deleted) => Json(Deleted { deleted }).into_response(),
        Err(_) => CACHE_ERROR.into_response(),
    }
}

pub(super) async fn delete_entry(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Response {
    match state.storage.delete_response_cache_entry(&key) {
        Ok(0) => StatusCode::NOT_FOUND.into_response(),
        Ok(deleted) => Json(Deleted { deleted }).into_response(),
        Err(_) => CACHE_ERROR.into_response(),
    }
}
