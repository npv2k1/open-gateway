//! Config source and revision history endpoints.
//!
//! - `GET  {base}/api/config/source`
//! - `GET  {base}/api/config/revisions?limit=`
//! - `GET  {base}/api/config/revisions/:rev`
//! - `POST {base}/api/config/revisions/:rev/rollback`
//!
//! Without a config store (file mode) the source is reported as `file` and the
//! revision list is empty. These routes sit behind the global master token guard.

use crate::config::store::{ConfigSourceKind, ConfigSourceStatus, ConfigStoreError};
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use tracing::{error, info};

pub(super) fn routes(app: Router<AppState>, base: &str) -> Router<AppState> {
    app.route(&format!("{base}/api/config/source"), get(source))
        .route(&format!("{base}/api/config/revisions"), get(list_revisions))
        .route(
            &format!("{base}/api/config/revisions/:rev"),
            get(get_revision),
        )
        .route(
            &format!("{base}/api/config/revisions/:rev/rollback"),
            post(rollback),
        )
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    limit: Option<u32>,
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn store_error(context: &str, e: ConfigStoreError) -> Response {
    match e {
        ConfigStoreError::Conflict { .. } => error_response(
            StatusCode::CONFLICT,
            "Configuration changed. Reload and review your edits.",
        ),
        ConfigStoreError::Invalid(message) => error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid configuration: {message}"),
        ),
        ConfigStoreError::Unsupported => error_response(
            StatusCode::CONFLICT,
            "Not supported: configuration is loaded from a file",
        ),
        ConfigStoreError::Other(e) => {
            error!("config store {context} failed: {e:#}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "Config store error")
        }
    }
}

async fn source(State(state): State<AppState>) -> Response {
    match &state.config_store {
        Some(store) => Json(store.status().await).into_response(),
        None => Json(ConfigSourceStatus {
            source: ConfigSourceKind::File,
            revision: 0,
            healthy: true,
            from_lkg: false,
            detail: None,
        })
        .into_response(),
    }
}

async fn list_revisions(State(state): State<AppState>, Query(query): Query<ListQuery>) -> Response {
    let Some(store) = &state.config_store else {
        return Json(Vec::<crate::config::store::RevisionSummary>::new()).into_response();
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    match store.list_revisions(limit).await {
        Ok(revisions) => Json(revisions).into_response(),
        Err(e) => store_error("list_revisions", e),
    }
}

async fn get_revision(State(state): State<AppState>, Path(rev): Path<u64>) -> Response {
    let Some(store) = &state.config_store else {
        return error_response(StatusCode::NOT_FOUND, "Revision not found");
    };
    match store.get_revision(rev).await {
        Ok(Some(detail)) => Json(detail).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Revision not found"),
        Err(e) => store_error("get_revision", e),
    }
}

async fn rollback(State(state): State<AppState>, Path(rev): Path<u64>) -> Response {
    let Some(store) = &state.config_store else {
        return error_response(
            StatusCode::CONFLICT,
            "Rollback is not supported: configuration is loaded from a file",
        );
    };
    if store.kind() != ConfigSourceKind::Postgres {
        return error_response(
            StatusCode::CONFLICT,
            "Rollback is not supported: configuration is loaded from a file",
        );
    }
    match store.get_revision(rev).await {
        Ok(Some(_)) => {}
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "Revision not found"),
        Err(e) => return store_error("get_revision", e),
    }
    match store.rollback(rev, "ui").await {
        Ok(new_rev) => {
            info!("config rolled back to revision {rev}, new revision {new_rev}");
            Json(json!({ "ok": true, "revision": new_rev })).into_response()
        }
        Err(e) => store_error("rollback", e),
    }
}
