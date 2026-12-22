use super::*;

// Captures live in the TimescaleDB logs backend when `OG_LOGS_BACKEND=timescale`.
async fn capture_get(
    state: &AppState,
    id: &str,
) -> anyhow::Result<Option<crate::storage::captures::CaptureDetail>> {
    match &state.pg_logs {
        Some(logs) => logs.get_capture(id).await,
        None => state.storage.get_capture(id),
    }
}

async fn capture_list(
    state: &AppState,
    filter: &CaptureFilter,
) -> anyhow::Result<crate::storage::captures::CaptureListPage> {
    match &state.pg_logs {
        Some(logs) => logs.list_captures(filter).await,
        None => state.storage.list_captures(filter),
    }
}

async fn capture_bytes(state: &AppState) -> anyhow::Result<u64> {
    match &state.pg_logs {
        Some(logs) => logs.capture_storage_bytes().await,
        None => state.storage.capture_storage_bytes(),
    }
}

#[derive(Deserialize)]
pub(super) struct CaptureExportQuery {
    format: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CaptureReplayQuery {
    target: Option<String>,
    n: Option<u32>,
}

pub(super) fn infer_base_url(headers: &HeaderMap, fallback_port: u16) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http");
    match host {
        Some(h) => format!("{}://{}", proto, h),
        None => format!("http://127.0.0.1:{}", fallback_port),
    }
}

pub(super) async fn capture_stats_handler(State(state): State<AppState>) -> Response {
    let cfg = state.capture.config();
    let (total_count, storage_bytes) = match &state.pg_logs {
        Some(logs) => logs.capture_storage_stats().await,
        None => state.storage.capture_storage_stats(),
    }
    .unwrap_or((0, 0));
    Json(serde_json::json!({
        "enabled": cfg.enabled,
        "include_stream_chunks": cfg.include_stream_chunks,
        "include_binary": cfg.include_binary,
        "only_errors": cfg.only_errors,
        "retention_days": cfg.retention_days,
        "max_storage_mb": cfg.max_storage_mb,
        "max_body_kb": cfg.max_body_kb,
        "queue_size": cfg.queue_size,
        "storage_bytes": storage_bytes,
        "total_count": total_count,
        "active_sessions": state.capture.active_session_count(),
    }))
    .into_response()
}

pub(super) async fn list_captures_handler(
    State(state): State<AppState>,
    Query(filter): Query<CaptureFilter>,
) -> Response {
    match capture_list(&state, &filter).await {
        Ok(page) => Json(page).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_captures_handler(
    State(state): State<AppState>,
    Query(filter): Query<CaptureFilter>,
) -> Response {
    let deleted = match &state.pg_logs {
        Some(logs) => logs.delete_captures_filtered(&filter).await,
        None => state.storage.delete_captures_filtered(&filter),
    };
    match deleted {
        Ok(deleted) => {
            if let Ok(bytes) = capture_bytes(&state).await {
                state.metrics.set_capture_storage_bytes(bytes);
            }
            Json(serde_json::json!({ "ok": true, "deleted": deleted })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn export_captures_jsonl_handler(
    State(state): State<AppState>,
    Query(mut filter): Query<CaptureFilter>,
) -> Response {
    let limit = filter.limit.unwrap_or(100).clamp(1, 200);
    filter.limit = Some(limit);
    let page = match capture_list(&state, &filter).await {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let mut details = Vec::with_capacity(page.items.len());
    for item in page.items {
        if let Ok(Some(d)) = capture_get(&state, &item.id).await {
            details.push(d);
        }
    }
    let body = capture_export::export_jsonl(&details);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")],
        body,
    )
        .into_response()
}

pub(super) async fn list_capture_sessions_handler(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({ "sessions": state.capture.list_sessions() })).into_response()
}

pub(super) async fn create_capture_session_handler(
    State(state): State<AppState>,
    Json(payload): Json<CreateCaptureSessionRequest>,
) -> Response {
    match state.capture.create_session(payload) {
        Ok(session) => (StatusCode::CREATED, Json(session)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_capture_session_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if state.capture.delete_session(&id) {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture session not found" })),
        )
            .into_response()
    }
}

pub(super) async fn get_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match capture_get(&state, &id).await {
        Ok(Some(detail)) => Json(detail).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let deleted = match &state.pg_logs {
        Some(logs) => logs.delete_capture(&id).await,
        None => state.storage.delete_capture(&id),
    };
    match deleted {
        Ok(true) => {
            if let Ok(bytes) = capture_bytes(&state).await {
                state.metrics.set_capture_storage_bytes(bytes);
            }
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Capture not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn export_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<CaptureExportQuery>,
    headers: HeaderMap,
) -> Response {
    let detail = match capture_get(&state, &id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Capture not found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let base_url = infer_base_url(&headers, state.config.server.port);
    let fmt = q
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase();
    match fmt.as_str() {
        "json" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            capture_export::export_json(&detail),
        )
            .into_response(),
        "curl" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            capture_export::export_curl(&detail, &base_url),
        )
            .into_response(),
        "har" => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            serde_json::to_string_pretty(&capture_export::export_har(&detail, &base_url))
                .unwrap_or_else(|_| "{}".to_string()),
        )
            .into_response(),
        other => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Unsupported export format '{}'; expected json, curl, or har", other)
            })),
        )
            .into_response(),
    }
}

pub(super) async fn replay_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<CaptureReplayQuery>,
    headers: HeaderMap,
) -> Response {
    let detail = match capture_get(&state, &id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Capture not found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let llm = state
        .gateways
        .llm_for(&detail.summary.gateway)
        .unwrap_or(&state.llm);
    let target = q
        .target
        .as_deref()
        .unwrap_or("combo")
        .trim()
        .to_ascii_lowercase();

    if target == "attempt" {
        let attempt_no = q.n.unwrap_or(1);
        let Some(part) = detail
            .parts
            .iter()
            .find(|p| p.kind == "attempt_request" && p.attempt_no == attempt_no)
        else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": format!("attempt_request #{} not found in capture", attempt_no)
                })),
            )
                .into_response();
        };
        if part.truncated {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "Captured attempt request body was truncated and cannot be replayed directly"
                })),
            )
                .into_response();
        }
        let provider = part.provider.as_deref().unwrap_or("");
        let model = part.model.as_deref().unwrap_or("");
        let ingress_path = detail
            .parts
            .iter()
            .find(|p| p.kind == "ingress_request")
            .and_then(|p| p.model.as_deref())
            .unwrap_or("/v1/chat/completions");
        match llm
            .replay_provider_attempt(provider, model, ingress_path, part.body.as_bytes())
            .await
        {
            Ok((status, body, latency_ms)) => {
                let body_json: Option<serde_json::Value> = serde_json::from_str(&body).ok();
                return Json(serde_json::json!({
                    "target": "attempt",
                    "attempt_no": attempt_no,
                    "status": status,
                    "provider": provider,
                    "model": model,
                    "latency_ms": latency_ms,
                    "body": body,
                    "body_json": body_json,
                }))
                .into_response();
            }
            Err((status, msg)) => {
                return (status, Json(serde_json::json!({ "error": msg }))).into_response();
            }
        }
    }

    if target != "combo" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Unsupported replay target '{}'; expected combo or attempt", target)
            })),
        )
            .into_response();
    }

    let Some(ingress_part) = detail.parts.iter().find(|p| p.kind == "ingress_request") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Captured request has no ingress_request part" })),
        )
            .into_response();
    };
    if ingress_part.truncated {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Captured ingress request body was truncated and cannot be replayed directly"
            })),
        )
            .into_response();
    }
    let body_json: serde_json::Value = match serde_json::from_str(&ingress_part.body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Captured ingress body is not valid JSON: {}", e)
                })),
            )
                .into_response();
        }
    };

    let mut replay_headers = HeaderMap::new();
    replay_headers.insert(
        HeaderName::from_static("x-og-replay"),
        HeaderValue::from_static("1"),
    );
    if headers
        .get("x-og-capture")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        replay_headers.insert(
            HeaderName::from_static("x-og-capture"),
            HeaderValue::from_static("1"),
        );
    }
    if state.master_access_token.enabled {
        if let Some(tok) = state.master_access_token.tokens.first() {
            if let Ok(name) =
                HeaderName::from_bytes(state.master_access_token.header_name.as_bytes())
            {
                let val_str = if name == header::AUTHORIZATION
                    && !tok.to_ascii_lowercase().starts_with("bearer ")
                {
                    format!("Bearer {}", tok)
                } else {
                    tok.clone()
                };
                if let Ok(val) = HeaderValue::from_str(&val_str) {
                    replay_headers.insert(name, val);
                }
            }
        }
    }

    let started = std::time::Instant::now();
    let ingress_path = ingress_part.model.as_deref().unwrap_or("");
    let (resp_status, resp_body) = if ingress_path.contains("/decisions") {
        match llm
            .execute_decision_internal_with_path(
                AuthenticatedClient::Master,
                body_json,
                None,
                None,
                Some(&replay_headers),
                Some(ingress_path),
            )
            .await
        {
            Ok(v) => (
                200u16,
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            ),
            Err((status, err_type, msg, _)) => {
                let err_resp = openai_error_response(status, err_type, &msg);
                let st = err_resp.status().as_u16();
                let bytes = axum::body::to_bytes(err_resp.into_body(), 10 * 1024 * 1024)
                    .await
                    .unwrap_or_default();
                (st, String::from_utf8_lossy(&bytes).into_owned())
            }
        }
    } else {
        let mut payload = body_json;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("stream".to_string(), serde_json::json!(false));
        }
        let resp = if ingress_path
            .split('?')
            .next()
            .is_some_and(|path| path.ends_with("/responses"))
        {
            crate::llm::responses::replay(
                state.clone(),
                &detail.summary.gateway,
                ingress_path,
                replay_headers,
                payload,
            )
            .await
        } else if ingress_path.contains("/embeddings") {
            llm.execute_embeddings_with_path(
                Some(ingress_path),
                &replay_headers,
                &state.master_access_token,
                payload,
            )
            .await
        } else if ingress_path.contains("/v1/tasks/")
            || ingress_path.contains("/audio/transcriptions")
            || ingress_path.contains("/audio/speech")
            || ingress_path.contains("/images/generations")
            || ingress_path.contains("/rerank")
        {
            let tasks = state
                .gateways
                .tasks_for(&detail.summary.gateway)
                .unwrap_or(&state.tasks);
            let body_bytes =
                axum::body::Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
            if ingress_path.contains("/audio/transcriptions") {
                crate::tasks::execute_transcription_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/audio/speech") {
                crate::tasks::execute_speech_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/images/generations") {
                crate::tasks::execute_images_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else if ingress_path.contains("/rerank") {
                crate::tasks::execute_rerank_shorthand_with_path(
                    tasks,
                    &state,
                    Some(ingress_path),
                    &replay_headers,
                    body_bytes,
                )
                .await
            } else {
                tasks
                    .execute_task_with_path(
                        &detail.summary.combo,
                        Some(ingress_path),
                        &replay_headers,
                        &state,
                        payload,
                        false,
                    )
                    .await
            }
        } else {
            llm.execute_chat_with_path(
                IngressFormat::OpenAi,
                Some(ingress_path),
                &replay_headers,
                &state.master_access_token,
                payload,
            )
            .await
        };
        let st = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024)
            .await
            .unwrap_or_default();
        (st, String::from_utf8_lossy(&bytes).into_owned())
    };
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let body_json_out: Option<serde_json::Value> = serde_json::from_str(&resp_body).ok();
    Json(serde_json::json!({
        "target": "combo",
        "status": resp_status,
        "gateway": detail.summary.gateway,
        "combo": detail.summary.combo,
        "latency_ms": latency_ms,
        "body": resp_body,
        "body_json": body_json_out,
    }))
    .into_response()
}

// =========================================================================
// OAuth Pools & Connections Management APIs
// =========================================================================
