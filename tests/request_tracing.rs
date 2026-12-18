use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::{stream, StreamExt};
use http_body_util::BodyExt;
use open_gateway::{config::GatewayConfig, server::LiveGateway};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tokio::{
    net::TcpListener,
    sync::{watch, Notify},
};
use tower::ServiceExt;

const CHAT: &str = "/chat/v1/chat/completions";
const TRACE_HEADER: &str = "x-open-gateway-trace-id";
const PAYLOAD: &str = r#"{"model":"demo","temperature":0,"messages":[{"role":"user","content":"trace-private-prompt"}]}"#;

async fn eventually<T>(mut read: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(value) = read() {
                break value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected trace record to be persisted")
}

fn request(path: &str, body: impl Into<Body>, authorized: bool) -> Request<Body> {
    let mut builder = Request::post(path).header("content-type", "application/json");
    if authorized {
        builder = builder.header("authorization", "Bearer local-test");
    }
    builder.body(body.into()).unwrap()
}

fn trace_id(response: &Response) -> String {
    let id = response.headers()[TRACE_HEADER].to_str().unwrap();
    uuid::Uuid::parse_str(id).unwrap();
    id.to_owned()
}

async fn traced_request(conn: &Connection, id: &str) -> (u16, String, bool) {
    eventually(|| {
        conn.query_row(
            "SELECT http_status, outcome, cache_hit FROM request_traces WHERE trace_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .unwrap()
    })
    .await
}

fn sends(conn: &Connection, id: &str) -> u32 {
    conn.query_row(
        "SELECT COUNT(*) FROM request_trace_steps WHERE trace_id = ?1 AND kind = 'send'",
        [id],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn request_metadata_covers_early_errors_cache_and_disconnect_with_billing_intact() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let resume = Arc::new(Notify::new());
    let upstream_resume = resume.clone();
    let upstream = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
        let resume = upstream_resume.clone();
        async move {
            if input["messages"][0]["content"] == "simulate rate limit" {
                let message = format!(
                    "Quota exhausted. Sent opaque-test-credential, api-key=arbitrary-test-key, Bearer fixture-bearer-token, endpoint https://example.invalid/v1?query=fixture-query-data. {}",
                    "ứ".repeat(240),
                );
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({
                    "error":{"message":message,"private_metadata":"irrelevant-provider-payload"}
                }))).into_response();
            }
            if input["stream"] == true {
                let frames = stream::iter([Ok::<_, Infallible>(Bytes::from_static(
                    b"data: {\"id\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"start\"}}]}\n\n",
                ))]).chain(stream::once(async move {
                    resume.notified().await;
                    Ok(Bytes::from_static(
                        b"data: {\"id\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"end\"}}]}\n\ndata: [DONE]\n\n",
                    ))
                }));
                return Response::builder().header("content-type", "text/event-stream")
                    .body(Body::from_stream(frames)).unwrap();
            }
            Json(json!({
                "id":"mock","object":"chat.completion","model":"m",
                "choices":[{"index":0,"message":{"role":"assistant","content":"private-response"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
            })).into_response()
        }
    }));
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("trace.sqlite");
    let cfg = GatewayConfig::parse(&format!(r#"
[llm]
db_path = {:?}
[ui]
enabled = true
[master_access_token]
enabled = true
tokens = ["Bearer local-test"]
[gateways.chat]
kind = "llm"
path = "/chat/v1"
ingress = ["openai", "gemini"]
[gateways.chat.providers.up]
format = "openai"
base_url = "http://{address}/v1"
api_key = "opaque-test-credential"
[[gateways.chat.combos]]
id = "demo"
cache = {{ enabled = true }}
targets = [{{ provider = "up", model = "m", input_cost_per_million = 2.0, output_cost_per_million = 4.0 }}]
"#, db_path.to_str().unwrap())).unwrap();
    let (shutdown, _) = watch::channel(false);
    let app = LiveGateway::new("trace-test.toml".into(), cfg, None, shutdown)
        .unwrap()
        .outer_router();
    let conn = Connection::open(db_path).unwrap();

    for (path, input, auth, status) in [
        (CHAT, PAYLOAD, false, StatusCode::UNAUTHORIZED),
        (
            "/chat/v1/models/demo:generateContent",
            "{",
            true,
            StatusCode::BAD_REQUEST,
        ),
        (
            CHAT,
            r#"{"model":"missing","messages":[]}"#,
            true,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(request(path, input, auth))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let id = trace_id(&response);
        to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            traced_request(&conn, &id).await,
            (status.as_u16(), "complete".into(), false)
        );
        assert_eq!(sends(&conn, &id), 0);
    }

    let mut usage_ids = Vec::new();
    for hit in [false, true] {
        let response = app
            .clone()
            .oneshot(request(CHAT, PAYLOAD, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let id = trace_id(&response);
        usage_ids.push(
            response.headers()["x-open-gateway-request-id"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
        to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            traced_request(&conn, &id).await,
            (200, "complete".into(), hit)
        );
        assert_eq!(sends(&conn, &id), u32::from(!hit));
    }
    let billed: (u32, f64) = conn.query_row(
        "SELECT SUM(total_tokens), SUM(cost_usd) FROM llm_usage_logs WHERE request_id IN (?1, ?2)",
        params![usage_ids[0], usage_ids[1]],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(billed.0, 15);
    let pre_trace_cost = (10.0 * 2.0 + 5.0 * 4.0) / 1_000_000.0;
    assert!((billed.1 - pre_trace_cost).abs() < 1e-12);

    let input = PAYLOAD.replace(r#""temperature":0"#, r#""temperature":0,"stream":true"#);
    let stream_request = Request::post(CHAT)
        .header("content-type", "application/json")
        .header("authorization", "Bearer local-test")
        .header("x-og-cache", "bypass")
        .body(Body::from(input))
        .unwrap();
    let response = app.clone().oneshot(stream_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stream_id = trace_id(&response);
    let mut body = response.into_body();
    body.frame().await.unwrap().unwrap();
    assert!(conn
        .query_row(
            "SELECT 1 FROM request_traces WHERE trace_id = ?1",
            [&stream_id],
            |row| row.get::<_, u32>(0),
        )
        .optional()
        .unwrap()
        .is_none());
    drop(body);
    assert_eq!(
        traced_request(&conn, &stream_id).await,
        (200, "client_disconnected".into(), false)
    );
    resume.notify_one();
    let outcome = eventually(|| conn.query_row(
        "SELECT http_status, error_type FROM request_trace_steps WHERE trace_id = ?1 AND kind = 'send'",
        [&stream_id], |row| Ok((row.get::<_, u16>(0)?, row.get::<_, String>(1)?)),
    ).optional().unwrap()).await;
    assert_eq!(outcome, (200, "client_disconnected".into()));

    let metadata = conn.query_row(
        "SELECT COUNT(*) FROM request_trace_steps WHERE combo_path LIKE '%trace-private-prompt%'
         OR error_message LIKE '%private-response%' OR key_label LIKE '%local-test%'",
        [], |row| row.get::<_, u32>(0),
    ).unwrap();
    assert_eq!(metadata, 0);

    let failure = PAYLOAD.replace("trace-private-prompt", "simulate rate limit");
    let response = app
        .clone()
        .oneshot(request(CHAT, failure, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let id = trace_id(&response);
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let (kind, message, label, joined) = eventually(|| {
        conn.query_row(
            "SELECT s.error_type, s.error_message, s.key_label, a.key_label
             FROM request_trace_steps s
             JOIN llm_provider_attempts a ON s.request_id = a.request_id AND s.key_label = a.key_label
             WHERE s.trace_id = ?1 AND s.kind = 'send' AND s.http_status = 429",
            [&id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                row.get::<_, String>(2)?, row.get::<_, String>(3)?)),
        ).optional().unwrap()
    }).await;
    assert_eq!(kind, "rate_limit");
    assert_eq!(label, "default");
    assert_eq!(joined, label);
    assert!(message.starts_with("Quota exhausted."));
    assert!(message.contains("[REDACTED"));
    assert!((510..=512).contains(&message.len()));
    for forbidden in [
        "opaque-test-credential",
        "arbitrary-test-key",
        "fixture-bearer-token",
        "example.invalid",
        "fixture-query-data",
        "irrelevant-provider-payload",
    ] {
        assert!(
            !message.contains(forbidden),
            "trace error leaked fixture {forbidden}"
        );
    }
    let sse = app
        .clone()
        .oneshot(
            Request::get("/_gateway/api/logs/stream?flow=true&window=60")
                .header("authorization", "Bearer local-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    let mut body = sse.into_body();
    let snapshot = tokio::time::timeout(Duration::from_secs(4), async {
        let mut pending = String::new();
        'snapshot: loop {
            let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
            pending.push_str(std::str::from_utf8(&bytes).unwrap());
            while let Some(end) = pending.find("\n\n") {
                let frame: String = pending.drain(..end + 2).collect();
                if frame.lines().any(|line| line == "event: snapshot") {
                    let raw = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap();
                    let snapshot: Value = serde_json::from_str(raw).unwrap();
                    if snapshot["requests"] == 7 {
                        break 'snapshot snapshot;
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(snapshot["errors"], 4);
    let logs_path = format!(
        "/_gateway/api/logs/flow?from={}&to={}&kind=key&label=default&node_provider=up&node_gateway=chat&errors_only=true",
        snapshot["from"], snapshot["to"]
    );
    let logs = app
        .clone()
        .oneshot(
            Request::get(logs_path)
                .header("authorization", "Bearer local-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logs.status(), StatusCode::OK);
    let page: Value =
        serde_json::from_slice(&to_bytes(logs.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(page["rows"].as_array().unwrap().len(), 1);
    assert_eq!(page["rows"][0]["trace_id"], id);
    assert_eq!(page["counts"]["requests"], 1);
    assert_eq!(page["statuses"][0], json!({"status":429,"requests":1}));

    let timeline = app
        .oneshot(
            Request::get(format!("/_gateway/api/logs/timeline/{id}"))
                .header("authorization", "Bearer local-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(timeline.status(), StatusCode::OK);
    let timeline: Value =
        serde_json::from_slice(&to_bytes(timeline.into_body(), usize::MAX).await.unwrap()).unwrap();
    let upstream_span = timeline["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|span| span["kind"] == "send")
        .unwrap();
    assert_eq!(upstream_span["error_message"], message);
    assert_eq!(upstream_span["error_type"], "rate_limit");
    assert_eq!(upstream_span["http_status"], 429);
    upstream.abort();
}
