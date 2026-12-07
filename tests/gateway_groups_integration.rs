use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::IntoResponse,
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
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage.clone()),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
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

#[tokio::test]
async fn response_cache_exact_semantic_bypass_ttl_streaming_and_admin() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let chats = Arc::new(AtomicUsize::new(0));
    let embeddings = Arc::new(AtomicUsize::new(0));
    let upstream = spawn_mock_upstream(
        Router::new()
            .route("/v1/chat/completions", post({
                let chats = chats.clone();
                move |Json(request): Json<Value>| {
                    let index = chats.fetch_add(1, Ordering::SeqCst) + 1;
                    async move {
                        let text = format!("reply-{index}");
                        let usage = json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15});
                        if request["stream"] == true {
                            let chunks = [
                                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"reply-"}}]}),
                                json!({"choices":[{"index":0,"delta":{"content":index.to_string()},"finish_reason":"stop"}]}),
                                json!({"choices":[],"usage":usage}),
                            ];
                            let mut body = chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect::<String>();
                            if request["messages"][1]["content"] != "broken stream" {
                                body.push_str("data: [DONE]\n\n");
                            }
                            ([("content-type", "text/event-stream")], body).into_response()
                        } else {
                            Json(json!({
                                "id": format!("upstream-{index}"), "created": 10,
                                "object": "chat.completion", "model": request["model"],
                                "choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}],
                                "usage":usage,
                            })).into_response()
                        }
                    }
                }
            }))
            .route("/v1/embeddings", post({
                let embeddings = embeddings.clone();
                move |Json(request): Json<Value>| {
                    embeddings.fetch_add(1, Ordering::SeqCst);
                    async move {
                        let vector = if request["input"] == "hello there" { vec![1.0, 0.001] } else { vec![1.0, 0.0] };
                        Json(json!({"object":"list","data":[{"index":0,"object":"embedding","embedding":vector}],"usage":{"prompt_tokens":2,"total_tokens":2}}))
                    }
                }
            })),
    ).await;

    let (app, storage) = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
tokens = ["cache-test-token"]

[ui]
enabled = true

[gateways.chat]
kind = "llm"
path = "/cache-test/v1"
default = true
enabled = true
[gateways.chat.providers.mock]
format = "openai"
base_url = "{upstream}/v1"
api_key = "mock-key"

[[gateways.chat.combos]]
id = "semantic"
aliases = ["semantic-alias"]
targets = [{{ provider = "mock", model = "mock-chat", input_cost_per_million = 2, output_cost_per_million = 4 }}]
cache = {{ enabled = true, semantic = true, embedding_gateway = "embed", embedding_combo = "vector" }}

[[gateways.chat.combos]]
id = "short"
targets = [{{ provider = "mock", model = "mock-chat" }}]
cache = {{ enabled = true, ttl_secs = 1 }}

[[gateways.chat.combos]]
id = "stream"
targets = [{{ provider = "mock", model = "mock-chat" }}]
cache = {{ enabled = true }}

[[gateways.chat.combos]]
id = "off"
targets = [{{ provider = "mock", model = "mock-chat" }}]

[gateways.embed]
kind = "embedding"
path = "/cache-vector/v1"
default = true
enabled = true
[gateways.embed.providers.mock]
format = "openai_embedding"
base_url = "{upstream}/v1"
api_key = "mock-key"
[[gateways.embed.combos]]
id = "vector"
targets = [{{ provider = "mock", model = "mock-vector" }}]
"#
    ));
    let send = |method: Method, path: &str, body: Value, directive: Option<&str>, auth: bool| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if auth {
            request = request.header("authorization", "cache-test-token");
        }
        if let Some(directive) = directive {
            request = request.header("x-og-cache", directive);
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap() }
    };
    let request = |model: &str, system: &str, prompt: &str| {
        json!({
            "model":model, "temperature":0,
            "messages":[{"role":"system","content":system},{"role":"user","content":prompt}],
        })
    };
    let endpoint = "/cache-test/v1/chat/completions";
    let first_request = request("semantic", "system A", "hello");
    let first = send(Method::POST, endpoint, first_request.clone(), None, true).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["x-og-cache"], "miss");
    let first_body: Value =
        serde_json::from_slice(&first.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let mut alias = first_request.clone();
    alias["model"] = json!("semantic-alias");
    alias["user"] = json!("ignored");
    let exact = send(Method::POST, endpoint, alias, None, true).await;
    assert_eq!(exact.headers()["x-og-cache"], "hit");
    let hit: Value =
        serde_json::from_slice(&exact.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(hit["choices"], first_body["choices"]);
    assert_eq!(hit["model"], "semantic-alias");
    assert_ne!(hit["id"], first_body["id"]);
    assert_ne!(hit["created"], first_body["created"]);
    assert_eq!(chats.load(Ordering::SeqCst), 1);
    assert_eq!(embeddings.load(Ordering::SeqCst), 1);

    let similar = send(
        Method::POST,
        endpoint,
        request("semantic", "system A", "hello there"),
        None,
        true,
    )
    .await;
    assert_eq!(similar.headers()["x-og-cache"], "semantic-hit");
    assert!(
        similar.headers()["x-og-cache-similarity"]
            .to_str()
            .unwrap()
            .parse::<f64>()
            .unwrap()
            >= 0.95
    );
    assert_eq!(chats.load(Ordering::SeqCst), 1);
    assert_eq!(embeddings.load(Ordering::SeqCst), 2);
    let isolated = send(
        Method::POST,
        endpoint,
        request("semantic", "system B", "hello there"),
        None,
        true,
    )
    .await;
    assert_eq!(isolated.headers()["x-og-cache"], "miss");
    assert_eq!(chats.load(Ordering::SeqCst), 2);

    let bypass = send(
        Method::POST,
        endpoint,
        first_request.clone(),
        Some("bypass"),
        true,
    )
    .await;
    assert_eq!(bypass.headers()["x-og-cache"], "bypass");
    assert_eq!(chats.load(Ordering::SeqCst), 3);
    assert_eq!(embeddings.load(Ordering::SeqCst), 3);
    let hot = send(
        Method::POST,
        endpoint,
        first_request.clone(),
        Some("refresh"),
        true,
    )
    .await;
    assert_eq!(hot.headers()["x-og-cache"], "miss");
    let refreshed: Value =
        serde_json::from_slice(&hot.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let rehit = send(Method::POST, endpoint, first_request.clone(), None, true).await;
    let rehit: Value =
        serde_json::from_slice(&rehit.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(rehit["choices"], refreshed["choices"]);
    assert_eq!(chats.load(Ordering::SeqCst), 4);
    let mut random = first_request;
    random["temperature"] = json!(0.7);
    let random_response = send(Method::POST, endpoint, random, None, true).await;
    assert!(!random_response.headers().contains_key("x-og-cache"));

    let short = request("short", "system", "expire");
    let initial = send(Method::POST, endpoint, short.clone(), None, true).await;
    assert_eq!(initial.headers()["x-og-cache"], "miss");
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let expired = send(Method::POST, endpoint, short, None, true).await;
    assert_eq!(expired.headers()["x-og-cache"], "miss");

    let plain = request("stream", "system", "stream test");
    let mut streaming = plain.clone();
    streaming["stream"] = json!(true);
    streaming["stream_options"] = json!({"include_usage":true});
    let miss = send(Method::POST, endpoint, streaming.clone(), None, true).await;
    assert_eq!(miss.headers()["x-og-cache"], "miss");
    let miss_body = miss.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&miss_body).contains("[DONE]"));
    let calls = chats.load(Ordering::SeqCst);
    let cached_json = send(Method::POST, endpoint, plain, None, true).await;
    assert_eq!(cached_json.headers()["x-og-cache"], "hit");
    let cached_json: Value =
        serde_json::from_slice(&cached_json.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        cached_json["choices"][0]["message"]["content"],
        format!("reply-{calls}")
    );
    let cached_stream = send(Method::POST, endpoint, streaming.clone(), None, true).await;
    assert_eq!(cached_stream.headers()["x-og-cache"], "hit");
    let stream_body = cached_stream
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let stream_body = String::from_utf8_lossy(&stream_body);
    assert!(stream_body.contains("\"total_tokens\":15"));
    assert!(stream_body.contains("\"role\":\"assistant\""));
    assert!(stream_body.ends_with("data: [DONE]\n\n"));
    assert_eq!(chats.load(Ordering::SeqCst), calls);

    let bypassed_stream = send(
        Method::POST,
        endpoint,
        streaming.clone(),
        Some("ByPaSs"),
        true,
    )
    .await;
    assert_eq!(bypassed_stream.headers()["x-og-cache"], "bypass");
    let bypassed_body = bypassed_stream
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    assert!(String::from_utf8_lossy(&bypassed_body).contains("[DONE]"));
    assert_eq!(chats.load(Ordering::SeqCst), calls + 1);

    streaming["messages"][1]["content"] = json!("broken stream");
    for _ in 0..2 {
        let broken = send(Method::POST, endpoint, streaming.clone(), None, true).await;
        assert_eq!(broken.headers()["x-og-cache"], "miss");
        let _ = broken.into_body().collect().await.unwrap();
    }
    for _ in 0..2 {
        let off = send(
            Method::POST,
            endpoint,
            request("off", "system", "off"),
            None,
            true,
        )
        .await;
        assert!(!off.headers().contains_key("x-og-cache"));
    }

    assert_eq!(
        send(
            Method::GET,
            "/_gateway/api/cache/stats",
            Value::Null,
            None,
            false
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let stats = send(
        Method::GET,
        "/_gateway/api/cache/stats",
        Value::Null,
        None,
        true,
    )
    .await;
    assert_eq!(stats.status(), StatusCode::OK);
    let stats: Value =
        serde_json::from_slice(&stats.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let semantic = stats["combos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["combo"] == "semantic")
        .unwrap();
    assert_eq!(semantic["hits"], 3);
    assert_eq!(semantic["misses"], 3);
    assert_eq!(semantic["tokens_saved"], 45);
    assert_eq!(semantic["last_24h"]["hits"], 3);
    assert!(semantic["saved_cost_usd"].as_f64().unwrap() > 0.0);
    let usage = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert!(usage.rows.iter().any(|row| row.resolved_provider == "cache"
        && row.cost_usd == 0.0
        && row.total_tokens == 0
        && row.saved_cost_usd.unwrap_or_default() > 0.0));

    let entries = send(
        Method::GET,
        "/_gateway/api/cache/entries?combo=semantic&q=there&limit=1",
        Value::Null,
        None,
        true,
    )
    .await;
    let entries: Value =
        serde_json::from_slice(&entries.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let entry = &entries["entries"][0];
    assert_eq!(entry["prompt_preview"], "hello there");
    let path = format!(
        "/_gateway/api/cache/entries/{}",
        entry["key"].as_str().unwrap()
    );
    assert_eq!(
        send(Method::DELETE, &path, Value::Null, None, true)
            .await
            .status(),
        StatusCode::OK
    );
    let purged = send(
        Method::POST,
        "/_gateway/api/cache/purge",
        json!({"combo":"semantic"}),
        None,
        true,
    )
    .await;
    let purged: Value =
        serde_json::from_slice(&purged.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(purged["deleted"], 1);
    assert!(!storage
        .response_cache_entries(None, Some("stream"), None, 10)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn prompt_arena_runs_both_judges_replays_complete_captures_and_cancels() {
    use open_gateway::storage::captures::{CapturePartRecord, CaptureRecordInput, CaptureSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    let chat_calls = Arc::new(AtomicUsize::new(0));
    let slow_started = Arc::new(Notify::new());
    let mock = Router::new().route("/v1/chat/completions", post({
        let calls = chat_calls.clone();
        let slow = slow_started.clone();
        move |Json(request): Json<Value>| {
            let calls = calls.clone();
            let slow = slow.clone();
            async move {
                assert_eq!(request["stream"], false);
                let message = request["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
                let reply = match request["model"].as_str().unwrap() {
                    "mock-baseline" | "mock-candidate" => {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if message == "slow input" {
                            slow.notify_one();
                            tokio::time::sleep(Duration::from_secs(10)).await;
                        }
                        if request["model"] == "mock-baseline" { "Short answer." } else { "Complete answer with examples." }.to_owned()
                    }
                    "mock-judge" => {
                        assert_eq!(request["response_format"]["type"], "json_object");
                        let blind: Value = serde_json::from_str(message).unwrap();
                        assert!(blind["conversation"].as_str().unwrap().contains("test query"));
                        assert!(!message.contains("mock-baseline") && !message.contains("mock-candidate"));
                        let label = if blind["A"] == "Complete answer with examples." { "A" } else { "B" };
                        format!("Verdict:\n```json\n{}\n```", json!({"winner":label,"reason":"The examples help."}))
                    }
                    "mock-decision" => {
                        assert!(message.contains("captured input"));
                        assert!(message.contains("\"winner\"") && message.contains("\"reason\""));
                        let input = message.split_once("INPUT:\n").unwrap().1.split_once("\n\nQUESTIONS:").unwrap().0;
                        let blind: Value = serde_json::from_str(input).unwrap();
                        let label = if blind["A"] == "Complete answer with examples." { "A" } else { "B" };
                        json!({
                            "winner":{"type":"choice","choice":label},
                            "reason":{"type":"choice","choice":"completeness"}
                        }).to_string()
                    }
                    model => panic!("Unexpected model {model}"),
                };
                Json(json!({
                    "id":"mock-id","object":"chat.completion","model":request["model"],
                    "choices":[{"index":0,"message":{"role":"assistant","content":reply},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":100,"completion_tokens":50,"total_tokens":150},
                }))
            }
        }
    }));
    let upstream = spawn_mock_upstream(mock).await;
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
tokens = ["arena-test-token"]

[ui]
enabled = true

[gateways.chat]
kind = "llm"
path = "/arena-test/v1"
enabled = true
default = true
[gateways.chat.providers.mock]
format = "openai"
base_url = "{upstream}/v1"
api_key = "mock-key"
[[gateways.chat.combos]]
id = "baseline"
cache = {{ enabled = true }}
targets = [{{ provider = "mock", model = "mock-baseline", input_cost_per_million = 4, output_cost_per_million = 4 }}]
[[gateways.chat.combos]]
id = "candidate"
targets = [{{ provider = "mock", model = "mock-candidate", input_cost_per_million = 2, output_cost_per_million = 2 }}]
[[gateways.chat.combos]]
id = "judge"
targets = [{{ provider = "mock", model = "mock-judge", input_cost_per_million = 1, output_cost_per_million = 1 }}]

[gateways.decision]
kind = "decision"
path = "/arena-decision/v1"
enabled = true
default = true
[gateways.decision.providers.mock]
format = "openai"
base_url = "{upstream}/v1"
api_key = "mock-key"
[[gateways.decision.combos]]
id = "structured"
targets = [{{ provider = "mock", model = "mock-decision", input_cost_per_million = 1, output_cost_per_million = 1 }}]
"#
    ));

    let call_api = |method: Method, path: &str, body: Value, auth: bool| {
        let app = app.clone();
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if auth {
            req = req.header("authorization", "arena-test-token");
        }
        let request = req.body(Body::from(body.to_string())).unwrap();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
            )
        }
    };
    let base = "/_gateway/api/arena/runs";
    let selectors = |judge: Value, source: Value| {
        json!({
            "baseline":{"gateway":"chat","combo":"baseline"},
            "candidate":{"gateway":"chat","combo":"candidate"},
            "judge":judge,"source":source,"n":2,"concurrency":1,
        })
    };
    let chat_judge = json!({"gateway":"chat","combo":"judge"});
    let (status, _) = call_api(Method::GET, base, Value::Null, false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let ordinary = json!({
        "model": "baseline", "stream": false,
        "messages": [{"role": "user", "content": "test query one"}]
    });
    for _ in 0..2 {
        let (status, _) = call_api(
            Method::POST,
            "/arena-test/v1/chat/completions",
            ordinary.clone(),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(
        chat_calls.load(Ordering::SeqCst),
        1,
        "the ordinary repeat should hit the cache"
    );

    let (status, created) = call_api(Method::POST, base, selectors(
        chat_judge.clone(), json!({"type":"prompts","prompts":["test query one", "test query two", "not selected"]}),
    ), true).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    let await_run = async |id: &str| {
        let path = format!("{base}/{id}");
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let (status, detail) = call_api(Method::GET, &path, Value::Null, true).await;
                assert_eq!(status, StatusCode::OK);
                if detail["status"] != "running" {
                    return detail;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap()
    };
    let report = await_run(id).await;
    assert_eq!(report["status"], "completed");
    assert_eq!(report["n"], 2);
    assert_eq!(report["summary"]["wins"], 2);
    assert_eq!(
        chat_calls.load(Ordering::SeqCst),
        5,
        "Arena must bypass the warm baseline cache"
    );
    assert_eq!(report["summary"]["savings_pct"], 50.0);
    assert!(report["summary"]["judge_cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(report["items"][0]["baseline_answer"], "Short answer.");
    assert_eq!(
        report["items"][0]["candidate_answer"],
        "Complete answer with examples."
    );
    assert_eq!(report["items"][0]["reason"], "The examples help.");
    let (_, history) = call_api(Method::GET, base, Value::Null, true).await;
    assert_eq!(history["runs"][0]["id"], id);

    let from = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
    let to = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    let slo = storage
        .combo_slo_samples(
            &from,
            &to,
            &["baseline".into(), "candidate".into(), "judge".into()],
            Some("chat"),
        )
        .unwrap();
    assert_eq!(slo.len(), 1, "only ordinary upstream traffic should count");
    let stats = storage.gateway_error_rate_stats(300).unwrap();
    let chat_stats = stats.iter().find(|row| row.gateway == "chat").unwrap();
    assert_eq!(
        (chat_stats.total_requests, chat_stats.error_requests),
        (1, 0)
    );
    let usage = storage
        .query_usage_logs(&UsageLogFilter {
            split_parent_id: None,
            search: Some(format!("req_arena_{id}")),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(usage.total, 6);

    let captures: Vec<_> = [
        ("complete", false, "selected-session"),
        ("truncated", true, "selected-session"),
        ("other", false, "other-session"),
    ]
    .into_iter()
    .map(|(id, truncated, session)| CaptureRecordInput {
        summary: CaptureSummary {
            id: id.into(),
            request_id: format!("req_capture_{id}"),
            created_at: chrono::Utc::now().to_rfc3339(),
            gateway: "chat".into(),
            combo: "baseline".into(),
            status: 200,
            latency_ms: 1.0,
            fallback_count: 0,
            size_bytes: 128,
            truncated,
            session_id: Some(session.into()),
            virtual_key_id: None,
            attempt_count: 0,
            traffic_type: "chat".into(),
            split_parent_id: None,
        },
        parts: vec![CapturePartRecord {
            seq: 1,
            kind: "ingress_request".into(),
            attempt_no: 0,
            provider: None,
            model: Some("/arena-test/v1/chat/completions".into()),
            status: None,
            headers_json: "{}".into(),
            body_bytes:
                br#"{"stream":true,"messages":[{"role":"user","content":"captured input"}]}"#
                    .to_vec(),
            body_mime: "application/json".into(),
            truncated,
        }],
    })
    .collect();
    storage.insert_capture_batch(&captures).unwrap();
    let (status, captured) = call_api(
        Method::POST,
        base,
        selectors(
            json!({"gateway":"decision","combo":"structured"}),
            json!({"type":"captures","filter":{"session_id":"selected-session","gateway":"chat"}}),
        ),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{captured}");
    let captured = await_run(captured["id"].as_str().unwrap()).await;
    assert_eq!(captured["n"], 1);
    assert_eq!(captured["summary"]["wins"], 1, "{captured}");
    assert_eq!(captured["items"][0]["prompt_preview"], "captured input");
    assert_eq!(
        captured["items"][0]["reason"],
        "The winning answer addresses more of the request."
    );
    assert!(captured["summary"]["judge_cost_usd"].as_f64().unwrap() > 0.0);

    let calls_before = chat_calls.load(Ordering::SeqCst);
    let (_, slow) = call_api(
        Method::POST,
        base,
        selectors(
            chat_judge,
            json!({"type":"prompts","prompts":["slow input", "pending input"]}),
        ),
        true,
    )
    .await;
    let slow_id = slow["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(3), slow_started.notified())
        .await
        .unwrap();
    let path = format!("{base}/{slow_id}");
    let (status, _) = call_api(Method::DELETE, &path, Value::Null, true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call_api(Method::POST, &format!("{path}/cancel"), Value::Null, true).await;
    assert_eq!(status, StatusCode::OK);
    let cancelled = await_run(slow_id).await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["summary"]["completed"], 0);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(chat_calls.load(Ordering::SeqCst), calls_before + 1);
    let (status, _) = call_api(Method::DELETE, &path, Value::Null, true).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call_api(Method::GET, &path, Value::Null, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn gemini_live_transcribe_stt_streams_after_setup_failover() {
    use axum::extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query,
    };
    use axum::{response::IntoResponse, routing::get};
    use futures::{SinkExt, StreamExt};
    use open_gateway::live::upstream::GEMINI_LIVE_WS_PATH;
    use std::time::Duration;
    use tokio::time::timeout;
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

    async fn spawn_local(app: Router) -> String {
        for port in 18800..=18899 {
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
                tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                return format!("http://127.0.0.1:{port}");
            }
        }
        panic!("No loopback test port available");
    }

    async fn mock_transcribe_session(mut stream: WebSocket) {
        let setup: Value =
            serde_json::from_slice(&stream.recv().await.unwrap().unwrap().into_data()).unwrap();
        let config = &setup["setup"];
        assert_eq!(
            config["generationConfig"],
            json!({"responseModalities": ["TEXT"]})
        );
        assert_eq!(
            config["inputAudioTranscription"],
            json!({"mode": "VERBATIM", "languageCodes": ["vi-VN"]})
        );
        match config["model"].as_str().unwrap() {
            "models/rejected" => {
                stream
                    .send(Message::Text(r#"{"error":{"message":"rejected"}}"#.into()))
                    .await
                    .unwrap();
                return;
            }
            "models/timeout" => {
                // Hold the connection open until the gateway gives up waiting for setup.
                let _ = stream.recv().await;
                return;
            }
            "models/gemini-3.5-transcribe-live" => {}
            model => panic!("Unexpected upstream model {model}"),
        }
        stream
            .send(Message::Binary(br#"{"setupComplete":{}}"#.to_vec()))
            .await
            .unwrap();

        let audio: Value =
            serde_json::from_slice(&stream.recv().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(
            audio,
            json!({"realtimeInput": {"audio": {"data": "AID/fw==", "mimeType": "audio/pcm;rate=16000"}}})
        );
        for text in ["Xin", "Xin ch"] {
            let message = json!({"serverContent": {"interimInputTranscription": {"text": text}}});
            stream
                .send(Message::Binary(message.to_string().into_bytes()))
                .await
                .unwrap();
        }

        let end: Value =
            serde_json::from_slice(&stream.recv().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(end, json!({"realtimeInput": {"audioStreamEnd": true}}));
        for content in [
            json!({"inputTranscription": {"text": "Xin chào"}}),
            json!({"turnComplete": true}),
            json!({"interimInputTranscription": {"text": "Cảm"}}),
        ] {
            stream
                .send(Message::Text(json!({"serverContent": content}).to_string()))
                .await
                .unwrap();
        }
    }

    let rejected_keys = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mock = Router::new().route(
        GEMINI_LIVE_WS_PATH,
        get({
            let rejected_keys = rejected_keys.clone();
            move |Query(query): Query<HashMap<String, String>>, ws: WebSocketUpgrade| {
                let rejected_keys = rejected_keys.clone();
                async move {
                    if query["key"] == "mock-rejected-key" {
                        rejected_keys.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    assert_eq!(query["key"], "mock-gemini-key");
                    ws.on_upgrade(mock_transcribe_session)
                }
            }
        }),
    );
    let upstream = spawn_local(mock).await;
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[gateways.stt]
kind = "stt"
path = "/test-stt/v1"
default = true
enabled = true

[gateways.stt.providers.gemini-live-transcribe]
format = "gemini_live_transcribe_stt"
base_url = "{upstream}"
api_keys = [{{ key = "mock-rejected-key" }}, {{ key = "mock-gemini-key", label = "good" }}]
timeout_seconds = 1

[[gateways.stt.combos]]
id = "dictation"
strategy = "priority"
targets = [
    {{ provider = "gemini-live-transcribe", model = "rejected", priority = 1 }},
    {{ provider = "gemini-live-transcribe", model = "timeout", priority = 2 }},
    {{ provider = "gemini-live-transcribe", model = "models/gemini-3.5-transcribe-live", priority = 3 }},
]
"#
    ));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/test-stt/v1/audio/transcriptions")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"dictation","audio_base64":"AID/fw==","format":"wav"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("/audio/stream"));

    let gateway = spawn_local(app).await.replacen("http://", "ws://", 1);
    for path in [
        "/test-stt/v1/audio/stream?model=dictation&language=vi-VN",
        "/v1/tasks/dictation/stream?language=vi-VN",
    ] {
        let (stream, _) = connect_async(format!("{gateway}{path}")).await.unwrap();
        let (mut send, mut receive) = stream.split();
        let mut read = async || {
            let message = timeout(Duration::from_secs(5), receive.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_slice::<Value>(&message.into_data()).unwrap()
        };

        let ready = read().await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["model"], "models/gemini-3.5-transcribe-live");
        send.send(ClientMessage::Binary(vec![0, 128, 255, 127]))
            .await
            .unwrap();
        for text in ["Xin", "Xin ch"] {
            let part = read().await;
            assert_eq!(part["type"], "partial");
            assert_eq!(part["text"], text);
        }
        send.send(ClientMessage::Text(r#"{"type":"flush"}"#.into()))
            .await
            .unwrap();
        assert_eq!(read().await["type"], "flushed");
        let final_text = read().await;
        assert_eq!(final_text["type"], "final");
        assert_eq!(final_text["text"], "Xin chào");
        let next = read().await;
        assert_eq!(next["type"], "partial");
        assert_eq!(next["text"], "Cảm");
    }
    assert!(rejected_keys.load(std::sync::atomic::Ordering::Relaxed) > 0);
    timeout(Duration::from_secs(5), async {
        loop {
            let usage = storage
                .query_usage_logs(&UsageLogFilter::default())
                .unwrap();
            let sessions: Vec<_> = usage
                .rows
                .iter()
                .filter(|row| row.status_code == 101)
                .collect();
            if sessions.len() == 2 {
                assert!(sessions.iter().all(|row| {
                    row.resolved_model == "models/gemini-3.5-transcribe-live"
                        && row.upstream_key_label.as_deref() == Some("good")
                }));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn native_tools_inject_defaults_and_stream_gemini_grounding() {
    use axum::{extract::Path, response::IntoResponse};

    let mock = Router::new().route(
        "/v1beta/models/:action",
        post(|Path(action): Path<String>, Json(request): Json<Value>| async move {
            let case = request["contents"][0]["parts"][0]["text"].as_str().unwrap();
            let expected = match case {
                "default" | "stream" => json!([{"googleSearch":{}}]),
                "disabled" => Value::Null,
                "override" => json!([{"urlContext":{}}]),
                "explicit" => json!([{"codeExecution":{}},{"urlContext":{}}]),
                _ => panic!("unexpected request {case}"),
            };
            assert_eq!(request["tools"], expected, "{case}");
            if case == "stream" {
                assert_eq!(action, "mock-chat:streamGenerateContent");
                let events = [
                    json!({"candidates":[{"content":{"parts":[{"text":"Écho"}]},"groundingMetadata":{
                        "groundingChunks":[{"web":{"uri":"https://example.org/one","title":"First"}}]
                    }}]}),
                    json!({"candidates":[{"finishReason":"STOP","groundingMetadata":{
                        "groundingChunks":[{"web":{"uri":"https://example.org/two","title":"Second"}}]
                    }}]}),
                    json!({"candidates":[{"groundingMetadata":{"groundingSupports":[{
                        "groundingChunkIndices":[1],"segment":{"startIndex":0,"endIndex":5,"text":"Écho"}
                    }]}}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":1}}),
                ];
                let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
                return ([("content-type", "text/event-stream")], body).into_response();
            }
            assert_eq!(action, "mock-chat:generateContent");
            let mut result = json!({"candidates": [{
                "content":{"parts":[{"text":"Answer"}]},"finishReason":"STOP"
            }],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":1}});
            if case == "explicit" {
                result["candidates"][0]["urlContextMetadata"] = json!({"urlMetadata":[{
                    "retrievedUrl":"https://example.org/fetched",
                    "urlRetrievalStatus":"URL_RETRIEVAL_STATUS_SUCCESS"
                }]});
            }
            Json(result).into_response()
        }),
    );
    let mut listener = None;
    for port in 18800..=18899 {
        if let Ok(bound) = TcpListener::bind(("127.0.0.1", port)).await {
            listener = Some(bound);
            break;
        }
    }
    let listener = listener.expect("a mock loopback port must be available");
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let (app, storage) = build_app_from_toml(&format!(
        r#"
[gateways.llm]
kind = "llm"
path = "/native/v1"
default = true

[gateways.llm.providers.google]
format = "gemini"
base_url = "{upstream}"
api_key = "mock-native-tools"
native_tools = ["google_search"]

[[gateways.llm.combos]]
id = "defaults"
cache = {{ enabled = true }}
targets = [{{ provider = "google", model = "mock-chat" }}]

[[gateways.llm.combos]]
id = "disabled"
targets = [{{ provider = "google", model = "mock-chat", native_tools = [] }}]

[[gateways.llm.combos]]
id = "override"
targets = [{{ provider = "google", model = "mock-chat", native_tools = ["url_context"] }}]
"#
    ));
    let send = |body: Value| {
        app.clone().oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/native/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    for (combo, text) in [
        ("defaults", "default"),
        ("disabled", "disabled"),
        ("override", "override"),
    ] {
        let response = send(json!({"model":combo,"messages":[{"role":"user","content":text}]}))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key("x-og-cache"));
    }

    let explicit = send(json!({
        "model":"disabled","messages":[{"role":"user","content":"explicit"}],
        "tools":[{"type":"code_execution"},{"type":"url_context"},{"type":"unsupported"}]
    }))
    .await
    .unwrap();
    assert_eq!(explicit.status(), StatusCode::OK);
    assert_eq!(
        explicit.headers()["x-og-native-tools-skipped"],
        "unsupported"
    );
    let body: Value =
        serde_json::from_slice(&explicit.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["annotations"][0]["url_citation"]["url"],
        "https://example.org/fetched"
    );

    let stream = send(json!({
        "model":"defaults","stream":true,"messages":[{"role":"user","content":"stream"}]
    }))
    .await
    .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(!stream.headers().contains_key("x-og-cache"));
    let bytes = stream.into_body().collect().await.unwrap().to_bytes();
    let body = std::str::from_utf8(&bytes).unwrap();
    assert!(body.ends_with("data: [DONE]\n\n"));
    let chunks: Vec<Value> = body
        .lines()
        .filter_map(|line| {
            let data = line.strip_prefix("data: ")?;
            (data != "[DONE]").then(|| serde_json::from_str(data).unwrap())
        })
        .collect();
    assert_eq!(chunks[0]["choices"][0]["delta"]["content"], "Écho");
    assert!(chunks[0]["choices"][0]["delta"]
        .get("annotations")
        .is_none());
    let final_chunk = chunks
        .iter()
        .find(|chunk| chunk["choices"][0]["finish_reason"] == "stop")
        .unwrap();
    let delta = &final_chunk["choices"][0]["delta"];
    assert_eq!(
        delta["grounding_metadata"]["groundingChunks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        delta["annotations"][0]["url_citation"],
        json!({
            "url":"https://example.org/two","title":"Second","start_index":0,"end_index":4
        })
    );

    let usage = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(usage.rows.iter().filter(|row| row.grounded).count(), 2);
    assert!(usage.rows.iter().any(|row| row.grounded && row.stream));
    assert!(usage.rows.iter().any(|row| row.grounded && !row.stream));
}

#[tokio::test]
async fn split_pipeline_joins_and_aggregates_with_linked_accounting() {
    use axum::response::IntoResponse;
    use futures::StreamExt;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::{
        sync::Notify,
        time::{sleep, timeout},
    };

    #[derive(Default)]
    struct MockState {
        running: AtomicUsize,
        peak: AtomicUsize,
        retry: AtomicUsize,
        failed: AtomicUsize,
        release_early: Notify,
    }

    async fn run_mock(state: Arc<MockState>, request: Value) -> axum::response::Response {
        let model = request["model"].as_str().unwrap();
        let messages = request["messages"].as_array().unwrap();
        let first_user = messages
            .iter()
            .find(|message| message["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        let last = messages.last().unwrap()["content"].as_str().unwrap();
        let response_content = match model {
            "planner" => {
                assert_eq!(request["response_format"]["type"], "json_object");
                if first_user.contains("deadline-test") {
                    sleep(Duration::from_secs(3)).await;
                }
                if first_user.contains("bad-plan") {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"error":{"message":"planner declined"}})),
                    )
                        .into_response();
                }
                json!({
                    "mode":"split", "merge_instructions":"Include all completed sections",
                    "subtasks":[
                        {"id":"A","title":"Alpha","prompt":"write A"},
                        {"id":"B","title":"Beta","prompt":"write B"},
                        {"id":"C","title":"Gamma","prompt":"write C"}
                    ]
                })
                .to_string()
            }
            "worker" => {
                assert_eq!(messages[0]["content"], "Keep the original system message");
                assert_eq!(request["temperature"], 0);
                assert_eq!(request["max_tokens"], 3);
                assert_ne!(request["stream"], true);
                let active = state.running.fetch_add(1, Ordering::SeqCst) + 1;
                state.peak.fetch_max(active, Ordering::SeqCst);
                let title = if last.contains("Title: Alpha") {
                    "Alpha"
                } else if last.contains("Title: Beta") {
                    "Beta"
                } else {
                    "Gamma"
                };
                if first_user.contains("join") {
                    assert!(last.contains("Write ONLY section"));
                    assert!(
                        last.contains("1. Alpha")
                            && last.contains("2. Beta")
                            && last.contains("3. Gamma")
                    );
                }
                if first_user == "join-early" && title != "Alpha" {
                    state.release_early.notified().await;
                } else {
                    sleep(Duration::from_millis(if title == "Alpha" {
                        55
                    } else {
                        15
                    }))
                    .await;
                }
                state.running.fetch_sub(1, Ordering::SeqCst);
                let fail = if first_user == "all-fail" {
                    true
                } else if first_user == "aggregate" && title == "Beta" {
                    state.retry.fetch_add(1, Ordering::SeqCst) == 0
                } else if first_user == "aggregate" && title == "Gamma" {
                    state.failed.fetch_add(1, Ordering::SeqCst);
                    true
                } else {
                    false
                };
                if fail {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"error":{"message":"worker declined"}})),
                    )
                        .into_response();
                }
                format!("{title} section text")
            }
            "aggregator" => {
                if first_user == "aggregate" {
                    assert!(last.contains("Include all completed sections"));
                    assert!(
                        last.contains("Alpha section text") && last.contains("Beta section text")
                    );
                    assert!(last.contains("\"status\":\"failed\""));
                }
                if request["stream"] == true {
                    let first = json!({"id":"mock","choices":[{"index":0,"delta":{"role":"assistant","content":"Aggregate streamed"},"finish_reason":null}]});
                    let last = json!({"id":"mock","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}});
                    let body = format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n");
                    return ([("content-type", "text/event-stream")], body).into_response();
                }
                if first_user == "bad-plan" {
                    assert_eq!(messages.len(), 2);
                    "Direct fallback".into()
                } else {
                    "Merged answer".into()
                }
            }
            other => panic!("Unexpected stage {other}"),
        };
        Json(json!({
            "choices":[{"index":0,"message":{"role":"assistant","content":response_content},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}
        })).into_response()
    }

    let state = Arc::new(MockState::default());
    let upstream_app = Router::new().route(
        "/v1/chat/completions",
        post({
            let state = state.clone();
            move |Json(request): Json<Value>| run_mock(state.clone(), request)
        }),
    );
    let mut bound = None;
    for port in 18800..=18899 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            bound = Some(listener);
            break;
        }
    }
    let listener = bound.expect("split mock listener");
    let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream_app).await.unwrap() });
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[gateways.llm]
kind = "llm"
path = "/split/v1"

[gateways.llm.providers.mock]
format = "openai"
base_url = "{upstream}"

[[gateways.llm.combos]]
id = "plan"
targets = [{{provider="mock",model="planner",input_cost_per_million=1,output_cost_per_million=1}}]
[[gateways.llm.combos]]
id = "work"
cache = {{enabled = true}}
targets = [{{provider="mock",model="worker",input_cost_per_million=1,output_cost_per_million=1}}]
[[gateways.llm.combos]]
id = "merge"
targets = [{{provider="mock",model="aggregator",input_cost_per_million=1,output_cost_per_million=1}}]

[[gateways.llm.combos]]
id = "aggregate"
strategy = "split"
split = {{planner="plan",worker="work",merge="aggregate",aggregator="merge",max_parallel=2,subtask_max_tokens=3,timeout_secs=12}}

[[gateways.llm.combos]]
id = "join"
strategy = "split"
split = {{planner="plan",worker="work",merge="join",max_parallel=2,subtask_max_tokens=3,timeout_secs=12}}
cache = {{enabled = true}}

[[gateways.llm.combos]]
id = "deadline"
strategy = "split"
split = {{planner="plan",worker="work",merge="join",timeout_secs=1}}
"#
    ));
    let send = |combo: &str, text: &str, streaming: bool| {
        app.clone().oneshot(
            Request::builder().method(Method::POST).uri("/split/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(json!({
                    "model":combo,"stream":streaming,"temperature":0,
                    "messages":[{"role":"system","content":"Keep the original system message"},{"role":"user","content":text}]
                }).to_string())).unwrap(),
        )
    };
    let read = |response: axum::response::Response| async move {
        serde_json::from_slice::<Value>(&response.into_body().collect().await.unwrap().to_bytes())
            .unwrap()
    };

    let aggregate = send("aggregate", "aggregate", false).await.unwrap();
    assert_eq!(aggregate.status(), StatusCode::OK);
    assert_eq!(aggregate.headers()["x-og-split-subtasks"], "3");
    let parent_id = aggregate.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let aggregate = read(aggregate).await;
    assert_eq!(
        aggregate["choices"][0]["message"]["content"],
        "Merged answer"
    );
    assert_eq!(aggregate["split"]["subtasks"][1]["attempts"], 2);
    assert_eq!(aggregate["split"]["subtasks"][2]["status"], "failed");
    assert_eq!(aggregate["usage"]["total_tokens"], 20);
    assert!(aggregate["split"]["cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(state.peak.load(Ordering::SeqCst), 2);
    assert_eq!(state.failed.load(Ordering::SeqCst), 2);
    assert_eq!(state.retry.load(Ordering::SeqCst), 2);

    let logs = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(
        logs.rows
            .iter()
            .filter(|row| row.split_parent_id.as_deref() == Some(&parent_id))
            .count(),
        7
    );
    assert!(logs
        .rows
        .iter()
        .any(|row| row.request_id == parent_id && row.split_parent_id.is_none()));
    let samples = storage
        .combo_slo_samples(
            "2000",
            "9999",
            &[
                "aggregate".into(),
                "plan".into(),
                "work".into(),
                "merge".into(),
            ],
            None,
        )
        .unwrap();
    assert_eq!(samples.len(), 1);
    let errors = storage.gateway_error_rate_stats(300).unwrap();
    assert_eq!((errors[0].total_requests, errors[0].error_requests), (1, 0));

    let join = send("join", "join", false).await.unwrap();
    assert_eq!(join.headers()["x-og-cache"], "miss");
    let join = read(join).await;
    assert_eq!(
        join["choices"][0]["message"]["content"],
        "Alpha section text\n\nBeta section text\n\nGamma section text"
    );
    assert_eq!(join["usage"]["completion_tokens"], 12);
    let cached = send("join", "join", false).await.unwrap();
    assert_eq!(cached.headers()["x-og-cache"], "hit");
    assert_eq!(cached.headers()["x-og-split-subtasks"], "3");
    assert_eq!(read(cached).await["split"]["merge"], "join");

    let direct = send("aggregate", "bad-plan", false).await.unwrap();
    assert_eq!(direct.status(), StatusCode::OK);
    let direct = read(direct).await;
    assert_eq!(direct["split"]["mode"], "direct");
    assert_eq!(
        direct["choices"][0]["message"]["content"],
        "Direct fallback"
    );

    let failed = send("aggregate", "all-fail", false).await.unwrap();
    assert_eq!(failed.status(), StatusCode::BAD_GATEWAY);
    assert!(read(failed).await["split"]["subtasks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|task| task["status"] == "failed"));

    let early = send("join", "join-early", true).await.unwrap();
    assert_eq!(early.headers()["x-og-split-plan-ms"], "pending");
    let mut body = early.into_body().into_data_stream();
    let mut events = String::new();
    timeout(Duration::from_secs(5), async {
        while !events.contains("Alpha section text") {
            let bytes = body.next().await.unwrap().unwrap();
            events.push_str(std::str::from_utf8(&bytes).unwrap());
        }
    })
    .await
    .expect("the first section must arrive before other workers are released");
    assert!(events.contains(": split in progress"));
    assert!(!events.contains("Beta section text"));
    // Beta is already blocked. Gamma will get scheduled once Alpha or Beta completes.
    state.release_early.notify_waiters();
    state.release_early.notify_one();
    while let Some(frame) = timeout(Duration::from_secs(5), body.next()).await.unwrap() {
        events.push_str(std::str::from_utf8(&frame.unwrap()).unwrap());
    }
    assert!(events.find("Beta section text").unwrap() < events.find("Gamma section text").unwrap());
    assert!(events.contains("\"work_ms\"") && events.ends_with("data: [DONE]\n\n"));

    let out = send("aggregate", "stream-aggregate", true)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let out = String::from_utf8(out.to_vec()).unwrap();
    assert!(
        out.contains("Aggregate streamed")
            && out.contains("\"merge_ms\"")
            && out.ends_with("data: [DONE]\n\n")
    );
    let deadline = send("deadline", "deadline-test", false).await.unwrap();
    assert_eq!(deadline.status(), StatusCode::GATEWAY_TIMEOUT);
    let deadline = read(deadline).await;
    assert!(deadline["split"]["plan_ms"].as_u64().unwrap() >= 900);
    let children = storage
        .query_usage_logs(&UsageLogFilter {
            split_parent_id: Some(deadline["id"].as_str().unwrap().to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(children.rows.len(), 1);
    assert_eq!(children.rows[0].status_code, 504);
    assert_eq!(children.rows[0].requested_model, "plan");
}

#[tokio::test]
async fn split_native_stages_ground_children_and_keep_parent_cache_fresh() {
    use axum::extract::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let worker_calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new().route(
        "/v1beta/models/:action",
        post({
            let worker_calls = worker_calls.clone();
            move |Path(action): Path<String>, Json(request): Json<Value>| {
                let worker_calls = worker_calls.clone();
                async move {
                    let mut result = json!({
                        "candidates": [{"content":{"parts":[]},"finishReason":"STOP"}],
                        "usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":3,"totalTokenCount":5}
                    });
                    let candidate = &mut result["candidates"][0];
                    match action.as_str() {
                        "planner:generateContent" => {
                            assert!(request.get("tools").is_none());
                            candidate["content"]["parts"] = json!([{"text":json!({
                                "mode":"split",
                                "subtasks":[
                                    {"id":"one","title":"One","prompt":"Write the first section"},
                                    {"id":"two","title":"Two","prompt":"Write the second section"}
                                ]
                            }).to_string()}]);
                        }
                        "grounded-worker:generateContent" | "metadata-worker:generateContent" => {
                            worker_calls.fetch_add(1, Ordering::SeqCst);
                            if action.starts_with("grounded-worker") {
                                assert_eq!(request["tools"], json!([{"googleSearch":{}}]));
                            } else {
                                assert!(request.get("tools").is_none());
                            }
                            candidate["content"]["parts"] = json!([{"text":"Grounded section"}]);
                            candidate["groundingMetadata"] = json!({
                                "webSearchQueries":["mock query"],
                                "groundingChunks":[{"web":{"uri":"https://example.org/source","title":"Mock source"}}]
                            });
                        }
                        _ => panic!("Unexpected Gemini action: {action}"),
                    }
                    Json(result)
                }
            }
        }),
    );
    let mut listener = None;
    for port in 18800..=18899 {
        if let Ok(bound) = TcpListener::bind(("127.0.0.1", port)).await {
            listener = Some(bound);
            break;
        }
    }
    let listener = listener.expect("a loopback mock port must be available");
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[gateways.llm]
kind = "llm"
path = "/split-native/v1"

[gateways.llm.providers.mock]
format = "gemini"
base_url = "{upstream}"
api_key = "mock-split-native-key"
native_tools = ["google_search"]

[[gateways.llm.combos]]
id = "planner"
targets = [{{provider="mock",model="planner",native_tools=[]}}]

[[gateways.llm.combos]]
id = "grounded-worker"
targets = [{{provider="mock",model="grounded-worker"}}]
cache = {{enabled = true}}

[[gateways.llm.combos]]
id = "metadata-worker"
targets = [{{provider="mock",model="metadata-worker",native_tools=[]}}]
cache = {{enabled = true}}

[[gateways.llm.combos]]
id = "split-grounded"
strategy = "split"
split = {{planner="planner",worker="grounded-worker",merge="join",max_parallel=2}}
cache = {{enabled = true}}

[[gateways.llm.combos]]
id = "split-metadata"
strategy = "split"
split = {{planner="planner",worker="metadata-worker",merge="join",max_parallel=2}}
cache = {{enabled = true}}
"#
    ));

    for (combo, cache_header) in [("split-grounded", None), ("split-metadata", Some("miss"))] {
        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/split-native/v1/chat/completions")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"model":combo,"temperature":0,
                                "messages":[{"role":"user","content":"Write a two-part answer"}]
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("x-og-cache")
                    .and_then(|value| value.to_str().ok()),
                cache_header
            );
            let parent = response.headers()["x-open-gateway-request-id"]
                .to_str()
                .unwrap()
                .to_owned();
            let body: Value =
                serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                    .unwrap();
            assert_eq!(
                body["choices"][0]["message"]["content"],
                "Grounded section\n\nGrounded section"
            );
            assert_eq!(body["usage"]["total_tokens"], 15);
            let children = storage
                .query_usage_logs(&UsageLogFilter {
                    split_parent_id: Some(parent),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(children.rows.len(), 3);
            assert_eq!(children.rows.iter().filter(|row| row.grounded).count(), 2);
            assert!(children
                .rows
                .iter()
                .filter(|row| row.grounded)
                .all(|row| row.requested_model.ends_with("-worker")));
        }
    }
    assert_eq!(worker_calls.load(Ordering::SeqCst), 8);
    let logs = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert!(logs
        .rows
        .iter()
        .filter(|row| row.split_parent_id.is_none())
        .all(|row| !row.grounded));
}

#[tokio::test]
async fn json_guard_validates_repairs_and_replays_structured_chat() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let upstream_seen = seen.clone();
    let mock = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
        let seen = upstream_seen.clone();
        async move {
            assert!(body.get("og_json_guard").is_none());
            seen.lock().unwrap().push(body.clone());
            let messages = body["messages"].as_array().unwrap();
            let scenario = messages.iter().find(|message| message["role"] == "user").unwrap()["content"].as_str().unwrap();
            let repaired = messages.last().unwrap()["content"].as_str().unwrap().starts_with("The previous output failed");
            if repaired {
                assert_eq!(body["temperature"], 0);
                assert_eq!(body["stream"], false);
                assert_eq!(messages[messages.len() - 2]["role"], "assistant");
            }
            if scenario == "unsupported" && body.get("response_format").is_some() {
                return (StatusCode::BAD_REQUEST, Json(json!({"error":{"message":"response_format is unsupported"}}))).into_response();
            }
            let output = match scenario {
                "fenced" => "```json\n{\"count\":1}\n```",
                "prose" => "Result: {\"count\":1}",
                "parse only" => "[true, 3]",
                "unsupported" => "{\"count\":2}",
                "same" | "stream repair" if repaired => "{\"count\":2}",
                "next" if body["model"] == "fallback-model" => "{\"count\":3}",
                "bad" if body["model"] == "fallback-model" => "last output remains raw",
                _ => "{\"count\":\"bad\"}",
            };
            let finish = if scenario == "bad" { "length" } else { "stop" };
            let usage = json!({"prompt_tokens":10,"completion_tokens":5,"total_tokens":15});
            if body["stream"] == true {
                let (head, tail) = output.split_at(output.len() / 2);
                let sse = [json!({"choices":[{"index":0,"delta":{"role":"assistant","content":head},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{"content":tail},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]}),
                    json!({"choices":[],"usage":usage})]
                    .into_iter()
                    .map(|event| format!("data: {event}\n\n"))
                    .collect::<String>() + "data: [DONE]\n\n";
                return ([("content-type", "text/event-stream")], sse).into_response();
            }
            Json(json!({"id":"mock","object":"chat.completion","created":123,
                "model":body["model"], "choices":[{"index":0,"message":{"role":"assistant","content":output},"finish_reason":finish}],
                "usage":usage})).into_response()
        }
    }));
    let mut listener = None;
    for port in 18800..=18899 {
        if let Ok(bound) = TcpListener::bind(("127.0.0.1", port)).await {
            listener = Some(bound);
            break;
        }
    }
    let listener = listener.expect("expected an open Night 3 loopback port");
    let upstream = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let (app, storage) = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["test-master"]

[capture]
enabled = true

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.local]
format = "openai"
base_url = "http://{upstream}/v1"
api_key = "mock"

[[gateways.llm.combos]]
id = "guard"
aliases = ["guard-alias"]
strategy = "priority"
targets = [
    {{ provider = "local", model = "primary-model", priority = 1, input_cost_per_million = 1.0, output_cost_per_million = 2.0 }},
    {{ provider = "local", model = "fallback-model", priority = 2, input_cost_per_million = 1.0, output_cost_per_million = 2.0 }}
]

[[gateways.llm.combos]]
id = "guard-off"
json_guard = {{ enabled = false }}
targets = [{{ provider = "local", model = "primary-model" }}]
"#
    ));
    let schema = json!({"type":"json_schema","json_schema":{"name":"test","strict":true,"schema":{
        "type":"object","properties":{"count":{"type":"integer"}},"required":["count"],"additionalProperties":false
    }}});
    let send = |payload: Value| {
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .header("x-og-capture", "1")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
    };
    for (scenario, expected_status, expected_output, models) in [
        ("fenced", "valid", "{\"count\":1}", vec!["primary-model"]),
        ("prose", "valid", "{\"count\":1}", vec!["primary-model"]),
        (
            "same",
            "repaired",
            "{\"count\":2}",
            vec!["primary-model", "primary-model"],
        ),
        (
            "next",
            "repaired",
            "{\"count\":3}",
            vec!["primary-model", "primary-model", "fallback-model"],
        ),
        (
            "bad",
            "failed",
            "last output remains raw",
            vec!["primary-model", "primary-model", "fallback-model"],
        ),
        ("parse only", "valid", "[true, 3]", vec!["primary-model"]),
        (
            "unsupported",
            "repaired",
            "{\"count\":2}",
            vec!["primary-model", "primary-model"],
        ),
    ] {
        seen.lock().unwrap().clear();
        let format = if scenario == "parse only" {
            json!({"type":"json_object"})
        } else {
            schema.clone()
        };
        let res = send(json!({"model":"guard-alias", "messages":[{"role":"user","content":scenario}], "response_format":format})).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{scenario}");
        assert_eq!(
            res.headers()["x-og-json-guard"],
            expected_status,
            "{scenario}"
        );
        let id = res.headers()["x-open-gateway-request-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let value: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(value["choices"][0]["message"]["content"], expected_output);
        assert_eq!(value["og_json_guard"]["repairs"], models.len() - 1);
        if expected_status == "failed" {
            assert_eq!(value["choices"][0]["finish_reason"], "length");
            assert!(!value["og_json_guard"]["errors"]
                .as_array()
                .unwrap()
                .is_empty());
        }
        let calls = seen.lock().unwrap().clone();
        let actual_models: Vec<_> = calls
            .iter()
            .map(|call| call["model"].as_str().unwrap())
            .collect();
        assert_eq!(actual_models, models);
        assert_eq!(calls[0]["response_format"], format);
        if scenario == "unsupported" {
            assert!(calls[1].get("response_format").is_none());
        }
        if scenario == "next" {
            let logs = storage
                .query_usage_logs(&UsageLogFilter::default())
                .unwrap();
            let parent = logs.rows.iter().find(|row| row.request_id == id).unwrap();
            let children: Vec<_> = logs
                .rows
                .iter()
                .filter(|row| row.repair_of.as_deref() == Some(&id))
                .collect();
            assert_eq!(children.len(), 3);
            assert_eq!(parent.cost_usd, 0.0);
            assert_eq!(children.iter().map(|row| row.total_tokens).sum::<u64>(), 45);
            let cost: f64 = children.iter().map(|row| row.cost_usd).sum();
            assert!((cost - 0.00006).abs() < 1e-9);
            assert!((value["og_json_guard"]["cost_usd"].as_f64().unwrap() - cost).abs() < 1e-9);
            assert_eq!(value["usage"]["total_tokens"], 45);
            let captured = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    let rows = storage
                        .query_usage_logs(&UsageLogFilter::default())
                        .unwrap()
                        .rows;
                    let count = rows
                        .iter()
                        .filter(|row| {
                            row.repair_of.as_deref() == Some(&id) && row.capture_id.is_some()
                        })
                        .count();
                    if count == 3 {
                        break count;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("all repair captures are persisted");
            assert_eq!(captured, 3);
        }
    }

    for (scenario, expected_status, expected_output, calls) in [
        ("fenced", "valid", r#"{"count":1}"#, 1),
        ("stream repair", "repaired", r#"{"count":2}"#, 2),
        ("bad", "failed", "last output remains raw", 3),
    ] {
        seen.lock().unwrap().clear();
        let res = send(
            json!({"model":"guard","stream":true,"stream_options":{"include_usage":true},
            "messages":[{"role":"user","content":scenario}], "response_format":schema}),
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{scenario}");
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        assert_eq!(res.headers()["x-og-json-guard"], expected_status);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let sse = std::str::from_utf8(&bytes).unwrap();
        assert!(sse.ends_with("data: [DONE]\n\n"));
        let events: Vec<Value> = sse
            .lines()
            .filter_map(|line| serde_json::from_str(line.strip_prefix("data: ")?).ok())
            .collect();
        assert!(events
            .iter()
            .any(|event| event["choices"][0]["delta"]["content"] == expected_output));
        assert!(events
            .iter()
            .any(|event| event["usage"]["total_tokens"] == calls * 15));
        assert!(events
            .iter()
            .any(|event| event["og_json_guard"]["status"] == expected_status));
        assert!(!sse.contains("count\\\":\\\"bad"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), calls);
        assert_eq!(seen[0]["stream"], true);
    }

    for (model, opt_out) in [
        ("guard", json!({"og_json_guard":false})),
        ("guard-off", json!({})),
    ] {
        seen.lock().unwrap().clear();
        let mut payload = json!({"model":model, "messages":[{"role":"user","content":"fenced"}], "response_format":schema});
        payload
            .as_object_mut()
            .unwrap()
            .extend(opt_out.as_object().unwrap().clone());
        let res = send(payload).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(!res.headers().contains_key("x-og-json-guard"));
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value["choices"][0]["message"]["content"]
            .as_str()
            .unwrap()
            .starts_with("```json"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["messages"].as_array().unwrap().len(), 1);
    }

    seen.lock().unwrap().clear();
    let res = send(json!({"model":"guard","messages":[{"role":"user","content":"fenced"}],
        "response_format":{"type":"json_schema","json_schema":{"schema":{"$ref":"https://example.invalid/schema"}}}
    })).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(seen.lock().unwrap().is_empty());
}
