use super::*;

pub(super) async fn mcp_tools_handler(State(state): State<AppState>) -> Response {
    Json(state.mcp.aggregated_tools_snapshot().await).into_response()
}

pub(super) async fn mcp_keys_health_handler(State(state): State<AppState>) -> Response {
    Json(state.mcp.key_health_snapshot()).into_response()
}

#[derive(Deserialize)]
pub(super) struct McpResetPayload {
    server: Option<String>,
}

pub(super) async fn mcp_keys_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<McpResetPayload>>,
) -> Response {
    state
        .mcp
        .reset_key_cooldown(payload.as_ref().and_then(|p| p.0.server.as_deref()));
    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
pub(super) struct McpInspectPayload {
    server: String,
    #[serde(default)]
    config: Option<crate::config::McpServerConfig>,
}

/// With config in PostgreSQL the dashboard holds saved keys as `secret://` refs, while a draft is
/// sent upstream as it is: put the keys back first.
async fn resolve_draft(
    state: &AppState,
    draft: Option<&mut crate::config::McpServerConfig>,
) -> Result<(), Response> {
    let (Some(draft), Some(secrets), Some(store)) = (draft, &state.secrets, &state.config_store)
    else {
        return Ok(());
    };
    let resolved = async {
        let saved: crate::config::GatewayConfig = match store.latest_snapshot_text().await? {
            Some((_, text)) => serde_json::from_str(&text)?,
            None => return Ok(()),
        };
        crate::pg::secrets::resolve_mcp_draft_secrets(draft, &saved.mcp.servers, secrets.as_ref())
            .await
    };
    resolved.await.map_err(|e: anyhow::Error| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response()
    })
}

pub(super) async fn mcp_server_inspect_handler(
    State(state): State<AppState>,
    Json(mut payload): Json<McpInspectPayload>,
) -> Response {
    if let Err(resp) = resolve_draft(&state, payload.config.as_mut()).await {
        return resp;
    }
    Json(
        state
            .mcp
            .inspect_server(&payload.server, payload.config)
            .await,
    )
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct McpCallPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    original_tool: Option<String>,
    #[serde(default)]
    config: Option<crate::config::McpServerConfig>,
    #[serde(default)]
    arguments: serde_json::Value,
    /// Optional combo to test the call under
    #[serde(default)]
    combo: Option<String>,
}

fn dashboard_ctx(
    state: &AppState,
    combo: Option<&str>,
) -> Result<crate::mcp::McpCallContext, String> {
    let combo = match combo.map(str::trim).filter(|c| !c.is_empty()) {
        None => None,
        Some(name) => {
            let cfg = state
                .mcp
                .config()
                .combos
                .get(name)
                .ok_or_else(|| format!("Unknown MCP combo '{}'", name))?;
            Some((name.to_string(), cfg.clone()))
        }
    };
    let mut ctx = crate::mcp::McpCallContext::dashboard(combo);
    // Admins can try code before turning code mode on for clients.
    ctx.code_mode = true;
    Ok(ctx)
}

pub(super) async fn mcp_call_handler(
    State(state): State<AppState>,
    Json(mut payload): Json<McpCallPayload>,
) -> Response {
    if let Err(resp) = resolve_draft(&state, payload.config.as_mut()).await {
        return resp;
    }
    let args = if payload.arguments.is_null() {
        serde_json::json!({})
    } else {
        payload.arguments
    };
    let result = match (payload.server, payload.original_tool) {
        (Some(srv), Some(orig)) if !srv.is_empty() && !orig.is_empty() => {
            state
                .mcp
                .call_tool_on_server(&srv, &orig, args, payload.config)
                .await
        }
        _ => match dashboard_ctx(&state, payload.combo.as_deref()) {
            Ok(ctx) => state.mcp.call_tool_ctx(&payload.name, args, &ctx).await,
            Err(e) => Err(e),
        },
    };
    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

pub(super) async fn mcp_logs_handler(
    State(state): State<AppState>,
    Query(q): Query<crate::storage::McpToolLogQuery>,
) -> Response {
    let result = match &state.pg_logs {
        Some(logs) => logs.list_mcp_tool_calls(&q).await,
        None => state.storage.list_mcp_tool_calls(&q),
    };
    match result {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn mcp_logs_stats_handler(State(state): State<AppState>) -> Response {
    let result = match &state.pg_logs {
        Some(logs) => logs.mcp_tool_call_stats().await,
        None => state.storage.mcp_tool_call_stats(),
    };
    match result {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn mcp_logs_clear_handler(State(state): State<AppState>) -> Response {
    let result = match &state.pg_logs {
        Some(logs) => {
            // SQLite keeps a copy of the call log, so clear both.
            let _ = state.storage.clear_mcp_tool_calls();
            logs.clear_mcp_tool_calls().await
        }
        None => state.storage.clear_mcp_tool_calls(),
    };
    match result {
        Ok(n) => Json(serde_json::json!({ "ok": true, "deleted": n })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct McpWorkflowTestPayload {
    #[serde(default)]
    name: Option<String>,
    workflow: crate::config::McpWorkflowConfig,
    #[serde(default)]
    arguments: serde_json::Value,
    #[serde(default)]
    combo: Option<String>,
}

/// Run a draft workflow (unsaved) and return each step's record
pub(super) async fn mcp_workflow_test_handler(
    State(state): State<AppState>,
    Json(payload): Json<McpWorkflowTestPayload>,
) -> Response {
    let ctx = match dashboard_ctx(&state, payload.combo.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    };
    let args = if payload.arguments.is_null() {
        serde_json::json!({})
    } else {
        payload.arguments
    };
    let call_id = uuid::Uuid::new_v4().simple().to_string();
    let started = std::time::Instant::now();
    let run = state
        .mcp
        .run_workflow(&payload.workflow, args, &ctx, &call_id)
        .await;
    Json(serde_json::json!({
        "name": payload.name,
        "ok": run.ok,
        "call_id": run.call_id,
        "result": run.result,
        "steps": run.steps,
        "calls": run.calls,
        "error": run.error,
        "latency_ms": started.elapsed().as_secs_f64() * 1000.0,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct McpSuggestQuery {
    #[serde(default)]
    max_gap_secs: Option<i64>,
    #[serde(default)]
    min_count: Option<usize>,
    #[serde(default)]
    scan: Option<u32>,
}

/// Repeated tool sequences from the call log, each with a draft workflow
pub(super) async fn mcp_workflow_suggestions_handler(
    State(state): State<AppState>,
    Query(q): Query<McpSuggestQuery>,
) -> Response {
    let result = match &state.pg_logs {
        Some(logs) => {
            logs.recent_mcp_tool_calls_ascending(q.scan.unwrap_or(2000))
                .await
        }
        None => state
            .storage
            .recent_mcp_tool_calls_ascending(q.scan.unwrap_or(2000)),
    };
    match result {
        Ok(rows) => Json(crate::mcp::codemode::suggest_sequences(
            &rows,
            q.max_gap_secs.unwrap_or(120),
            q.min_count.unwrap_or(2),
        ))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}
