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
    atomic::{AtomicU8, Ordering},
    Arc,
};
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

fn build_app_from_toml(toml: &str) -> (Router, Arc<LiveLogHub>) {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse cleanly");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
    let api_key_selectors: HashMap<String, _> = cfg
        .api_key_pools
        .iter()
        .map(|(n, p)| (n.clone(), create_selector(p)))
        .collect();
    let llm = Arc::new(
        LlmRouter::new(
            cfg.llm.clone(),
            api_key_selectors.clone(),
            storage.clone(),
            metrics.clone(),
        )
        .with_live_logs(live_logs.clone()),
    );
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), api_key_selectors.clone()));
    let tasks = Arc::new(TaskGateway::new(
        cfg.tasks.clone(),
        cfg.llm.clone(),
        api_key_selectors.clone(),
        storage.clone(),
        metrics.clone(),
    ));
    let gateways = Arc::new(GatewayRegistry::from_config_with_logs(
        &cfg,
        &api_key_selectors,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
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
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "phase-e-test.toml".into(),
        reload_tx,
        storage,
        llm,
        mcp,
        tasks,
        gateways,
        live_logs: live_logs.clone(),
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
    let app = build_inner_router(state, &cfg);
    (app, live_logs)
}

#[tokio::test]
async fn combo_strategy_auto_difficulty_shadow_rules_preview_and_sse() {
    let decision_mode = Arc::new(AtomicU8::new(0));
    let decision_mode_clone = decision_mode.clone();

    let mock_upstream = Router::new()
        .route(
            "/v1beta/decisions",
            post(move |Json(payload): Json<Value>| {
                let mode = decision_mode_clone.load(Ordering::Relaxed);
                async move {
                    let (choice, prob) = match mode {
                        1 => ("needs_strong", 0.15),
                        _ => ("fast_ok", 0.96),
                    };
                    assert_eq!(payload["questions"]["route"]["type"], "choice");
                    Json(json!({
                        "answers": {
                            "route": {
                                "type": "choice",
                                "choice": choice,
                                "probabilities": { (choice): prob }
                            }
                        },
                        "usageMetadata": { "promptTokenCount": 12 }
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(payload): Json<Value>| async move {
                // Emulated LLM classifier target inside decision gateway
                if payload["model"] == "gpt-4o-mini-judge" {
                    return Json(json!({
                        "id": "dec_chat",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": r#"{"route":{"type":"choice","choice":"rule_1","probabilities":{"rule_1":0.95,"default":0.05}}}"#
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12 }
                    }));
                }
                let model = payload["model"].as_str().unwrap_or("unknown");
                Json(json!({
                    "id": "chat_1",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": format!("served:{model}") },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
                }))
            }),
        );

    let mock_base = spawn_mock_upstream(mock_upstream).await;

    let toml = format!(
        r#"
[admin]
enabled = true
path = "/admin"

[master_access_token]
enabled = true
tokens = ["Bearer test-master"]

[gateways.llm]
kind = "llm"

[gateways.llm.providers.oa]
format = "openai"
base_url = "{mock_base}/v1"
api_key = "oa-key"

[[gateways.llm.combos]]
id = "fast-combo"
targets = [{{ provider = "oa", model = "gpt-4o-mini" }}]

[[gateways.llm.combos]]
id = "strong-combo"
targets = [{{ provider = "oa", model = "gpt-4o-strong" }}]

[[gateways.llm.combos]]
id = "code-combo"
targets = [{{ provider = "oa", model = "coder-model" }}]

[[gateways.llm.combos]]
id = "smart-router"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "gemini-clf"
mode = "difficulty"
fast_combo = "fast-combo"
strong_combo = "strong-combo"
fast_threshold = 0.85
timeout_ms = 2000

[[gateways.llm.combos]]
id = "shadow-router"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "gemini-clf"
mode = "difficulty"
fast_combo = "fast-combo"
strong_combo = "strong-combo"
shadow = true
timeout_ms = 2000

[[gateways.llm.combos]]
id = "rules-router"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "oa-clf"
mode = "rules"
strong_combo = "strong-combo"
timeout_ms = 2000
[[gateways.llm.combos.auto.rules]]
condition = "Write or debug source code"
combo = "code-combo"

[gateways.decision]
kind = "decision"

[gateways.decision.providers.gem]
format = "gemini"
base_url = "{mock_base}"
api_key = "gem-key"

[gateways.decision.providers.oa_dec]
format = "openai"
base_url = "{mock_base}/v1"
api_key = "oa-dec-key"

[[gateways.decision.combos]]
id = "gemini-clf"
targets = [{{ provider = "gem", model = "gemini-decision-1" }}]

[[gateways.decision.combos]]
id = "oa-clf"
targets = [{{ provider = "oa_dec", model = "gpt-4o-mini-judge" }}]
"#
    );

    let (app, live_logs) = build_app_from_toml(&toml);
    let mut rx = live_logs.subscribe();

    // 1. Difficulty -> fast_ok selects fast-combo
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-router",
                        "messages": [{"role": "user", "content": "Say hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-open-gateway-auto-routing")
            .and_then(|v| v.to_str().ok()),
        Some("fast")
    );
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "served:gpt-4o-mini"
    );

    // Verify AutoDecision event was emitted
    let mut saw_fast_decision = false;
    while let Ok(ev) = rx.try_recv() {
        if let LiveLogEvent::AutoDecision {
            gateway,
            combo,
            decision_gateway,
            decision_combo,
            mode,
            chosen_combo,
            shadow,
            ..
        } = ev
        {
            if combo == "smart-router" {
                assert_eq!(gateway, "llm");
                assert_eq!(decision_gateway, "decision");
                assert_eq!(decision_combo, "gemini-clf");
                assert_eq!(mode, "difficulty");
                assert_eq!(chosen_combo, "fast-combo");
                assert!(!shadow);
                saw_fast_decision = true;
            }
        }
    }
    assert!(saw_fast_decision, "expected AutoDecision live log event");

    // 2. Difficulty -> needs_strong selects strong-combo
    decision_mode.store(1, Ordering::Relaxed);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-router",
                        "messages": [{"role": "user", "content": "Solve this distributed lock issue"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-open-gateway-auto-routing")
            .and_then(|v| v.to_str().ok()),
        Some("strong")
    );
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "served:gpt-4o-strong"
    );

    // 3. Shadow mode -> classifier picks fast, serves strong-combo, logs shadow=true
    decision_mode.store(0, Ordering::Relaxed);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "shadow-router",
                        "messages": [{"role": "user", "content": "Hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-open-gateway-auto-routing")
            .and_then(|v| v.to_str().ok()),
        Some("shadow-fast")
    );
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "served:gpt-4o-strong"
    );

    let mut saw_shadow_decision = false;
    while let Ok(ev) = rx.try_recv() {
        if let LiveLogEvent::AutoDecision {
            combo,
            chosen_combo,
            shadow,
            ..
        } = ev
        {
            if combo == "shadow-router" {
                assert!(shadow);
                assert_eq!(chosen_combo, "fast-combo");
                saw_shadow_decision = true;
            }
        }
    }
    assert!(saw_shadow_decision, "expected shadow AutoDecision event");

    // 4. Rules mode backed by OpenAI json_schema classifier inside decision gateway
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "rules-router",
                        "messages": [{"role": "user", "content": "Fix my Rust lifetime bug"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-open-gateway-auto-routing")
            .and_then(|v| v.to_str().ok()),
        Some("custom-rule-1")
    );
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "served:coder-model"
    );

    // 5. Non-chat/completions ingress (/messages) rejects strategy=auto combos with 400
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/messages")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart-router",
                        "max_tokens": 32,
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 6. Route preview for gateway combo strategy=auto
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/admin/route-preview")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "source": "active",
                        "request": {
                            "gateway": "llm",
                            "model": "smart-router",
                            "ingress": "openai",
                            "tools": false,
                            "image": false,
                            "audio": false
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let preview: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(preview["deterministic"], false);
    assert_eq!(preview["strategy"], "auto");
    assert_eq!(
        preview["candidate_combos"],
        json!(["fast-combo", "strong-combo"])
    );
    let uncertainty_msg = preview["uncertainties"][0]["message"]
        .as_str()
        .unwrap_or("");
    assert!(uncertainty_msg.contains("decision_gateway='decision'"));
    assert!(uncertainty_msg.contains("decision_combo='gemini-clf'"));
}

#[test]
fn gateway_validation_rejects_cyclic_auto_and_wrong_decision_gateway_kind() {
    let cyclic_toml = r#"
[gateways.llm]
kind = "llm"

[gateways.llm.providers.oa]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "k"

[[gateways.llm.combos]]
id = "auto-a"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "clf"
strong_combo = "auto-b"

[[gateways.llm.combos]]
id = "auto-b"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "clf"
strong_combo = "leaf"

[[gateways.llm.combos]]
id = "leaf"
targets = [{ provider = "oa", model = "gpt-4o" }]

[gateways.decision]
kind = "decision"

[gateways.decision.providers.gem]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "g"

[[gateways.decision.combos]]
id = "clf"
targets = [{ provider = "gem", model = "gemini-decision-1" }]
"#;
    let err = GatewayConfig::parse(cyclic_toml)
        .expect_err("auto targeting another auto combo must fail")
        .to_string();
    assert!(err.contains("cycle prevention"), "unexpected error: {err}");

    let wrong_kind_toml = r#"
[gateways.llm]
kind = "llm"

[gateways.llm.providers.oa]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "k"

[[gateways.llm.combos]]
id = "leaf"
targets = [{ provider = "oa", model = "gpt-4o" }]

[[gateways.llm.combos]]
id = "smart"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "llm"
decision_combo = "leaf"
strong_combo = "leaf"
"#;
    let err = GatewayConfig::parse(wrong_kind_toml)
        .expect_err("non-decision decision_gateway must fail")
        .to_string();
    assert!(err.contains("kind 'decision'"), "unexpected error: {err}");
}
