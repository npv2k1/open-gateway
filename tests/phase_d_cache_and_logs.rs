use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    routing::{get, post},
    Json, Router,
};
use futures::StreamExt;
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::{LiveLogEvent, LiveLogHub},
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    proxy::ProxyService,
    server::build_inner_router,
    storage::Storage,
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn spawn_mock(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn build_app(toml: &str, hub: Arc<LiveLogHub>) -> (Router, Arc<Storage>) {
    let cfg = GatewayConfig::parse(toml).unwrap();
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let selectors: HashMap<String, _> = cfg
        .api_key_pools
        .iter()
        .map(|(n, p)| (n.clone(), create_selector(p)))
        .collect();
    let llm = Arc::new(
        LlmRouter::new(
            cfg.llm.clone(),
            selectors.clone(),
            storage.clone(),
            metrics.clone(),
        )
        .with_live_logs(hub.clone()),
    );
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), selectors.clone()));
    let tasks = Arc::new(
        TaskGateway::new(
            cfg.tasks.clone(),
            cfg.llm.clone(),
            selectors.clone(),
            storage.clone(),
            metrics.clone(),
        )
        .with_live_logs(hub.clone()),
    );
    let gateways = Arc::new(GatewayRegistry::from_config_with_logs(
        &cfg,
        &selectors,
        storage.clone(),
        metrics.clone(),
        hub.clone(),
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
    let oauth =
        open_gateway::oauth::OAuthManager::new(&cfg, storage.clone(), metrics.clone(), hub.clone());
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "phase-d-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp,
        tasks,
        gateways,
        live_logs: hub,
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

#[tokio::test]
async fn test_provider_models_sqlite_cache_ttl_refresh_and_error_fallback() {
    let models_hits = Arc::new(AtomicUsize::new(0));
    let fail_upstream = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let models_payload = Arc::new(Mutex::new(json!({
        "object": "list",
        "data": [
            {
                "id": "gpt-4o-mini",
                "context_length": 128000,
                "pricing": { "prompt": "0.00000015", "completion": "0.0000006" }
            },
            {
                "id": "gpt-4.1",
                "context_length": 1000000
            }
        ]
    })));

    let upstream = spawn_mock(Router::new().route(
        "/v1/models",
        get({
            let hits = models_hits.clone();
            let fail = fail_upstream.clone();
            let payload = models_payload.clone();
            move || {
                let hits = hits.clone();
                let fail = fail.clone();
                let payload = payload.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if fail.load(Ordering::SeqCst) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "error": "boom" })),
                        );
                    }
                    let body = payload.lock().unwrap().clone();
                    (StatusCode::OK, Json(body))
                }
            }
        }),
    ))
    .await;

    let master = "phase-d-master";
    let toml = format!(
        r#"
model_list_ttl_hours = 1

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
enabled = true

[gateways.llm.providers.up]
format = "openai"
base_url = "{upstream}/v1"
api_key = "k-1"

[[gateways.llm.combos]]
id = "c1"
targets = [{{ provider = "up", model = "gpt-4o-mini" }}]
"#
    );

    let (app, storage) = build_app(&toml, Arc::new(LiveLogHub::new()));

    // 1. Cold fetch hits upstream and populates SQLite cache + metadata
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/gateways/llm/providers/up/models")
                .header("authorization", master)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let b1: Value =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b1["source"], "live");
    assert_eq!(b1["stale"], false);
    assert_eq!(models_hits.load(Ordering::SeqCst), 1);
    assert_eq!(b1["metadata"]["gpt-4o-mini"]["context_window"], 128000);
    assert!(
        (b1["metadata"]["gpt-4o-mini"]["input_cost_per_million"]
            .as_f64()
            .unwrap()
            - 0.15)
            .abs()
            < 1e-6
    );

    // 2. Warm read hits SQLite cache (upstream hit count unchanged)
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/gateways/llm/providers/up/models")
                .header("authorization", master)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(models_hits.load(Ordering::SeqCst), 1);

    // 3. Upstream failure during ?refresh=1 preserves cached models and returns error
    fail_upstream.store(true, Ordering::SeqCst);
    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/gateways/llm/providers/up/models?refresh=1")
                .header("authorization", master)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    let b3: Value =
        serde_json::from_slice(&r3.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(models_hits.load(Ordering::SeqCst), 2);
    assert_eq!(b3["models"], json!(["gpt-4.1", "gpt-4o-mini"]));
    assert!(b3["error"].as_str().unwrap().contains("HTTP 500"));

    // 4. Stale cache returns stale=true immediately and triggers background refresh
    fail_upstream.store(false, Ordering::SeqCst);
    *models_payload.lock().unwrap() = json!({
        "object": "list",
        "data": [{ "id": "gpt-4.1-mini", "context_length": 200000 }]
    });
    let mut cached = storage
        .get_provider_models_cache("llm", "up")
        .unwrap()
        .unwrap();
    cached.fetched_at -= 7200; // older than 1h TTL
    storage.upsert_provider_models_cache(&cached).unwrap();

    let r4 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/gateways/llm/providers/up/models")
                .header("authorization", master)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    let b4: Value =
        serde_json::from_slice(&r4.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b4["stale"], true);
    assert_eq!(b4["models"], json!(["gpt-4.1", "gpt-4o-mini"]));

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let updated = storage
        .get_provider_models_cache("llm", "up")
        .unwrap()
        .unwrap();
    assert_eq!(updated.models, vec!["gpt-4.1-mini".to_string()]);

    // 5. base_url hash mismatch invalidates cache and re-fetches
    let mut mismatched = storage
        .get_provider_models_cache("llm", "up")
        .unwrap()
        .unwrap();
    mismatched.base_url_hash = "different-hash".to_string();
    mismatched.models = vec!["old-stale-url-model".to_string()];
    storage.upsert_provider_models_cache(&mismatched).unwrap();

    let r5 = app
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/gateways/llm/providers/up/models")
                .header("authorization", master)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b5: Value =
        serde_json::from_slice(&r5.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b5["stale"], false);
    assert_eq!(b5["models"], json!(["gpt-4.1-mini"]));
}

#[tokio::test]
async fn test_sse_live_logs_redaction_filtering_and_lagged_event() {
    let upstream = spawn_mock(Router::new().route(
        "/v1/chat/completions",
        post(|| async move {
            Json(json!({
                "id": "cmpl-1",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "TOP_SECRET_RESPONSE_BODY" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            }))
        }),
    ))
    .await;

    let master = "sse-master";
    let toml = format!(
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
enabled = true

[gateways.llm.providers.up]
format = "openai"
base_url = "{upstream}/v1"
api_key = "sk-super-secret-live-key"

[[gateways.llm.combos]]
id = "c1"
targets = [{{ provider = "up", model = "gpt-4o-mini" }}]
"#
    );

    let hub = Arc::new(LiveLogHub::with_capacity(16));
    let (app, _storage) = build_app(&toml, hub.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app_bg = app.clone();
    tokio::spawn(async move {
        axum::serve(listener, app_bg).await.unwrap();
    });

    // Connect SSE stream filtered to gateway=llm
    let client = reqwest::Client::new();
    let sse_resp = client
        .get(format!(
            "http://{}/_gateway/api/logs/stream?gateway=llm",
            addr
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);
    let mut byte_stream = sse_resp.bytes_stream();

    // Send a request with distinctive prompt text to verify prompt/response redaction
    let chat_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", format!("Bearer {}", master))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "c1",
                        "messages": [{"role": "user", "content": "TOP_SECRET_PROMPT_BODY"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);

    let mut received = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(std::time::Duration::from_millis(250), byte_stream.next()).await
        {
            received.push_str(&String::from_utf8_lossy(&chunk));
            if received.contains("request_finished") {
                break;
            }
        }
    }

    assert!(
        received.contains("event: request_started"),
        "got: {}",
        received
    );
    assert!(received.contains("event: attempt"), "got: {}", received);
    assert!(
        received.contains("event: request_finished"),
        "got: {}",
        received
    );
    assert!(!received.contains("TOP_SECRET_PROMPT_BODY"));
    assert!(!received.contains("TOP_SECRET_RESPONSE_BODY"));
    assert!(!received.contains("sk-super-secret-live-key"));

    // Lagged behavior when >16 events flood a slow receiver
    let slow_resp = client
        .get(format!("http://{}/_gateway/api/logs/stream", addr))
        .header("authorization", master)
        .send()
        .await
        .unwrap();
    let mut slow_stream = slow_resp.bytes_stream();
    for i in 0..40 {
        hub.emit(LiveLogEvent::RequestStarted {
            request_id: format!("req-flood-{}", i),
            timestamp: "2026-12-04T00:00:00Z".into(),
            gateway: "llm".into(),
            combo: "c1".into(),
            client: "test".into(),
            ingress: "openai".into(),
        });
    }
    let mut lag_buf = String::new();
    let lag_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < lag_deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(std::time::Duration::from_millis(250), slow_stream.next()).await
        {
            lag_buf.push_str(&String::from_utf8_lossy(&chunk));
            if lag_buf.contains("event: lagged") {
                break;
            }
        }
    }
    assert!(
        lag_buf.contains("event: lagged"),
        "expected lagged event, got: {}",
        lag_buf
    );
}

#[tokio::test]
async fn early_rejections_emit_live_log_events() {
    let hub = Arc::new(LiveLogHub::new());
    let mut rx = hub.subscribe();
    let master = "Bearer early-rej-master";
    let toml = format!(
        r#"
[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["{master}"]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
enabled = true

[gateways.llm.providers.up]
format = "openai"
base_url = "http://127.0.0.1:9/v1"
api_key = "fake-k"

[[gateways.llm.combos]]
id = "c1"
targets = [{{ provider = "up", model = "gpt-4o-mini" }}]

[gateways.stt]
kind = "stt"
path = "/stt/v1"
enabled = true

[gateways.stt.providers.up_stt]
format = "openai_stt"
base_url = "http://127.0.0.1:9/v1"
api_key = "fake-k"

[[gateways.stt.combos]]
id = "asr-1"
targets = [{{ provider = "up_stt", adapter = "openai_stt", model = "whisper-1" }}]
"#
    );

    let (app, storage) = build_app(&toml, hub);
    let vk = storage
        .create_virtual_key(open_gateway::storage::CreateVirtualKeyRequest {
            name: "vk-restricted".into(),
            allowed_models: vec!["other-model".into()],
            allowed_gateways: vec!["stt".into()],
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

    // 1. 401 bad token on LLM router
    let r401 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer wrong-token")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "c1", "messages": [{"role":"user","content":"hi"}] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r401.status(), StatusCode::UNAUTHORIZED);
    let ev1 = tokio::time::timeout(std::time::Duration::from_millis(250), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match ev1 {
        LiveLogEvent::RequestFinished {
            status,
            combo,
            provider,
            error,
            ..
        } => {
            assert_eq!(status, 401);
            assert_eq!(combo, "c1");
            assert_eq!(provider, "");
            assert!(error.is_some());
        }
        other => panic!("expected RequestFinished for 401, got {:?}", other),
    }

    // 2. 404 unknown model on LLM router
    let r404 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", master)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "missing-model", "messages": [{"role":"user","content":"hi"}] }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r404.status(), StatusCode::NOT_FOUND);
    let ev2 = tokio::time::timeout(std::time::Duration::from_millis(250), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match ev2 {
        LiveLogEvent::RequestFinished {
            status,
            combo,
            provider,
            error,
            ..
        } => {
            assert_eq!(status, 404);
            assert_eq!(combo, "missing-model");
            assert_eq!(provider, "");
            assert!(error.is_some());
        }
        other => panic!("expected RequestFinished for 404, got {:?}", other),
    }

    // 3. 403 VK blocked by allowed_gateways
    let r403_gw = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", format!("Bearer {}", vk.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "model": "c1", "messages": [{"role":"user","content":"hi"}] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r403_gw.status(), StatusCode::FORBIDDEN);
    let ev3 = tokio::time::timeout(std::time::Duration::from_millis(250), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match ev3 {
        LiveLogEvent::RequestFinished {
            status,
            provider,
            error,
            ..
        } => {
            assert_eq!(status, 403);
            assert_eq!(provider, "");
            assert!(error.unwrap_or_default().contains("not permitted"));
        }
        other => panic!("expected RequestFinished for 403 gw, got {:?}", other),
    }

    // 4. 403 VK blocked by allowed_models on task gateway
    let r403_task = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-1")
                .header("authorization", format!("Bearer {}", vk.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "audio_base64": "AQID" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r403_task.status(), StatusCode::FORBIDDEN);
    let ev4 = tokio::time::timeout(std::time::Duration::from_millis(250), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match ev4 {
        LiveLogEvent::RequestFinished {
            status,
            gateway,
            combo,
            provider,
            ..
        } => {
            assert_eq!(status, 403);
            assert_eq!(gateway, "stt");
            assert_eq!(combo, "asr-1");
            assert_eq!(provider, "");
        }
        other => panic!("expected RequestFinished for 403 task, got {:?}", other),
    }
}

#[tokio::test]
async fn draft_provider_config_test_and_discover_work_for_unsaved_virtual_group() {
    let seen_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let upstream = spawn_mock(Router::new().route(
        "/v1/models",
        get({
            let seen_auth = seen_auth.clone();
            move |req: axum::extract::Request| {
                let seen_auth = seen_auth.clone();
                async move {
                    if let Some(auth) = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                    {
                        seen_auth.lock().unwrap().push(auth.to_string());
                    }
                    Json(json!({
                        "object": "list",
                        "data": [
                            { "id": "mock-draft-whisper" },
                            { "id": "mock-draft-whisper-2" }
                        ]
                    }))
                }
            }
        }),
    ))
    .await;

    let toml = r#"
[server]
host = "127.0.0.1"
port = 0

[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["master-tok"]

[ui]
enabled = true
path = "/_gateway"
"#;

    let hub = Arc::new(LiveLogHub::new());
    let (app, _) = build_app(toml, hub);

    // Notice gateway group "stt" is NOT in active config yet (virtual unconfigured group in U1/U3)
    let draft_payload = json!({
        "provider": "groq-stt",
        "provider_config": {
            "format": "openai",
            "base_url": format!("{}/v1", upstream),
            "api_key": "sk-draft-secret",
            "enabled": true
        }
    });

    let test_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/gateways/stt/providers/test")
                .header("authorization", "master-tok")
                .header("content-type", "application/json")
                .body(Body::from(draft_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(test_res.status(), StatusCode::OK);
    let test_body = test_res.into_body().collect().await.unwrap().to_bytes();
    let test_json: Value = serde_json::from_slice(&test_body).unwrap();
    assert_eq!(test_json["ok"], true, "test_json={test_json}");

    let disc_res = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/gateways/stt/providers/discover")
                .header("authorization", "master-tok")
                .header("content-type", "application/json")
                .body(Body::from(draft_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disc_res.status(), StatusCode::OK);
    let disc_body = disc_res.into_body().collect().await.unwrap().to_bytes();
    let disc_json: Value = serde_json::from_slice(&disc_body).unwrap();
    assert_eq!(disc_json["source"], "live", "disc_json={disc_json}");
    let models = disc_json["models"].as_array().unwrap();
    assert!(models.iter().any(|m| m == "mock-draft-whisper"));

    let auths = seen_auth.lock().unwrap();
    assert_eq!(auths.len(), 2);
    assert!(auths.iter().all(|h| h == "Bearer sk-draft-secret"));
}
