//! Admin sandbox lifecycle API. Provider credentials stay in the worker environment.
mod terminal;

use crate::{AppState, GatewayConfig};
use axum::{
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

static WORKERS: Semaphore = Semaphore::const_new(8);

fn routes(config: &GatewayConfig) -> Router<AppState> {
    let path = format!("{}/api/sandboxes", config.ui.base_path());
    Router::new()
        .route(&path, get(list).post(create))
        .route(&format!("{path}/providers"), get(providers))
        .route(&format!("{path}/providers/:name"), put(set_provider))
        .route(
            &format!("{path}/providers/:name/network"),
            put(set_network_default),
        )
        .route(
            &format!("{path}/:id/network"),
            get(get_network).put(set_network),
        )
        .route(&format!("{path}/providers/:name/keys"), post(add_key))
        .route(&format!("{path}/providers/:name/keys/:id"), put(set_key))
        .route(&format!("{path}/:id"), get(status).delete(close))
        .route(&format!("{path}/:id/commands"), post(run))
        .route(&format!("{path}/:id/terminals"), post(terminal::open))
        .route(
            &format!("{path}/:id/terminals/:terminal"),
            post(terminal::input),
        )
        .layer(DefaultBodyLimit::max(16 * 1024))
        .route(
            &format!("{path}/:id/files"),
            get(download)
                .put(upload)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
}

pub fn add_routes(app: Router<AppState>, state: &AppState) -> Router<AppState> {
    app.merge(
        routes(&state.config)
            .route_layer(middleware::from_fn_with_state(state.clone(), require_admin)),
    )
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": code}))).into_response()
}

async fn require_admin(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let auth = &state.master_access_token;
    if !state.config.admin.enabled || !auth.enabled {
        return error(StatusCode::FORBIDDEN, "admin_disabled");
    }
    let token = req
        .headers()
        .get(&auth.header_name)
        .and_then(|v| v.to_str().ok());
    if !token.is_some_and(|v| !v.is_empty() && auth.validate_token(v)) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    next.run(req).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    provider: String,
    allow_internet_access: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    command: String,
}

#[derive(Deserialize)]
struct ListQuery {
    before: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    allow_internet_access: bool,
}

async fn set_network_default(Path(name): Path<String>, Json(body): Json<Network>) -> Response {
    worker(json!({"op":"set_network_default","provider":name,"allow_internet_access":body.allow_internet_access})).await
}

async fn get_network(Path(id): Path<String>) -> Response {
    worker(json!({"op":"get_network","id":id})).await
}

async fn set_network(Path(id): Path<String>, Json(body): Json<Network>) -> Response {
    worker(json!({"op":"set_network","id":id,"allow_internet_access":body.allow_internet_access}))
        .await
}

async fn providers() -> Response {
    worker(json!({"op":"providers"})).await
}

async fn set_provider(Path(name): Path<String>, Json(body): Json<Enabled>) -> Response {
    worker(json!({"op":"set_provider", "provider":name, "enabled":body.enabled})).await
}

async fn set_key(Path((name, id)): Path<(String, String)>, Json(body): Json<Enabled>) -> Response {
    worker(json!({"op":"set_key", "provider":name, "key_id":id, "enabled":body.enabled})).await
}

async fn add_key(Path(name): Path<String>, body: axum::body::Bytes) -> Response {
    // Use a fixed error for malformed input so serde never echoes submitted credentials.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Secret {
        key: String,
    }
    let Ok(input) = serde_json::from_slice::<Secret>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid_key");
    };
    worker(json!({"op":"add_key", "provider":name, "key":input.key})).await
}

async fn list(Query(query): Query<ListQuery>) -> Response {
    worker(json!({"op": "list", "before": query.before})).await
}

async fn create(headers: HeaderMap, Json(body): Json<Create>) -> Response {
    if !matches!(body.provider.as_str(), "e2b" | "sbx") {
        return error(StatusCode::BAD_REQUEST, "unknown_provider");
    }
    let request_id = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| uuid::Uuid::parse_str(v).ok());
    let Some(id) = request_id else {
        return error(StatusCode::BAD_REQUEST, "uuid_idempotency_key_required");
    };
    worker(json!({"op":"create","provider":body.provider,"request_id":id.to_string(),"allow_internet_access":body.allow_internet_access})).await
}
async fn status(Path(id): Path<String>) -> Response {
    worker(json!({"op":"status","id":id})).await
}
async fn close(Path(id): Path<String>) -> Response {
    worker(json!({"op":"close","id":id})).await
}
async fn run(Path(id): Path<String>, Json(body): Json<Run>) -> Response {
    if body.command.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "empty_command");
    }
    worker(json!({"op":"run","id":id,"command":body.command})).await
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
}

fn valid_path(path: &str) -> bool {
    !path.trim().is_empty() && path.len() <= 4096 && !path.contains('\0')
}

async fn upload(
    Path(id): Path<String>,
    Query(file): Query<FileQuery>,
    body: axum::body::Bytes,
) -> Response {
    if !valid_path(&file.path) {
        return error(StatusCode::BAD_REQUEST, "invalid_path");
    }
    worker(json!({"op":"upload", "id":id, "path":file.path, "data":STANDARD.encode(body)})).await
}

async fn download(Path(id): Path<String>, Query(file): Query<FileQuery>) -> Response {
    if !valid_path(&file.path) {
        return error(StatusCode::BAD_REQUEST, "invalid_path");
    }
    worker(json!({"op":"download", "id":id, "path":file.path})).await
}

fn spawn_worker() -> std::io::Result<tokio::process::Child> {
    let python =
        std::env::var_os("OPEN_GATEWAY_SANDBOX_PYTHON").unwrap_or_else(|| "python3".into());
    Command::new(python)
        .args(["-I", "-c", include_str!("worker.py")])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

async fn worker(request: Value) -> Response {
    if std::env::var_os("OPEN_GATEWAY_SANDBOX_DB").is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "sandbox_disabled");
    }
    let Ok(_permit) = WORKERS.try_acquire() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "sandbox_busy");
    };
    let download = request["op"] == "download";
    let job = async {
        let mut child = spawn_worker()?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .await?;
        child.wait_with_output().await
    };
    #[derive(Deserialize)]
    struct Reply {
        status: u16,
        body: Value,
    }
    match tokio::time::timeout(Duration::from_secs(55), job).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "timeout"),
        Ok(Ok(out)) if out.status.success() => {
            if let Ok(reply) = serde_json::from_slice::<Reply>(&out.stdout) {
                if let Ok(status) = StatusCode::from_u16(reply.status) {
                    if download && status.is_success() {
                        let Some(data) = reply.body["data"]
                            .as_str()
                            .and_then(|s| STANDARD.decode(s).ok())
                        else {
                            return error(StatusCode::BAD_GATEWAY, "invalid_file_response");
                        };
                        return (
                            [
                                (axum::http::header::CONTENT_TYPE, "application/octet-stream"),
                                (axum::http::header::CONTENT_DISPOSITION, "attachment"),
                                (axum::http::header::CACHE_CONTROL, "no-store"),
                                (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                            ],
                            data,
                        )
                            .into_response();
                    }
                    return (status, Json(reply.body)).into_response();
                }
            }
            error(StatusCode::BAD_GATEWAY, "adapter_error")
        }
        _ => error(StatusCode::BAD_GATEWAY, "adapter_unavailable"),
    }
}
