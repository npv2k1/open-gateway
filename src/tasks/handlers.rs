use super::*;

/// Mount unified Task Gateway endpoints + legacy shorthands when `config.gateways` is empty
pub fn add_task_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.tasks.enabled {
        return app;
    }
    let base = config.tasks.base_path();
    info!("  Task Gateway endpoints at {}/*", base);

    let mut router = app
        .route(&base, get(list_tasks_handler))
        .route(&format!("{}/:task_id", base), post(run_task_handler))
        .route(
            &format!("{}/:task_id/stream", base),
            get(realtime::task_stream_handler),
        );

    if config.gateways.is_empty() {
        let llm_prefix = config.llm.base_path();
        router = router
            .route(
                &format!("{}/audio/speech", llm_prefix),
                post(openai_speech_shorthand),
            )
            .route(
                &format!("{}/audio/transcriptions", llm_prefix),
                post(openai_transcription_shorthand),
            )
            .route(
                &format!("{}/audio/stream", llm_prefix),
                get(realtime::audio_stream_shorthand),
            )
            .route(
                &format!("{}/images/generations", llm_prefix),
                post(openai_images_shorthand),
            )
            .route(&format!("{}/rerank", llm_prefix), post(rerank_shorthand));
    }

    router
}

/// Whether an incoming path targets the Task Gateway endpoints
pub fn is_task_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.tasks.enabled {
        return false;
    }
    let base = config.tasks.base_path();
    if path == base || path.starts_with(&format!("{}/", base)) {
        return true;
    }
    if config.gateways.is_empty() {
        let llm_prefix = config.llm.base_path();
        return path == format!("{}/audio/speech", llm_prefix)
            || path == format!("{}/audio/transcriptions", llm_prefix)
            || path == format!("{}/audio/stream", llm_prefix)
            || path == format!("{}/images/generations", llm_prefix)
            || path == format!("{}/rerank", llm_prefix);
    }
    false
}

#[derive(Deserialize)]
pub(super) struct TaskQuery {
    raw: Option<bool>,
}

pub(super) async fn list_tasks_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err((status, err_type, msg)) =
        state.llm.authenticate(&headers, &state.master_access_token)
    {
        return openai_error_response(status, err_type, &msg);
    }

    let items: Vec<Value> = state
        .config
        .tasks
        .pipelines
        .iter()
        .filter(|p| p.enabled)
        .map(|p| {
            json!({
                "id": p.id,
                "task_type": p.task_type,
                "description": p.description,
                "strategy": p.strategy,
                "input_schema": p.input_schema,
                "output_schema": p.output_schema,
                "targets_count": p.targets.iter().filter(|t| t.enabled).count(),
            })
        })
        .collect();
    Json(json!({ "tasks": items })).into_response()
}

pub(super) async fn run_task_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    Path(task_id): Path<String>,
    Query(q): Query<TaskQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON task body: {}", e),
            );
        }
    };
    let accept_raw = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|a| a.contains("audio/") || a.contains("image/") || a.contains("octet-stream"))
        .unwrap_or(false);
    let want_raw = q.raw.unwrap_or(false) || accept_raw;
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    state
        .tasks
        .execute_task_with_path(&task_id, Some(path), &headers, &state, parsed, want_raw)
        .await
}

pub(crate) fn compute_task_unit_cost(
    task_type: TaskType,
    unit_cost: Option<f64>,
    input: &Value,
    adapter_res: &AdapterResult,
    override_audio_secs: Option<f64>,
) -> f64 {
    let Some(uc) = unit_cost.filter(|c| *c > 0.0) else {
        return 0.0;
    };
    let units = match task_type {
        TaskType::AudioToText => {
            if let Some(secs) = override_audio_secs {
                secs
            } else if let AdapterResult::Json(val) = adapter_res {
                val.get("duration_seconds")
                    .and_then(Value::as_f64)
                    .or_else(|| val.get("duration").and_then(Value::as_f64))
                    .unwrap_or(0.0)
            } else {
                0.0
            }
        }
        TaskType::TextToAudio => input
            .get("text")
            .or_else(|| input.get("input"))
            .or_else(|| input.get("ssml"))
            .and_then(Value::as_str)
            .map(|s| s.chars().count() as f64)
            .unwrap_or(0.0),
        TaskType::TextToImage => {
            if let AdapterResult::Json(val) = adapter_res {
                val.get("data")
                    .or_else(|| val.get("images"))
                    .and_then(Value::as_array)
                    .map(|arr| arr.len() as f64)
                    .unwrap_or_else(|| input.get("n").and_then(Value::as_u64).unwrap_or(1) as f64)
            } else {
                input.get("n").and_then(Value::as_u64).unwrap_or(1) as f64
            }
        }
        TaskType::Rerank => input
            .get("documents")
            .and_then(Value::as_array)
            .map(|arr| arr.len() as f64)
            .unwrap_or(1.0),
        TaskType::Embedding | TaskType::JevDecision | TaskType::ImageToText | TaskType::Custom => {
            1.0
        }
    };
    units.max(0.0) * uc
}

pub(crate) async fn execute_speech_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::TextToAudio, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled text_to_audio task pipeline configured"),
        );
    };

    let mut canonical = parsed.clone();
    if canonical.get("text").is_none() {
        if let Some(inp) = parsed.get("input").cloned() {
            canonical["text"] = inp;
        }
    }
    if canonical.get("format").is_none() {
        if let Some(rf) = parsed.get("response_format").cloned() {
            canonical["format"] = rf;
        }
    }
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, canonical, true)
        .await
}

pub(super) async fn openai_speech_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_speech_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}

pub(crate) async fn execute_transcription_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let canonical = if ct.contains("multipart/form-data") {
        let Ok((fields, file_opt)) = parse_multipart_form(ct, &body) else {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Failed parsing multipart/form-data body",
            );
        };
        let Some((fname, file_bytes)) = file_opt else {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Missing 'file' part in multipart audio transcription request",
            );
        };
        let ext = fname
            .rsplit('.')
            .next()
            .unwrap_or("wav")
            .to_ascii_lowercase();
        let mut obj = json!({
            "audio_base64": base64::engine::general_purpose::STANDARD.encode(file_bytes),
            "format": ext,
        });
        if let Some(lang) = fields.get("language") {
            obj["language"] = json!(lang);
        }
        if let Some(prompt) = fields.get("prompt") {
            obj["prompt"] = json!(prompt);
        }
        if let Some(model) = fields.get("model") {
            obj["model"] = json!(model);
        }
        obj
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    &format!("Invalid transcription body: {}", e),
                );
            }
        }
    };

    let model_hint = canonical.get("model").and_then(Value::as_str);
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::AudioToText, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled audio_to_text task pipeline configured"),
        );
    };

    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, canonical, false)
        .await
}

pub(super) async fn openai_transcription_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_transcription_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body)
        .await
}

pub(crate) async fn execute_images_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::TextToImage, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled text_to_image task pipeline configured"),
        );
    };
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, parsed, false)
        .await
}

pub(super) async fn openai_images_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_images_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}

pub(crate) async fn execute_rerank_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::Rerank, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled rerank task pipeline configured"),
        );
    };
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, parsed, false)
        .await
}

pub(super) async fn rerank_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_rerank_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}
