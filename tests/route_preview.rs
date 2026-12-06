//! Routing preview: shared eligibility rules, active vs draft, and no side effects.
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    routing::post,
    Json, Router,
};
use open_gateway::{config::GatewayConfig, server::LiveGateway};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::{fs, path::Path};
use tokio::{net::TcpListener, sync::watch};
use tower::ServiceExt;

/// Upstream mock: `tool-model` fails with 503 (to create a cooldown), others succeed.
async fn upstream(hits: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if body["model"] == "tool-model" {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": {"message": "down"}})));
                }
                (StatusCode::OK, Json(json!({
                    "id": "chatcmpl-1", "object": "chat.completion", "model": body["model"],
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
                })))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/v1")
}

fn config(dir: &Path, base_url: &str) -> GatewayConfig {
    serde_json::from_value(json!({
        "admin": {"enabled": true, "path": "/control"},
        "ui": {"enabled": true},
        "llm": {
            "enabled": true,
            "db_path": dir.join("gw.db").to_str().unwrap(),
            "providers": {
                "alpha": {"base_url": base_url, "api_key": "a"},
                "beta": {"base_url": base_url, "api_key": "b"}
            },
            "models": [
                {"id": "combo", "max_retries": 1, "cooldown_seconds": 600, "targets": [
                    {"provider": "alpha", "model": "tool-model", "priority": 1},
                    {"provider": "beta", "model": "plain-model", "priority": 2, "supports_tools": false}
                ]},
                {"id": "plain-only", "targets": [
                    {"provider": "beta", "model": "plain-model", "supports_tools": false}
                ]}
            ]
        }
    }))
    .unwrap()
}

fn gateway(dir: &Path, config: &GatewayConfig) -> Router {
    let text = toml::to_string(config).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, &text).unwrap();
    LiveGateway::new(
        path.to_str().unwrap().into(),
        config.clone(),
        Some(text),
        watch::channel(false).0,
    )
    .unwrap()
    .outer_router()
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())),
    )
}

async fn usage_total(app: &Router) -> u64 {
    call(app, Method::GET, "/_gateway/api/llm/logs", None)
        .await
        .1["total"]
        .as_u64()
        .unwrap()
}

async fn health(app: &Router) -> Vec<(String, String, bool, u64, u64)> {
    let (_, body) = call(app, Method::GET, "/_gateway/api/llm/health", None).await;
    body.as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["provider"].as_str().unwrap().into(),
                t["target_model"].as_str().unwrap().into(),
                t["healthy"].as_bool().unwrap(),
                t["consecutive_failures"].as_u64().unwrap(),
                t["total_requests"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn tools_request() -> Value {
    json!({"model": "combo", "ingress": "openai", "tools": true})
}

fn target<'a>(preview: &'a Value, provider: &str) -> &'a Value {
    preview["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["provider"] == provider)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_preview_explains_targets_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let base = upstream(hits.clone()).await;
    let active = config(dir.path(), &base);
    let app = gateway(dir.path(), &active);

    // Shared rule on the real router: a tools request to a combo with no tool-capable
    // target is rejected before any upstream call.
    let (status, body) = call(&app, Method::POST, "/v1/chat/completions", Some(json!({
        "model": "plain-only", "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}}]
    }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.to_string().contains("tool calling"));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Real traffic: alpha fails (enters cooldown), beta serves the request.
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/chat/completions",
        Some(json!({
            "model": "combo", "messages": [{"role": "user", "content": "hi"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut usage_before = 0;
    for _ in 0..50 {
        usage_before = usage_total(&app).await;
        if usage_before > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(usage_before > 0);
    let hits_before = hits.load(Ordering::SeqCst);
    let health_before = health(&app).await;
    assert!(health_before
        .iter()
        .any(|(p, _, healthy, _, _)| p == "alpha" && !healthy));
    let (_, config_before) = call(&app, Method::GET, "/control", None).await;

    // 1. Tools request on the active config: alpha eligible, beta excluded with a reason.
    let (status, preview) = call(
        &app,
        Method::POST,
        "/control/route-preview",
        Some(json!({"source": "active", "request": tools_request()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["source"], "active");
    assert_eq!(preview["resolved_model"], "combo");
    let alpha = target(&preview, "alpha");
    assert_eq!(alpha["eligible"], true);
    assert_eq!(alpha["order"], 1);
    assert_eq!(alpha["cooling_down"], true);
    let beta = target(&preview, "beta");
    assert_eq!(beta["eligible"], false);
    assert_eq!(beta["order"], Value::Null);
    assert_eq!(beta["reasons"][0]["code"], "tools_unsupported");
    // Cooldown is runtime state; the result says so.
    assert!(preview["uncertainties"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["kind"] == "cooldown"));

    // 2. Same request on a draft that swaps the targets.
    let mut draft = json!(active);
    draft["llm"]["models"][0]["targets"] = json!([
        {"provider": "alpha", "model": "tool-model", "priority": 1, "enabled": false},
        {"provider": "beta", "model": "plain-model-v2", "priority": 1, "supports_tools": true}
    ]);
    let (status, drafted) = call(
        &app,
        Method::POST,
        "/control/route-preview",
        Some(json!({"source": "draft", "config": draft, "request": tools_request()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{drafted}");
    assert_eq!(drafted["source"], "draft");
    assert_eq!(
        target(&drafted, "alpha")["reasons"][0]["code"],
        "target_disabled"
    );
    let beta = target(&drafted, "beta");
    assert_eq!(
        (
            beta["eligible"].clone(),
            beta["order"].clone(),
            beta["model"].clone()
        ),
        (json!(true), json!(1), json!("plain-model-v2"))
    );

    // The running configuration is unchanged after both previews.
    let (_, again) = call(
        &app,
        Method::POST,
        "/control/route-preview",
        Some(json!({"source": "active", "request": tools_request()})),
    )
    .await;
    assert_eq!(again, preview);
    let (_, config_after) = call(&app, Method::GET, "/control", None).await;
    assert_eq!(config_after, config_before);

    // 3. No upstream calls, no usage rows, no cooldown changes.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(hits.load(Ordering::SeqCst), hits_before);
    assert_eq!(usage_total(&app).await, usage_before);
    assert_eq!(health(&app).await, health_before);

    // Random strategy is flagged as nondeterministic.
    let mut weighted = json!(active);
    weighted["llm"]["models"][0]["strategy"] = json!("weighted");
    weighted["llm"]["models"][0]["targets"][0]["model"] = json!("fresh-model");
    let (_, random) = call(
        &app,
        Method::POST,
        "/control/route-preview",
        Some(json!({
            "source": "draft", "config": weighted,
            "request": {"model": "combo", "ingress": "openai", "tools": false}
        })),
    )
    .await;
    assert_eq!(random["deterministic"], false);
    assert!(random["uncertainties"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["kind"] == "random"));

    // Bad input is rejected.
    let (status, _) = call(
        &app,
        Method::POST,
        "/control/route-preview",
        Some(json!({"source": "draft", "request": tools_request()})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
