use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector, config::GatewayConfig, doctor::DoctorService,
    gateways::GatewayRegistry, health::HealthChecker, live_logs::LiveLogHub, llm::LlmRouter,
    mcp::McpGateway, metrics::GatewayMetrics, oauth::OAuthManager, proxy::ProxyService,
    server::build_inner_router, storage::Storage, tasks::TaskGateway, AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn spawn_mock_http(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn build_app_from_toml(toml: &str) -> Router {
    let cfg = GatewayConfig::parse(toml).expect("doctor test TOML should parse");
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
    let capture = open_gateway::capture::CaptureService::new(
        cfg.capture.clone(),
        storage.clone(),
        metrics.clone(),
    );
    let oauth = OAuthManager::new(&cfg, storage.clone(), metrics.clone(), live_logs.clone())
        .with_cipher_key([0x77u8; 32]);
    let doctor = Arc::new(DoctorService::new());

    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        Duration::from_secs(10),
    ));
    let alerts = open_gateway::alerts::AlertManager::new(&cfg, storage.clone());
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "doctor-test.toml".into(),
        reload_tx,
        storage,
        llm,
        mcp,
        tasks,
        gateways,
        live_logs,
        capture,
        oauth,
        doctor,
        alerts,
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
    };
    build_inner_router(state, &cfg)
}

#[tokio::test]
async fn doctor_detects_401_key_404_model_with_suggestions_and_combo_failover() {
    let bad_secret = "sk-bad-key-1234567890";
    let good_secret = "sk-good-key-9876543210";

    let mock_url = spawn_mock_http(
        Router::new()
            .route(
                "/models",
                get({
                    move |headers: HeaderMap| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if auth.contains(bad_secret) {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({ "error": { "message": "Invalid API key" } })),
                            );
                        }
                        (
                            StatusCode::OK,
                            Json(json!({
                                "object": "list",
                                "data": [
                                    { "id": "gpt-4o-mini", "object": "model" },
                                    { "id": "gpt-4.1-mini", "object": "model" }
                                ]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/chat/completions",
                post({
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if auth.contains(bad_secret) {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({
                                    "error": {
                                        "message": "Incorrect API key provided",
                                        "type": "authentication_error"
                                    }
                                })),
                            );
                        }
                        let model = body.get("model").and_then(Value::as_str).unwrap_or("");
                        if model == "gpt-missing" {
                            return (
                                StatusCode::NOT_FOUND,
                                Json(json!({
                                    "error": {
                                        "message": "The model `gpt-missing` does not exist",
                                        "type": "invalid_request_error"
                                    }
                                })),
                            );
                        }
                        if model == "gpt-down" {
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(json!({
                                    "error": {
                                        "message": "Upstream deployment overloaded",
                                        "type": "server_error"
                                    }
                                })),
                            );
                        }
                        (
                            StatusCode::OK,
                            Json(json!({
                                "id": "chatcmpl-doc",
                                "object": "chat.completion",
                                "created": 1,
                                "model": model,
                                "choices": [{
                                    "index": 0,
                                    "message": { "role": "assistant", "content": "OK" },
                                    "finish_reason": "stop"
                                }],
                                "usage": {
                                    "prompt_tokens": 5,
                                    "completion_tokens": 1,
                                    "total_tokens": 6
                                }
                            })),
                        )
                    }
                }),
            ),
    )
    .await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer doc-master"]

[ui]
enabled = true

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa]
format = "openai"
base_url = "{mock_url}"
key_strategy = "round_robin"

[[gateways.llm.providers.oa.api_keys]]
label = "bad-k1"
key = "{bad_secret}"

[[gateways.llm.providers.oa.api_keys]]
label = "good-k2"
key = "{good_secret}"

[[gateways.llm.combos]]
id = "broken-model"
strategy = "priority"
[[gateways.llm.combos.targets]]
provider = "oa"
model = "gpt-missing"
priority = 1
input_cost_per_million = 0.15
output_cost_per_million = 0.6

[[gateways.llm.combos]]
id = "smart"
strategy = "priority"
[[gateways.llm.combos.targets]]
provider = "oa"
model = "gpt-down"
priority = 1
input_cost_per_million = 0.15
output_cost_per_million = 0.6

[[gateways.llm.combos.targets]]
provider = "oa"
model = "gpt-4o-mini"
priority = 2
input_cost_per_million = 0.15
output_cost_per_million = 0.6
"#
    );

    let app = build_app_from_toml(&toml);

    // Before first run, GET /_gateway/api/doctor/last returns null
    let last_empty = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/doctor/last")
                .header("authorization", "Bearer doc-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(last_empty.status(), StatusCode::OK);
    let last_empty_val: Value =
        serde_json::from_slice(&last_empty.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert!(last_empty_val.is_null());

    // Run live doctor checkup
    let run_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/doctor/run")
                .header("authorization", "Bearer doc-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "live": true, "gateway": "llm" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(run_resp.status(), StatusCode::OK);
    let raw_body = String::from_utf8(
        run_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();

    // Never leak full raw API keys
    assert!(!raw_body.contains(bad_secret));
    assert!(!raw_body.contains(good_secret));

    let report: Value = serde_json::from_str(&raw_body).unwrap();
    let findings = report["findings"].as_array().unwrap();
    assert!(report["summary"]["error"].as_u64().unwrap() >= 2);
    assert!(report["score"].as_u64().unwrap() < 100);

    // 1. Key #1 rejected (401) with masked hint sk-b…7890
    assert!(findings.iter().any(|f| {
        f["area"] == "providers"
            && f["severity"] == "error"
            && f["title"].as_str().unwrap_or("").contains("401")
            && f["subject"].as_str().unwrap_or("").contains("sk-b…7890")
    }));

    // 2. 404 model finding includes discovered upstream model suggestions
    assert!(findings.iter().any(|f| {
        f["area"] == "combos"
            && f["severity"] == "error"
            && f["title"].as_str().unwrap_or("").contains("404")
            && f["fix"].as_str().unwrap_or("").contains("gpt-4o-mini")
    }));

    // 3. Combo smart succeeded via failover to oa/gpt-4o-mini
    assert!(findings.iter().any(|f| {
        f["area"] == "combos"
            && f["severity"] == "ok"
            && f["subject"] == "llm:smart"
            && f["title"]
                .as_str()
                .unwrap_or("")
                .contains("failover to oa/gpt-4o-mini")
            && f["detail"].as_str().unwrap_or("").contains("latency_ms=")
    }));

    // 4. GET /_gateway/api/doctor/last returns stored report
    let last_resp = app
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/doctor/last")
                .header("authorization", "Bearer doc-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(last_resp.status(), StatusCode::OK);
    let last_json: Value =
        serde_json::from_slice(&last_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(last_json["started_at"], report["started_at"]);
    assert_eq!(last_json["score"], report["score"]);
}

#[tokio::test]
async fn doctor_live_probe_bypasses_a_healthy_cached_completion() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let failing = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = spawn_mock_http(
        Router::new()
            .route("/models", get(|| async { Json(json!({"data":[{"id":"gpt-mock"}]})) }))
            .route("/chat/completions", post({
                let failing = failing.clone();
                let calls = calls.clone();
                move || {
                    let failing = failing.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if failing.load(Ordering::SeqCst) {
                            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":{"message":"mock unavailable"}})));
                        }
                        (StatusCode::OK, Json(json!({
                            "id":"mock", "object":"chat.completion", "created":1, "model":"gpt-mock",
                            "choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
                        })))
                    }
                }
            })),
    ).await;
    let app = build_app_from_toml(&format!(
        r#"
[ui]
enabled = true

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.mock]
format = "openai"
base_url = "{upstream}"
api_key = "mock-test-key"

[[gateways.llm.combos]]
id = "cached"
cache = {{ enabled = true }}
targets = [{{ provider = "mock", model = "gpt-mock" }}]
"#
    ));

    let request = || {
        Request::builder()
            .method(Method::POST)
            .uri("/llm/v1/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "model":"cached", "messages":[{"role":"user","content":"Reply OK"}],
                    "max_tokens":1, "stream":false,
                })
                .to_string(),
            ))
            .unwrap()
    };
    let warm = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(warm.status(), StatusCode::OK);
    assert_eq!(warm.headers()["x-og-cache"], "miss");
    let hit = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(hit.headers()["x-og-cache"], "hit");
    let before = calls.load(Ordering::SeqCst);
    failing.store(true, Ordering::SeqCst);
    let report = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/doctor/run")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"live":true,"gateway":"llm"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(report.status(), StatusCode::OK);
    assert!(calls.load(Ordering::SeqCst) > before);
    let report: Value =
        serde_json::from_slice(&report.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| {
                finding["id"] == "combo_target_fail:llm:cached:mock:gpt-mock"
                    && finding["severity"] == "error"
                    && finding["title"]
                        .as_str()
                        .is_some_and(|title| title.contains("HTTP 503"))
            }),
        "{report}"
    );
}

const DOCTOR_TEST_CONFIG: &str = r#"
[master_access_token]
enabled = true
tokens = ["Bearer doc-master"]

[ui]
enabled = true

[gateways.embedding]
kind = "embedding"
"#;

async fn run_live_doctor(toml: &str) -> Value {
    let response = build_app_from_toml(toml)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/doctor/run")
                .header("authorization", "Bearer doc-master")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"live":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn doctor_skips_implicit_live_gateway_but_checks_explicit_live_gateway() {
    let report = run_live_doctor(&format!(
        r#"{DOCTOR_TEST_CONFIG}
[gateways.llm]
kind = "llm"

[gateways.llm.providers.gemini]
format = "gemini"
base_url = "http://127.0.0.1"
api_key = "$OG_DOCTOR_QA_UNSET_LIVE"
"#
    ))
    .await;
    assert_eq!(report["summary"]["error"], 0);
    assert!(report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|finding| { !finding["subject"].as_str().unwrap().starts_with("live:") }));

    let report = run_live_doctor(&format!(
        r#"{DOCTOR_TEST_CONFIG}
[gateways.live]
kind = "live"

[gateways.live.providers.gemini]
format = "gemini"
base_url = "http://127.0.0.1"
api_key = "$OG_DOCTOR_QA_UNSET_LIVE"

[[gateways.live.combos]]
id = "gemini-live"
targets = [{{ provider = "gemini", model = "gemini-4-live" }}]
"#
    ))
    .await;
    let findings = report["findings"].as_array().unwrap();
    for id in [
        "env_unset:live:gemini:$OG_DOCTOR_QA_UNSET_LIVE",
        "probe_key_fail:live:gemini:0",
    ] {
        assert!(
            findings
                .iter()
                .any(|finding| { finding["id"] == id && finding["severity"] == "error" }),
            "{id}: {findings:?}"
        );
    }
}

#[tokio::test]
async fn doctor_caps_unused_provider_findings_at_warn() {
    let report = run_live_doctor(&format!(
        r#"{DOCTOR_TEST_CONFIG}
[gateways.embedding.providers.active]
format = "openai_embedding"
base_url = "http://127.0.0.1"
api_key = "$OG_DOCTOR_QA_UNSET_ACTIVE"

[gateways.embedding.providers.unused]
format = "openai_embedding"
base_url = "http://127.0.0.1"
api_key = "$OG_DOCTOR_QA_UNSET_UNUSED"

[[gateways.embedding.combos]]
id = "active"
targets = [
    {{ provider = "active", model = "model" }},
    {{ provider = "unused", model = "model", enabled = false }},
]

[[gateways.embedding.combos]]
id = "disabled"
enabled = false
targets = [{{ provider = "unused", model = "model" }}]
"#
    ))
    .await;
    let findings = report["findings"].as_array().unwrap();
    for (provider, env, severity) in [
        ("active", "$OG_DOCTOR_QA_UNSET_ACTIVE", "error"),
        ("unused", "$OG_DOCTOR_QA_UNSET_UNUSED", "warn"),
    ] {
        for id in [
            format!("env_unset:embedding:{provider}:{env}"),
            format!("probe_key_fail:embedding:{provider}:0"),
        ] {
            assert!(
                findings
                    .iter()
                    .any(|finding| { finding["id"] == id && finding["severity"] == severity }),
                "{id}: {findings:?}"
            );
        }
    }
}
