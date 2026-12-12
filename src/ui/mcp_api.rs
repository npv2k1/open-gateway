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

pub(super) async fn mcp_server_inspect_handler(
    State(state): State<AppState>,
    Json(payload): Json<McpInspectPayload>,
) -> Response {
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
}

pub(super) async fn mcp_call_handler(
    State(state): State<AppState>,
    Json(payload): Json<McpCallPayload>,
) -> Response {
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
        _ => state.mcp.call_tool_direct(&payload.name, args).await,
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
