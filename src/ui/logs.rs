use super::*;

#[derive(Deserialize)]
pub(super) struct LiveLogsStreamQuery {
    gateway: Option<String>,
    combo: Option<String>,
    provider: Option<String>,
    status: Option<String>,
    #[serde(default, deserialize_with = "parse_bool_query")]
    errors_only: Option<bool>,
    event: Option<String>,
    window: Option<u16>,
    #[serde(default, deserialize_with = "parse_bool_query")]
    flow: Option<bool>,
}

/// `GET {ui.path}/api/logs/stream` — SSE stream of realtime redacted request lifecycle events.
pub(super) async fn logs_stream_handler(
    State(state): State<AppState>,
    Query(q): Query<LiveLogsStreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(256);
    if q.flow.unwrap_or(false) {
        tokio::spawn(stream_flow(
            state,
            crate::live_flow::Filter {
                gateway: q.gateway,
                combo: q.combo,
                errors_only: q.errors_only.unwrap_or(false),
                seconds: q.window.unwrap_or(60),
            },
            tx,
        ));
        return Sse::new(ReceiverStream::new(stream_rx)).keep_alive(log_keepalive());
    }
    let filter = LiveLogFilter {
        gateway: q.gateway.filter(|s| !s.trim().is_empty()),
        combo: q.combo.filter(|s| !s.trim().is_empty()),
        provider: q.provider.filter(|s| !s.trim().is_empty()),
        status: q.status.filter(|s| !s.trim().is_empty()),
        errors_only: q.errors_only.unwrap_or(false),
        event: q.event.filter(|s| !s.trim().is_empty()),
    };
    let mut rx = state.live_logs.subscribe();

    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if !filter.matches(&ev) {
                        continue;
                    }
                    let ev_name = ev.event_name();
                    if let Ok(data) = serde_json::to_string(&ev) {
                        let sse_ev = Event::default().event(ev_name).data(data);
                        if tx.send(Ok(sse_ev)).await.is_err() {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    let payload = serde_json::json!({ "dropped": dropped }).to_string();
                    let sse_ev = Event::default().event("lagged").data(payload);
                    if tx.send(Ok(sse_ev)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    Sse::new(ReceiverStream::new(stream_rx)).keep_alive(log_keepalive())
}

pub(super) async fn flow_logs_handler(
    State(state): State<AppState>,
    Query(filter): Query<crate::storage::trace_logs::TraceLogFilter>,
) -> Response {
    if !filter.valid_range() {
        return (StatusCode::BAD_REQUEST, "Invalid request log time range").into_response();
    }
    if let Some(logs) = &state.pg_logs {
        return match logs.flow_logs(&filter).await {
            Ok(page) => Json(page).into_response(),
            Err(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to read request logs",
            )
                .into_response(),
        };
    }
    match tokio::task::spawn_blocking(move || state.storage.flow_logs(&filter)).await {
        Ok(Ok(page)) => Json(page).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to read request logs",
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct TimelineQuery {
    #[serde(default)]
    by_request_id: bool,
}

#[derive(Serialize)]
struct TimelineReply {
    #[serde(flatten)]
    timeline: crate::storage::trace_logs::TraceTimeline,
    body_store_enabled: bool,
}

pub(super) async fn trace_timeline_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TimelineQuery>,
) -> Response {
    let allowed = state.master_access_token.enabled && state.config.log_store.enabled;
    let gateways = state.config.log_store.gateways.clone();
    if let Some(logs) = &state.pg_logs {
        return match logs.trace_timeline(&id, query.by_request_id).await {
            Ok(Some(mut timeline)) => {
                let body_store_enabled = allowed
                    && timeline["request"]["gateway"]
                        .as_str()
                        .is_some_and(|gateway| gateways.iter().any(|g| g == gateway));
                timeline["body_store_enabled"] = serde_json::Value::Bool(body_store_enabled);
                Json(timeline).into_response()
            }
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to read request timeline",
            )
                .into_response(),
        };
    }
    match tokio::task::spawn_blocking(move || {
        state.storage.trace_timeline(&id, query.by_request_id)
    })
    .await
    {
        Ok(Ok(Some(timeline))) => {
            let body_store_enabled = allowed
                && timeline
                    .request
                    .gateway
                    .as_ref()
                    .is_some_and(|gateway| gateways.contains(gateway));
            Json(TimelineReply {
                timeline,
                body_store_enabled,
            })
            .into_response()
        }
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to read request timeline",
        )
            .into_response(),
    }
}

fn log_keepalive() -> KeepAlive {
    KeepAlive::new()
        .interval(Duration::from_secs(15))
        .text("heartbeat")
}

async fn stream_flow(
    state: AppState,
    filter: crate::live_flow::Filter,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) {
    #[derive(Serialize)]
    struct Frame<'a> {
        #[serde(flatten)]
        snapshot: &'a crate::live_flow::Snapshot,
        cooling: Vec<usize>,
    }
    let hub = state.live_logs.flow.clone();
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = None;
    loop {
        tokio::select! {
            _ = tx.closed() => break,
            _ = timer.tick() => {}
        }
        let now = chrono::Utc::now().timestamp();
        if last == Some(now) {
            continue;
        }
        let snapshot = hub.snapshot(&filter, now);
        let cooling = snapshot
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, summary)| {
                use crate::live_flow::NodeKind::{Host, Key};
                if !matches!(summary.node.kind, Host | Key) {
                    return None;
                }
                let router = summary
                    .node
                    .gateway
                    .as_deref()
                    .and_then(|id| state.gateways.llm_for(id))
                    .unwrap_or(&state.llm);
                router.flow_node_cooling(&summary.node).then_some(index)
            })
            .collect();
        let frame = Frame {
            snapshot: &snapshot,
            cooling,
        };
        let Ok(event) = Event::default().event("snapshot").json_data(&frame) else {
            continue;
        };
        if tx.send(Ok(event)).await.is_err() {
            break;
        }
        if last.is_some() {
            for spans in hub.samples(&filter, now - 1) {
                let events: Result<Vec<_>, _> = spans
                    .iter()
                    .map(|span| Event::default().event("span").json_data(span))
                    .collect();
                if let Ok(events) = events {
                    if let Ok(permits) = tx.try_reserve_many(events.len()) {
                        for (permit, event) in permits.zip(events) {
                            permit.send(Ok(event));
                        }
                    }
                }
            }
        }
        last = Some(now);
    }
}
