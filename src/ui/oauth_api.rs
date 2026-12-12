use super::*;

pub(super) fn sanitize_pool_summary(
    mut summary: crate::oauth::OAuthPoolSummary,
) -> crate::oauth::OAuthPoolSummary {
    if let Some(ref sec) = summary.config.client_secret {
        if !sec.trim().starts_with('$') {
            summary.config.client_secret = Some(crate::oauth::mask_token_preview(sec));
        }
    }
    summary
}

pub(super) async fn oauth_presets_handler() -> Response {
    Json(serde_json::json!({
        "presets": crate::oauth::builtin_oauth_presets(),
    }))
    .into_response()
}

pub(super) async fn list_oauth_pools_handler(State(state): State<AppState>) -> Response {
    let pools: Vec<_> = state
        .oauth
        .list_pools_summary(&state.config)
        .into_iter()
        .map(sanitize_pool_summary)
        .collect();
    Json(serde_json::json!({
        "pools": pools,
        "secret_key_configured": state.oauth.is_secret_key_configured(),
        "public_base_url": state.oauth.public_base_url(),
        "redirect_uri": state.oauth.redirect_uri(),
    }))
    .into_response()
}

pub(super) async fn get_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let summary = state
        .oauth
        .list_pools_summary(&state.config)
        .into_iter()
        .find(|p| p.id == id);
    let Some(summary) = summary else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    };
    let connections = state.oauth.list_connections(Some(&id)).unwrap_or_default();
    let audit = state.oauth.list_audit(Some(&id), 50).unwrap_or_default();
    // The pool's own redirect_uri override wins over the global callback URL.
    let redirect_uri = summary
        .redirect_uri
        .clone()
        .or_else(|| state.oauth.redirect_uri());
    Json(serde_json::json!({
        "pool": sanitize_pool_summary(summary),
        "connections": connections,
        "audit": audit,
        "secret_key_configured": state.oauth.is_secret_key_configured(),
        "public_base_url": state.oauth.public_base_url(),
        "redirect_uri": redirect_uri,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct UpsertOAuthPoolBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(flatten)]
    pool: crate::config::OAuthPoolConfig,
}

pub(super) async fn create_oauth_pool_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpsertOAuthPoolBody>,
) -> Response {
    let pool_id = body
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(pool_id) = pool_id else {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Missing non-empty 'id' for new OAuth pool",
        );
    };
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if cfg.oauth_pools.contains_key(&pool_id) {
        return openai_error_response(
            StatusCode::CONFLICT,
            "conflict",
            &format!("OAuth pool '{}' already exists", pool_id),
        );
    }
    cfg.oauth_pools.insert(pool_id.clone(), body.pool);
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

pub(super) async fn update_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<crate::config::OAuthPoolConfig>,
) -> Response {
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !cfg.oauth_pools.contains_key(&id) {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    }
    cfg.oauth_pools.insert(id, body);
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

pub(super) async fn delete_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut cfg = match crate::handlers::load_current_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if cfg.oauth_pools.shift_remove(&id).is_none() {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("OAuth pool '{}' not found", id),
        );
    }
    crate::handlers::persist_and_apply_config(&state, &headers, cfg).await
}

pub(super) async fn list_oauth_pool_connections_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.oauth.list_connections(Some(&id)) {
        Ok(connections) => Json(serde_json::json!({ "connections": connections })).into_response(),
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn create_oauth_connection_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<crate::oauth::CreateOAuthConnectionRequest>,
) -> Response {
    match state.oauth.create_connection(&id, body, "admin").await {
        Ok(conn) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "connection": conn })),
        )
            .into_response(),
        Err(e) => openai_error_response(StatusCode::BAD_REQUEST, "oauth_error", &e.to_string()),
    }
}

pub(super) async fn refresh_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
) -> Response {
    match state
        .oauth
        .force_refresh_connection(&cid, Some("admin"), None)
        .await
    {
        Ok(tok) => Json(serde_json::json!({
            "ok": true,
            "connection_id": tok.connection_id,
            "token_preview": tok.token_preview,
        }))
        .into_response(),
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            "oauth_refresh_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct DisableOAuthConnectionBody {
    #[serde(default)]
    enabled: bool,
}

pub(super) async fn disable_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
    body: Option<Json<DisableOAuthConnectionBody>>,
) -> Response {
    let enabled = body.map(|b| b.enabled).unwrap_or(false);
    match state.oauth.set_connection_enabled(&cid, enabled, "admin") {
        Ok(true) => Json(serde_json::json!({ "ok": true, "enabled": enabled })).into_response(),
        Ok(false) => {
            openai_error_response(StatusCode::NOT_FOUND, "not_found", "Connection not found")
        }
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn delete_oauth_connection_handler(
    State(state): State<AppState>,
    Path(cid): Path<String>,
) -> Response {
    match state.oauth.delete_connection(&cid, "admin").await {
        Ok(true) => Json(serde_json::json!({ "ok": true, "deleted": true })).into_response(),
        Ok(false) => {
            openai_error_response(StatusCode::NOT_FOUND, "not_found", "Connection not found")
        }
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn test_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.oauth.test_pool(&id).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => Json(crate::oauth::OAuthPoolTestResult {
            ok: false,
            pool_id: id,
            connection_id: None,
            token_preview: None,
            status: None,
            message: e.to_string(),
        })
        .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct OAuthAuditQuery {
    pool_id: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn oauth_audit_handler(
    State(state): State<AppState>,
    Query(q): Query<OAuthAuditQuery>,
) -> Response {
    match state
        .oauth
        .list_audit(q.pool_id.as_deref(), q.limit.unwrap_or(100))
    {
        Ok(entries) => Json(serde_json::json!({ "entries": entries })).into_response(),
        Err(e) => openai_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct ConnectOAuthBody {
    label: Option<String>,
}

pub(super) async fn connect_oauth_pool_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<ConnectOAuthBody>>,
) -> Response {
    let label = body.and_then(|b| b.0.label);
    match state.oauth.start_connect_flow(&id, "admin", label).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => openai_error_response(
            StatusCode::BAD_REQUEST,
            "oauth_connect_error",
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize)]
pub(super) struct ProbeMcpBody {
    url: String,
}

pub(super) async fn probe_mcp_oauth_handler(
    State(state): State<AppState>,
    Json(body): Json<ProbeMcpBody>,
) -> Response {
    let res = state.oauth.probe_mcp(&body.url).await;
    Json(res).into_response()
}

#[derive(Deserialize)]
pub(super) struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// JSON string literal safe to embed inside an inline `<script>`.
pub(super) fn js_string_literal(value: &str) -> String {
    serde_json::Value::from(value)
        .to_string()
        .replace('<', "\\u003c")
}

pub(super) async fn oauth_callback_handler(
    State(state): State<AppState>,
    Query(q): Query<OAuthCallbackQuery>,
) -> Response {
    let render = |status: StatusCode, ok: bool, title: &str, msg: &str, pool_id: Option<&str>| {
        let safe_title = escape_html_attr(title);
        let safe_msg = escape_html_attr(msg);
        let notify_script = if ok {
            let pool_js = js_string_literal(pool_id.unwrap_or_default());
            format!(
                "<script>try{{if(window.opener){{window.opener.postMessage({{type:'og-oauth-connected',poolId:{}}},window.location.origin);}}}}catch(e){{}}</script>",
                pool_js
            )
        } else {
            String::new()
        };
        let html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font-family:system-ui,-apple-system,sans-serif;background:#0f172a;color:#e2e8f0;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}}.card{{background:#111827;border:1px solid {};border-radius:12px;padding:24px 28px;max-width:440px;text-align:center}}h1{{font-size:18px;margin:0 0 8px}}p{{font-size:13px;color:#94a3b8;margin:0}}</style></head><body><div class=\"card\"><h1>{}</h1><p>{}</p></div>{}</body></html>",
            safe_title,
            if ok { "#059669" } else { "#dc2626" },
            safe_title,
            safe_msg,
            notify_script,
        );
        (status, axum::response::Html(html)).into_response()
    };

    if let Some(err) = q.error.filter(|s| !s.trim().is_empty()) {
        let desc = q.error_description.unwrap_or_else(|| err.clone());
        return render(
            StatusCode::BAD_REQUEST,
            false,
            "OAuth Authorization Failed",
            &desc,
            None,
        );
    }

    let code = q.code.as_deref().unwrap_or("");
    let state_param = q.state.as_deref().unwrap_or("");
    match state.oauth.complete_callback(code, state_param).await {
        Ok(res) => render(
            StatusCode::OK,
            true,
            "Connected — có thể đóng tab này",
            &format!(
                "OAuth account connected to pool \"{}\". You may close this window.",
                res.pool_id
            ),
            Some(&res.pool_id),
        ),
        Err(e) => render(
            StatusCode::BAD_REQUEST,
            false,
            "OAuth Callback Error",
            &e.to_string(),
            None,
        ),
    }
}
