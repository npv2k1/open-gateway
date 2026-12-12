use super::*;

pub(super) async fn tasks_health_handler(State(state): State<AppState>) -> Response {
    Json(state.tasks.health_snapshot()).into_response()
}

pub(super) async fn tasks_presets_handler() -> Response {
    Json(crate::tasks::builtin_task_presets()).into_response()
}

#[derive(Deserialize)]
pub(super) struct TaskResetPayload {
    task_id: Option<String>,
}

pub(super) async fn tasks_cooldown_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<TaskResetPayload>>,
) -> Response {
    state
        .tasks
        .reset_cooldown(payload.as_ref().and_then(|p| p.0.task_id.as_deref()));
    Json(serde_json::json!({ "ok": true })).into_response()
}
