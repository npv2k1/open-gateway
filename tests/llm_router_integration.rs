//! End-to-end integration tests for the LLM Model Router, cross-format translation,
//! fallback chains, Virtual API Keys, SQLite usage logging, and embedded UI routes.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    middleware,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    config::{
        GatewayConfig, LlmConfig, LlmModelConfig, LlmModelTarget, LlmProviderConfig,
        LlmRoutingStrategy, MasterAccessTokenConfig, ProviderFormat,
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
use std::sync::Arc;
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

fn build_test_router(
    llm_cfg: LlmConfig,
    master: MasterAccessTokenConfig,
) -> (Router, Arc<Storage>) {
    build_test_router_with_config(
        GatewayConfig {
            llm: llm_cfg,
            ..GatewayConfig::default()
        },
        master,
    )
}

fn build_test_router_with_config(
    mut cfg: GatewayConfig,
    master: MasterAccessTokenConfig,
) -> (Router, Arc<Storage>) {
    let llm_cfg = cfg.llm.clone();
    let pool_selectors = cfg
        .api_key_pools
        .iter()
        .map(|(name, pool)| (name.clone(), create_selector(pool)))
        .collect();
    cfg.ui.enabled = true;
    cfg.ui.path = "/_gateway".to_string();
    cfg.admin.enabled = true;
    cfg.master_access_token = master.clone();
    cfg.llm = llm_cfg.clone();

    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let health = Arc::new(HealthChecker::new());
    let llm = Arc::new(LlmRouter::new(
        llm_cfg.clone(),
        pool_selectors,
        storage.clone(),
        metrics.clone(),
    ));
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), HashMap::new()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        llm_cfg,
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
        ProxyService::routes_from_config(&[], &HashMap::new()),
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
        master_access_token: master,
        config: cfg.clone(),
        config_path: "test.toml".to_string(),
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
    let app = app
        .layer(middleware::from_fn_with_state(
            state.clone(),
            master_access_token_guard,
        ))
        .with_state(state);

    (app, storage)
}

#[tokio::test]
async fn test_llm_fallback_cross_format_and_virtual_keys() {
    // 1. Mock Tier 1 (OpenAI) that always returns 429 rate limit
    let tier1_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error": {"message": "rate limit hit"}})),
            )
        }),
    ))
    .await;

    // 2. Mock Tier 2 (Anthropic) handling both non-streaming and streaming
    let tier2_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(|Json(body): Json<Value>| async move {
            let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
            if stream {
                let sse = concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":90,\"cache_creation_input_tokens\":0}}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello \"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Anthropic!\"}}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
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
                            "id": "msg_test_1",
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "text", "text": "Fallback succeeded!"}],
                            "stop_reason": "end_turn",
                            "usage": {"input_tokens": 100, "output_tokens": 50}
                        })
                        .to_string(),
                    ))
                    .unwrap()
            }
        }),
    ))
    .await;

    // 3. Mock OpenAI provider for Anthropic ingress test + Gemini mock
    let oa_ok_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-ok",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "From OpenAI"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
            }))
        }),
    ))
    .await;

    let gemini_url = spawn_mock_server(Router::new().route(
        "/v1beta/models/gemini-2.5-flash:generateContent",
        post(|| async {
            Json(json!({
                "candidates": [{
                    "content": {"role": "model", "parts": [{"text": "Hello from Gemini"}]},
                    "finishReason": "STOP"
                }],
                "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 6, "totalTokenCount": 18}
            }))
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "tier1_oa".to_string(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/v1", tier1_url),
            api_key: Some("k1".into()),
            api_key_limits: Default::default(),
            account_id: None,
            api_keys: vec![],
            key_strategy: Default::default(),
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "tier2_ant".to_string(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Anthropic,
            base_url: tier2_url,
            api_key: Some("k2".into()),
            api_key_limits: Default::default(),
            account_id: None,
            api_keys: vec![],
            key_strategy: Default::default(),
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "oa_direct".to_string(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/v1", oa_ok_url),
            api_key: Some("k3".into()),
            api_key_limits: Default::default(),
            account_id: None,
            api_keys: vec![],
            key_strategy: Default::default(),
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );
    providers.insert(
        "gem".to_string(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Gemini,
            base_url: gemini_url,
            api_key: Some("k4".into()),
            api_key_limits: Default::default(),
            account_id: None,
            api_keys: vec![],
            key_strategy: Default::default(),
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let llm_cfg = LlmConfig {
        enabled: true,
        path_prefix: "/v1".to_string(),
        db_path: ":memory:".to_string(),
        default_timeout_seconds: 10,
        default_cooldown_seconds: 60,
        default_max_retries: 3,
        default_vision_fallback_model: None,
        default_audio_fallback_model: None,
        prompt_cache_pricing: HashMap::new(),
        auto_routing: None,
        providers,
        models: vec![
            LlmModelConfig {
                id: "smart-combo".to_string(),
                aliases: vec!["gpt-4o".to_string()],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![
                    LlmModelTarget {
                        combo: None,
                        provider: "tier1_oa".to_string(),
                        model: "gpt-4o".to_string(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 2.5,
                        output_cost_per_million: 10.0,
                        supports_vision: true,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    },
                    LlmModelTarget {
                        combo: None,
                        provider: "tier2_ant".to_string(),
                        model: "claude-3-5-sonnet-latest".to_string(),
                        priority: 2,
                        weight: 1,
                        input_cost_per_million: 1000.0,
                        output_cost_per_million: 1000.0,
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
                id: "claude-via-oa".to_string(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    combo: None,
                    provider: "oa_direct".to_string(),
                    model: "gpt-4o-mini".to_string(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 1.0,
                    output_cost_per_million: 2.0,
                    supports_vision: true,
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
                id: "gem-flash".to_string(),
                aliases: vec![],
                strategy: LlmRoutingStrategy::Priority,
                targets: vec![LlmModelTarget {
                    combo: None,
                    provider: "gem".to_string(),
                    model: "gemini-2.5-flash".to_string(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.1,
                    output_cost_per_million: 0.4,
                    supports_vision: true,
                    supports_audio: true,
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
    };

    let master = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".to_string(),
        tokens: vec!["Bearer master-secret".to_string()],
        password_hash: None,
    };

    let (app, storage) = build_test_router(llm_cfg, master);

    // Create a Virtual API Key restricted to `smart-combo` and budget $0.05
    let create_req = Request::builder()
        .method(Method::POST)
        .uri("/_gateway/api/llm/keys")
        .header("Authorization", "Bearer master-secret")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "test-client",
                "allowed_models": ["smart-combo"],
                "max_budget_usd": 0.05
            })
            .to_string(),
        ))
        .unwrap();
    let create_resp = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: Value =
        serde_json::from_slice(&create_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let vkey = created_json["raw_key"].as_str().unwrap().to_string();
    assert!(vkey.starts_with("sk-og-"));

    // A. Missing token -> 401
    let unauth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // B. GET /v1/models with Virtual Key -> only shows allowed model `smart-combo`
    let models_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/models")
                .header("Authorization", format!("Bearer {}", vkey))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models_resp.status(), StatusCode::OK);
    let models_json: Value =
        serde_json::from_slice(&models_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(models_json["data"].as_array().unwrap().len(), 1);
    assert_eq!(models_json["data"][0]["id"], "smart-combo");

    // C. Disallowed model -> 403
    let forbidden_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("Authorization", format!("Bearer {}", vkey))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gem-flash", "messages": [{"role":"user","content":"hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden_resp.status(), StatusCode::FORBIDDEN);

    // D. POST /v1/chat/completions on `smart-combo`: Tier 1 returns 429 -> falls back to Tier 2 Anthropic!
    let chat_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("Authorization", format!("Bearer {}", vkey))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-combo",
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);
    assert_eq!(
        chat_resp.headers().get("x-open-gateway-provider").unwrap(),
        "tier2_ant"
    );
    assert_eq!(
        chat_resp.headers().get("x-open-gateway-fallbacks").unwrap(),
        "1"
    );
    let request_id = chat_resp.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap();
    let attempts_uri = format!("/_gateway/api/llm/logs/{request_id}/attempts");
    let attempts_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&attempts_uri)
                .header("Authorization", "Bearer master-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(attempts_resp.status(), StatusCode::OK);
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
    assert_eq!(attempts.len(), 2);
    for (index, (provider, status)) in [("tier1_oa", 429), ("tier2_ant", 200)].iter().enumerate() {
        let attempt = &attempts[index];
        assert_eq!(attempt["request_id"], request_id);
        assert_eq!(attempt["ordinal"], index + 1);
        assert_eq!(attempt["provider"], *provider);
        assert_eq!(attempt["status_code"], *status);
        assert!(attempt["latency_ms"].as_f64().unwrap() >= 0.0);
    }
    let chat_json: Value =
        serde_json::from_slice(&chat_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        chat_json["choices"][0]["message"]["content"],
        "Fallback succeeded!"
    );

    // E. Because Tier 2 cost was $0.15 > $0.05 budget, next request with that Virtual Key is rejected with 429!
    let over_budget_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("Authorization", format!("Bearer {}", vkey))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-combo",
                        "messages": [{"role": "user", "content": "hello again"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(over_budget_resp.status(), StatusCode::TOO_MANY_REQUESTS);

    // F. A bounded stream settles the provider's final usage on the virtual key.
    let stream_key = storage
        .create_virtual_key(
            serde_json::from_value(json!({
                "name":"stream-budget","max_budget_usd":10.0
            }))
            .unwrap(),
        )
        .unwrap();
    let stream_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("Authorization", format!("Bearer {}", stream_key.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-combo",
                        "stream": true,
                        "max_tokens": 100,
                        "messages": [{"role": "user", "content": "stream test"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let stream_id = stream_resp.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let stream_text = String::from_utf8(
        stream_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(stream_text.contains("chat.completion.chunk"));
    assert!(stream_text.contains("Anthropic!"));
    assert!(stream_text.contains("[DONE]"));

    let stream_attempts = storage.query_provider_attempts(&stream_id).unwrap();
    let last_attempt = stream_attempts.last().unwrap();
    assert_eq!(last_attempt.provider, "tier2_ant");
    assert_eq!(last_attempt.outcome, "success");

    let stream_logs = storage
        .query_usage_logs(&open_gateway::storage::UsageLogFilter {
            virtual_key_id: Some(stream_key.record.id.clone()),
            ..Default::default()
        })
        .unwrap();
    let row = &stream_logs.rows[0];
    assert_eq!(row.prompt_tokens, 10);
    assert_eq!(row.completion_tokens, 5);
    let cache = row.prompt_cache.unwrap();
    assert_eq!(cache.usage.cache_read_input_tokens, 90);
    assert!(cache.upstream_cost_estimate_usd.is_none());

    let stream_spend = storage
        .get_virtual_key(&stream_key.record.id)
        .unwrap()
        .unwrap()
        .spend_usd;
    assert!((stream_spend - 0.015).abs() < 1e-9);

    // G. Anthropic ingress `/v1/messages` -> OpenAI upstream
    let ant_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/messages")
                .header("x-api-key", "Bearer master-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "claude-via-oa",
                        "max_tokens": 128,
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ant_resp.status(), StatusCode::OK);
    let ant_json: Value =
        serde_json::from_slice(&ant_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(ant_json["type"], "message");
    assert_eq!(ant_json["content"][0]["text"], "From OpenAI");

    // H. Gemini provider translation
    let gem_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("Authorization", "Bearer master-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gem-flash",
                        "messages": [{"role": "user", "content": "hi gemini"}]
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
    assert_eq!(
        gem_json["choices"][0]["message"]["content"],
        "Hello from Gemini"
    );

    // I. Embedded UI page loads without token & injects base path, and usage summary has records
    let ui_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(ui_html.contains("window.__OPEN_GATEWAY_BASE__ = \"/_gateway\";"));

    let summary = storage.get_usage_summary(24).unwrap();
    assert!(summary.total_requests >= 3);
    assert!(summary.fallback_requests >= 1);
}

#[tokio::test]
async fn test_provider_multi_key_load_balancing_and_failover() {
    use axum::http::HeaderMap;
    use open_gateway::config::{ApiKeyStrategy, ProviderApiKeyConfig};
    use std::sync::atomic::{AtomicBool, Ordering};

    let key1_rate_limited = Arc::new(AtomicBool::new(false));
    let flag = key1_rate_limited.clone();

    let mock_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let rate_limit = flag.load(Ordering::Relaxed);
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer sk-multi-1" && rate_limit {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error": {"message": "key 1 rate limited"}})),
                    )
                        .into_response();
                }
                Json(json!({
                    "id": "chatcmpl-mk",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": format!("served by {}", auth)},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                }))
                .into_response()
            }
        }),
    ))
    .await;

    let mut providers = HashMap::new();
    providers.insert(
        "oa_multi".to_string(),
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
                    label: Some("acct-a".into()),
                    key: "sk-multi-1".into(),
                    account_id: None,
                    limits: Default::default(),
                    weight: 1,
                    enabled: true,
                },
                ProviderApiKeyConfig {
                    label: Some("acct-b".into()),
                    key: "sk-multi-2".into(),
                    account_id: None,
                    limits: Default::default(),
                    weight: 1,
                    enabled: true,
                },
            ],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let llm_cfg = LlmConfig {
        enabled: true,
        path_prefix: "/v1".to_string(),
        db_path: ":memory:".to_string(),
        default_timeout_seconds: 10,
        default_cooldown_seconds: 60,
        default_max_retries: 2,
        default_vision_fallback_model: None,
        default_audio_fallback_model: None,
        prompt_cache_pricing: HashMap::new(),
        auto_routing: None,
        providers,
        models: vec![LlmModelConfig {
            id: "multi-model".to_string(),
            aliases: vec![],
            strategy: LlmRoutingStrategy::Priority,
            targets: vec![LlmModelTarget {
                combo: None,
                provider: "oa_multi".to_string(),
                model: "gpt-4o-mini".to_string(),
                priority: 1,
                weight: 1,
                input_cost_per_million: 0.15,
                output_cost_per_million: 0.6,
                supports_vision: true,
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
    };

    let (app, _) = build_test_router(llm_cfg, MasterAccessTokenConfig::default());

    let send_chat = || async {
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"model": "multi-model", "messages": [{"role":"user","content":"hi"}]})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    };

    // 1. Round-robin alternates acct-a -> acct-b
    let r1 = send_chat().await;
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(
        r1.headers().get("x-open-gateway-key-label").unwrap(),
        "acct-a"
    );

    let r2 = send_chat().await;
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(
        r2.headers().get("x-open-gateway-key-label").unwrap(),
        "acct-b"
    );

    // 2. When acct-a hits 429, it automatically fails over to acct-b on the same provider and cools down acct-a!
    key1_rate_limited.store(true, Ordering::Relaxed);
    let r3 = send_chat().await;
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(
        r3.headers().get("x-open-gateway-key-label").unwrap(),
        "acct-b"
    );

    // 3. Subsequent calls skip cooled-down acct-a and go straight to acct-b
    let r4 = send_chat().await;
    assert_eq!(r4.status(), StatusCode::OK);
    assert_eq!(
        r4.headers().get("x-open-gateway-key-label").unwrap(),
        "acct-b"
    );

    // 4. Health API reports acct-a in cooldown and acct-b healthy (without exposing raw secret)
    let health_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/provider-keys/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health_json: Value =
        serde_json::from_slice(&health_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let arr = health_json.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["label"], "acct-a");
    assert_eq!(arr[0]["healthy"], false);
    assert_eq!(arr[1]["label"], "acct-b");
    assert_eq!(arr[1]["healthy"], true);
}

#[tokio::test]
async fn test_zero_downtime_config_hot_swap_keeps_inflight_stream_alive() {
    use bytes::Bytes;
    use futures::StreamExt;
    use open_gateway::config::{ApiKeyStrategy, ProviderApiKeyConfig};
    use open_gateway::server::LiveGateway;
    use tokio::sync::Notify;

    let chunk1_sent = Arc::new(Notify::new());
    let chunk1_sent_srv = chunk1_sent.clone();

    let slow_mock_url = spawn_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let notify = chunk1_sent_srv.clone();
            async move {
                let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                if stream {
                    let s = async_stream_body(notify);
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(s)
                        .unwrap()
                } else {
                    Json(json!({
                        "id": "chatcmpl-v2",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "v2 ready"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
                    }))
                    .into_response()
                }
            }
        }),
    ))
    .await;

    fn async_stream_body(notify: Arc<Notify>) -> Body {
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        tokio::spawn(async move {
            let c1 = "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"part1-\"}}]}\n\n";
            let _ = tx.send(Ok(Bytes::from(c1))).await;
            notify.notify_one();
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let c2 = "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"part2\"}}]}\n\ndata: [DONE]\n\n";
            let _ = tx.send(Ok(Bytes::from(c2))).await;
        });
        Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    let tmp_cfg = tempfile::NamedTempFile::new().unwrap();
    let cfg_path = tmp_cfg.path().to_string_lossy().to_string();

    let mut providers = HashMap::new();
    providers.insert(
        "mock".to_string(),
        LlmProviderConfig {
            host: None,
            code_assist: false,
            native_tools: Vec::new(),
            format: ProviderFormat::Openai,
            base_url: format!("{}/v1", slow_mock_url),
            account_id: None,
            api_key: None,
            api_key_limits: Default::default(),
            api_keys: vec![ProviderApiKeyConfig {
                label: Some("k1".into()),
                key: "sk-test".into(),
                account_id: None,
                limits: Default::default(),
                weight: 1,
                enabled: true,
            }],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            timeout_seconds: Some(5),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            description: None,
            enabled: true,
        },
    );

    let mut initial_cfg = GatewayConfig::default();
    initial_cfg.admin.enabled = true;
    initial_cfg.llm = LlmConfig {
        enabled: true,
        path_prefix: "/v1".to_string(),
        db_path: ":memory:".to_string(),
        default_timeout_seconds: 10,
        default_cooldown_seconds: 60,
        default_max_retries: 1,
        default_vision_fallback_model: None,
        default_audio_fallback_model: None,
        prompt_cache_pricing: HashMap::new(),
        auto_routing: None,
        providers,
        models: vec![LlmModelConfig {
            id: "model-v1".to_string(),
            aliases: vec![],
            strategy: LlmRoutingStrategy::Priority,
            targets: vec![LlmModelTarget {
                combo: None,
                provider: "mock".to_string(),
                model: "gpt-v1".to_string(),
                priority: 1,
                weight: 1,
                input_cost_per_million: 0.0,
                output_cost_per_million: 0.0,
                supports_vision: true,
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
    };

    std::fs::write(&cfg_path, toml::to_string_pretty(&initial_cfg).unwrap()).unwrap();

    let (restart_tx, mut restart_rx) = watch::channel(false);
    let live = LiveGateway::new(cfg_path, initial_cfg.clone(), None, restart_tx).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, live.outer_router().into_make_service())
            .await
            .unwrap();
    });
    let gw_url = format!("http://{}", addr);
    let client = reqwest::Client::new();

    // 1. Start slow SSE stream on model-v1 and wait until chunk 1 arrives
    let stream_resp = client
        .post(format!("{}/v1/chat/completions", gw_url))
        .json(&json!({
            "model": "model-v1",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), reqwest::StatusCode::OK);
    chunk1_sent.notified().await;

    // 2. While stream is in-flight, update config via POST /admin/config adding model-v2
    let mut updated_cfg = initial_cfg.clone();
    updated_cfg.llm.models.push(LlmModelConfig {
        id: "model-v2".to_string(),
        aliases: vec![],
        strategy: LlmRoutingStrategy::Priority,
        targets: vec![LlmModelTarget {
            combo: None,
            provider: "mock".to_string(),
            model: "gpt-v2".to_string(),
            priority: 1,
            weight: 1,
            input_cost_per_million: 0.0,
            output_cost_per_million: 0.0,
            supports_vision: true,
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
    });

    let save_resp = client
        .post(format!("{}/admin/config", gw_url))
        .json(&updated_cfg)
        .send()
        .await
        .unwrap();
    assert_eq!(save_resp.status(), reqwest::StatusCode::OK);
    let save_json: Value = save_resp.json().await.unwrap();
    assert_eq!(save_json["mode"], "hot_swapped");
    // Listener restart must NOT have been triggered!
    assert!(!*restart_rx.borrow_and_update());

    // 3. New model-v2 is immediately active with zero downtime
    let v2_resp = client
        .post(format!("{}/v1/chat/completions", gw_url))
        .json(&json!({
            "model": "model-v2",
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(v2_resp.status(), reqwest::StatusCode::OK);
    let v2_json: Value = v2_resp.json().await.unwrap();
    assert_eq!(v2_json["choices"][0]["message"]["content"], "v2 ready");

    // 4. Original in-flight SSE stream finishes cleanly with both part1 and part2!
    let mut full_stream = String::new();
    let mut byte_stream = stream_resp.bytes_stream();
    while let Some(chunk) = byte_stream.next().await {
        full_stream.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    assert!(full_stream.contains("part1-"), "stream={}", full_stream);
    assert!(full_stream.contains("part2"), "stream={}", full_stream);
    assert!(full_stream.contains("[DONE]"), "stream={}", full_stream);
}

#[tokio::test]
async fn bounded_chats_cannot_reserve_the_same_budget_twice() {
    use tokio::sync::Notify;
    use tokio::time::{timeout, Duration};

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let upstream = spawn_mock_server(Router::new().route("/chat/completions", post({
        let entered = entered.clone();
        let release = release.clone();
        move || {
            let entered = entered.clone();
            let release = release.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                Json(json!({
                    "choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}
                }))
            }
        }
    }))).await;
    let llm: LlmConfig = serde_json::from_value(json!({
        "enabled":true, "providers":{"mock":{"base_url":upstream}},
        "models":[{"id":"paid","targets":[{"provider":"mock","model":"paid",
            "output_cost_per_million":1000.0, "input_cost_per_million":0.01}]}]
    }))
    .unwrap();
    let master: MasterAccessTokenConfig = serde_json::from_value(json!({
        "enabled":true,"tokens":["Bearer admin"]
    }))
    .unwrap();
    let (app, storage) = build_test_router(llm, master);
    let key = storage
        .create_virtual_key(
            serde_json::from_value(json!({
                "name":"budget-test", "max_budget_usd":0.11
            }))
            .unwrap(),
        )
        .unwrap();
    let send = || {
        app.clone().oneshot(
            Request::post("/v1/chat/completions")
                .header("authorization", format!("Bearer {}", key.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model":"paid","max_tokens":100,
            "messages":[{"role":"user","content":"hi"}]})
                    .to_string(),
                ))
                .unwrap(),
        )
    };
    let first = tokio::spawn(send());
    timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let competing = timeout(Duration::from_secs(3), send())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(competing.status(), StatusCode::TOO_MANY_REQUESTS);
    release.notify_one();
    assert_eq!(first.await.unwrap().unwrap().status(), StatusCode::OK);
    let spent = storage
        .get_virtual_key(&key.record.id)
        .unwrap()
        .unwrap()
        .spend_usd;
    assert!((spent - 0.00200001).abs() < 1e-9);
    release.notify_one();
    assert_eq!(send().await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn gemini_ai_studio_chat_native_and_sse() {
    use axum::{
        body::Bytes,
        http::{HeaderMap, Uri},
    };
    use futures::StreamExt;
    use open_gateway::storage::UsageLogFilter;
    use tokio::sync::Notify;

    const PROVIDER_KEY: &str = "mock-ai-studio-credential";
    const GATEWAY_KEY: &str = "gateway-credential";

    let native_request = json!({
        "contents": [
            {"role": "user", "parts": [{"text": "My name is An."}]},
            {"role": "model", "parts": [{"text": "Hello, An."}]},
            {"role": "user", "parts": [{"text": "What is my name?"}, {"text": "Answer briefly."}]}
        ],
        "systemInstruction": {"parts": [{"text": "Be concise."}]},
        "generationConfig": {"maxOutputTokens": 64, "temperature": 0.4, "topP": 0.9}
    });
    let native_response = json!({
        "candidates": [{
            "index": 0, "content": {"role": "model", "parts": [{"text": "An"}]},
            "finishReason": "STOP"
        }],
        "usageMetadata": {"promptTokenCount": 20, "cachedContentTokenCount": 16, "candidatesTokenCount": 2, "totalTokenCount": 22}
    });

    let release_stream = Arc::new(Notify::new());
    let mock = Router::new().route("/v1beta/models/:model_action", post({
        let expected = native_request.clone();
        let response = native_response.clone();
        let release = release_stream.clone();
        move |headers: HeaderMap, uri: Uri, Json(payload): Json<Value>| async move {
            assert_eq!(headers["x-goog-api-key"], PROVIDER_KEY);
            assert!(!headers.contains_key("authorization"));

            match uri.path() {
                "/v1beta/models/gemini-configured:generateContent" => {
                    assert!(uri.query().is_none());
                    if payload["contents"][0]["parts"][0]["text"] == "Hello from chat" {
                        assert_eq!(payload["contents"], json!([
                            {"role": "user", "parts": [{"text": "Hello from chat"}]}
                        ]));
                        assert_eq!(payload["generationConfig"]["temperature"], 0.4);
                    } else {
                        assert_eq!(payload, expected);
                    }
                    Json(response).into_response()
                }
                "/v1beta/models/gemini-configured:streamGenerateContent" => {
                    assert_eq!(uri.query(), Some("alt=sse"));
                    assert_eq!(payload, expected);

                    // Split a UTF-8 character over HTTP chunks and a JSON object over SSE data lines.
                    let first = concat!(
                        ": comment\r\n",
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\r\n",
                        "data: \"parts\":[{\"text\":\"Chào\"}]}}]}\r\n\r\n"
                    );
                    let split = first.find('à').unwrap() + 1;
                    let (a, b) = first.as_bytes().split_at(split);
                    let chunks = futures::stream::iter([a, b].map(|part| {
                        Ok::<_, std::io::Error>(Bytes::from_static(part))
                    }));
                    let last = futures::stream::once(async move {
                        release.notified().await;
                        Ok(Bytes::from_static(concat!(
                            "data: {\"candidates\":[{\"finishReason\":\"STOP\"}],",
                            "\"usageMetadata\":{\"promptTokenCount\":20,\"cachedContentTokenCount\":16,\"candidatesTokenCount\":2,\"totalTokenCount\":22}}\n\n"
                        ).as_bytes()))
                    });
                    ([("content-type", "text/event-stream")], Body::from_stream(chunks.chain(last))).into_response()
                }
                "/v1beta/models/gemini-denied:streamGenerateContent" => {
                    assert_eq!(uri.query(), Some("alt=sse"));
                    (StatusCode::FORBIDDEN, Json(json!({"error": {
                        "code": 403, "status": "PERMISSION_DENIED",
                        "message": format!("Rejected credential {PROVIDER_KEY}")
                    }}))).into_response()
                }
                path => panic!("unexpected Gemini upstream path: {path}"),
            }
        }
    }));
    let mock_url = spawn_mock_server(mock).await;

    let config: GatewayConfig = toml::from_str(&format!(
        r#"
[llm]
enabled = true
path_prefix = "/ai/v1beta"
default_max_retries = 0

[llm.providers.other]
format = "openai"
base_url = "{mock_url}"

[llm.providers.studio]
format = "gemini"
base_url = "{mock_url}/v1beta/"
api_key = "{PROVIDER_KEY}"

[llm.prompt_cache_pricing."studio/gemini-configured"]
input_per_million = 1.0
cache_read_per_million = 0.1
output_per_million = 4.0

[[llm.models]]
id = "studio-flash"
aliases = ["studio-alias"]
[[llm.models.targets]]
provider = "studio"
model = "gemini-configured"

[[llm.models]]
id = "mixed"
[[llm.models.targets]]
provider = "other"
model = "should-not-receive-native"
priority = 1
[[llm.models.targets]]
provider = "studio"
model = "gemini-configured"
priority = 2

[[llm.models]]
id = "denied"
[[llm.models.targets]]
provider = "studio"
model = "gemini-denied"
"#
    ))
    .unwrap();
    let master = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".into(),
        tokens: vec![format!("Bearer {GATEWAY_KEY}")],
        password_hash: None,
    };
    let (app, storage) = build_test_router(config.llm, master);
    let post_request = |path: &'static str, header: &'static str, token: &str, body: &Value| {
        let app = app.clone();
        let req = Request::post(path)
            .header(header, token)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        async move { app.oneshot(req).await.unwrap() }
    };

    let chat = post_request(
        "/ai/v1beta/chat/completions",
        "authorization",
        &format!("Bearer {GATEWAY_KEY}"),
        &json!({
            "model": "studio-alias",
            "messages": [{"role": "user", "content": "Hello from chat"}],
            "temperature": 0.4
        }),
    )
    .await;
    assert_eq!(chat.status(), StatusCode::OK);
    assert_eq!(chat.headers()["x-open-gateway-model"], "gemini-configured");
    let chat: Value =
        serde_json::from_slice(&chat.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(chat["model"], "studio-alias");
    assert_eq!(chat["object"], "chat.completion");
    assert_eq!(
        chat["choices"][0]["message"],
        json!({"role": "assistant", "content": "An"})
    );
    assert_eq!(chat["usage"]["total_tokens"], 22);

    let native = post_request(
        "/ai/v1beta/models/mixed:generateContent",
        "x-goog-api-key",
        GATEWAY_KEY,
        &native_request,
    )
    .await;
    assert_eq!(native.status(), StatusCode::OK);
    let native: Value =
        serde_json::from_slice(&native.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(native, native_response);

    let stream = post_request(
        "/ai/v1beta/models/studio-alias:streamGenerateContent?alt=sse",
        "x-goog-api-key",
        GATEWAY_KEY,
        &native_request,
    )
    .await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(stream.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let mut body = stream.into_body();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let first = std::str::from_utf8(&first).unwrap();
    let first: Value = serde_json::from_str(first.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(
        first["candidates"][0]["content"]["parts"][0]["text"],
        "Chào"
    );
    release_stream.notify_one();
    let remaining = body.collect().await.unwrap().to_bytes();
    let remaining = std::str::from_utf8(&remaining).unwrap();
    let (event, end) = remaining.split_once("\n\n").unwrap();
    assert!(end.is_empty());
    let last: Value = serde_json::from_str(event.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(last["candidates"][0]["finishReason"], "STOP");
    assert_eq!(last["usageMetadata"]["totalTokenCount"], 22);

    for (path, token, status, google_status) in [
        (
            "/ai/v1beta/models/denied:streamGenerateContent?alt=sse",
            GATEWAY_KEY,
            StatusCode::FORBIDDEN,
            "PERMISSION_DENIED",
        ),
        (
            "/ai/v1beta/models/missing:generateContent",
            GATEWAY_KEY,
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
        ),
        (
            "/ai/v1beta/models/studio-flash:generateContent",
            PROVIDER_KEY,
            StatusCode::UNAUTHORIZED,
            "UNAUTHENTICATED",
        ),
    ] {
        let response = post_request(path, "x-goog-api-key", token, &native_request).await;
        assert_eq!(response.status(), status);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(!std::str::from_utf8(&bytes).unwrap().contains(PROVIDER_KEY));
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["error"]["code"], status.as_u16());
        assert_eq!(error["error"]["status"], google_status);
    }
    let logs = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    let completed: Vec<_> = logs
        .rows
        .iter()
        .filter(|row| row.status_code == 200)
        .collect();
    assert_eq!(completed.len(), 3);
    assert!(completed
        .iter()
        .any(|row| row.ingress_format == "gemini" && row.stream));
    for row in completed {
        let cache = row.prompt_cache.unwrap();
        assert_eq!(row.total_tokens, 22);
        assert_eq!(cache.usage.uncached_input_tokens, 4);
        assert_eq!(cache.usage.cache_read_input_tokens, 16);
        assert_eq!(cache.usage.cache_write_input_tokens, 0);
        assert!((cache.upstream_cost_estimate_usd.unwrap() - 0.0000136).abs() < 1e-10);
        assert!((cache.cache_savings_estimate_usd.unwrap() - 0.0000144).abs() < 1e-10);
        assert_eq!(
            row.cost_usd, 0.0,
            "upstream price sheet must not affect existing billing"
        );
    }
    assert!(logs
        .rows
        .iter()
        .filter(|row| row.status_code >= 400)
        .all(|row| row.prompt_cache.is_none()));
    let rows = storage
        .export_usage_logs(&UsageLogFilter {
            status_class: Some("2xx".into()),
            ..Default::default()
        })
        .unwrap();
    let csv = open_gateway::storage::usage_logs_to_csv(&rows);
    assert!(csv.lines().skip(1).all(|line| line.contains(",4,16,0,,")));
    assert!(logs.rows.iter().all(|row| row
        .error_message
        .as_deref()
        .is_none_or(|message| !message.contains(PROVIDER_KEY))));
}

#[tokio::test]
async fn upstream_key_quotas_skip_without_sending_and_reset_independently() {
    use axum::http::HeaderMap;

    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mock = spawn_mock_server(Router::new().route("/chat/completions", post({
        let calls = calls.clone();
        move |headers: HeaderMap| async move {
            let key = headers["authorization"].to_str().unwrap().to_owned();
            calls.lock().unwrap().push(key);
            Json(json!({
                "choices": [{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":4,"completion_tokens":0,"total_tokens":4}
            }))
        }
    }))).await;
    let cfg: GatewayConfig = toml::from_str(&format!(
        r#"
[api_key_pools.shared]
keys = [
    {{ key = "daily-key", limits = {{ rpd = 1 }} }},
    {{ key = "token-key", limits = {{ max_tokens = 4 }} }},
]
[llm]
enabled = true
default_max_retries = 0
[llm.providers.primary]
base_url = "{mock}"
api_key_pool = "shared"
[llm.providers.backup]
base_url = "{mock}"
api_key = "budget-key"
api_key_limits = {{ max_budget_usd = 0.000004 }}
[[llm.models]]
id = "limited"
[[llm.models.targets]]
provider = "primary"
model = "model"
priority = 1
[[llm.models.targets]]
provider = "backup"
model = "model"
priority = 2
input_cost_per_million = 1.0
"#
    ))
    .unwrap();
    let master = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".into(),
        tokens: vec!["Bearer test-master".into()],
        password_hash: None,
    };
    let (app, storage) = build_test_router_with_config(cfg, master);
    let chat = || {
        app.clone().oneshot(
            Request::post("/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model":"limited","messages":[{"role":"user","content":"hello"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
    };

    for expected_provider in ["primary", "primary", "backup"] {
        let response = chat().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["x-open-gateway-provider"],
            expected_provider
        );
    }
    let exhausted = chat().await.unwrap();
    assert_eq!(exhausted.status(), StatusCode::TOO_MANY_REQUESTS);
    let id = exhausted.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap();
    assert!(storage.query_provider_attempts(id).unwrap().is_empty());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["Bearer daily-key", "Bearer token-key", "Bearer budget-key"]
    );

    let response = app
        .clone()
        .oneshot(
            Request::get("/_gateway/api/llm/provider-keys/health")
                .header("authorization", "Bearer test-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let snapshot: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let keys = snapshot.as_array().unwrap();
    assert_eq!(keys.len(), 3);
    assert!(keys
        .iter()
        .all(|key| key["quota_counters"][0]["exhausted"] == true));
    let daily = keys
        .iter()
        .find(|key| key["pool"] == "shared" && key["key_index"] == 0)
        .unwrap();
    let reset_request = |counter| {
        Request::post("/_gateway/api/llm/provider-keys/quota/reset")
            .header("authorization", "Bearer test-master")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"quota_id":daily["quota_id"],"counter":counter}).to_string(),
            ))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(reset_request("tpm"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.clone()
            .oneshot(reset_request("rpd"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(chat().await.unwrap().status(), StatusCode::OK);
    assert_eq!(calls.lock().unwrap().last().unwrap(), "Bearer daily-key");
}

#[tokio::test]
async fn gemini_decisions_returns_native_answers_and_usage() {
    use axum::http::HeaderMap;
    use open_gateway::storage::UsageLogFilter;

    let request = json!({
        "model": "support-decision",
        "input": [{"type":"text","text":"A customer received a cracked mug."}],
        "questions": {
            "damaged": {"type":"noul","instructions":"Is the item damaged?"},
            "queue": {"type":"choice","instructions":"Choose the support queue",
                      "criteria":{"replacement":"Product is damaged","general":"Other"}},
            "impact": {"type":"score","instructions":"Score the impact","levels":["low","high"]}
        }
    });
    let expected = json!({
        "answers": {
            "damaged": {"type":"noul","noul":0.98,"confidence":0.98},
            "queue": {"type":"choice","choice":"replacement","probabilities":{"replacement":0.96,"general":0.04},"confidence":0.96},
            "impact": {"type":"score","score":0.9,"probabilities":[0.1,0.9],"legend":["low","high"],"confidence":0.9}
        },
        "usage": {"total_input_tokens":123,"total_output_tokens":0,"total_tokens":123}
    });
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mock = spawn_mock_server(Router::new().route(
        "/v1beta/decisions",
        post({
            let mut upstream_request = request.clone();
            upstream_request["model"] = json!("gemini-decision-1");
            let response = expected.clone();
            let calls = calls.clone();
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["x-goog-api-key"], "studio-provider-key");
                assert!(!headers.contains_key("authorization"));
                assert_eq!(body, upstream_request);
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Json(response)
            }
        }),
    ))
    .await;

    let config: GatewayConfig = toml::from_str(&format!(
        r#"
[llm]
enabled = true
default_max_retries = 0
[llm.providers.studio]
format = "gemini"
base_url = "{mock}/v1"
api_key = "studio-provider-key"
[[llm.models]]
id = "support-decision"
[[llm.models.targets]]
provider = "studio"
model = "models/gemini-decision-1"
priority = 1
input_cost_per_million = 0.1
"#
    ))
    .unwrap();
    let master = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".into(),
        tokens: vec!["Bearer test-master".into()],
        password_hash: None,
    };
    let (app, storage) = build_test_router_with_config(config, master);
    let send = |path, key: Option<&str>, payload: Value| {
        let mut req = Request::post(path).header("content-type", "application/json");
        if let Some(key) = key {
            req = req.header("x-goog-api-key", key);
        }
        app.clone()
            .oneshot(req.body(Body::from(payload.to_string())).unwrap())
    };

    let unauthorized = send("/v1/decisions", None, request.clone()).await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let malformed = send(
        "/v1/decisions",
        Some("test-master"),
        json!({"model":"support-decision","input":"x","questions":{}}),
    )
    .await
    .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let wrong_endpoint = send(
        "/v1/models/studio%2Fgemini-decision-1:generateContent",
        Some("test-master"),
        json!({"contents":[]}),
    )
    .await
    .unwrap();
    assert_eq!(wrong_endpoint.status(), StatusCode::NOT_FOUND);
    let unified_alias = app.clone().oneshot(
        Request::post("/v1/jev/decide")
            .header("x-goog-api-key", "test-master")
            .header("content-type", "application/json")
            .body(Body::from(json!({
                "model": "studio/gemini-decision-1",
                "state": [{"type":"text","text":"A customer received a cracked mug."}],
                "questions": {
                    "damaged": {"type":"noul","instructions":"Is the item damaged?"},
                    "queue": {"type":"choice","instructions":"Choose the support queue",
                              "criteria":{"replacement":"Product is damaged","general":"Other"}},
                    "impact": {"type":"score","instructions":"Score the impact","levels":["low","high"]}
                }
            }).to_string())).unwrap(),
    ).await.unwrap();
    assert_eq!(unified_alias.status(), StatusCode::OK);
    let alias_body: Value = serde_json::from_slice(
        &unified_alias
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(alias_body["answers"], expected["answers"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let response = send("/v1/decisions", Some("test-master"), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-open-gateway-provider"], "studio");
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body["id"].as_str().unwrap_or("").starts_with("dec_"));
    assert_eq!(body["model"], "support-decision");
    assert_eq!(body["provider"], "studio");
    assert_eq!(body["provider_model"], "models/gemini-decision-1");
    assert_eq!(body["answers"], expected["answers"]);
    assert_eq!(body["usage"]["total_tokens"], 123);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let logs = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(logs.rows.len(), 2);
    assert_eq!(logs.rows[0].ingress_format, "decision");
    assert_eq!(logs.rows[0].prompt_tokens, 123);
    assert_eq!(logs.rows[0].completion_tokens, 0);
    assert!((logs.rows[0].cost_usd - 0.0000123).abs() < 1e-12);
}

#[tokio::test]
async fn provider_key_diagnostics_probe_exact_saved_keys() {
    use axum::{http::HeaderMap, routing::get};
    use std::sync::Mutex;

    let calls = Arc::new(Mutex::new(Vec::new()));
    let upstream = spawn_mock_server(Router::new().route(
        "/v1beta/models",
        get({
            let calls = calls.clone();
            move |headers: HeaderMap| async move {
                let key = headers["x-goog-api-key"].to_str().unwrap();
                calls.lock().unwrap().push(key.to_owned());
                match key {
                    "valid-studio-test-key" => (StatusCode::OK, Json(json!({"models": []}))),
                    "invalid-studio-test-key" => (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": {"message": key, "details": [{"reason": "API_KEY_INVALID"}]}
                        })),
                    ),
                    "limited-studio-test-key" => (StatusCode::TOO_MANY_REQUESTS, Json(json!({}))),
                    _ => panic!("Unexpected diagnostic credential"),
                }
            }
        }),
    ))
    .await;
    let config = toml::from_str(&format!(
        r#"
[api_key_pools.studio]
header_name = "x-goog-api-key"
keys = [
  {{ key = "valid-studio-test-key", limits = {{ rpd = 1 }} }},
  {{ key = "invalid-studio-test-key", enabled = false }},
  {{ key = "limited-studio-test-key" }},
  {{ key = "$OPEN_GATEWAY_INTEGRATION_ABSENT_PROBE_KEY" }},
]
[llm]
enabled = true
[llm.providers.studio]
format = "gemini"
base_url = "{upstream}"
api_key_pool = "studio"
"#
    ))
    .unwrap();
    let master = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".into(),
        tokens: vec!["Bearer test-master".into()],
        password_hash: None,
    };
    let (app, storage) = build_test_router_with_config(config, master);
    let roster_uri = "/_gateway/api/llm/providers/keys?provider=studio";
    let no_auth = app
        .clone()
        .oneshot(Request::get(roster_uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);
    let roster = app
        .clone()
        .oneshot(
            Request::get(roster_uri)
                .header("authorization", "Bearer test-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(roster.status(), StatusCode::OK);
    let body = roster.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&body).contains("studio-test-key"));
    let keys: Vec<Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(keys.len(), 4);
    assert_eq!(keys[0]["key_hint"], "vali…-key");
    assert_eq!(keys[1]["enabled"], false);
    assert!(calls.lock().unwrap().is_empty());

    let probe = |body: Value| {
        app.clone().oneshot(
            Request::post("/_gateway/api/llm/providers/test-keys")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let missing = probe(json!({"provider": "studio", "key_index": 5}))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let single = probe(json!({"provider": "studio", "key_index": 0}))
        .await
        .unwrap();
    assert_eq!(single.status(), StatusCode::OK);
    let body = single.into_body().collect().await.unwrap().to_bytes();
    let tested: Vec<Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(tested.len(), 1);
    assert_eq!(tested[0]["outcome"], "connected");
    assert_eq!(*calls.lock().unwrap(), ["valid-studio-test-key"]);
    calls.lock().unwrap().clear();

    let batch = probe(json!({"provider": "studio"})).await.unwrap();
    assert_eq!(batch.status(), StatusCode::OK);
    let body = batch.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&body).contains("studio-test-key"));
    let tested: Vec<Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(tested.len(), 4);
    for (index, (outcome, status)) in [
        ("connected", json!(200)),
        ("rejected", json!(400)),
        ("rate_limited", json!(429)),
        ("missing_credential", Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(tested[index]["key_index"], index);
        assert_eq!(tested[index]["outcome"], outcome);
        assert_eq!(tested[index]["status_code"], status);
        assert!(tested[index]["latency_ms"].as_f64().unwrap() >= 0.0);
    }
    let mut seen = calls.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            "invalid-studio-test-key",
            "limited-studio-test-key",
            "valid-studio-test-key"
        ]
    );
    assert_eq!(storage.get_usage_summary(24).unwrap().total_requests, 0);
}
