//! `GET {base}/api/secrets` and `PUT {base}/api/secrets/:id`.
//! See docs/pg-migration-contract.md. Plaintext is never returned.

use crate::config::secret_ref::parse_secret_ref;
use crate::pg::secrets::{secret_paths, PgSecrets};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

const MAX_SECRET_BYTES: usize = 64 * 1024;

pub(super) fn routes(app: Router<AppState>, base: &str) -> Router<AppState> {
    app.route(&format!("{base}/api/secrets"), get(list_secrets))
        .route(&format!("{base}/api/secrets/:id"), put(put_secret))
}

fn require_postgres(state: &AppState) -> Result<Arc<PgSecrets>, Response> {
    state.secrets.clone().ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            Json(json!({"error": "secrets require OG_CONFIG_SOURCE=postgres"})),
        )
            .into_response()
    })
}

fn internal(message: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": message})),
    )
        .into_response()
}

async fn list_secrets(State(state): State<AppState>) -> Response {
    let secrets = match require_postgres(&state) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let infos = match secrets.list().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("listing secrets failed: {e}");
            return internal("could not list secrets");
        }
    };

    // The runtime config holds resolved plaintext, so the refs are read from the
    // latest stored revision; fall back to the in-memory config (refs only there
    // when it was loaded unresolved).
    let mut paths = match secrets.latest_snapshot_paths().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("reading latest revision for secret usage failed: {e}");
            Vec::new()
        }
    };
    paths.extend(secret_paths(&state.config));

    let mut used_by: HashMap<String, Vec<String>> = HashMap::new();
    for (path, secret_ref) in paths {
        if let Some(id) = parse_secret_ref(&secret_ref) {
            let entry = used_by.entry(id.to_string()).or_default();
            if !entry.contains(&path) {
                entry.push(path);
            }
        }
    }

    let body: Vec<_> = infos
        .into_iter()
        .map(|s| {
            let mut paths = used_by.remove(&s.id).unwrap_or_default();
            paths.sort();
            json!({
                "id": s.id,
                "secret_ref": s.secret_ref,
                "label": s.label,
                "fingerprint": s.fingerprint,
                "created_at": s.created_at,
                "rotated_at": s.rotated_at,
                "used_by": paths,
            })
        })
        .collect();
    Json(body).into_response()
}

#[derive(Deserialize)]
struct PutSecretBody {
    value: String,
}

async fn put_secret(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PutSecretBody>,
) -> Response {
    let secrets = match require_postgres(&state) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    if uuid::Uuid::parse_str(id.trim()).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid secret id"})),
        )
            .into_response();
    }
    let value = body.value.trim_end_matches(['\r', '\n']);
    if value.is_empty() || value.len() > MAX_SECRET_BYTES {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "value must be between 1 and 65536 bytes"})),
        )
            .into_response();
    }

    let fingerprint = match secrets.rotate(&id, value, "ui").await {
        Ok(fp) => fp,
        Err(e) => {
            let msg = e.to_string();
            if msg == "secret not found" {
                return (StatusCode::NOT_FOUND, Json(json!({"error": msg}))).into_response();
            }
            tracing::warn!("rotating secret failed: {msg}");
            return internal("could not rotate secret");
        }
    };

    // Ask every replica (including this one) to rebuild the runtime snapshot.
    if let Err(e) = secrets.notify_config_changed().await {
        tracing::warn!("secret rotated but config reload notification failed: {e}");
    }
    Json(json!({"ok": true, "fingerprint": fingerprint})).into_response()
}
