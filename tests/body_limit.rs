//! `server.max_body_mb` limits request bodies on every endpoint that buffers them.

use axum::body::{Body, Bytes};
use axum::extract::DefaultBodyLimit;
use axum::http::{header, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use open_gateway::server::LiveGateway;
use open_gateway::GatewayConfig;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

const MB: usize = 1024 * 1024;

async fn spawn_mock() -> String {
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|_: Bytes| async {
                Json(json!({"id":"chat-mock","choices":[{"index":0,
                    "message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
            }),
        )
        .fallback(|_: Bytes| async {
            Json(
                json!({"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},
                "finishReason":"STOP"}]}),
            )
        })
        .layer(DefaultBodyLimit::disable());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/v1")
}

/// Gateway with `server_toml` in `[server]`. `grouped` mounts the routes through `[gateways]`.
async fn gateway(dir: &tempfile::TempDir, server_toml: &str, grouped: bool) -> Router {
    let host = spawn_mock().await;
    let db = dir.path().join("limit.db");
    let db = db.display();
    let (section, models, llm) = if grouped {
        (
            "gateways.chat",
            "combos",
            format!("[llm]\ndb_path = \"{db}\"\n[gateways.chat]\nkind = \"llm\"\npath = \"/v1\"\ndefault = true"),
        )
    } else {
        (
            "llm",
            "models",
            format!("[llm]\ndb_path = \"{db}\"\nenabled = true\npath_prefix = \"/v1\""),
        )
    };
    let config = GatewayConfig::parse(&format!(
        r#"
[server]
{server_toml}
[master_access_token]
enabled = true
tokens = ["Bearer master"]
{llm}
[{section}.providers.mock]
format = "openai"
base_url = "{host}"
api_key = "sk-mock"
[[{section}.{models}]]
id = "test"
[[{section}.{models}.targets]]
provider = "mock"
model = "mock-model"
[{section}.providers.gemini]
format = "gemini"
base_url = "{host}"
api_key = "sk-mock"
[[{section}.{models}]]
id = "gem"
[[{section}.{models}.targets]]
provider = "gemini"
model = "gemini-mock"
"#
    ))
    .unwrap();
    let (tx, _) = watch::channel(false);
    LiveGateway::new("body-limit.toml".into(), config, None, tx)
        .unwrap()
        .outer_router()
}

async fn send(app: &Router, path: &str, size: usize) -> StatusCode {
    let text = "a".repeat(size);
    let body: Value = match path {
        p if p.ends_with("/responses") => json!({"model":"test","input":text,"store":false}),
        p if p.contains(":generateContent") => json!({"contents":[{"parts":[{"text":text}]}]}),
        _ => json!({"model":"test","max_tokens":8,"messages":[{"role":"user","content":text}]}),
    };
    app.clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer master")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

const PATHS: [&str; 4] = [
    "/v1/chat/completions",
    "/v1/messages",
    "/v1/responses",
    "/v1/models/gem:generateContent",
];

async fn assert_limit(app: &Router, size: usize, too_large: bool) {
    for path in PATHS {
        let status = send(app, path, size).await;
        let expected = if too_large {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::OK
        };
        assert_eq!(status, expected, "{path} with {size} bytes");
    }
}

#[tokio::test]
async fn default_limit_accepts_bodies_over_2_mb() {
    let dir = tempfile::tempdir().unwrap();
    let app = gateway(&dir, "", true).await;
    assert_limit(&app, 17 * MB, false).await;
    assert_limit(&app, 33 * MB, true).await;
}

#[tokio::test]
async fn configured_limit_applies_to_every_llm_endpoint() {
    for grouped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let app = gateway(&dir, "max_body_mb = 1", grouped).await;
        assert_limit(&app, MB / 2, false).await;
        assert_limit(&app, MB + 1, true).await;
    }
}

#[test]
fn limit_must_be_between_1_and_1024_mb() {
    for (value, ok) in [(0, false), (1, true), (1024, true), (1025, false)] {
        let config =
            GatewayConfig::parse(&format!("[server]\nmax_body_mb = {value}")).and_then(|c| {
                c.validate()?;
                Ok(c)
            });
        assert_eq!(config.is_ok(), ok, "max_body_mb = {value}");
    }
}
