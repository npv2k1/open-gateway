use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct AlertsEventsQuery {
    #[serde(default)]
    limit: Option<u32>,
}

pub(super) async fn alerts_events_handler(
    State(state): State<AppState>,
    Query(q): Query<AlertsEventsQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    match state.storage.list_alert_events(limit) {
        Ok(events) => Json(serde_json::json!({ "events": events })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn alerts_state_handler(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({
        "enabled": state.alerts.is_enabled(),
        "firing": state.alerts.firing_state(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct AlertTestBody {
    channel: String,
    #[serde(default)]
    alerts: Option<crate::config::AlertsConfig>,
}

pub(super) async fn alerts_test_handler(
    State(state): State<AppState>,
    Json(body): Json<AlertTestBody>,
) -> Response {
    if let Some(ref override_cfg) = body.alerts {
        if let Err(e) = override_cfg.validate() {
            return (StatusCode::BAD_REQUEST, e.to_string()).into_response();
        }
    }
    match state
        .alerts
        .send_test(&body.channel, body.alerts.as_ref())
        .await
    {
        Ok(res) => Json(res).into_response(),
        Err((status, msg)) => (status, msg).into_response(),
    }
}

pub(super) async fn doctor_run_handler(
    State(state): State<AppState>,
    payload: Option<Json<crate::doctor::DoctorRunRequest>>,
) -> impl IntoResponse {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let report = state.doctor.run(&state, req).await;
    Json(report)
}

pub(super) async fn doctor_last_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.doctor.last_report())
}

#[derive(Deserialize)]
pub(super) struct ForecastQuery {
    month: Option<String>,
}

pub(super) async fn forecast_handler(
    State(state): State<AppState>,
    Query(q): Query<ForecastQuery>,
) -> Response {
    match crate::forecast::compute_forecast(
        &state.storage,
        &state.config.budget,
        q.month.as_deref(),
    ) {
        Ok(report) => Json(report).into_response(),
        Err(msg) => openai_error_response(StatusCode::BAD_REQUEST, "invalid_request_error", &msg),
    }
}
