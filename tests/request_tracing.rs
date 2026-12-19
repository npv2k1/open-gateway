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

#[tokio::test]
async fn nested_combos_retry_their_own_leaves_then_bill_one_root_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = Router::new()
        .route("/limited/chat/completions", post(|| async {
            (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{"message":"Rate limited"}})))
        }))
        .route("/healthy/chat/completions", post(|| async {
            Json(json!({
                "id":"mock","object":"chat.completion","model":"backup",
                "choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
            }))
        }));
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("nested.sqlite");
    let cap_keys = (0..17)
        .map(|i| format!(r#"{{ key = "fixture-cap-{i}" }}"#))
        .collect::<Vec<_>>()
        .join(",");
    let cfg = GatewayConfig::parse(&format!(r#"
[llm]
db_path = {:?}
[master_access_token]
enabled = true
tokens = ["Bearer local-test"]
[gateways.chat]
kind = "llm"
path = "/chat/v1"
[gateways.chat.providers.limited]
format = "openai"
base_url = "http://{address}/limited"
api_keys = [{{ key = "fixture-key-one" }}, {{ key = "fixture-key-two" }}]
[gateways.chat.providers.healthy]
format = "openai"
base_url = "http://{address}/healthy"
api_key = "fixture-fallback-key"
[gateways.chat.providers.cap]
format = "openai"
base_url = "http://{address}/limited"
api_keys = [{cap_keys}]
[[gateways.chat.combos]]
id = "demo"
max_retries = 1
targets = [
    {{ combo = "middle", priority = 1 }},
    {{ provider = "healthy", model = "backup", priority = 2, input_cost_per_million = 2.0, output_cost_per_million = 4.0 }},
]
[[gateways.chat.combos]]
id = "middle"
max_retries = 0
targets = [{{ combo = "child" }}]
[[gateways.chat.combos]]
id = "child"
strategy = "priority"
max_retries = 1
cooldown_seconds = 30
targets = [
    {{ provider = "limited", model = "tools-only", priority = 2, supports_vision = false }},
    {{ provider = "limited", model = "vision-only", priority = 1, supports_tools = false }},
]
[[gateways.chat.combos]]
id = "budget-root"
max_retries = 1
nested_max_sends = 4
nested_timeout_seconds = 180
targets = [{{ combo = "budget-child", priority = 1 }}, {{ provider = "healthy", model = "backup", priority = 2 }}]
[[gateways.chat.combos]]
id = "budget-child"
targets = [{{ provider = "cap", model = "limited" }}]
"#, db_path.to_str().unwrap())).unwrap();
    let (shutdown, _) = watch::channel(false);
    let app = LiveGateway::new("trace-nested-test.toml".into(), cfg, None, shutdown)
        .unwrap()
        .outer_router();
    let conn = Connection::open(db_path).unwrap();

    let response = app
        .clone()
        .oneshot(request(CHAT, PAYLOAD, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let trace = trace_id(&response);
    let root_request = response.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        traced_request(&conn, &trace).await,
        (200, "complete".into(), false)
    );

    let mut query = conn.prepare(
        "SELECT kind, span_id, parent_span_id, combo_path, model, key_label, http_status, error_type
         FROM request_trace_steps WHERE trace_id = ?1 AND kind IN ('stage', 'send') ORDER BY seq"
    ).unwrap();
    let steps = query
        .query_map([&trace], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, u16>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(steps.len(), 7);
    assert_eq!(
        (&*steps[0].0, &*steps[0].2, &*steps[0].3, steps[0].6),
        ("stage", trace.as_str(), r#"["demo","middle"]"#, 429)
    );
    assert_eq!(
        (&*steps[1].0, &*steps[1].2, &*steps[1].3, steps[1].6),
        (
            "stage",
            steps[0].1.as_str(),
            r#"["demo","middle","child"]"#,
            429
        )
    );
    for (step, expected) in steps[2..6].iter().zip([
        ("vision-only", "key#1"),
        ("vision-only", "key#2"),
        ("tools-only", "key#1"),
        ("tools-only", "key#2"),
    ]) {
        assert_eq!(
            (&*step.0, &*step.2, &*step.3, step.6, step.7.as_deref()),
            (
                "send",
                steps[1].1.as_str(),
                r#"["demo","middle","child"]"#,
                429,
                Some("rate_limit")
            )
        );
        assert_eq!(
            (step.4.as_deref().unwrap(), step.5.as_deref().unwrap()),
            expected
        );
    }
    assert_eq!(
        (
            &*steps[6].0,
            &*steps[6].2,
            &*steps[6].3,
            steps[6].4.as_deref(),
            steps[6].6
        ),
        ("send", trace.as_str(), r#"["demo"]"#, Some("backup"), 200)
    );

    let attempts: String = conn
        .query_row(
            "SELECT group_concat(status_code) FROM (
             SELECT status_code FROM llm_provider_attempts WHERE request_id = ?1 ORDER BY ordinal
         )",
            [&root_request],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(attempts, "429,429,429,429,200");
    let usage: (u32, u32, u32, f64, String, u16) = conn.query_row(
        "SELECT COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), SUM(cost_usd), MAX(request_id), MAX(status_code)
         FROM llm_usage_logs", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
    ).unwrap();
    assert_eq!(
        (usage.0, usage.1, usage.2, usage.4, usage.5),
        (1, 10, 5, root_request, 200)
    );
    assert!((usage.3 - (10.0 * 2.0 + 5.0 * 4.0) / 1_000_000.0).abs() < 1e-12);

    // A branch that could serve either feature separately cannot serve both.
    let multimodal = json!({
        "model":"demo",
        "messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/image.png"}}]}],
        "tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}]
    });
    let response = app
        .clone()
        .oneshot(request(CHAT, multimodal.to_string(), true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let trace = trace_id(&response);
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(traced_request(&conn, &trace).await.0, 200);
    assert_eq!(sends(&conn, &trace), 1);

    let response = app
        .oneshot(request(CHAT, PAYLOAD.replace("demo", "budget-root"), true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let trace = trace_id(&response);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("exhausted its upstream send budget"));
    assert_eq!(traced_request(&conn, &trace).await.0, 503);
    assert_eq!(sends(&conn, &trace), 4);
    upstream.abort();
}

#[test]
fn nested_combo_validation_rejects_invalid_graphs() {
    let parse = |extra: &str| {
        GatewayConfig::parse(&format!(
            r#"
[gateways.chat]
kind = "llm"
[gateways.chat.providers.fixture]
format = "openai"
base_url = "https://example.invalid"
[[gateways.chat.combos]]
id = "a"
targets = [{{ combo = "b" }}]
{extra}
"#
        ))
    };
    for (extra, expected) in [
        ("", "unknown or disabled combo 'b'"),
        (
            r#"nested_timeout_seconds = 0
[[gateways.chat.combos]]
id = "b"
targets = [{ provider = "fixture", model = "model" }]
"#,
            "nested_timeout_seconds",
        ),
        (
            r#"nested_max_sends = 0
[[gateways.chat.combos]]
id = "b"
targets = [{ provider = "fixture", model = "model" }]
"#,
            "nested_max_sends",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
enabled = false
"#,
            "unknown or disabled combo 'b'",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
targets = [{ combo = "a" }]
"#,
            "cycle",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
targets = [{ combo = "c" }]
[[gateways.chat.combos]]
id = "c"
targets = [{ combo = "d" }]
[[gateways.chat.combos]]
id = "d"
targets = [{ provider = "fixture", model = "model" }]
"#,
            "maximum depth of 3",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
targets = [{ combo = "a", provider = "fixture", model = "model" }]
"#,
            "exactly one combo or provider/model",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
strategy = "auto"
"#,
            "ordinary chat combo",
        ),
        (
            r#"[[gateways.chat.combos]]
id = "b"
strategy = "split"
"#,
            "ordinary chat combo",
        ),
    ] {
        let error = parse(extra).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[tokio::test]
async fn decision_rerank_trace_keeps_the_rerank_request_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = Router::new().route(
        "/accounts/:account/ai/run/@cf/cloudflare/:model",
        post(|Json(_body): Json<Value>| async move {
            Json(json!({
                "result": {
                    "answers": { "relevant": { "type": "noul", "noul": 0.7, "confidence": 0.7 } },
                    "usage": { "input_tokens": 10, "output_tokens": 0 }
                },
                "success": true, "errors": [], "messages": []
            }))
        }),
    );
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("trace.sqlite");
    let cfg = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = {:?}
[ui]
enabled = true
[master_access_token]
enabled = true
tokens = ["Bearer local-test"]
[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true
[gateways.decision.providers.cf]
format = "cloudflare_clef"
base_url = "http://{address}"
account_id = "acct"
api_key = "cf-secret"
[[gateways.decision.combos]]
id = "clef"
targets = [{{ provider = "cf", model = "clef-flash" }}]
[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
default = true
[gateways.rerank.providers.decision]
format = "decision"
decision_gateway = "decision"
[gateways.rerank.providers.decision.decision_rerank]
isolation = "per_document"
concurrency = 2
[[gateways.rerank.combos]]
id = "dec-rerank"
targets = [{{ provider = "decision", model = "clef" }}]
"#,
        db_path.to_str().unwrap()
    ))
    .unwrap();
    let (shutdown, _) = watch::channel(false);
    let app = LiveGateway::new("trace-test.toml".into(), cfg, None, shutdown)
        .unwrap()
        .outer_router();
    let conn = Connection::open(db_path).unwrap();

    let body = json!({"model": "dec-rerank", "query": "q", "documents": ["a", "b", "c"]});
    let response = app
        .oneshot(request("/rerank/v1/rerank", body.to_string(), true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let id = trace_id(&response);
    let request_id = response.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(traced_request(&conn, &id).await.0, 200);
    let traced_id: String = conn
        .query_row(
            "SELECT request_id FROM request_traces WHERE trace_id = ?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    // The rerank request owns the trace; its sub-calls appear as `_dN` steps.
    assert_eq!(traced_id, request_id);
    assert!(!traced_id.ends_with("_d0"));
    assert_eq!(sends(&conn, &id), 3);
    upstream.abort();
}
