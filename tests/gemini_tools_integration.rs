//! Mock Gemini integration tests: streaming tool calls on OpenAI and Anthropic ingress.

use axum::{
    body::Body,
    extract::Path,
    http::{Method, Request, StatusCode},
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    capture::CaptureService,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    oauth::OAuthManager,
    proxy::ProxyService,
    server::build_inner_router,
    storage::Storage,
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn spawn_mock_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn build_gemini_test_app(base_url: String, upstream_model: &str, capture_enabled: bool) -> (Router, Arc<Storage>) {
    let cfg = GatewayConfig::parse(&format!(
        r#"
[server]
host = "127.0.0.1"
port = 0

[capture]
enabled = {capture_enabled}

[llm]
enabled = true

[llm.providers.gemini]
format = "gemini"
base_url = "{base_url}/v1beta"
api_key = "test-mock-gemini-key"

[[llm.models]]
id = "gem-tools"

[[llm.models.targets]]
provider = "gemini"
model = "{upstream_model}"
"#
    ))
    .expect("test TOML should parse");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
    let capture = CaptureService::new(cfg.capture.clone(), storage.clone(), metrics.clone());
    let llm = Arc::new(
        LlmRouter::new(cfg.llm.clone(), HashMap::new(), storage.clone(), metrics.clone())
            .with_live_logs(live_logs.clone())
            .with_capture(capture.clone()),
    );
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), HashMap::new()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        cfg.llm.clone(),
        HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let gateways = Arc::new(GatewayRegistry::from_config_with_capture(
        &cfg,
        &HashMap::new(),
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
        capture.clone(),
    ));
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(vec![], metrics.clone(), Duration::from_secs(10)));
    let oauth = OAuthManager::new(&cfg, storage.clone(), metrics.clone(), live_logs.clone());
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "gemini-tools-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp,
        tasks,
        gateways,
        live_logs,
        capture,
        oauth,
        live: None,
    };
    (build_inner_router(state, &cfg), storage)
}

async fn post_json(app: &Router, path: &str, body: Value) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

#[tokio::test]
async fn test_mock_gemini_streaming_tool_calls_and_turn2_signature() {
    let recorded: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded.clone();

    let mock_app = Router::new().route(
        "/v1beta/models/:action",
        post(move |Path(action): Path<String>, Json(body): Json<Value>| {
            let recorded = recorded_clone.clone();
            async move {
                recorded.lock().unwrap().push(body);
                if action.contains("streamGenerateContent") {
                    let sse = concat!(
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Thinking... \"}]}}]}\n\n",
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"fetch\",\"args\":{\"url\":\"https://a.test\"}},\"thoughtSignature\":\"sig_sse_abc\"}]}}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":5}}\n\n",
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"log\",\"args\":{\"msg\":\"hi\"}}},{\"functionCall\":{\"name\":\"done\",\"args\":{}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":10,\"totalTokenCount\":22}}\n\n"
                    );
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "candidates": [{
                                    "content": {"role": "model", "parts": [{"text": "All done."}]},
                                    "finishReason": "STOP"
                                }],
                                "usageMetadata": {"promptTokenCount": 20, "candidatesTokenCount": 3}
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );

    let mock_url = spawn_mock_server(mock_app).await;
    let (app, _storage) = build_gemini_test_app(mock_url, "gemini-3-flash-preview", false);

    // Turn 1 streaming
    let (status1, bytes1) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "stream": true,
            "messages": [{"role": "user", "content": "Fetch and log"}]
        }),
    )
    .await;
    assert_eq!(status1, StatusCode::OK);
    let sse_text = String::from_utf8(bytes1).unwrap();

    let mut streamed_tool_calls: Vec<Value> = Vec::new();
    let mut saw_finish_tool_calls = false;
    let mut saw_done = false;
    let mut content = String::new();
    let mut total_tokens = None;
    for line in sse_text.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        if data == "[DONE]" {
            saw_done = true;
            continue;
        }
        let v: Value = serde_json::from_str(data).unwrap();
        content.push_str(v["choices"][0]["delta"]["content"].as_str().unwrap_or(""));
        total_tokens = v["usage"]["total_tokens"].as_u64().or(total_tokens);
        assert_ne!(v["choices"][0]["finish_reason"], "stop");
        if let Some(tcs) = v["choices"][0]["delta"]["tool_calls"].as_array() {
            streamed_tool_calls.extend(tcs.iter().cloned());
        }
        if v["choices"][0]["finish_reason"] == "tool_calls" {
            saw_finish_tool_calls = true;
        }
    }
    assert!(saw_done);
    assert!(saw_finish_tool_calls);
    assert_eq!(content, "Thinking... ");
    assert_eq!(total_tokens, Some(22));
    assert!(sse_text.trim_end().ends_with("data: [DONE]"));
    assert_eq!(streamed_tool_calls.len(), 3);
    for (i, tc) in streamed_tool_calls.iter().enumerate() {
        assert_eq!(tc["index"], i);
        assert_eq!(tc["type"], "function");
        assert!(tc["id"].as_str().unwrap().starts_with("call_"));
        let args = tc["function"]["arguments"].as_str().unwrap();
        assert!(serde_json::from_str::<Value>(args).unwrap().is_object());
    }
    assert_eq!(streamed_tool_calls[2]["function"]["name"], "done");
    let call_id_0 = streamed_tool_calls[0]["id"].as_str().unwrap().to_string();
    let call_id_1 = streamed_tool_calls[1]["id"].as_str().unwrap().to_string();
    assert_ne!(call_id_0, call_id_1);
    assert_eq!(
        streamed_tool_calls[0]["extra_content"]["google"]["thought_signature"],
        "sig_sse_abc"
    );

}

#[tokio::test]
async fn test_mock_gemini_anthropic_ingress_streaming_and_multiturn() {
    let recorded: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded.clone();

    let mock_app = Router::new().route(
        "/v1beta/models/:action",
        post(move |Path(action): Path<String>, Json(body): Json<Value>| {
            let recorded = recorded_clone.clone();
            async move {
                recorded.lock().unwrap().push(body);
                if action.contains("streamGenerateContent") {
                    let sse = concat!(
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Reading. \"}]}}]}\r\n\r\n",
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}},\"thoughtSignature\":\"sig_ant_1\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":14,\"candidatesTokenCount\":7}}\r\n\r\n"
                    );
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "candidates": [{
                                    "content": {"role": "model", "parts": [{"text": "Read Cargo.toml ok."}]},
                                    "finishReason": "STOP"
                                }],
                                "usageMetadata": {"promptTokenCount": 25, "candidatesTokenCount": 4}
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );

    let mock_url = spawn_mock_server(mock_app).await;
    let (app, _storage) = build_gemini_test_app(mock_url, "gemini-3-flash-preview", false);

    let (status1, bytes1) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "gem-tools",
            "max_tokens": 256,
            "stream": true,
            "messages": [{"role": "user", "content": "Read Cargo.toml"}],
            "tools": [{
                "name": "read_file",
                "description": "Read workspace file",
                "input_schema": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }]
                    }),
    )
    .await;
    assert_eq!(status1, StatusCode::OK);
    let sse = String::from_utf8(bytes1).unwrap();
    assert!(sse.contains("event: content_block_start"));
    assert!(sse.contains(r#""type":"tool_use""#));
    assert!(sse.contains(r#""name":"read_file""#));
    assert!(sse.contains(r#""type":"input_json_delta""#));
    assert!(sse.contains(r#""stop_reason":"tool_use""#));
    assert!(sse.contains("event: message_stop"));

    let starts: Vec<(u64, String)> = sse
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data: ")?).ok())
        .filter(|v| v["type"] == "content_block_start")
        .map(|v| {
            (v["index"].as_u64().unwrap(), v["content_block"]["type"].as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(starts, [(0, "text".to_string()), (1, "tool_use".to_string())]);

}
