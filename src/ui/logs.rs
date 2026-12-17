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
}

/// `GET {ui.path}/api/logs/stream` — SSE stream of realtime redacted request lifecycle events.
pub(super) async fn logs_stream_handler(
    State(state): State<AppState>,
    Query(q): Query<LiveLogsStreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let filter = LiveLogFilter {
        gateway: q.gateway.filter(|s| !s.trim().is_empty()),
        combo: q.combo.filter(|s| !s.trim().is_empty()),
        provider: q.provider.filter(|s| !s.trim().is_empty()),
        status: q.status.filter(|s| !s.trim().is_empty()),
        errors_only: q.errors_only.unwrap_or(false),
        event: q.event.filter(|s| !s.trim().is_empty()),
    };
    let mut rx = state.live_logs.subscribe();
    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(256);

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

    Sse::new(ReceiverStream::new(stream_rx)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    )
}
