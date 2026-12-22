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
    config::{GatewayKind, GatewayProviderFormat},
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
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
    atomic::{AtomicBool, Ordering},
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

fn build_app_from_toml(toml: &str) -> Router {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse cleanly");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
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
        config_path: "phase-f-test.toml".into(),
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
    build_inner_router(state, &cfg)
}

#[tokio::test]
async fn unified_decision_endpoint_mixes_jev_gemini_llm_and_deprecates_v1_aliases() {
    let fail_jev = Arc::new(AtomicBool::new(true));
    let fail_jev_srv = fail_jev.clone();

    let mock_upstream = Router::new()
        .route(
            "/v1/systemone",
            post(move |Json(payload): Json<Value>| {
                let should_fail = fail_jev_srv.load(Ordering::SeqCst);
                async move {
                    if should_fail {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "jev unavailable")
                            .into_response_fallback();
                    }
                    assert!(payload.get("state").is_some(), "Jev upstream expects state");
                    Json(json!({
                        "answers": {
                            "route": { "type": "choice", "choice": "fast", "probabilities": { "fast": 0.9, "strong": 0.1 } }
                        },
                        "usage": { "input_tokens": 10, "output_tokens": 2, "total_tokens": 12 }
                    }))
                    .into_response_fallback()
                }
            }),
        )
        .route(
            "/v1beta/decisions",
            post(|Json(payload): Json<Value>| async move {
                assert!(payload.get("input").is_some(), "Gemini decision expects input");
                Json(json!({
                    "answers": {
                        "route": { "type": "choice", "choice": "strong", "probabilities": { "fast": 0.15, "strong": 0.85 } }
                    },
                    "usage": { "total_input_tokens": 20, "total_output_tokens": 0, "total_tokens": 20 }
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(req): Json<Value>| async move {
                assert_eq!(
                    req["response_format"]["type"], "json_object",
                    "OpenAI decision emulation must enable JSON object response_format"
                );
                Json(json!({
                    "id": "chatcmpl-dec",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": r#"{"route":{"type":"choice","choice":"billing","probabilities":{"billing":0.92,"tech":0.08}}}"#
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 15, "completion_tokens": 5, "total_tokens": 20 }
                }))
            }),
        );

    trait IntoRespCompat {
        fn into_response_fallback(self) -> axum::response::Response;
    }
    impl<T: axum::response::IntoResponse> IntoRespCompat for T {
        fn into_response_fallback(self) -> axum::response::Response {
            self.into_response()
        }
    }

    let mock_base = spawn_mock_upstream(mock_upstream).await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer dec-master"]

[gateways.decision]
kind = "decision"

[gateways.decision.providers.jev-main]
format = "jev"
base_url = "{mock_base}"
api_key = "jev-k"

[gateways.decision.providers.gem-dec]
format = "gemini_decision"
base_url = "{mock_base}"
api_key = "gem-k"

[gateways.decision.providers.oa-dec]
format = "openai"
base_url = "{mock_base}/v1"
api_key = "oa-k"

[[gateways.decision.combos]]
id = "mixed-fallback"
cooldown_seconds = 0
targets = [
  {{ provider = "jev-main", model = "jev-latest", priority = 1 }},
  {{ provider = "gem-dec", model = "gemini-decision-1", priority = 2 }},
]

[[gateways.decision.combos]]
id = "llm-only"
targets = [
  {{ provider = "oa-dec", model = "gpt-4o-mini", priority = 1 }},
]
"#
    );

    let app = build_app_from_toml(&toml);

    // 1. Removed redundant routes on Decision gateway return 404
    for removed in ["/decision/v1/chat/completions", "/decision/v1/jev/decide"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(removed)
                    .header("authorization", "Bearer dec-master")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "{removed} must be removed"
        );
    }

    // 2. Mixed combo: Jev fails 500 -> falls back to gemini_decision (200) and returns canonical shape
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/decisions")
                .header("authorization", "Bearer dec-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "mixed-fallback",
                        "input": "Should we escalate?",
                        "questions": {
                            "route": { "type": "choice", "instructions": "Choose tier", "criteria": { "fast": "Easy", "strong": "Hard" } }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body["id"].as_str().unwrap_or("").starts_with("dec_"));
    assert_eq!(body["model"], "mixed-fallback");
    assert_eq!(body["provider"], "gem-dec");
    assert_eq!(body["provider_model"], "gemini-decision-1");
    assert_eq!(body["answers"]["route"]["choice"], "strong");
    assert_eq!(body["usage"]["total_tokens"], 20);

    // 3. LLM-only combo emulates canonical decision format
    let llm_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/decisions")
                .header("authorization", "Bearer dec-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "llm-only",
                        "input": "Charged twice!",
                        "questions": {
                            "route": { "type": "choice", "instructions": "Which team?", "criteria": { "billing": "Payments", "tech": "Bug" } }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(llm_res.status(), StatusCode::OK);
    let llm_body: Value =
        serde_json::from_slice(&llm_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(llm_body["provider"], "oa-dec");
    assert_eq!(llm_body["provider_model"], "gpt-4o-mini");
    assert_eq!(llm_body["answers"]["route"]["choice"], "billing");

    // 4. Legacy /v1/systemone (with state) works + emits Deprecation & Link headers
    fail_jev.store(false, Ordering::SeqCst);
    let sys_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/systemone")
                .header("authorization", "Bearer dec-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "mixed-fallback",
                        "state": { "text": "Hello" },
                        "questions": {
                            "route": { "type": "choice", "instructions": "Choose tier", "criteria": { "fast": "Easy", "strong": "Hard" } }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sys_res.status(), StatusCode::OK);
    assert_eq!(sys_res.headers().get("Deprecation").unwrap(), "true");
    assert_eq!(
        sys_res.headers().get("Link").unwrap(),
        "</decision/v1/decisions>; rel=\"successor-version\""
    );
    let sys_body: Value =
        serde_json::from_slice(&sys_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(sys_body["provider"], "jev-main");
    assert_eq!(sys_body["answers"]["route"]["choice"], "fast");

    // 5. Legacy /v1/jev/decide with old `options` shape normalizes cleanly
    let opt_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/jev/decide")
                .header("authorization", "Bearer dec-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "mixed-fallback",
                        "input": "Hello",
                        "options": ["fast", "strong"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(opt_res.status(), StatusCode::OK);
    assert_eq!(opt_res.headers().get("Deprecation").unwrap(), "true");
}

#[test]
fn unused_jev_provider_migrates_into_decision_gateway() {
    let legacy_toml = r#"
[llm]
enabled = true

[llm.providers.unused-jev]
format = "jev"
base_url = "https://jev.example.com"
api_key = "k"
"#;
    let cfg = GatewayConfig::parse(legacy_toml).unwrap();
    let dec = cfg
        .gateways
        .get("decision")
        .expect("decision group created for Jev provider");
    assert_eq!(dec.kind, GatewayKind::Decision);
    assert_eq!(
        dec.providers.get("unused-jev").map(|p| p.format),
        Some(GatewayProviderFormat::Jev)
    );
}

#[tokio::test]
async fn decision_emulation_enforces_json_mode_on_gemini_and_redacts_invalid_json_preview() {
    let seen_gemini_req = Arc::new(tokio::sync::Mutex::new(None::<Value>));
    let seen_gemini_srv = seen_gemini_req.clone();

    let mock_upstream = Router::new().route(
        "/v1beta/models/gemini-2.5-flash:generateContent",
        post(move |Json(payload): Json<Value>| {
            let seen = seen_gemini_srv.clone();
            async move {
                *seen.lock().await = Some(payload);
                Json(json!({
                    "candidates": [{
                        "content": {
                            "parts": [{ "text": "Sorry alice@example.com I cannot output json right now." }],
                            "role": "model"
                        },
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 6, "totalTokenCount": 11 }
                }))
            }
        }),
    );

    let mock_base = spawn_mock_upstream(mock_upstream).await;
    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer dec-master"]

[gateways.decision]
kind = "decision"

[gateways.decision.providers.gem-llm]
format = "gemini"
base_url = "{mock_base}"
api_key = "gem-k"

[[gateways.decision.combos]]
id = "gem-emulated"
targets = [
  {{ provider = "gem-llm", model = "gemini-2.5-flash", priority = 1 }},
]
"#
    );

    let app = build_app_from_toml(&toml);
    let res = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/decisions")
                .header("authorization", "Bearer dec-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gem-emulated",
                        "input": "Hello",
                        "questions": {
                            "route": { "type": "choice", "instructions": "Pick one", "criteria": { "a": "Option A", "b": "Option B" } }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let err_raw =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(
        err_raw.contains("Model did not return valid JSON"),
        "got: {err_raw}"
    );
    assert!(err_raw.contains("[REDACTED:email]"), "got: {err_raw}");
    assert!(
        !err_raw.contains("alice@example.com"),
        "PII leaked in preview: {err_raw}"
    );

    let captured_req = seen_gemini_req
        .lock()
        .await
        .clone()
        .expect("gemini upstream hit");
    assert_eq!(
        captured_req["generationConfig"]["responseMimeType"],
        "application/json"
    );
}
