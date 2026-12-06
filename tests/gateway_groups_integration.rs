use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    gateways::GatewayRegistry,
    health::HealthChecker,
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    proxy::ProxyService,
    server::build_inner_router,
    storage::{CreateVirtualKeyRequest, Storage, UsageLogFilter},
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn spawn_mock_upstream(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn build_app_from_toml(toml: &str) -> (Router, Arc<Storage>) {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse cleanly");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let api_key_selectors: HashMap<String, _> = cfg
        .api_key_pools
        .iter()
        .map(|(n, p)| (n.clone(), create_selector(p)))
        .collect();
    let llm = Arc::new(LlmRouter::new(
        cfg.llm.clone(),
        api_key_selectors.clone(),
        storage.clone(),
        metrics.clone(),
    ));
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), api_key_selectors.clone()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        cfg.llm.clone(),
        api_key_selectors.clone(),
        storage.clone(),
        metrics.clone(),
    ));
    let gateways = Arc::new(GatewayRegistry::from_config(
        &cfg,
        &api_key_selectors,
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
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "gateway-groups-test.toml".into(),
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
    let app = build_inner_router(state, &cfg);
    (app, storage)
}

#[tokio::test]
async fn test_all_seven_gateway_kinds_aliases_acl_and_unit_costs() {
    let upstream = spawn_mock_upstream(
        Router::new()
            .route(
                "/v1/chat/completions",
                post(|Json(body): Json<Value>| async move {
                    let model = body["model"].as_str().unwrap_or("unknown");
                    Json(json!({
                        "id": "chatcmpl-1",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": format!("reply:{}", model) },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                    }))
                }),
            )
            .route(
                "/v1/messages",
                post(|Json(body): Json<Value>| async move {
                    let model = body["model"].as_str().unwrap_or("claude-test");
                    Json(json!({
                        "id": "msg_1",
                        "type": "message",
                        "role": "assistant",
                        "model": model,
                        "content": [{ "type": "text", "text": "anthropic ok" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 8, "output_tokens": 4 }
                    }))
                }),
            )
            .route(
                "/v1/embeddings",
                post(|Json(_body): Json<Value>| async move {
                    Json(json!({
                        "object": "list",
                        "data": [{ "object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3] }],
                        "model": "text-embedding-3-small",
                        "usage": { "prompt_tokens": 6, "total_tokens": 6 }
                    }))
                }),
            )
            .route(
                "/v1beta/decisions",
                post(|| async move {
                    Json(json!({
                        "answers": { "q1": { "type": "noul", "noul": 0.91, "confidence": 0.91 } },
                        "usage": { "total_input_tokens": 4, "total_output_tokens": 0, "total_tokens": 4 }
                    }))
                }),
            )
            .route(
                "/v1/audio/transcriptions",
                post(|| async move {
                    Json(json!({
                        "text": "xin chao",
                        "language": "vi",
                        "duration": 10.0
                    }))
                }),
            )
            .route(
                "/v1/audio/speech",
                post(|| async move { b"ID3_MOCK_AUDIO".to_vec() }),
            )
            .route(
                "/v1/images/generations",
                post(|| async move {
                    Json(json!({
                        "created": 123,
                        "data": [
                            { "url": "https://img.local/1.png" },
                            { "url": "https://img.local/2.png" }
                        ]
                    }))
                }),
            )
            .route(
                "/rerank",
                post(|| async move {
                    Json(json!({
                        "id": "rr-1",
                        "results": [
                            { "index": 1, "relevance_score": 0.95 },
                            { "index": 0, "relevance_score": 0.42 }
                        ],
                        "meta": { "tokens": { "input_tokens": 12, "output_tokens": 0 } }
                    }))
                }),
            ),
    )
    .await;

    let master_token = "master-secret-token";
    let cfg_toml = format!(
        r#"
[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["{master}"]

[ui]
enabled = true
path = "/_gateway"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true
enabled = true

[gateways.llm.providers.openai_up]
format = "openai"
base_url = "{up}/v1"
api_key = "k-openai"

[gateways.llm.providers.anthropic_up]
format = "anthropic"
base_url = "{up}"
api_key = "k-anth"

[[gateways.llm.combos]]
id = "chat-primary"
aliases = ["chat-alias"]
targets = [{{ provider = "openai_up", model = "gpt-4o-mini", input_cost_per_million = 1.0, output_cost_per_million = 2.0 }}]

[[gateways.llm.combos]]
id = "claude-combo"
targets = [{{ provider = "anthropic_up", model = "claude-sonnet" }}]

[gateways.llm-fast]
kind = "llm"
path = "/llm-fast/v1"
enabled = true

[gateways.llm-fast.providers.fast_up]
format = "openai"
base_url = "{up}/v1"
api_key = "k-fast"

[[gateways.llm-fast.combos]]
id = "fast-only"
targets = [{{ provider = "fast_up", model = "fast-model" }}]

[gateways.embedding]
kind = "embedding"
path = "/embedding/v1"
default = true
enabled = true

[gateways.embedding.providers.emb_up]
format = "openai_embedding"
base_url = "{up}/v1"
api_key = "k-emb"

[[gateways.embedding.combos]]
id = "emb-small"
targets = [{{ provider = "emb_up", model = "text-embedding-3-small" }}]

[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true
enabled = true

[gateways.decision.providers.gem_dec]
format = "gemini"
base_url = "{up}/v1beta"
api_key = "k-gem"

[gateways.decision.providers.json_dec]
format = "openai"
base_url = "{up}/v1"
api_key = "k-oai"

[[gateways.decision.combos]]
id = "classifier-gem"
targets = [{{ provider = "gem_dec", model = "gemini-decision-1" }}]

[[gateways.decision.combos]]
id = "classifier-json"
targets = [{{ provider = "json_dec", model = "gpt-4o-mini" }}]

[gateways.stt]
kind = "stt"
path = "/stt/v1"
default = true
enabled = true

[gateways.stt.providers.stt_up]
format = "openai_stt"
base_url = "{up}/v1"
api_key = "k-stt"

[[gateways.stt.combos]]
id = "stt-combo"
targets = [{{ provider = "stt_up", model = "whisper-1", unit_cost = 0.002 }}]

[gateways.tts]
kind = "tts"
path = "/tts/v1"
default = true
enabled = true

[gateways.tts.providers.tts_up]
format = "openai_tts"
base_url = "{up}/v1"
api_key = "k-tts"

[[gateways.tts.combos]]
id = "tts-combo"
targets = [{{ provider = "tts_up", model = "tts-1", unit_cost = 0.001 }}]

[gateways.image]
kind = "image"
path = "/image/v1"
default = true
enabled = true

[gateways.image.providers.img_up]
format = "openai_image"
base_url = "{up}/v1"
api_key = "k-img"

[[gateways.image.combos]]
id = "img-combo"
targets = [{{ provider = "img_up", model = "gpt-image-1", unit_cost = 0.04 }}]

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
default = true
enabled = true

[gateways.rerank.providers.rr_up]
format = "cohere_rerank"
base_url = "{up}"
api_key = "k-rr"

[[gateways.rerank.combos]]
id = "rr-combo"
targets = [{{ provider = "rr_up", model = "rerank-v3.5", unit_cost = 0.0005 }}]
"#,
        master = master_token,
        up = upstream
    );

    let (app, storage) = build_app_from_toml(&cfg_toml);
    let auth = format!("Bearer {}", master_token);

    // 1. Model list isolation per group
    let llm_models: Value = serde_json::from_slice(
        &app.clone()
            .oneshot(
                Request::builder()
                    .uri("/llm/v1/models")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let llm_ids: Vec<&str> = llm_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(llm_ids, vec!["chat-primary", "claude-combo"]);

    let fast_models: Value = serde_json::from_slice(
        &app.clone()
            .oneshot(
                Request::builder()
                    .uri("/llm-fast/v1/models")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let fast_ids: Vec<&str> = fast_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(fast_ids, vec!["fast-only"]);

    // 2. LLM group: OpenAI chat + Anthropic messages + legacy /v1 alias
    let chat_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm-fast/v1/chat/completions")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "fast-only", "messages": [{"role": "user", "content": "hi"}] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);
    let chat_json: Value =
        serde_json::from_slice(&chat_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        chat_json["choices"][0]["message"]["content"],
        "reply:fast-model"
    );

    let msg_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/messages")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "claude-combo",
                        "max_tokens": 32,
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(msg_resp.status(), StatusCode::OK);

    // 3. Embedding group + /v1/embeddings alias
    for uri in ["/embedding/v1/embeddings", "/v1/embeddings"] {
        let emb_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header("authorization", &auth)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "model": "emb-small", "input": "hello world" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(emb_resp.status(), StatusCode::OK, "failed uri {}", uri);
    }

    // 4. Decision group: only /decisions is mounted (/chat/completions and /jev/decide return 404)
    let removed_chat = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/chat/completions")
                .header("authorization", master_token)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "classifier-json", "messages": [{"role": "user", "content": "classify"}] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(removed_chat.status(), StatusCode::NOT_FOUND);

    let removed_jev = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/jev/decide")
                .header("authorization", master_token)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "classifier-gem",
                        "input": "hello?",
                        "questions": { "q1": { "type": "noul", "criteria": "is greeting" } }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(removed_jev.status(), StatusCode::NOT_FOUND);

    let ok_dec_native = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/decisions")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "classifier-gem",
                        "input": "hello?",
                        "questions": { "q1": { "type": "noul", "criteria": "is greeting" } }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_dec_native.status(), StatusCode::OK);

    // 5. STT / TTS / Image / Rerank groups (plus unit cost verification)
    let stt_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/stt/v1/audio/transcriptions")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "stt-combo", "audio_base64": "AAA=", "format": "wav" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stt_resp.status(), StatusCode::OK);

    let tts_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/tts/v1/audio/speech")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "tts-combo", "input": "Hello!" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tts_resp.status(), StatusCode::OK);
    let tts_bytes = tts_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(tts_bytes.as_ref(), b"ID3_MOCK_AUDIO");

    let img_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/image/v1/images/generations")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "img-combo", "prompt": "a cat", "n": 2 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(img_resp.status(), StatusCode::OK);

    let rr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/rerank/v1/rerank")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "rr-combo", "query": "rust", "documents": ["a", "b", "c"] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rr_resp.status(), StatusCode::OK);

    // 6. Virtual key `allowed_gateways` ACL enforcement
    let vk_llm_only = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "only-llm".into(),
            allowed_models: vec![],
            allowed_gateways: vec!["llm".into()],
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();
    let vk_auth = format!("Bearer {}", vk_llm_only.raw_key);

    let allowed_call = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("authorization", &vk_auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "chat-primary", "messages": [{"role": "user", "content": "hi"}] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed_call.status(), StatusCode::OK);

    for denied_uri in ["/embedding/v1/embeddings", "/v1/embeddings"] {
        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(denied_uri)
                    .header("authorization", &vk_auth)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "model": "emb-small", "input": "x" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            denied.status(),
            StatusCode::FORBIDDEN,
            "expected 403 on {}",
            denied_uri
        );
    }

    let denied_stt = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/stt/v1/audio/transcriptions")
                .header("authorization", &vk_auth)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "stt-combo", "audio_base64": "AAA=", "format": "wav" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_stt.status(), StatusCode::FORBIDDEN);

    // 7. Verify `gateway` column + unit cost + gateway SLO & UI status
    let stt_logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("stt".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(stt_logs.rows.len(), 1);
    assert_eq!(stt_logs.rows[0].gateway, "stt");
    assert!((stt_logs.rows[0].cost_usd - 0.02).abs() < 1e-6);

    let tts_logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("tts".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tts_logs.rows.len(), 1);
    assert!((tts_logs.rows[0].cost_usd - 0.006).abs() < 1e-6);

    let img_logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("image".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(img_logs.rows.len(), 1);
    assert!((img_logs.rows[0].cost_usd - 0.08).abs() < 1e-6);

    let rr_logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("rerank".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rr_logs.rows.len(), 1);
    assert!((rr_logs.rows[0].cost_usd - 0.0015).abs() < 1e-6);

    let status_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/status")
                .header("authorization", master_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_json: Value =
        serde_json::from_slice(&status_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let gw_list = status_json["gateways"].as_array().unwrap();
    assert_eq!(gw_list.len(), 9);
    assert!(gw_list
        .iter()
        .any(|g| g["id"] == "live" && g["kind"] == "live"));
    let fast_gw = gw_list.iter().find(|g| g["id"] == "llm-fast").unwrap();
    assert_eq!(fast_gw["requests_24h"], 1);

    let slo_resp = app
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/llm/slo?gateway=llm-fast")
                .header("authorization", master_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(slo_resp.status(), StatusCode::OK);
    let slo_json: Value =
        serde_json::from_slice(&slo_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let combos = slo_json["combos"].as_array().unwrap();
    assert_eq!(combos.len(), 1);
    assert_eq!(combos[0]["combo"], "fast-only");
    assert_eq!(combos[0]["samples"], 1);
}

#[tokio::test]
async fn empty_seven_default_gateway_groups_mount_and_return_helpful_error() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("init.toml");
    open_gateway::cli::generate_sample_config(cfg_path.to_str().unwrap()).unwrap();
    let raw_toml = std::fs::read_to_string(&cfg_path).unwrap();
    let mut doc: toml::Value = toml::from_str(&raw_toml).unwrap();
    let tbl = doc.as_table_mut().unwrap();
    tbl.insert(
        "master_access_token".to_string(),
        toml::Value::try_from(open_gateway::MasterAccessTokenConfig {
            enabled: true,
            header_name: "Authorization".into(),
            tokens: vec!["Bearer empty-test".into()],
        })
        .unwrap(),
    );
    let toml_str = toml::to_string(&doc).unwrap();
    let (app, _) = build_app_from_toml(&toml_str);
    let checks = [
        (
            "llm",
            "/llm/v1/chat/completions",
            json!({"model": "any", "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "embedding",
            "/embedding/v1/embeddings",
            json!({"model": "any", "input": "hi"}),
        ),
        (
            "decision",
            "/decision/v1/decisions",
            json!({"model": "any", "input": "hi", "questions": {"q": {"type": "choice", "instructions": "Pick one", "criteria": {"a": "A", "b": "B"}}}}),
        ),
        (
            "stt",
            "/stt/v1/audio/transcriptions",
            json!({"model": "any", "audio_base64": "QQ==", "format": "wav"}),
        ),
        (
            "tts",
            "/tts/v1/audio/speech",
            json!({"model": "any", "text": "hello"}),
        ),
        (
            "image",
            "/image/v1/images/generations",
            json!({"model": "any", "prompt": "cat"}),
        ),
        (
            "rerank",
            "/rerank/v1/rerank",
            json!({"model": "any", "query": "q", "documents": ["d1"]}),
        ),
    ];
    for (gw_id, uri, payload) in checks {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("authorization", "Bearer empty-test")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "gateway {gw_id} should return 404, not 500"
        );
        let body_txt = String::from_utf8(
            resp.into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        let expected = format!("Gateway '{}' has no combos configured", gw_id);
        assert!(
            body_txt.contains(&expected),
            "for {gw_id}, expected '{expected}', got: {body_txt}"
        );
    }
}
