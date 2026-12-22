//! Integration tests for Multimodal Bridge, Batch Embeddings, Jev System One,
//! MCP Gateway (multi-key LB + tool aggregation), and Unified Task Pipelines.

use axum::{
    body::{Body, Bytes},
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
        LlmProviderConfig, LlmRoutingStrategy, McpGatewayConfig, McpServerConfig,
        ProviderApiKeyConfig, ProviderFormat, TaskAdapter, TaskGatewayConfig, TaskOutputMode,
        TaskPipelineConfig, TaskTargetConfig, TaskType, UpstreamKeyLimits,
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
    let gateways = Arc::new(open_gateway::gateways::GatewayRegistry::from_config(
        &cfg,
        &HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        std::time::Duration::from_secs(10),
    ));

    let capture = open_gateway::capture::CaptureService::new(
        cfg.capture.clone(),
        storage.clone(),
        metrics.clone(),
    );
    let live_logs = Arc::new(open_gateway::live_logs::LiveLogHub::new());
    let oauth = open_gateway::oauth::OAuthManager::new(
        &cfg,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
    );
    let alerts = open_gateway::alerts::AlertManager::new(&cfg, storage.clone());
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
        gateways,
        live_logs,
        capture,
        oauth,
        alerts,
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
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
        host: None,
        code_assist: false,
        native_tools: Vec::new(),
        format,
        base_url,
        account_id: None,
        api_key: Some("sk-test".into()),
        api_key_limits: Default::default(),
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        oauth_pool: None,
        auth_header: None,
        auth_prefix: None,
        headers: HashMap::new(),
        api_revision: None,
        poll_interval_ms: None,
        max_poll_timeout_seconds: None,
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
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "smart-text-with-bridge".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    combo: None,
                    provider: "deepseek_mock".into(),
                    model: "deepseek-reasoner".into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.5,
                    output_cost_per_million: 2.0,
                    supports_vision: false,
                    supports_audio: false,
                    supports_tools: true,
                    native_tools: None,
                    enabled: true,
                }],
                vision_fallback_model: Some("gemini_mock/gemini-2.5-flash".into()),
                audio_fallback_model: Some("gemini_mock/gemini-2.5-flash".into()),
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: None,
                max_retries: None,
                nested_timeout_seconds: None,
                nested_max_sends: None,
                auto: None,
                split: None,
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
        "/v1beta/models/gemini-embedding-2:batchEmbedContents",
        post(|Json(body): Json<Value>| async move {
            let reqs = body["requests"].as_array().unwrap();
            assert_eq!(reqs.len(), 2);
            assert_eq!(reqs[0]["model"], "models/gemini-embedding-2");
            assert_eq!(reqs[0]["outputDimensionality"], 768);
            Json(json!({
                "embeddings": [
                    { "values": vec![1.0; 768] },
                    { "values": vec![0.5; 768] }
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
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "embed-combo".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    combo: None,
                    provider: "gem".into(),
                    model: "models/gemini-embedding-2".into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_vision: false,
                    supports_audio: false,
                    supports_tools: true,
                    native_tools: None,
                    enabled: true,
                }],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: None,
                max_retries: None,
                nested_timeout_seconds: None,
                nested_max_sends: None,
                auto: None,
                split: None,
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
                        "dimensions": 768,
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
    providers.insert(
        "typesafe".into(),
        base_provider(ProviderFormat::Jev, jev_url),
    );
    providers.insert(
        "oa".into(),
        base_provider(ProviderFormat::Openai, format!("{}/v1", oa_fallback_url)),
    );

    let cfg = GatewayConfig {
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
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
                        combo: None,
                        provider: "typesafe".into(),
                        model: "jev-latest".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.1,
                        output_cost_per_million: 0.2,
                        supports_vision: false,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    },
                    LlmModelTarget {
                        combo: None,
                        provider: "oa".into(),
                        model: "gpt-4o-mini".into(),
                        priority: 2,
                        weight: 1,
                        input_cost_per_million: 0.15,
                        output_cost_per_million: 0.6,
                        supports_vision: true,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    },
                ],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: Some(60),
                max_retries: Some(2),
                nested_timeout_seconds: None,
                nested_max_sends: None,
                auto: None,
                split: None,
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
            "topic": { "type": "choice", "instructions": "Classify topic", "criteria": { "billing": "Payments", "tech": "Bug" } },
            "urgent": { "type": "noul", "instructions": "Needs immediate attention?" }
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
    assert_eq!(
        r1.headers().get("x-open-gateway-provider").unwrap(),
        "typesafe"
    );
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
                    account_id: None,
                    limits: Default::default(),
                    weight: 1,
                    enabled: true,
                },
                ProviderApiKeyConfig {
                    label: Some("gh-2".into()),
                    key: "mcp-key-2".into(),
                    account_id: None,
                    limits: Default::default(),
                    weight: 1,
                    enabled: true,
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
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
            oauth_pool: None,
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
    assert_eq!(
        call_a.headers().get("x-open-gateway-mcp-server").unwrap(),
        "github"
    );
    assert_eq!(
        call_a
            .headers()
            .get("x-open-gateway-mcp-key-label")
            .unwrap(),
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
                            oauth_pool: None,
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
                            oauth_pool: None,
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
                        oauth_pool: None,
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
    assert_eq!(
        tts_resp.headers().get("x-open-gateway-task-id").unwrap(),
        "tts"
    );
    assert_eq!(
        tts_resp.headers().get("x-open-gateway-fallbacks").unwrap(),
        "1"
    );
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
            oauth_pool: None,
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
        &dash_tools_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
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
        &rpc_list_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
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

fn build_gateway_router_with_state(cfg: GatewayConfig) -> (Router, Arc<Storage>) {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let health = Arc::new(HealthChecker::new());
    let mut selectors = HashMap::new();
    for (name, pool) in &cfg.api_key_pools {
        selectors.insert(name.clone(), open_gateway::api_key::create_selector(pool));
    }
    let llm = Arc::new(LlmRouter::new(
        cfg.llm.clone(),
        selectors,
        storage.clone(),
        metrics.clone(),
    ));
    let mcp =
        Arc::new(McpGateway::new(cfg.mcp.clone(), HashMap::new()).with_storage(storage.clone()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        cfg.llm.clone(),
        HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let gateways = Arc::new(open_gateway::gateways::GatewayRegistry::from_config(
        &cfg,
        &HashMap::new(),
        storage.clone(),
        metrics.clone(),
    ));
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        std::time::Duration::from_secs(10),
    ));

    let capture = open_gateway::capture::CaptureService::new(
        cfg.capture.clone(),
        storage.clone(),
        metrics.clone(),
    );
    let live_logs = Arc::new(open_gateway::live_logs::LiveLogHub::new());
    let oauth = open_gateway::oauth::OAuthManager::new(
        &cfg,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
    );
    let state = AppState {
        proxy,
        metrics,
        health,
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "test.toml".into(),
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

    let mut app = Router::new();
    app = add_llm_routes(app, &cfg);
    app = add_mcp_routes(app, &cfg);
    app = add_task_routes(app, &cfg);
    app = add_ui_routes(app, &cfg);
    let router = app
        .layer(middleware::from_fn_with_state(
            state.clone(),
            master_access_token_guard,
        ))
        .with_state(state);
    (router, storage)
}

#[tokio::test]
async fn test_embedding_input_token_counting_and_account_summary() {
    let gemini_url = spawn_mock_server(Router::new().route(
        "/v1beta/models/gemini-embedding-2:embedContent",
        post(|Json(_body): Json<Value>| async move {
            Json(json!({
                "embedding": { "values": [0.1, 0.2, 0.3] }
            }))
        }),
    ))
    .await;

    let openai_url = spawn_mock_server(Router::new().route(
        "/v1/embeddings",
        post(|Json(_body): Json<Value>| async move {
            // Mock OpenAI-compatible provider omitting `usage`
            Json(json!({
                "object": "list",
                "data": [{ "object": "embedding", "index": 0, "embedding": [0.4, 0.5] }]
            }))
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "gem".into(),
        base_provider(ProviderFormat::Gemini, gemini_url),
    );
    providers.insert(
        "oa".into(),
        base_provider(ProviderFormat::Openai, format!("{}/v1", openai_url)),
    );

    let cfg = GatewayConfig {
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![
                LlmModelConfig {
                    id: "gemini-embedding-2".into(),
                    aliases: vec![],
                    strategy: LlmRoutingStrategy::Priority,
                    targets: vec![LlmModelTarget {
                        combo: None,
                        provider: "gem".into(),
                        model: "gemini-embedding-2".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.0,
                        output_cost_per_million: 0.0,
                        supports_vision: false,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    }],
                    vision_fallback_model: None,
                    audio_fallback_model: None,
                    vision_bridge_prompt: None,
                    audio_bridge_prompt: None,
                    cooldown_seconds: None,
                    max_retries: None,
                    nested_timeout_seconds: None,
                    nested_max_sends: None,
                    auto: None,
                    split: None,
                    description: None,
                    enabled: true,
                },
                LlmModelConfig {
                    id: "oa-embed".into(),
                    aliases: vec![],
                    strategy: LlmRoutingStrategy::Priority,
                    targets: vec![LlmModelTarget {
                        combo: None,
                        provider: "oa".into(),
                        model: "text-embedding-3-small".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.0,
                        output_cost_per_million: 0.0,
                        supports_vision: false,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    }],
                    vision_fallback_model: None,
                    audio_fallback_model: None,
                    vision_bridge_prompt: None,
                    audio_bridge_prompt: None,
                    cooldown_seconds: None,
                    max_retries: None,
                    nested_timeout_seconds: None,
                    nested_max_sends: None,
                    auto: None,
                    split: None,
                    description: None,
                    enabled: true,
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let (app, storage) = build_gateway_router_with_state(cfg);
    let mem_key = storage
        .create_virtual_key(open_gateway::storage::CreateVirtualKeyRequest {
            name: "memory".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();

    let gem_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/embeddings")
                .header("authorization", format!("Bearer {}", mem_key.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gemini-embedding-2",
                        "input": "Hello world embedding token counter"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gem_resp.status(), StatusCode::OK);
    let gem_json: Value =
        serde_json::from_slice(&gem_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let gem_tokens = gem_json["usage"]["prompt_tokens"].as_u64().unwrap();
    assert!(gem_tokens > 0);
    assert_eq!(
        gem_json["usage"]["total_tokens"].as_u64().unwrap(),
        gem_tokens
    );

    let oa_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/embeddings")
                .header("authorization", format!("Bearer {}", mem_key.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "oa-embed",
                        "input": ["first sentence", "second sentence"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oa_resp.status(), StatusCode::OK);
    let oa_json: Value =
        serde_json::from_slice(&oa_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let oa_tokens = oa_json["usage"]["prompt_tokens"].as_u64().unwrap();
    assert!(oa_tokens > 0);

    let summary_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/usage/summary?hours=24")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(summary_resp.status(), StatusCode::OK);
    let summary: Value =
        serde_json::from_slice(&summary_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(summary["embedding_requests"].as_u64().unwrap(), 2);
    assert_eq!(
        summary["embedding_tokens"].as_u64().unwrap(),
        gem_tokens + oa_tokens
    );
    let by_account = summary["by_account"].as_array().unwrap();
    let mem_row = by_account
        .iter()
        .find(|r| r["account_name"] == "memory")
        .unwrap();
    assert_eq!(
        mem_row["embedding_tokens"].as_u64().unwrap(),
        gem_tokens + oa_tokens
    );
    let by_key = summary["by_upstream_key"].as_array().unwrap();
    assert!(by_key
        .iter()
        .any(|k| k["key_label"] == "default" && k["embedding_tokens"].as_u64().unwrap() > 0));
}

#[tokio::test]
async fn test_most_failing_key_and_scoped_timeseries() {
    let mock_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(|headers: HeaderMap, Json(_body): Json<Value>| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if auth.contains("bad-secret") || auth.contains("pool-bad-secret") {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error": {"message": "rate limited"}})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                Json(json!({
                    "id": "chatcmpl-ok",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
                })),
            )
                .into_response()
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "inline_prov".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/v1", mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![
                ProviderApiKeyConfig {
                    label: Some("bad-key".into()),
                    key: "bad-secret".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
                ProviderApiKeyConfig {
                    label: Some("good-key".into()),
                    key: "good-secret".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "pool_prov".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/v1", mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: Some("shared_pool".into()),
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let mut api_key_pools = HashMap::new();
    api_key_pools.insert(
        "shared_pool".into(),
        open_gateway::config::ApiKeyPool {
            keys: vec![
                open_gateway::config::ApiKeyConfig {
                    key: "pool-bad-secret".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
                open_gateway::config::ApiKeyConfig {
                    key: "pool-good-secret".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
            ],
            strategy: ApiKeyStrategy::RoundRobin,
            header_name: "Authorization".into(),
            query_param_name: None,
        },
    );

    let cfg = GatewayConfig {
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        api_key_pools,
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            default_cooldown_seconds: 0,
            providers,
            models: vec![
                LlmModelConfig {
                    id: "inline-model".into(),
                    aliases: vec![],
                    strategy: LlmRoutingStrategy::Priority,
                    targets: vec![LlmModelTarget {
                        combo: None,
                        provider: "inline_prov".into(),
                        model: "m1".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.0,
                        output_cost_per_million: 0.0,
                        supports_vision: false,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    }],
                    vision_fallback_model: None,
                    audio_fallback_model: None,
                    vision_bridge_prompt: None,
                    audio_bridge_prompt: None,
                    cooldown_seconds: Some(0),
                    max_retries: None,
                    nested_timeout_seconds: None,
                    nested_max_sends: None,
                    auto: None,
                    split: None,
                    description: None,
                    enabled: true,
                },
                LlmModelConfig {
                    id: "pool-model".into(),
                    aliases: vec![],
                    strategy: LlmRoutingStrategy::Priority,
                    targets: vec![LlmModelTarget {
                        combo: None,
                        provider: "pool_prov".into(),
                        model: "m2".into(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.0,
                        output_cost_per_million: 0.0,
                        supports_vision: false,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    }],
                    vision_fallback_model: None,
                    audio_fallback_model: None,
                    vision_bridge_prompt: None,
                    audio_bridge_prompt: None,
                    cooldown_seconds: Some(0),
                    max_retries: None,
                    nested_timeout_seconds: None,
                    nested_max_sends: None,
                    auto: None,
                    split: None,
                    description: None,
                    enabled: true,
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let (app, storage) = build_gateway_router_with_state(cfg);
    let acct1 = storage
        .create_virtual_key(open_gateway::storage::CreateVirtualKeyRequest {
            name: "acct-1".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();
    let acct2 = storage
        .create_virtual_key(open_gateway::storage::CreateVirtualKeyRequest {
            name: "acct-2".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();

    // Send 3 requests on inline-model via acct-1 (bad-key fails on attempts 1 & 3 -> 2 failures)
    let mut last_req_id = String::new();
    for _ in 0..3 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", acct1.raw_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"model": "inline-model", "messages": [{"role": "user", "content": "hi"}]})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        last_req_id = resp
            .headers()
            .get("x-open-gateway-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
    }

    // Send 1 request on pool-model via acct-2 (pool:shared_pool/1 fails with 429, fails over to /2)
    let pool_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("authorization", format!("Bearer {}", acct2.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "pool-model", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pool_resp.status(), StatusCode::OK);

    // Check attempts include key_label
    let attempts_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/_gateway/api/llm/logs/{}/attempts", last_req_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let attempts_json: Value = serde_json::from_slice(
        &attempts_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let attempts = attempts_json["attempts"].as_array().unwrap();
    assert_eq!(attempts[0]["key_label"], "bad-key");
    assert_eq!(attempts[1]["key_label"], "good-key");

    // Check summary ranks bad-key as #1 most failing key and includes both accounts
    let summary_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/usage/summary?hours=24")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let summary: Value =
        serde_json::from_slice(&summary_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(summary["most_failing_key"]["provider"], "inline_prov");
    assert_eq!(summary["most_failing_key"]["key_label"], "bad-key");
    assert_eq!(summary["most_failing_key"]["is_most_failing"], true);
    assert_eq!(summary["most_failing_key"]["error_rank"], 1);
    assert!(
        summary["most_failing_key"]["rate_limit_errors"]
            .as_u64()
            .unwrap()
            >= 2
    );
    let by_account = summary["by_account"].as_array().unwrap();
    assert!(by_account.iter().any(|a| a["account_name"] == "acct-1"));
    assert!(by_account.iter().any(|a| a["account_name"] == "acct-2"));

    // Check scoped timeseries for acct-1
    let ts_acct = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/_gateway/api/llm/usage/timeseries?hours=24&account_id={}",
                    acct1.record.id
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ts_acct.status(), StatusCode::OK);
    let ts_acct_json: Value =
        serde_json::from_slice(&ts_acct.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        ts_acct_json["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["requests"].as_u64().unwrap())
            .sum::<u64>(),
        3
    );

    // Check scoped timeseries for bad-key
    let ts_key = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/usage/timeseries?hours=24&provider=inline_prov&key_label=bad-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ts_key.status(), StatusCode::OK);
    let ts_key_json: Value =
        serde_json::from_slice(&ts_key.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        ts_key_json["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["errors"].as_u64().unwrap())
            .sum::<u64>()
            >= 2
    );

    // Check provider-keys/health marks is_most_failing and includes pool keys
    let health_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/provider-keys/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let health_json: Value =
        serde_json::from_slice(&health_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let keys = health_json.as_array().unwrap();
    assert!(keys.iter().any(|k| k["provider"] == "inline_prov"
        && k["label"] == "bad-key"
        && k["is_most_failing"] == true));
    assert!(keys.iter().any(|k| k["pool"] == "shared_pool"
        && k["label"] == "pool:shared_pool/1"
        && k["failures_24h"].as_u64().unwrap() >= 1));
}

#[tokio::test]
async fn test_groq_stt_task_separation_and_audio_quota_failover() {
    let seen_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let sc_clone = seen_calls.clone();

    let mock_url = spawn_mock_server(Router::new().route(
        "/openai/v1/audio/transcriptions",
        post(move |headers: HeaderMap, body: Bytes| {
            let sc = sc_clone.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let body_str = String::from_utf8_lossy(&body).to_string();
                sc.lock().unwrap().push((auth, body_str));
                Json(json!({
                    "task": "transcribe",
                    "language": "vi",
                    "duration": 25.0,
                    "text": "xin chao"
                }))
            }
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "groq".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: Some("llm-key".into()),
            api_key_limits: UpstreamKeyLimits {
                rpm: Some(30),
                rpd: Some(1_000),
                tpm: Some(12_000),
                tpd: Some(100),
                ..Default::default()
            },
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "groq-stt".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![
                ProviderApiKeyConfig {
                    label: Some("stt-key-1".into()),
                    key: "stt-secret-1".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: UpstreamKeyLimits {
                        rpm: Some(20),
                        rpd: Some(2_000),
                        ash: Some(20),
                        asd: Some(28_800),
                        ..Default::default()
                    },
                },
                ProviderApiKeyConfig {
                    label: Some("stt-key-2".into()),
                    key: "stt-secret-2".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: UpstreamKeyLimits {
                        rpm: Some(20),
                        rpd: Some(2_000),
                        ash: Some(7_200),
                        asd: Some(28_800),
                        ..Default::default()
                    },
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let cfg = GatewayConfig {
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            ..Default::default()
        },
        tasks: TaskGatewayConfig {
            enabled: true,
            path_prefix: "/v1/tasks".into(),
            default_timeout_seconds: 10,
            default_cooldown_seconds: 0,
            default_max_retries: 2,
            pipelines: vec![TaskPipelineConfig {
                id: "groq-stt".into(),
                task_type: TaskType::AudioToText,
                description: Some("Dedicated Groq Whisper STT".into()),
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                cooldown_seconds: None,
                max_retries: None,
                enabled: true,
                targets: vec![TaskTargetConfig {
                    provider: Some("groq-stt".into()),
                    url: None,
                    api_key: None,
                    api_keys: vec![],
                    key_strategy: ApiKeyStrategy::RoundRobin,
                    api_key_pool: None,
                    oauth_pool: None,
                    auth_header: None,
                    auth_prefix: None,
                    adapter: TaskAdapter::GroqStt,
                    model: "whisper-large-v3-turbo".into(),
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
                    timeout_seconds: None,
                    enabled: true,
                }],
            }],
        },
        ..Default::default()
    };

    let (app, _) = build_gateway_router_with_state(cfg);

    // 1. Canonical POST /v1/tasks/groq-stt -> uses stt-key-1, consumes 25s (> ash=20)
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/groq-stt")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "audio_base64": "aGVsbG8=",
                        "format": "wav",
                        "language": "vi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers()["x-open-gateway-provider"], "groq-stt");
    assert_eq!(r1.headers()["x-open-gateway-key-label"], "stt-key-1");
    let body1: Value =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body1["text"], "xin chao");
    assert_eq!(body1["duration_seconds"], 25.0);

    // 2. OpenAI multipart shorthand POST /v1/audio/transcriptions -> skips exhausted stt-key-1, uses stt-key-2!
    let boundary = "TESTBOUNDARY123";
    let multipart = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFDATA\r\n--{b}--\r\n",
        b = boundary
    );
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/audio/transcriptions")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={}", boundary),
                )
                .body(Body::from(multipart))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers()["x-open-gateway-key-label"], "stt-key-2");
    let body2: Value =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body2["text"], "xin chao");
    assert_eq!(body2["duration_seconds"], 25.0);

    // Verify upstream received response_format=verbose_json and rotated stt-secret-1 -> stt-secret-2
    let calls = seen_calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "Bearer stt-secret-1");
    assert!(calls[0].1.contains("verbose_json"));
    assert_eq!(calls[1].0, "Bearer stt-secret-2");
}

#[tokio::test]
async fn test_groq_llm_tpd_quota_failover() {
    let seen_keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sk_clone = seen_keys.clone();

    let mock_url = spawn_mock_server(Router::new().route(
        "/openai/v1/chat/completions",
        post(move |headers: HeaderMap, Json(_body): Json<Value>| {
            let sk = sk_clone.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                sk.lock().unwrap().push(auth);
                Json(json!({
                    "id": "chatcmpl-groq",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                }))
            }
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "groq".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![
                ProviderApiKeyConfig {
                    label: Some("groq-free-1".into()),
                    key: "groq-secret-1".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: UpstreamKeyLimits {
                        rpm: Some(30),
                        rpd: Some(1_000),
                        tpm: Some(12_000),
                        tpd: Some(10),
                        ..Default::default()
                    },
                },
                ProviderApiKeyConfig {
                    label: Some("groq-free-2".into()),
                    key: "groq-secret-2".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: UpstreamKeyLimits {
                        rpm: Some(30),
                        rpd: Some(1_000),
                        tpm: Some(12_000),
                        tpd: Some(100_000),
                        ..Default::default()
                    },
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let cfg = GatewayConfig {
        ui: open_gateway::config::UiConfig {
            enabled: true,
            ..Default::default()
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            models: vec![LlmModelConfig {
                id: "groq-chat".into(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    combo: None,
                    provider: "groq".into(),
                    model: "llama-3.3-70b-versatile".into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_vision: false,
                    supports_audio: false,
                    supports_tools: true,
                    native_tools: None,
                    enabled: true,
                }],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: Some(0),
                max_retries: None,
                nested_timeout_seconds: None,
                nested_max_sends: None,
                auto: None,
                split: None,
                description: None,
                enabled: true,
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let (app, _) = build_gateway_router_with_state(cfg);
    let send = || {
        app.clone().oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "groq-chat", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
    };

    let r1 = send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers()["x-open-gateway-key-label"], "groq-free-1");

    // Request 2 & 3 must both skip exhausted groq-free-1 (15 >= tpd=10) and route to groq-free-2
    let r2 = send().await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers()["x-open-gateway-key-label"], "groq-free-2");

    let r3 = send().await.unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(r3.headers()["x-open-gateway-key-label"], "groq-free-2");

    assert_eq!(
        seen_keys.lock().unwrap().as_slice(),
        [
            "Bearer groq-secret-1",
            "Bearer groq-secret-2",
            "Bearer groq-secret-2"
        ]
    );

    let health_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/provider-keys/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let health_json: Value =
        serde_json::from_slice(&health_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let k1 = health_json
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["label"] == "groq-free-1")
        .unwrap();
    assert!(k1["quota_counters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["counter"] == "tpd" && c["exhausted"] == true));
}

#[tokio::test]
async fn test_gcloud_stt_v1_v2_and_asr_groq_to_gemini_fallback() {
    let seen_v1: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_v2: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_gemini: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));

    let v1_clone = seen_v1.clone();
    let v2_clone = seen_v2.clone();
    let gem_clone = seen_gemini.clone();

    let mock_url = spawn_mock_server(
        Router::new()
            .route(
                "/v1/speech:recognize",
                post(move |headers: HeaderMap, Json(payload): Json<Value>| {
                    let s = v1_clone.clone();
                    async move {
                        let key = headers
                            .get("x-goog-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        s.lock().unwrap().push((key, payload));
                        Json(json!({
                            "results": [{
                                "alternatives": [{ "transcript": "xin chao gcloud v1" }],
                                "languageCode": "vi-VN",
                                "resultEndTime": "3.500s"
                            }],
                            "metadata": { "totalBilledTime": "3.500s" }
                        }))
                    }
                }),
            )
            .route(
                "/v2/projects/demo-proj/locations/global/recognizers/_:recognize",
                post(move |headers: HeaderMap, Json(payload): Json<Value>| {
                    let s = v2_clone.clone();
                    async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        s.lock().unwrap().push((auth, payload));
                        Json(json!({
                            "results": [{
                                "alternatives": [{ "transcript": "xin chao chirp 3" }],
                                "languageCode": "vi-VN",
                                "resultEndOffset": "4.200s"
                            }]
                        }))
                    }
                }),
            )
            .route(
                "/openai/v1/audio/transcriptions",
                post(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({ "error": { "message": "groq rate limit" } })),
                    )
                }),
            )
            .route(
                "/v1beta/models/gemini-2.5-flash:generateContent",
                post(move |headers: HeaderMap, Json(payload): Json<Value>| {
                    let s = gem_clone.clone();
                    async move {
                        let key = headers
                            .get("x-goog-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        s.lock().unwrap().push((key, payload));
                        Json(json!({
                            "candidates": [{
                                "content": {
                                    "parts": [{ "text": "xin chao gemini fallback" }]
                                }
                            }]
                        }))
                    }
                }),
            ),
    )
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "groq-stt".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: Some("gsk_test_1".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "gemini".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: mock_url.clone(),
            account_id: None,
            api_key: Some("AIzaTestGemini".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "gcloud-stt".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: mock_url.clone(),
            account_id: None,
            api_key: Some("AIzaTestGcloud".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let base_target = TaskTargetConfig {
        provider: None,
        url: None,
        api_key: None,
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        oauth_pool: None,
        auth_header: None,
        auth_prefix: None,
        adapter: TaskAdapter::GcloudStt,
        model: "".into(),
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
        timeout_seconds: None,
        enabled: true,
    };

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
            default_timeout_seconds: 10,
            default_cooldown_seconds: 0,
            default_max_retries: 2,
            pipelines: vec![
                TaskPipelineConfig {
                    id: "gcloud-v1".into(),
                    task_type: TaskType::AudioToText,
                    description: None,
                    strategy: LlmRoutingStrategy::Priority,
                    input_schema: None,
                    output_schema: None,
                    cooldown_seconds: None,
                    max_retries: None,
                    enabled: true,
                    targets: vec![TaskTargetConfig {
                        provider: Some("gcloud-stt".into()),
                        adapter: TaskAdapter::GcloudStt,
                        model: "latest_long".into(),
                        ..base_target.clone()
                    }],
                },
                TaskPipelineConfig {
                    id: "gcloud-v2".into(),
                    task_type: TaskType::AudioToText,
                    description: None,
                    strategy: LlmRoutingStrategy::Priority,
                    input_schema: None,
                    output_schema: None,
                    cooldown_seconds: None,
                    max_retries: None,
                    enabled: true,
                    targets: vec![TaskTargetConfig {
                        provider: Some("gcloud-stt".into()),
                        api_key: Some("ya29.test_oauth".into()),
                        adapter: TaskAdapter::GcloudStt,
                        model: "chirp_3".into(),
                        static_params: HashMap::from([("project_id".into(), json!("demo-proj"))]),
                        ..base_target.clone()
                    }],
                },
                TaskPipelineConfig {
                    id: "asr-fallback".into(),
                    task_type: TaskType::AudioToText,
                    description: None,
                    strategy: LlmRoutingStrategy::Priority,
                    input_schema: None,
                    output_schema: None,
                    cooldown_seconds: None,
                    max_retries: None,
                    enabled: true,
                    targets: vec![
                        TaskTargetConfig {
                            provider: Some("groq-stt".into()),
                            adapter: TaskAdapter::GroqStt,
                            model: "whisper-large-v3-turbo".into(),
                            priority: 1,
                            ..base_target.clone()
                        },
                        TaskTargetConfig {
                            provider: Some("gemini".into()),
                            adapter: TaskAdapter::GeminiStt,
                            model: "gemini-2.5-flash".into(),
                            priority: 2,
                            ..base_target
                        },
                    ],
                },
            ],
        },
        ..Default::default()
    };

    let (app, _) = build_gateway_router_with_state(cfg);

    // 1. gcloud v1 with API key & ISO language normalization ("vi" -> "vi-VN")
    let r_v1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/gcloud-v1")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "audio_base64": "aGVsbG8=",
                        "format": "wav",
                        "language": "vi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_v1.status(), StatusCode::OK);
    let b_v1: Value =
        serde_json::from_slice(&r_v1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b_v1["text"], "xin chao gcloud v1");
    assert_eq!(b_v1["language"], "vi-VN");
    assert_eq!(b_v1["duration_seconds"], 3.5);
    {
        let calls = seen_v1.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "AIzaTestGcloud");
        assert_eq!(calls[0].1["config"]["languageCode"], "vi-VN");
        assert_eq!(calls[0].1["config"]["model"], "latest_long");
    }

    // 2. gcloud v2 with Chirp 3, project_id & ya29 OAuth2 Bearer auto-detection
    let r_v2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/gcloud-v2")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "audio_base64": "aGVsbG8=",
                        "format": "wav",
                        "language": "vi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_v2.status(), StatusCode::OK);
    let b_v2: Value =
        serde_json::from_slice(&r_v2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b_v2["text"], "xin chao chirp 3");
    assert_eq!(b_v2["duration_seconds"], 4.2);
    {
        let calls = seen_v2.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "Bearer ya29.test_oauth");
        assert_eq!(calls[0].1["config"]["model"], "chirp_3");
        assert_eq!(calls[0].1["config"]["languageCodes"], json!(["vi-VN"]));
    }

    // 3. asr-fallback combo: Groq 429 fails over to Gemini STT
    let r_fb = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "audio_base64": "aGVsbG8=",
                        "format": "wav",
                        "language": "vi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_fb.status(), StatusCode::OK);
    assert_eq!(r_fb.headers()["x-open-gateway-provider"], "gemini");
    assert_eq!(r_fb.headers()["x-open-gateway-fallbacks"], "1");
    let b_fb: Value =
        serde_json::from_slice(&r_fb.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b_fb["text"], "xin chao gemini fallback");
    {
        let calls = seen_gemini.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "AIzaTestGemini");
        let prompt = calls[0].1["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(prompt.contains("Language: vi."));
    }
}

#[tokio::test]
async fn test_realtime_ws_utterance_pipeline_and_groq_to_gemini_fallback() {
    use futures::{SinkExt, StreamExt};
    use open_gateway::config::MasterAccessTokenConfig;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let seen_gemini: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let gem_clone = seen_gemini.clone();

    let mock_url = spawn_mock_server(
        Router::new()
            .route(
                "/openai/v1/audio/transcriptions",
                post(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({ "error": { "message": "groq busy" } })),
                    )
                }),
            )
            .route(
                "/v1beta/models/gemini-2.5-flash:generateContent",
                post(move |Json(payload): Json<Value>| {
                    let s = gem_clone.clone();
                    async move {
                        s.lock().unwrap().push(payload);
                        Json(json!({
                            "candidates": [{
                                "content": {
                                    "parts": [{ "text": "realtime fallback ok" }]
                                }
                            }]
                        }))
                    }
                }),
            ),
    )
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "groq-stt".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: Some("gsk_test_1".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "gemini".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: mock_url.clone(),
            account_id: None,
            api_key: Some("AIzaTestGemini".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let base_target = TaskTargetConfig {
        provider: None,
        url: None,
        api_key: None,
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        oauth_pool: None,
        auth_header: None,
        auth_prefix: None,
        adapter: TaskAdapter::GroqStt,
        model: "".into(),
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
        timeout_seconds: None,
        enabled: true,
    };

    let cfg = GatewayConfig {
        master_access_token: MasterAccessTokenConfig {
            enabled: true,
            header_name: "Authorization".into(),
            tokens: vec!["Bearer ws-secret".into()],
            password_hash: None,
        },
        llm: LlmConfig {
            enabled: true,
            db_path: ":memory:".into(),
            providers,
            ..Default::default()
        },
        tasks: TaskGatewayConfig {
            enabled: true,
            path_prefix: "/v1/tasks".into(),
            default_timeout_seconds: 10,
            default_cooldown_seconds: 0,
            default_max_retries: 2,
            pipelines: vec![TaskPipelineConfig {
                id: "asr-fallback".into(),
                task_type: TaskType::AudioToText,
                description: None,
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                cooldown_seconds: None,
                max_retries: None,
                enabled: true,
                targets: vec![
                    TaskTargetConfig {
                        provider: Some("groq-stt".into()),
                        adapter: TaskAdapter::GroqStt,
                        model: "whisper-large-v3-turbo".into(),
                        priority: 1,
                        ..base_target.clone()
                    },
                    TaskTargetConfig {
                        provider: Some("gemini".into()),
                        adapter: TaskAdapter::GeminiStt,
                        model: "gemini-2.5-flash".into(),
                        priority: 2,
                        ..base_target
                    },
                ],
            }],
        },
        ..Default::default()
    };

    let gw_http = spawn_mock_server(build_gateway_router(cfg)).await;
    let gw_ws = gw_http.replacen("http://", "ws://", 1);

    // 1. Unauthenticated WebSocket attempt must fail with 401 before upgrade
    let err = connect_async(format!(
        "{}/v1/tasks/asr-fallback/stream?language=vi",
        gw_ws
    ))
    .await
    .expect_err("unauthenticated WS must be rejected");
    let err_str = format!("{:?}", err);
    assert!(
        err_str.contains("401"),
        "expected 401 rejection, got {err_str}"
    );

    // 2. Authenticated WS stream in manual buffer mode (vad=false) + flush
    let mut req = format!(
        "{}/v1/tasks/asr-fallback/stream?language=vi&vad=false",
        gw_ws
    )
    .into_client_request()
    .unwrap();
    req.headers_mut()
        .insert("Authorization", "Bearer ws-secret".parse().unwrap());

    let (mut ws, _) = connect_async(req).await.unwrap();
    let ready: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["task_id"], "asr-fallback");
    assert_eq!(ready["mode"], "utterance_pipeline");

    // Send 1600 bytes (50ms PCM16) and flush
    ws.send(WsMsg::Binary(vec![0x22u8; 1600])).await.unwrap();
    ws.send(WsMsg::Text(json!({ "type": "flush" }).to_string()))
        .await
        .unwrap();

    let final_msg: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(final_msg["type"], "final");
    assert_eq!(final_msg["text"], "realtime fallback ok");
    assert_eq!(final_msg["provider"], "gemini");
    assert_eq!(final_msg["fallbacks"], 1);

    let flushed_msg: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(flushed_msg["type"], "flushed");
    assert_eq!(seen_gemini.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn test_realtime_ws_gemini_live_native_bridge() {
    use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
    use axum::routing::get;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let seen_setup: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let seen_audio_mimes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let setup_clone = seen_setup.clone();
    let mime_clone = seen_audio_mimes.clone();

    let mock_url = spawn_mock_server(Router::new().route(
        "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
        get(move |ws: WebSocketUpgrade| {
            let s_setup = setup_clone.clone();
            let s_mime = mime_clone.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    if let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await {
                        let v: Value = serde_json::from_str(&txt).unwrap();
                        *s_setup.lock().unwrap() = Some(v);
                        let _ = socket
                            .send(AxumWsMsg::Text(json!({ "setupComplete": {} }).to_string()))
                            .await;
                    }
                    while let Some(Ok(msg)) = socket.recv().await {
                        if let AxumWsMsg::Text(txt) = msg {
                            let v: Value = serde_json::from_str(&txt).unwrap();
                            if let Some(mime) = v
                                .pointer("/realtimeInput/audio/mimeType")
                                .and_then(Value::as_str)
                            {
                                s_mime.lock().unwrap().push(mime.to_string());
                                let _ = socket
                                    .send(AxumWsMsg::Text(
                                        json!({
                                            "serverContent": {
                                                "inputTranscription": { "text": "xin chao " }
                                            }
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                                let _ = socket
                                    .send(AxumWsMsg::Text(
                                        json!({
                                            "serverContent": {
                                                "inputTranscription": { "text": "gemini live" },
                                                "turnComplete": true
                                            }
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                        }
                    }
                })
            }
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "gemini".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: mock_url,
            account_id: None,
            api_key: Some("AIzaLiveKey".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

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
            default_timeout_seconds: 10,
            default_cooldown_seconds: 0,
            default_max_retries: 2,
            pipelines: vec![TaskPipelineConfig {
                id: "gemini-live-stt".into(),
                task_type: TaskType::AudioToText,
                description: None,
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                cooldown_seconds: None,
                max_retries: None,
                enabled: true,
                targets: vec![TaskTargetConfig {
                    provider: Some("gemini".into()),
                    url: None,
                    api_key: None,
                    api_keys: vec![],
                    key_strategy: ApiKeyStrategy::RoundRobin,
                    api_key_pool: None,
                    oauth_pool: None,
                    auth_header: None,
                    auth_prefix: None,
                    adapter: TaskAdapter::GeminiLiveStt,
                    model: "gemini-2.5-flash-native-audio-preview-12-2025".into(),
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
                    timeout_seconds: None,
                    enabled: true,
                }],
            }],
        },
        ..Default::default()
    };

    let gw_http = spawn_mock_server(build_gateway_router(cfg)).await;
    let gw_ws = gw_http.replacen("http://", "ws://", 1);

    let (mut ws, _) = connect_async(format!("{}/v1/audio/stream?model=gemini-live-stt", gw_ws))
        .await
        .unwrap();

    let ready: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["mode"], "native_stream");
    assert_eq!(ready["provider"], "gemini");

    ws.send(WsMsg::Binary(vec![0x11u8; 640])).await.unwrap();

    let p1: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(p1["type"], "partial");
    assert_eq!(p1["text"], "xin chao");

    let p2: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(p2["type"], "partial");
    assert_eq!(p2["text"], "xin chao gemini live");

    let f1: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(f1["type"], "final");
    assert_eq!(f1["text"], "xin chao gemini live");

    let setup = seen_setup.lock().unwrap().clone().unwrap();
    assert_eq!(
        setup["setup"]["model"],
        "models/gemini-2.5-flash-native-audio-preview-12-2025"
    );
    assert!(setup["setup"]["inputAudioTranscription"].is_object());
    assert_eq!(
        seen_audio_mimes.lock().unwrap().as_slice(),
        ["audio/pcm;rate=16000"]
    );
}

#[tokio::test]
async fn test_task_fallback_on_groq_400_org_restricted_and_404_model_retired() {
    let mode = Arc::new(AtomicUsize::new(0)); // 0 = 400 organization_restricted, 1 = 404 model retired
    let mode_clone = mode.clone();
    let groq_calls = Arc::new(AtomicUsize::new(0));
    let groq_calls_clone = groq_calls.clone();

    let mock_url = spawn_mock_server(
        Router::new()
            .route(
                "/openai/v1/audio/transcriptions",
                post(move || {
                    let m = mode_clone.clone();
                    let gc = groq_calls_clone.clone();
                    async move {
                        gc.fetch_add(1, Ordering::SeqCst);
                        if m.load(Ordering::SeqCst) == 0 {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "error": {
                                        "message": "Organization has been restricted.",
                                        "type": "invalid_request_error",
                                        "code": "organization_restricted"
                                    }
                                })),
                            )
                        } else {
                            (
                                StatusCode::NOT_FOUND,
                                Json(json!({
                                    "error": {
                                        "code": 404,
                                        "message": "model is no longer available"
                                    }
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1beta/models/gemini-3.5-flash-lite:generateContent",
                post(|| async {
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [{ "text": "fallback gemini ok" }]
                            }
                        }]
                    }))
                }),
            ),
    )
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "groq-stt".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/openai/v1", mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![
                ProviderApiKeyConfig {
                    label: Some("key-1".into()),
                    key: "gsk_1".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
                ProviderApiKeyConfig {
                    label: Some("key-2".into()),
                    key: "gsk_2".into(),
                    account_id: None,
                    weight: 1,
                    enabled: true,
                    limits: Default::default(),
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "gemini".into(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: mock_url,
            account_id: None,
            api_key: Some("AIzaOk".into()),
            api_key_limits: Default::default(),
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(10),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let base_target = TaskTargetConfig {
        provider: None,
        url: None,
        api_key: None,
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        oauth_pool: None,
        auth_header: None,
        auth_prefix: None,
        adapter: TaskAdapter::GroqStt,
        model: "".into(),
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
        timeout_seconds: None,
        enabled: true,
    };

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
            default_timeout_seconds: 10,
            default_cooldown_seconds: 0,
            default_max_retries: 3,
            pipelines: vec![TaskPipelineConfig {
                id: "asr-fallback".into(),
                task_type: TaskType::AudioToText,
                description: None,
                strategy: LlmRoutingStrategy::Priority,
                input_schema: None,
                output_schema: None,
                cooldown_seconds: None,
                max_retries: None,
                enabled: true,
                targets: vec![
                    TaskTargetConfig {
                        provider: Some("groq-stt".into()),
                        adapter: TaskAdapter::GroqStt,
                        model: "whisper-large-v3-turbo".into(),
                        priority: 1,
                        ..base_target.clone()
                    },
                    TaskTargetConfig {
                        provider: Some("gemini".into()),
                        adapter: TaskAdapter::GeminiStt,
                        model: "gemini-3.5-flash-lite".into(),
                        priority: 2,
                        ..base_target
                    },
                ],
            }],
        },
        ..Default::default()
    };

    let app = build_gateway_router(cfg);

    // Case 1: 400 organization_restricted tries both keys on groq-stt (2 calls), then falls back to gemini
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "audio_base64": "aGVsbG8=", "format": "wav", "language": "vi" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers()["x-open-gateway-provider"], "gemini");
    assert_eq!(r1.headers()["x-open-gateway-fallbacks"], "1");
    assert_eq!(groq_calls.load(Ordering::SeqCst), 2);

    // Case 2: 404 model retired skips remaining keys immediately (only 1 call to groq-stt) and falls back to gemini
    mode.store(1, Ordering::SeqCst);
    groq_calls.store(0, Ordering::SeqCst);
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "audio_base64": "aGVsbG8=", "format": "wav", "language": "vi" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers()["x-open-gateway-provider"], "gemini");
    assert_eq!(r2.headers()["x-open-gateway-fallbacks"], "1");
    assert_eq!(groq_calls.load(Ordering::SeqCst), 1);

    // Case 3: Missing audio_base64 returns 400 immediately without calling any upstream target
    groq_calls.store(0, Ordering::SeqCst);
    let r3 = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "format": "wav" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::BAD_REQUEST);
    assert_eq!(groq_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_mcp_combo_codemode_workflow_and_tool_call_log() {
    // Upstream "github": search returns JSON text, get_issue echoes its number, delete_repo fails
    let gh_url = spawn_mock_server(Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let id = body["id"].clone();
            let method = body["method"].as_str().unwrap_or("");
            let result = if method == "tools/list" {
                json!({ "tools": [
                    { "name": "search", "inputSchema": {"type":"object"} },
                    { "name": "get_issue", "inputSchema": {"type":"object"} },
                    { "name": "delete_repo", "inputSchema": {"type":"object"} }
                ]})
            } else {
                let tool = body["params"]["name"].as_str().unwrap_or("");
                let args = body["params"]["arguments"].clone();
                match tool {
                    "search" => json!({ "content": [{ "type": "text",
                        "text": json!({ "ids": [3, 5], "q": args["q"] }).to_string() }] }),
                    "get_issue" => json!({ "content": [{ "type": "text",
                        "text": format!("issue {}", args["number"]) }] }),
                    _ => {
                        json!({ "isError": true, "content": [{ "type": "text", "text": "nope" }] })
                    }
                }
            };
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
        }),
    ))
    .await;
    let pg_url = spawn_mock_server(Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let id = body["id"].clone();
            let result = if body["method"] == "tools/list" {
                json!({ "tools": [{ "name": "query", "inputSchema": {"type":"object"} }] })
            } else {
                json!({ "content": [{ "type": "text", "text": "rows" }] })
            };
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
        }),
    ))
    .await;

    let server = |url: String, prefix: &str| McpServerConfig {
        url: format!("{}/mcp", url),
        auth_header: "Authorization".into(),
        auth_prefix: "Bearer ".into(),
        api_key: None,
        api_keys: vec![],
        key_strategy: ApiKeyStrategy::RoundRobin,
        api_key_pool: None,
        oauth_pool: None,
        headers: HashMap::new(),
        tool_prefix: Some(prefix.into()),
        allowed_tools: vec![],
        denied_tools: vec![],
        timeout_seconds: Some(5),
        description: None,
        enabled: true,
    };
    let mut cfg = GatewayConfig::default();
    cfg.ui.enabled = true;
    cfg.ui.path = "/_gateway".into();
    cfg.mcp.enabled = true;
    cfg.mcp
        .servers
        .insert("github".into(), server(gh_url, "gh"));
    cfg.mcp.servers.insert("pg".into(), server(pg_url, "pg"));
    cfg.mcp.combos.insert(
        "dev".into(),
        open_gateway::config::McpComboConfig {
            servers: vec!["github".into()],
            disabled_tools: vec!["gh__delete_*".into()],
            ..Default::default()
        },
    );
    cfg.mcp.workflows.insert(
        "triage".into(),
        serde_json::from_value(json!({
            "description": "Search then read every issue",
            "input_schema": { "type": "object", "properties": { "q": { "type": "string" } } },
            "steps": [
                { "id": "found", "tool": "gh__search", "arguments": { "q": "{{input.q}}" } },
                { "id": "issues", "tool": "gh__get_issue",
                  "foreach": "{{steps.found.json.ids}}", "arguments": { "number": "{{item}}" } }
            ],
            "output": { "query": "{{steps.found.json.q}}", "issues": "{{steps.issues.text}}" }
        }))
        .unwrap(),
    );
    cfg.mcp.codemode.expose_runner = true;
    cfg.validate().unwrap();

    let (app, storage) = build_gateway_router_with_state(cfg);
    let rpc = |combo: Option<&str>, body: Value| {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header("content-type", "application/json");
        if let Some(c) = combo {
            b = b.header("x-mcp-combo", c);
        }
        b.body(Body::from(body.to_string())).unwrap()
    };
    async fn read(resp: axum::response::Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice::<Value>(&bytes).unwrap())
    }

    // Combo "dev": only github tools, delete_repo turned off, workflow + runner listed
    let (_, list) = read(
        app.clone()
            .oneshot(rpc(
                Some("dev"),
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            ))
            .await
            .unwrap(),
    )
    .await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["gh__search", "gh__get_issue", "wf__triage", "codemode__run"]
    );

    // Without a combo every server is visible
    let (_, all) = read(
        app.clone()
            .oneshot(rpc(
                None,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert!(all["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "pg__query"));

    // Tools outside the combo are refused; unknown combos are a 400
    let (_, refused) = read(
        app.clone()
            .oneshot(rpc(
                Some("dev"),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pg__query","arguments":{}}}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert!(refused["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not available in combo"));
    let (status, _) = read(
        app.clone()
            .oneshot(rpc(
                Some("nope"),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // One workflow call runs search + 2 get_issue calls
    let (_, wf) = read(
        app.clone()
            .oneshot(rpc(
                Some("dev"),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"wf__triage","arguments":{"q":"bug"}}}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        wf["result"]["structuredContent"],
        json!({ "query": "bug", "issues": ["issue 3", "issue 5"] })
    );

    // Ad-hoc runner: two steps in one call, second reads the first
    let (_, run) = read(
        app.clone()
            .oneshot(rpc(
                None,
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"codemode__run","arguments":{
                    "steps": [
                        { "id": "s", "tool": "gh__search", "arguments": { "q": "x" } },
                        { "tool": "gh__get_issue", "arguments": { "number": "{{steps.s.json.ids.1}}" } }
                    ]
                }}}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(run["result"]["content"][0]["text"], "issue 5");

    // A failing step ends the workflow with an isError result
    let (_, failed) = read(
        app.clone()
            .oneshot(rpc(
                None,
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"codemode__run","arguments":{
                    "steps": [{ "tool": "gh__delete_repo" }]
                }}}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(failed["result"]["isError"], true);

    // Every call is logged: workflow steps carry the workflow's call id
    let logs = storage
        .list_mcp_tool_calls(&open_gateway::storage::McpToolLogQuery::default())
        .unwrap();
    let wf_row = logs.iter().find(|r| r.tool == "wf__triage").unwrap();
    assert!(wf_row.ok);
    assert_eq!(wf_row.combo.as_deref(), Some("dev"));
    let steps: Vec<_> = logs
        .iter()
        .filter(|r| r.parent_id.as_deref() == Some(wf_row.call_id.as_str()))
        .collect();
    assert_eq!(steps.len(), 3);
    assert!(steps
        .iter()
        .all(|r| r.source == "workflow" && r.server == "github"));
    let refused_row = logs.iter().find(|r| r.tool == "pg__query").unwrap();
    assert!(!refused_row.ok);
    assert!(logs
        .iter()
        .any(|r| r.tool == "gh__delete_repo" && !r.ok && r.error.as_deref() == Some("nope")));

    // Dashboard log API
    let (status, api_rows) = read(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/_gateway/api/mcp/logs?tool=wf__triage")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api_rows.as_array().unwrap().len(), 1);
}
