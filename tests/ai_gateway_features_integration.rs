//! Integration tests for Multimodal Bridge, Batch Embeddings, Jev System One,
//! MCP Gateway (multi-key LB + tool aggregation), and Unified Task Pipelines.

use axum::{
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
    middleware,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    config::{
        ApiKeyStrategy, GatewayConfig, LlmConfig, LlmModelConfig, LlmModelTarget,
        LlmProviderConfig, LlmRoutingStrategy, McpGatewayConfig,
        McpServerConfig, ProviderApiKeyConfig, ProviderFormat, TaskAdapter, TaskGatewayConfig,
        TaskOutputMode, TaskPipelineConfig, TaskTargetConfig, TaskType,
    },
    handlers::master_access_token_guard,
    health::HealthChecker,
    llm::{add_llm_routes, LlmRouter},
    mcp::{add_mcp_routes, McpGateway},
    metrics::GatewayMetrics,
    proxy::ProxyService,
    storage::Storage,
    tasks::{add_task_routes, TaskGateway},
    ui::add_ui_routes,
    AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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

fn build_gateway_router(cfg: GatewayConfig) -> Router {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let health = Arc::new(HealthChecker::new());
    let llm = Arc::new(LlmRouter::new(
        cfg.llm.clone(),
        HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), HashMap::new()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        cfg.llm.clone(),
        HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        std::time::Duration::from_secs(10),
    ));

    let state = AppState {
        proxy,
        metrics,
        health,
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "test.toml".into(),
        reload_tx,
        storage,
        llm,
        mcp,
        tasks,
        live: None,
    };

    let mut app = Router::new();
    app = add_llm_routes(app, &cfg);
    app = add_mcp_routes(app, &cfg);
    app = add_task_routes(app, &cfg);
    app = add_ui_routes(app, &cfg);
    app.layer(middleware::from_fn_with_state(
        state.clone(),
        master_access_token_guard,
    ))
    .with_state(state)
}

fn base_provider(format: ProviderFormat, base_url: String) -> LlmProviderConfig {
    LlmProviderConfig {
        format,
        base_url,
        api_key: Some("sk-test".into()),
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        headers: HashMap::new(),
        timeout_seconds: Some(10),
        description: None,
        enabled: true,
    }
}

#[tokio::test]
async fn test_multimodal_vision_and_audio_fallback_bridge() {
    let captured_primary: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let cap_clone = captured_primary.clone();

    // Text-only primary reasoning model (should NOT receive raw image_url or input_audio)
    let text_primary_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let cap = cap_clone.clone();
            async move {
                *cap.lock().unwrap() = Some(body.clone());
                let full_text = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["content"].to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                Json(json!({
                    "id": "chatcmpl-primary",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": format!("Final Answer using context => {}", full_text)
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 30, "completion_tokens": 12, "total_tokens": 42}
                }))
            }
        }),
    ))
    .await;

    // Gemini multimodal helper handles BOTH image inlineData and audio inlineData
    let helper_calls = Arc::new(AtomicUsize::new(0));
    let hc = helper_calls.clone();
    let gemini_helper_url = spawn_mock_server(Router::new().route(
        "/v1beta/models/gemini-2.5-flash:generateContent",
        post(move |Json(body): Json<Value>| {
            let hc = hc.clone();
            async move {
                hc.fetch_add(1, Ordering::SeqCst);
                let parts = body["contents"][0]["parts"].as_array().unwrap();
                let has_inline_img = parts.iter().any(|p| {
                    p["inlineData"]["mimeType"]
                        .as_str()
                        .map(|m| m.starts_with("image/"))
                        .unwrap_or(false)
                });
                let has_inline_aud = parts.iter().any(|p| {
                    p["inlineData"]["mimeType"]
                        .as_str()
                        .map(|m| m.starts_with("audio/"))
                        .unwrap_or(false)
                });
                let txt = if has_inline_img {
                    "IMAGE_DESC: Red invoice stamp $500"
                } else if has_inline_aud {
                    "AUDIO_TRANSCRIPT: Approve invoice 500"
                } else {
                    "UNKNOWN"
                };
                Json(json!({
                    "candidates": [{
                        "content": {"role": "model", "parts": [{"text": txt}]},
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 4, "totalTokenCount": 9}
                }))
            }
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "deepseek_mock".into(),
        base_provider(ProviderFormat::Openai, format!("{}/v1", text_primary_url)),
    );
    providers.insert(
        "gemini_mock".into(),
        base_provider(ProviderFormat::Gemini, gemini_helper_url),
    );

    let cfg = GatewayConfig {
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "smart-text-with-bridge".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    provider: "deepseek_mock".into(),
                    model: "deepseek-reasoner".into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.5,
                    output_cost_per_million: 2.0,
                    supports_vision: false,
                    supports_audio: false,
                    enabled: true,
                }],
                vision_fallback_model: Some("gemini_mock/gemini-2.5-flash".into()),
                audio_fallback_model: Some("gemini_mock/gemini-2.5-flash".into()),
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: None,
                max_retries: None,
                description: None,
                enabled: true,
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let app = build_gateway_router(cfg);
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-text-with-bridge",
                        "messages": [{
                            "role": "user",
                            "content": [
                                {"type": "text", "text": "Summarize media"},
                                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw=="}},
                                {"type": "input_audio", "input_audio": {"data": "UklGRg==", "format": "wav"}}
                            ]
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let bridge_hdr = resp
        .headers()
        .get("x-open-gateway-modality-bridge")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(bridge_hdr.contains("vision=gemini_mock/gemini-2.5-flash"));
    assert!(bridge_hdr.contains("audio=gemini_mock/gemini-2.5-flash"));
    assert_eq!(helper_calls.load(Ordering::SeqCst), 2);

    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let reply = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(reply.contains("Red invoice stamp $500"));
    assert!(reply.contains("Approve invoice 500"));

    // Verify primary model NEVER received raw binary parts
    let prim = captured_primary.lock().unwrap().clone().unwrap();
    let prim_str = prim.to_string();
    assert!(!prim_str.contains("image_url"));
    assert!(!prim_str.contains("input_audio"));
}

#[tokio::test]
async fn test_batch_embeddings_openai_and_gemini_with_base64() {
    let gemini_url = spawn_mock_server(Router::new().route(
        "/v1beta/models/gemini-embedding-001:batchEmbedContents",
        post(|Json(body): Json<Value>| async move {
            let reqs = body["requests"].as_array().unwrap();
            assert_eq!(reqs.len(), 2);
            assert_eq!(reqs[0]["outputDimensionality"], 3);
            Json(json!({
                "embeddings": [
                    { "values": [1.0, 0.0, 0.5] },
                    { "values": [0.0, 1.0, 0.25] }
                ]
            }))
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "gem".into(),
        base_provider(ProviderFormat::Gemini, gemini_url),
    );

    let cfg = GatewayConfig {
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "embed-combo".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    provider: "gem".into(),
                    model: "gemini-embedding-001".into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_vision: false,
                    supports_audio: false,
                    enabled: true,
                }],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: None,
                max_retries: None,
                description: None,
                enabled: true,
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let app = build_gateway_router(cfg);
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/embeddings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "embed-combo",
                        "input": ["first doc", "second doc"],
                        "dimensions": 3,
                        "encoding_format": "base64"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let json_resp: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let data = json_resp["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert!(data[0]["embedding"].as_str().is_some());
    assert!(data[1]["embedding"].as_str().is_some());
}

#[tokio::test]
async fn test_jev_native_and_llm_fallback_emulation() {
    let fail_jev = Arc::new(AtomicBool::new(false));
    let fj = fail_jev.clone();

    let jev_url = spawn_mock_server(Router::new().route(
        "/v1/systemone",
        post(move |Json(_body): Json<Value>| {
            let should_fail = fj.load(Ordering::SeqCst);
            async move {
                if should_fail {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error": "jev overloaded"})),
                    )
                        .into_response();
                }
                Json(json!({
                    "model": "jev-latest",
                    "answers": {
                        "topic": { "type": "choice", "choice": "billing", "confidence": 0.96 },
                        "urgent": { "type": "noul", "noul": 0.91 }
                    },
                    "usage": { "input_tokens": 40, "output_tokens": 10 }
                }))
                .into_response()
            }
        }),
    ))
    .await;

    let oa_fallback_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-jev-emu",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"topic\":{\"type\":\"choice\",\"choice\":\"billing\",\"confidence\":0.88},\"urgent\":{\"type\":\"noul\",\"noul\":0.85}}"
                    },
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 80, "completion_tokens": 25, "total_tokens": 105}
            }))
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert("typesafe".into(), base_provider(ProviderFormat::Jev, jev_url));
    providers.insert(
        "oa".into(),
        base_provider(ProviderFormat::Openai, format!("{}/v1", oa_fallback_url)),
    );

    let cfg = GatewayConfig {
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "jev-router".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![
                    LlmModelTarget {
                        provider: "typesafe".into(),
                        model: "jev-latest".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.1,
                        output_cost_per_million: 0.2,
                        supports_vision: false,
                        supports_audio: false,
                        enabled: true,
                    },
                    LlmModelTarget {
                        provider: "oa".into(),
                        model: "gpt-4o-mini".into(),
                        priority: 2,
                        weight: 1,
                        input_cost_per_million: 0.15,
                        output_cost_per_million: 0.6,
                        supports_vision: true,
                        supports_audio: false,
                        enabled: true,
                    },
                ],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: Some(60),
                max_retries: Some(2),
                description: None,
                enabled: true,
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let app = build_gateway_router(cfg);
    let payload = json!({
        "model": "jev-router",
        "state": { "msg": "Charged twice!" },
        "questions": {
            "topic": { "type": "choice", "criteria": { "billing": "Payments", "tech": "Bug" } },
            "urgent": { "type": "noul" }
        }
    });

    // 1. Native TypeSafe Jev call succeeds on Tier 1
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/jev/decide")
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get("x-open-gateway-provider").unwrap(), "typesafe");
    let j1: Value =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(j1["answers"]["topic"]["choice"], "billing");

    // 2. When Jev returns 503, automatically falls back & emulates structured JSON on OpenAI Tier 2!
    fail_jev.store(true, Ordering::SeqCst);
    let r2 = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/systemone")
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers().get("x-open-gateway-provider").unwrap(), "oa");
    let j2: Value =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(j2["emulated"], true);
    assert_eq!(j2["answers"]["topic"]["choice"], "billing");
    assert_eq!(j2["answers"]["urgent"]["noul"], 0.85);
}

#[tokio::test]
async fn test_mcp_gateway_multi_key_lb_and_tool_aggregation() {
    let fail_key1 = Arc::new(AtomicBool::new(true));
    let fk1 = fail_key1.clone();

    // Upstream MCP Server A (JSON-RPC HTTP, two keys; key-1 hits 429 and fails over to key-2)
    let srv_a_url = spawn_mock_server(Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let fk = fk1.load(Ordering::SeqCst);
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer mcp-key-1" && fk {
                    return (StatusCode::TOO_MANY_REQUESTS, "rate limit").into_response();
                }
                let method = body["method"].as_str().unwrap_or("");
                let id = body["id"].clone();
                if method == "tools/list" {
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                { "name": "search_code", "description": "Search code", "inputSchema": {"type":"object"} },
                                { "name": "delete_repo", "description": "Danger", "inputSchema": {"type":"object"} }
                            ]
                        }
                    }))
                    .into_response()
                } else {
                    let tool = body["params"]["name"].as_str().unwrap_or("");
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("called {} with {}", tool, auth) }]
                        }
                    }))
                    .into_response()
                }
            }
        }),
    ))
    .await;

    // Upstream MCP Server B returning SSE text/event-stream
    let srv_b_url = spawn_mock_server(Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let method = body["method"].as_str().unwrap_or("");
            let id = body["id"].clone();
            let payload = if method == "tools/list" {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            { "name": "query_db", "description": "Query DB", "inputSchema": {"type":"object"} }
                        ]
                    }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": "db ok" }] }
                })
            };
            let sse = format!("event: message\ndata: {}\n\n", payload);
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from(sse))
                .unwrap()
        }),
    ))
    .await;

    let mut servers = HashMap::new();
    servers.insert(
        "github".into(),
        McpServerConfig {
            url: format!("{}/mcp", srv_a_url),
            auth_header: "Authorization".into(),
            auth_prefix: "Bearer ".into(),
            api_key: None,
            api_keys: vec![
                ProviderApiKeyConfig {
                    label: Some("gh-1".into()),
                    key: "mcp-key-1".into(),
                    weight: 1,
                    enabled: true,
                },
                ProviderApiKeyConfig {
                    label: Some("gh-2".into()),
                    key: "mcp-key-2".into(),
                    weight: 1,
                    enabled: true,
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            headers: HashMap::new(),
            tool_prefix: Some("gh".into()),
            allowed_tools: vec![],
            denied_tools: vec!["delete_*".into()],
            timeout_seconds: Some(5),
            description: None,
            enabled: true,
        },
    );
    servers.insert(
        "pg".into(),
        McpServerConfig {
            url: format!("{}/mcp", srv_b_url),
            auth_header: "Authorization".into(),
            auth_prefix: "Bearer ".into(),
            api_key: Some("pg-secret".into()),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            headers: HashMap::new(),
            tool_prefix: None,
            allowed_tools: vec![],
            denied_tools: vec![],
            timeout_seconds: Some(5),
            description: None,
            enabled: true,
        },
    );

    let cfg = GatewayConfig {
        mcp: McpGatewayConfig {
            enabled: true,
            path: "/mcp".into(),
            servers,
            ..Default::default()
        },
        ..Default::default()
    };

    let app = build_gateway_router(cfg);

    // 1. Unified tools/list aggregates tools from both servers, filters denied `delete_repo`, namespaces prefixes
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let tool_names: Vec<&str> = list_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tool_names.contains(&"gh__search_code"));
    assert!(tool_names.contains(&"pg__query_db"));
    assert!(!tool_names.iter().any(|n| n.contains("delete_repo")));

    // 2. Call `gh__search_code`: fails over from gh-1 (429) to gh-2 automatically
    let call_a = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc":"2.0",
                        "id":2,
                        "method":"tools/call",
                        "params":{"name":"gh__search_code","arguments":{"q":"router"}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(call_a.status(), StatusCode::OK);
    assert_eq!(call_a.headers().get("x-open-gateway-mcp-server").unwrap(), "github");
    assert_eq!(
        call_a.headers().get("x-open-gateway-mcp-key-label").unwrap(),
        "gh-2"
    );
    let ca_json: Value =
        serde_json::from_slice(&call_a.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        ca_json["result"]["content"][0]["text"],
        "called search_code with Bearer mcp-key-2"
    );

    // 3. Call `pg__query_db` routed to SSE MCP server B
    let call_b = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc":"2.0",
                        "id":3,
                        "method":"tools/call",
                        "params":{"name":"pg__query_db","arguments":{}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(call_b.status(), StatusCode::OK);
    let cb_json: Value =
        serde_json::from_slice(&call_b.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(cb_json["result"]["content"][0]["text"], "db ok");
}

#[tokio::test]
async fn test_task_gateway_text_to_audio_provider_switching_and_custom_template() {
    // Tier 1 OpenAI TTS mock fails with 503 so it automatically switches to Tier 2 ElevenLabs TTS
    let oa_tts_url = spawn_mock_server(Router::new().route(
        "/v1/audio/speech",
        post(|| async { (StatusCode::SERVICE_UNAVAILABLE, "tts busy") }),
    ))
    .await;

    // Tier 2 ElevenLabs TTS mock checks mapped voice ID in URL path & returns audio bytes
    let el_tts_url = spawn_mock_server(Router::new().route(
        "/v1/text-to-speech/voice_vi_narrator",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["text"], "Xin chao Open Gateway");
            assert_eq!(body["model_id"], "eleven_multilingual_v2");
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "audio/mpeg")
                .body(Body::from(b"ID3_FAKE_MP3_BYTES".to_vec()))
                .unwrap()
        }),
    ))
    .await;

    // Custom Template mock expecting mapped parameter & custom response structure
    let custom_url = spawn_mock_server(Router::new().route(
        "/custom/transform",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["payload_text"], "Hello template");
            assert_eq!(body["tone_code"], "PRO_FORMAL");
            Json(json!({
                "meta": { "id": "t-1" },
                "data": [{ "translated": "HELLO TEMPLATE!" }]
            }))
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "oa".into(),
        base_provider(ProviderFormat::Openai, format!("{}/v1", oa_tts_url)),
    );

    let mut voice_map = HashMap::new();
    voice_map.insert("narrator".into(), "voice_vi_narrator".into());
    let mut param_map_el = HashMap::new();
    param_map_el.insert("voice".into(), voice_map);

    let mut style_map = HashMap::new();
    style_map.insert("formal".into(), "PRO_FORMAL".into());
    let mut custom_param_map = HashMap::new();
    custom_param_map.insert("style".into(), style_map);

    let mut resp_map = HashMap::new();
    resp_map.insert("output_text".into(), "data.0.translated".into());

    let cfg = GatewayConfig {
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            ..Default::default()
        },
        tasks: TaskGatewayConfig {
        enabled: true,
        path_prefix: "/v1/tasks".into(),
        pipelines: vec![
            TaskPipelineConfig {
                id: "tts".into(),
                task_type: TaskType::TextToAudio,
                description: Some("Canonical Text -> Audio".into()),
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                targets: vec![
                    TaskTargetConfig {
                        provider: Some("oa".into()),
                        url: None,
                        api_key: None,
                        api_keys: vec![],
                        key_strategy: ApiKeyStrategy::RoundRobin,
                        api_key_pool: None,
                        auth_header: None,
                        auth_prefix: None,
                        adapter: TaskAdapter::OpenaiTts,
                        model: "gpt-4o-mini-tts".into(),
                        priority: 1,
                        weight: 1,
                        method: None,
                        endpoint_path: None,
                        headers: HashMap::new(),
                        static_params: HashMap::new(),
                        param_value_map: HashMap::new(),
                        request_template: None,
                        response_map: HashMap::new(),
                        output_mode: TaskOutputMode::Auto,
                        timeout_seconds: Some(5),
                        enabled: true,
                    },
                    TaskTargetConfig {
                        provider: None,
                        url: Some(el_tts_url),
                        api_key: Some("el-key".into()),
                        api_keys: vec![],
                        key_strategy: ApiKeyStrategy::RoundRobin,
                        api_key_pool: None,
                        auth_header: None,
                        auth_prefix: None,
                        adapter: TaskAdapter::ElevenlabsTts,
                        model: "eleven_multilingual_v2".into(),
                        priority: 2,
                        weight: 1,
                        method: None,
                        endpoint_path: None,
                        headers: HashMap::new(),
                        static_params: HashMap::new(),
                        param_value_map: param_map_el,
                        request_template: None,
                        response_map: HashMap::new(),
                        output_mode: TaskOutputMode::Auto,
                        timeout_seconds: Some(5),
                        enabled: true,
                    },
                ],
                cooldown_seconds: Some(60),
                max_retries: Some(2),
                enabled: true,
            },
            TaskPipelineConfig {
                id: "rewrite".into(),
                task_type: TaskType::Custom,
                description: None,
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                targets: vec![TaskTargetConfig {
                    provider: None,
                    url: Some(custom_url),
                    api_key: Some("custom-k".into()),
                    api_keys: vec![],
                    key_strategy: ApiKeyStrategy::RoundRobin,
                    api_key_pool: None,
                    auth_header: None,
                    auth_prefix: None,
                    adapter: TaskAdapter::Template,
                    model: "m1".into(),
                    priority: 1,
                    weight: 1,
                    method: Some("POST".into()),
                    endpoint_path: Some("/custom/transform".into()),
                    headers: HashMap::new(),
                    static_params: HashMap::new(),
                    param_value_map: custom_param_map,
                    request_template: Some(json!({
                        "payload_text": "{{input.text}}",
                        "tone_code": "{{map:style|DEFAULT}}"
                    })),
                    response_map: resp_map,
                    output_mode: TaskOutputMode::Json,
                    timeout_seconds: Some(5),
                    enabled: true,
                }],
                cooldown_seconds: None,
                max_retries: None,
                enabled: true,
            },
        ],
        ..Default::default()
    },
    ..Default::default()
    };

    let app = build_gateway_router(cfg);

    // 1. Canonical TTS call: client sends one stable format -> Tier 1 fails -> Tier 2 ElevenLabs returns mapped audio!
    let tts_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/tts")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "text": "Xin chao Open Gateway",
                        "voice": "narrator",
                        "format": "mp3"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tts_resp.status(), StatusCode::OK);
    assert_eq!(tts_resp.headers().get("x-open-gateway-task-id").unwrap(), "tts");
    assert_eq!(tts_resp.headers().get("x-open-gateway-fallbacks").unwrap(), "1");
    let tts_json: Value =
        serde_json::from_slice(&tts_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(tts_json["audio_base64"].as_str().is_some());
    assert_eq!(tts_json["byte_length"], 18);

    // 2. OpenAI-compatible shorthand `/v1/audio/speech` returns raw audio bytes
    let raw_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/audio/speech")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "tts",
                        "input": "Xin chao Open Gateway",
                        "voice": "narrator"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(raw_resp.status(), StatusCode::OK);
    let raw_bytes = raw_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(raw_bytes.as_ref(), b"ID3_FAKE_MP3_BYTES");

    // 3. Custom declarative template task with `param_value_map` & `response_map`
    let cust_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/rewrite")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "text": "Hello template", "style": "formal" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cust_resp.status(), StatusCode::OK);
    let cust_json: Value =
        serde_json::from_slice(&cust_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(cust_json["output_text"], "HELLO TEMPLATE!");
}

#[tokio::test]
async fn test_mcp_inspect_direct_call_and_tool_toggle_visibility() {
    let srv_url = spawn_mock_server(Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let method = body["method"].as_str().unwrap_or("");
            let id = body["id"].clone();
            match method {
                "initialize" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {}, "resources": {} },
                        "serverInfo": { "name": "mock-mcp-srv", "version": "1.2.3" }
                    }
                }))
                .into_response(),
                "tools/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            { "name": "read_doc", "description": "Read", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}} },
                            { "name": "drop_doc", "description": "Drop", "inputSchema": {"type": "object"} }
                        ]
                    }
                }))
                .into_response(),
                "resources/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "resources": [{ "uri": "doc://1", "name": "Doc 1" }] }
                }))
                .into_response(),
                "prompts/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "prompts": [] }
                }))
                .into_response(),
                "tools/call" => {
                    let tname = body["params"]["name"].as_str().unwrap_or("");
                    let arg = body["params"]["arguments"]["id"].as_str().unwrap_or("none");
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": format!("ok:{}:{}", tname, arg) }] }
                    }))
                    .into_response()
                }
                _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
            }
        }),
    ))
    .await;

    let mut servers = HashMap::new();
    servers.insert(
        "docs".into(),
        McpServerConfig {
            url: format!("{}/mcp", srv_url),
            auth_header: "Authorization".into(),
            auth_prefix: "Bearer ".into(),
            api_key: Some("k-docs".into()),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            headers: HashMap::new(),
            tool_prefix: Some("docs".into()),
            allowed_tools: vec![],
            denied_tools: vec!["drop_doc".into()],
            timeout_seconds: Some(5),
            description: None,
            enabled: true,
        },
    );

    let mut cfg = GatewayConfig::default();
    cfg.ui.enabled = true;
    cfg.ui.path = "/_gateway".into();
    cfg.mcp = McpGatewayConfig {
        enabled: true,
        path: "/mcp".into(),
        servers,
        ..Default::default()
    };

    let app = build_gateway_router(cfg);

    // 1. Inspect saved server -> handshake + all tools (including disabled drop_doc with enabled=false)
    let insp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/mcp/servers/inspect")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "server": "docs" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(insp_resp.status(), StatusCode::OK);
    let insp: Value =
        serde_json::from_slice(&insp_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(insp["ok"], true);
    assert_eq!(insp["server_info"]["name"], "mock-mcp-srv");
    assert_eq!(insp["resources_count"], 1);
    assert_eq!(insp["enabled_tools_count"], 1);
    let tools = insp["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["original_name"], "read_doc");
    assert_eq!(tools[0]["enabled"], true);
    assert_eq!(tools[1]["original_name"], "drop_doc");
    assert_eq!(tools[1]["enabled"], false);

    // 2. Dashboard `/_gateway/api/mcp/tools` returns BOTH enabled and disabled tools
    let dash_tools_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/mcp/tools")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let dash_tools: Value = serde_json::from_slice(
        &dash_tools_resp.into_body().collect().await.unwrap().to_bytes(),
    )
    .unwrap();
    assert_eq!(dash_tools["tools"].as_array().unwrap().len(), 2);

    // 3. MCP JSON-RPC `tools/list` on `/mcp` exposes ONLY enabled tools (`docs__read_doc`)
    let rpc_list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let rpc_list: Value = serde_json::from_slice(
        &rpc_list_resp.into_body().collect().await.unwrap().to_bytes(),
    )
    .unwrap();
    let rpc_names: Vec<&str> = rpc_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(rpc_names, vec!["docs__read_doc"]);

    // 4. Direct test invocation via server + original_tool (works for dashboard testing!)
    let direct_call_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/mcp/call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "server": "docs",
                        "original_tool": "read_doc",
                        "arguments": { "id": "42" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(direct_call_resp.status(), StatusCode::OK);
    let call_json: Value = serde_json::from_slice(
        &direct_call_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(call_json["ok"], true);
    assert_eq!(call_json["result"]["content"][0]["text"], "ok:read_doc:42");
}
