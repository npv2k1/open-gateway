use super::*;

/// Mount LLM Router endpoints when `config.llm.enabled` is true
pub fn add_llm_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.llm.enabled {
        return app;
    }

    let prefix = config.llm.base_path();
    info!("  LLM Router endpoints at {}/*", prefix);

    app.route(&format!("{}/models", prefix), get(models_handler))
        .route(
            &format!("{}/models/:model_action", prefix),
            any(gemini_handler),
        )
        .route(
            &format!("{}/chat/completions", prefix),
            post(chat_completions_handler),
        )
        .route(&format!("{}/embeddings", prefix), post(embeddings_handler))
        .route(
            &format!("{}/decisions", prefix),
            post(gemini_decisions_handler),
        )
        .route(&format!("{}/messages", prefix), post(messages_handler))
        .route(&format!("{}/jev/decide", prefix), post(jev_decide_handler))
        .route(&format!("{}/systemone", prefix), post(jev_decide_handler))
}

/// Check if an incoming request path targets the LLM Router endpoints
pub fn is_llm_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.llm.enabled {
        return false;
    }
    let prefix = config.llm.base_path();
    path == format!("{}/models", prefix)
        || path == format!("{}/chat/completions", prefix)
        || path == format!("{}/embeddings", prefix)
        || path == format!("{}/decisions", prefix)
        || path == format!("{}/messages", prefix)
        || path == format!("{}/jev/decide", prefix)
        || path == format!("{}/systemone", prefix)
        || path
            .strip_prefix(&format!("{}/models/", prefix))
            .is_some_and(|segment| {
                !segment.contains('/')
                    && percent_encoding::percent_decode_str(segment)
                        .decode_utf8()
                        .is_ok_and(|decoded| gemini_model_and_action(&decoded).is_some())
            })
}

pub(crate) fn gemini_model_and_action(segment: &str) -> Option<(&str, bool)> {
    let (model, action) = segment.rsplit_once(':')?;
    if model.is_empty() {
        return None;
    }
    match action {
        "generateContent" => Some((model, false)),
        "streamGenerateContent" => Some((model, true)),
        _ => None,
    }
}

pub(crate) async fn handle_gemini_with(
    llm: &LlmRouter,
    state: &AppState,
    model_action: &str,
    request: Request,
) -> Response {
    let Some((model, stream)) = gemini_model_and_action(model_action) else {
        return crate::handlers::proxy_handler(State(state.clone()), request)
            .await
            .into_response();
    };
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let ingress = IngressFormat::Gemini;
    let ingress_path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| request.uri().path().to_string());
    let mut headers = request.headers().clone();
    let body = match axum::body::Bytes::from_request(request, state).await {
        Ok(body) => body,
        Err(error) => {
            return format_error_response(
                ingress,
                error.status(),
                "invalid_request_error",
                &error.body_text(),
            )
        }
    };
    let payload = match serde_json::from_slice::<serde_json::Map<String, Value>>(&body) {
        Ok(payload) => payload,
        Err(_) => {
            return format_error_response(
                ingress,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Expected a Gemini JSON object",
            )
        }
    };
    apply_gemini_client_key(&mut headers);
    llm.execute_chat_with_path(
        ingress,
        Some(&ingress_path),
        &headers,
        &state.master_access_token,
        json!({"model": model, "stream": stream, "native_payload": payload}),
    )
    .await
}

pub(super) async fn gemini_handler(
    State(state): State<AppState>,
    Path(model_action): Path<String>,
    request: Request,
) -> Response {
    handle_gemini_with(&state.llm, &state, &model_action, request).await
}

pub(super) fn apply_gemini_client_key(headers: &mut HeaderMap) {
    if !headers.contains_key("x-api-key") {
        if let Some(key) = headers.get("x-goog-api-key").cloned() {
            headers.insert("x-api-key", key);
        }
    }
}

pub(crate) async fn handle_decisions_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    handle_jev_decide_with_path(llm, master, ingress_path, headers, body).await
}

pub(super) async fn gemini_decisions_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_decisions_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_models_with(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    headers: HeaderMap,
) -> Response {
    if let (Some(shop), Some(raw)) = (&llm.shop, shop::token(&headers)) {
        return match shop.models(raw).await {
            Ok(ids) => Json(json!({"object":"list","data":ids.iter().filter(|id|llm.selector.resolve_targets(id).is_ok()).map(|id|json!({"object":"model","id":id,"owned_by":"ai-shop"})).collect::<Vec<_>>() })).into_response(),
            Err(response) => response,
        };
    }
    llm.list_models_response(&headers, master)
}

pub(super) async fn models_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    handle_models_with(&state.llm, &state.master_access_token, headers).await
}

pub(crate) async fn handle_chat_completions_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let bypass = response_cache::request_directive(&headers).eq_ignore_ascii_case("bypass");
    let mut response = handle_openai_chat(llm, master, ingress_path, headers, body).await;
    if bypass {
        response
            .headers_mut()
            .insert("x-og-cache", HeaderValue::from_static("bypass"));
    }
    response
}

pub(super) async fn handle_openai_chat(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    if let Some(token) = crate::rooms::room_token(&headers) {
        let path = ingress_path.unwrap_or("/v1/chat/completions");
        let model = parsed["model"].as_str().unwrap_or_default();
        let Some((purpose @ ("pdf" | "agent"), id)) = crate::rooms::verify(token) else {
            return openai_error_response(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid or expired room chat grant",
            );
        };
        let client_tools = parsed.get("tools").is_none_or(|tools| {
            purpose == "agent"
                && tools
                    .as_array()
                    .is_some_and(|items| items.iter().all(|tool| tool["type"] == "function"))
        });
        if path != "/v1/chat/completions"
            || !client_tools
            || ["mcp", "previous_response_id", "functions", "function_call"]
                .iter()
                .any(|field| parsed.get(*field).is_some())
        {
            return openai_error_response(
                StatusCode::FORBIDDEN,
                "permission_error",
                "This room grant does not allow the requested operation",
            );
        }
        // Resolve the same persistent key on each chat so revocation, rate
        // limits, model ACLs and accumulated spend survive token rotation.
        let mut client = match llm.authenticate_oauth_subject(&format!("vk:{id}"), token, master) {
            Ok(client) => client,
            Err((status, kind, message)) => return openai_error_response(status, kind, &message),
        };
        if let Err((status, kind, message)) = llm.check_gateway_acl(&client) {
            return openai_error_response(status, kind, &message);
        }
        if !client.virtual_key().is_some_and(|key| {
            key.max_budget_usd.is_some() && crate::rooms::policy_model(key) == Some(model)
        }) {
            return openai_error_response(
                StatusCode::FORBIDDEN,
                "permission_error",
                "Room policy unavailable",
            );
        }
        let mut request = parsed;
        if !request["max_tokens"].is_u64() && !request["max_completion_tokens"].is_u64() {
            request["max_tokens"] = json!(1024);
        }
        // Web owns the agent loop; neither chat grant authorizes gateway MCP.
        if let AuthenticatedClient::VirtualKey(key) = &mut client {
            key.allowed_mcp_servers.clear();
        }
        if purpose == "pdf" {
            request["tool_choice"] = json!("none");
        }
        return llm
            .execute_chat_inner(
                IngressFormat::OpenAi,
                &HeaderMap::new(),
                path,
                client,
                request,
                false,
                None,
            )
            .await;
    }
    if let (Some(shop), Some(raw)) = (&llm.shop, shop::token(&headers)) {
        if let Some(model) = parsed.get("model").and_then(Value::as_str) {
            if llm.selector.is_auto_model(model) {
                return openai_error_response(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "Auto routing requires a gateway master token or virtual key",
                );
            }
        }
        if let Some(route) = parsed["model"]
            .as_str()
            .and_then(|model| llm.resolve_targets_or_empty_gateway_msg(model).ok())
        {
            if let Err((status, kind, message)) = llm.mcp_loop_config(
                &route,
                IngressFormat::OpenAi,
                &AuthenticatedClient::Retail,
                parsed.get("mcp").cloned(),
                true,
            ) {
                return openai_error_response(status, kind, message);
            }
        }
        let id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let mut request = parsed;
        let hold = match shop.reserve(raw, &id, &mut request).await {
            Ok(h) => h,
            Err(response) => return response,
        };
        let router = llm.clone();
        let req_hdrs = headers.clone();
        let shop_path = ingress_path.unwrap_or("/v1/chat/completions").to_string();
        return tokio::spawn(async move {
            router
                .execute_chat_inner(
                    IngressFormat::OpenAi,
                    &req_hdrs,
                    &shop_path,
                    AuthenticatedClient::Retail,
                    request,
                    true,
                    Some(hold),
                )
                .await
        })
        .await
        .unwrap_or_else(|_| {
            openai_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Request interrupted",
            )
        });
    }
    llm.execute_chat_with_path(
        IngressFormat::OpenAi,
        ingress_path,
        &headers,
        master,
        parsed,
    )
    .await
}

pub(super) async fn chat_completions_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_chat_completions_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_messages_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return format_error_response(
                IngressFormat::Anthropic,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_chat_with_path(
        IngressFormat::Anthropic,
        ingress_path,
        &headers,
        master,
        parsed,
    )
    .await
}

pub(super) async fn messages_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_messages_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_embeddings_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_embeddings_with_path(ingress_path, &headers, master, parsed)
        .await
}

pub(super) async fn embeddings_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_embeddings_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_jev_decide_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_jev_with_path(ingress_path, &headers, master, parsed)
        .await
}

pub(super) async fn jev_decide_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_jev_decide_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

/// Result of discovering models from an upstream provider
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscoverModelsResult {
    pub provider: String,
    /// "live" or "catalog"
    pub source: String,
    pub models: Vec<String>,
    pub error: Option<String>,
}

/// Resolve literal API keys or `$ENV_VAR` / `${ENV_VAR}` references at runtime
pub fn resolve_env_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(var_name) = trimmed
        .strip_prefix("${")
        .and_then(|s| s.strip_suffix('}'))
        .or_else(|| trimmed.strip_prefix('$'))
    {
        let key_name = var_name.trim();
        if key_name.is_empty()
            || !key_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Some(trimmed.to_string());
        }
        return std::env::var(key_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
    Some(trimmed.to_string())
}

/// Helper used by `master_access_token_guard` or tests
pub fn dummy_body_response() -> Body {
    Body::empty()
}
