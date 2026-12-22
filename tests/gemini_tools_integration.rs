//! Mock Gemini integration tests covering:
//! 1. Multi-turn OpenAI -> Gemini 3.x tool calls, thoughtSignature caching & echo, schema normalization, tool_choice, and coalesced parallel tool results.
//! 2. Missing thoughtSignature fallback (`skip_thought_signature_validator`) for Gemini 3.x.
//! 3. Streaming OpenAI -> Gemini multi-chunk & parallel tool calls + turn-2 signature echo.
//! 4. Anthropic `/v1/messages` -> Gemini streaming + multi-turn tool_use/tool_result.
//! 5. Gemini 400 error body preservation with secret redaction (`AIza...`, `ya29.`, `key=...`) in response, SQLite usage log, and capture store.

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
    storage::{captures::CaptureFilter, Storage, UsageLogFilter},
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

fn build_gemini_test_app(
    base_url: String,
    upstream_model: &str,
    capture_enabled: bool,
) -> (Router, Arc<Storage>) {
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
        LlmRouter::new(
            cfg.llm.clone(),
            HashMap::new(),
            storage.clone(),
            metrics.clone(),
        )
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
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        Duration::from_secs(10),
    ));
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
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage.clone()),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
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
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes)
}

#[tokio::test]
async fn test_mock_gemini_non_streaming_multiturn_tools_coalesce_and_schema() {
    let recorded: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded.clone();

    let mock_app = Router::new().route(
        "/v1beta/models/:action",
        post(move |Path(action): Path<String>, Json(body): Json<Value>| {
            let recorded = recorded_clone.clone();
            async move {
                assert!(action.ends_with(":generateContent"));
                let mut guard = recorded.lock().unwrap();
                let turn = guard.len();
                guard.push(body);
                drop(guard);

                if turn == 0 {
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [
                                    {
                                        "functionCall": { "name": "read_file", "args": {"path": "Cargo.toml"} },
                                        "thoughtSignature": "sig_turn1_real"
                                    },
                                    {
                                        "functionCall": { "name": "stat_file", "args": {"path": "README.md"} }
                                    }
                                ]
                            },
                            "finishReason": "STOP"
                        }],
                        "usageMetadata": { "promptTokenCount": 15, "candidatesTokenCount": 9, "totalTokenCount": 24 }
                    }))
                } else {
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "text": "Both files inspected successfully." }]
                            },
                            "finishReason": "STOP"
                        }],
                        "usageMetadata": { "promptTokenCount": 30, "candidatesTokenCount": 6, "totalTokenCount": 36 }
                    }))
                }
            }
        }),
    );

    let mock_url = spawn_mock_server(mock_app).await;
    let (app, _storage) = build_gemini_test_app(mock_url, "gemini-3-flash-preview", false);

    let tools = json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a file",
                "parameters": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "read_file_schema",
                    "$defs": { "PathStr": { "type": "string" } },
                    "type": "object",
                    "properties": {
                        "path": { "$ref": "#/$defs/PathStr" },
                        "mode": { "const": "utf8" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "stat_file",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } }
            }
        }
    ]);

    // Turn 1
    let (status1, bytes1) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "messages": [{"role": "user", "content": "Inspect files"}],
            "tools": tools,
            "tool_choice": "required"
        }),
    )
    .await;
    assert_eq!(status1, StatusCode::OK);
    let oa1: Value = serde_json::from_slice(&bytes1).unwrap();
    assert_eq!(oa1["choices"][0]["finish_reason"], "tool_calls");
    let tcs = oa1["choices"][0]["message"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(tcs.len(), 2);
    let id0 = tcs[0]["id"].as_str().unwrap().to_string();
    let id1 = tcs[1]["id"].as_str().unwrap().to_string();
    assert!(id0.starts_with("call_"));
    assert_ne!(id0, id1);
    assert_eq!(
        tcs[0]["extra_content"]["google"]["thought_signature"],
        "sig_turn1_real"
    );

    // Verify Turn 1 Gemini payload: parametersJsonSchema normalized + toolConfig ANY
    {
        let guard = recorded.lock().unwrap();
        let req0 = &guard[0];
        let decl0 = &req0["tools"][0]["functionDeclarations"][0];
        assert!(decl0.get("parameters").is_none());
        let pjs = &decl0["parametersJsonSchema"];
        assert!(pjs.get("$schema").is_none());
        assert!(pjs.get("$defs").is_none());
        assert_eq!(pjs["properties"]["path"]["type"], "string");
        assert_eq!(pjs["properties"]["mode"]["enum"], json!(["utf8"]));
        assert_eq!(req0["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    }

    // Turn 2: strip extra_content intentionally so gateway must recover signature from SQLite!
    let mut assistant_msg = oa1["choices"][0]["message"].clone();
    assistant_msg["tool_calls"][0]
        .as_object_mut()
        .unwrap()
        .remove("extra_content");

    let (status2, bytes2) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "messages": [
                {"role": "user", "content": "Inspect files"},
                assistant_msg,
                {"role": "tool", "tool_call_id": id0, "content": "{\"content\":\"[package]\"}"},
                {"role": "tool", "tool_call_id": id1, "content": "{\"size\":42}"}
            ]
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    let oa2: Value = serde_json::from_slice(&bytes2).unwrap();
    assert_eq!(
        oa2["choices"][0]["message"]["content"],
        "Both files inspected successfully."
    );

    // Verify Turn 2 Gemini payload: signature echoed on part 0, omitted on part 1, 2 tool results coalesced
    let guard = recorded.lock().unwrap();
    let req1 = &guard[1];
    let model_parts = req1["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts[0]["thoughtSignature"], "sig_turn1_real");
    assert!(model_parts[1].get("thoughtSignature").is_none());
    assert_eq!(req1["contents"].as_array().unwrap().len(), 3);
    assert_eq!(req1["contents"][2]["role"], "user");
    let fn_resps = req1["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(fn_resps.len(), 2);
    assert_eq!(fn_resps[0]["functionResponse"]["name"], "read_file");
    assert_eq!(fn_resps[1]["functionResponse"]["name"], "stat_file");
}

#[tokio::test]
async fn test_mock_gemini3_missing_signature_uses_skip_validator_fallback() {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = captured.clone();

    let mock_app = Router::new().route(
        "/v1beta/models/:action",
        post(move |Json(body): Json<Value>| {
            let captured = captured_clone.clone();
            async move {
                *captured.lock().unwrap() = Some(body);
                Json(json!({
                    "candidates": [{
                        "content": { "role": "model", "parts": [{ "text": "Done" }] },
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2 }
                }))
            }
        }),
    );

    let mock_url = spawn_mock_server(mock_app).await;
    let (app, _storage) = build_gemini_test_app(mock_url, "gemini-3-pro-preview", false);

    let (status, _) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "messages": [
                {"role": "user", "content": "Run"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_from_other_provider",
                        "type": "function",
                        "function": {"name": "ping", "arguments": "{}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_from_other_provider", "content": "pong"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sent = captured.lock().unwrap().clone().unwrap();
    assert_eq!(
        sent["contents"][1]["parts"][0]["thoughtSignature"],
        "skip_thought_signature_validator"
    );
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

    // Turn 2: client sends streamed IDs without extra_content -> gateway attaches cached sig_sse_abc
    let (status2, bytes2) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "messages": [
                {"role": "user", "content": "Fetch and log"},
                {
                    "role": "assistant",
                    "content": "Thinking... ",
                    "tool_calls": [
                        {"id": call_id_0, "type": "function", "function": {"name": "fetch", "arguments": "{\"url\":\"https://a.test\"}"}},
                        {"id": call_id_1, "type": "function", "function": {"name": "log", "arguments": "{\"msg\":\"hi\"}"}}
                    ]
                },
                {"role": "tool", "tool_call_id": call_id_0, "content": "200 ok"},
                {"role": "tool", "tool_call_id": call_id_1, "content": "logged"}
            ]
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    let oa2: Value = serde_json::from_slice(&bytes2).unwrap();
    assert_eq!(oa2["choices"][0]["message"]["content"], "All done.");

    let guard = recorded.lock().unwrap();
    assert_eq!(
        guard[1]["contents"][1]["parts"][1]["thoughtSignature"],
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
            }],
            "tool_choice": { "type": "tool", "name": "read_file" }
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
            (
                v["index"].as_u64().unwrap(),
                v["content_block"]["type"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        starts,
        [(0, "text".to_string()), (1, "tool_use".to_string())]
    );

    // Extract generated tool_use id from Anthropic SSE
    let mut tool_use_id = None;
    for line in sse.lines() {
        if let Some(d) = line.strip_prefix("data: ") {
            if let Ok(v) = serde_json::from_str::<Value>(d) {
                if v.get("type").and_then(Value::as_str) == Some("content_block_start")
                    && v["content_block"]["type"] == "tool_use"
                {
                    tool_use_id = v["content_block"]["id"].as_str().map(str::to_string);
                }
            }
        }
    }
    let tool_use_id = tool_use_id.unwrap();
    assert!(tool_use_id.starts_with("call_"));

    // Turn 2 via Anthropic /v1/messages -> echoes cached thoughtSignature & functionResponse
    let (status2, bytes2) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "gem-tools",
            "max_tokens": 256,
            "messages": [
                {"role": "user", "content": "Read Cargo.toml"},
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": tool_use_id,
                        "name": "read_file",
                        "input": {"path": "Cargo.toml"}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": "[package]\nname = \"open-gateway\""
                    }]
                }
            ]
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    let ant2: Value = serde_json::from_slice(&bytes2).unwrap();
    assert_eq!(ant2["content"][0]["text"], "Read Cargo.toml ok.");

    let guard = recorded.lock().unwrap();
    assert_eq!(
        guard[0]["toolConfig"]["functionCallingConfig"]["mode"],
        "ANY"
    );
    assert_eq!(
        guard[0]["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
        json!(["read_file"])
    );
    assert_eq!(
        guard[1]["contents"][1]["parts"][0]["thoughtSignature"],
        "sig_ant_1"
    );
    assert_eq!(
        guard[1]["contents"][2]["parts"][0]["functionResponse"]["name"],
        "read_file"
    );
}

#[tokio::test]
async fn test_mock_gemini_error_body_preserved_with_secret_redaction() {
    let secret_key = "AIzaSyTestMockSecretKey0123456789abcdefghijk";
    let secret_oauth = "ya29.a0FakeOauthTokenSecretXYZ.12345";
    let secret_q = "super_query_secret_987";

    let mock_app = Router::new().route(
        "/v1beta/models/:action",
        post(move || {
            let body = json!({
                "error": {
                    "code": 400,
                    "status": "INVALID_ARGUMENT",
                    "message": format!(
                        "Unknown field parameters in schema for https://generativelanguage.googleapis.com/v1beta?key={}&alt=json (k={}, tok={})",
                        secret_q, secret_key, secret_oauth
                    )
                }
            });
            async move { (StatusCode::BAD_REQUEST, Json(body)) }
        }),
    );

    let mock_url = spawn_mock_server(mock_app).await;
    let (app, storage) = build_gemini_test_app(mock_url, "gemini-3-flash-preview", true);

    let (status, bytes) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gem-tools",
            "messages": [{"role": "user", "content": "Hi"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_resp = String::from_utf8(bytes).unwrap();
    assert!(err_resp.contains("INVALID_ARGUMENT"));
    assert!(err_resp.contains("Unknown field parameters in schema"));
    assert!(!err_resp.contains(secret_key));
    assert!(!err_resp.contains(secret_oauth));
    assert!(!err_resp.contains(secret_q));
    assert!(err_resp.contains("[REDACTED_API_KEY]"));
    assert!(err_resp.contains("[REDACTED_OAUTH_TOKEN]"));
    assert!(err_resp.contains("key=[REDACTED]"));

    // Usage log has sanitized diagnostic error
    let logs = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(logs.rows.len(), 1);
    let logged_err = logs.rows[0].error_message.as_deref().unwrap();
    assert!(logged_err.contains("INVALID_ARGUMENT"));
    assert!(!logged_err.contains(secret_key));
    assert!(!logged_err.contains(secret_oauth));
    assert!(!logged_err.contains(secret_q));

    // Wait briefly for async capture writer and check capture record has redacted attempt body
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let captures = storage.list_captures(&CaptureFilter::default()).unwrap();
    assert_eq!(captures.items.len(), 1);
    let detail = storage.get_capture(&captures.items[0].id).unwrap().unwrap();
    let att_resp = detail
        .parts
        .iter()
        .find(|p| p.kind == "attempt_response")
        .unwrap();
    assert!(att_resp.body.contains("INVALID_ARGUMENT"));
    assert!(!att_resp.body.contains(secret_key));
    assert!(!att_resp.body.contains(secret_oauth));
    assert!(!att_resp.body.contains(secret_q));
}
