use crate::arena::{ArenaInput, ArenaJob, PrepareError};
use crate::storage::arena::RunChange;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

fn problem(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

fn unavailable() -> Response {
    problem(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Arena storage unavailable.",
    )
}

pub(super) async fn start(
    State(state): State<AppState>,
    Json(input): Json<ArenaInput>,
) -> Response {
    let registry = state.gateways.clone();
    let storage = state.storage.clone();
    let job =
        match tokio::task::spawn_blocking(move || ArenaJob::prepare(&registry, &storage, input))
            .await
        {
            Ok(Ok(job)) => job,
            Ok(Err(PrepareError::Invalid(message))) => {
                return problem(StatusCode::BAD_REQUEST, message)
            }
            _ => return unavailable(),
        };
    if state.storage.create_arena_run(&job.run).is_err() {
        return unavailable();
    }
    let id = job.run.id.clone();
    tokio::spawn(job.execute(state.storage, state.gateways));
    (StatusCode::ACCEPTED, Json(json!({"id":id}))).into_response()
}

#[derive(Deserialize)]
pub(super) struct ListQuery {
    limit: Option<u32>,
    offset: Option<u32>,
}

pub(super) async fn list(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    match state
        .storage
        .list_arena_runs(query.limit.unwrap_or(50), query.offset.unwrap_or(0))
    {
        Ok(runs) => Json(json!({"runs":runs})).into_response(),
        Err(_) => unavailable(),
    }
}

pub(super) async fn detail(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.storage.arena_detail(&id) {
        Ok(Some(run)) => Json(run).into_response(),
        Ok(None) => problem(StatusCode::NOT_FOUND, "Arena run not found."),
        Err(_) => unavailable(),
    }
}

fn change(state: &AppState, id: &str, cancel: bool) -> Response {
    match state.storage.change_arena_run(id, cancel) {
        Ok(RunChange::Changed) => Json(json!({"ok":true})).into_response(),
        Ok(RunChange::Missing) => problem(StatusCode::NOT_FOUND, "Arena run not found."),
        Ok(RunChange::Conflict) if cancel => {
            problem(StatusCode::CONFLICT, "This run has already finished.")
        }
        Ok(RunChange::Conflict) => {
            problem(StatusCode::CONFLICT, "Cancel the run before deleting it.")
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn cancel(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    change(&state, &id, true)
}

pub(super) async fn delete_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    change(&state, &id, false)
}
