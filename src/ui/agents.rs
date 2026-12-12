use super::*;

#[derive(Deserialize)]
pub(super) struct AgentInteractionsQuery {
    limit: Option<usize>,
    status: Option<String>,
    gateway: Option<String>,
}

pub(super) async fn agents_list_interactions_handler(
    State(state): State<AppState>,
    Query(q): Query<AgentInteractionsQuery>,
) -> Response {
    let status = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let gateway = q
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match state
        .storage
        .list_agent_interactions(q.limit.unwrap_or(50), status, gateway)
    {
        Ok(interactions) => {
            Json(serde_json::json!({ "interactions": interactions })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed listing interactions: {e}"),
        )
            .into_response(),
    }
}

pub(super) async fn agents_get_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.storage.get_agent_interaction(&id) {
        Ok(Some(rec)) => Json(rec).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn agents_poll_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let rec = match state.storage.get_agent_interaction(&id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response()
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let llm = state
        .gateways
        .llm_for(&rec.gateway)
        .map(|arc| arc.as_ref())
        .unwrap_or(state.llm.as_ref());
    match crate::llm::interactions::poll_interaction_by_id(llm, &id).await {
        Ok((updated, upstream)) => {
            Json(serde_json::json!({ "interaction": updated, "upstream": upstream }))
                .into_response()
        }
        Err((sc, msg)) => (sc, msg).into_response(),
    }
}

pub(super) async fn agents_cancel_interaction_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let rec = match state.storage.get_agent_interaction(&id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("Unknown interaction '{id}'")).into_response()
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let llm = state
        .gateways
        .llm_for(&rec.gateway)
        .map(|arc| arc.as_ref())
        .unwrap_or(state.llm.as_ref());
    match crate::llm::interactions::cancel_interaction_by_id(llm, &id).await {
        Ok((updated, upstream)) => {
            Json(serde_json::json!({ "interaction": updated, "upstream": upstream }))
                .into_response()
        }
        Err((sc, msg)) => (sc, msg).into_response(),
    }
}
