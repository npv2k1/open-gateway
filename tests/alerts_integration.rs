use axum::{
    body::Body,
    extract::{Path, Request},
    http::{HeaderMap, Method, StatusCode},
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    alerts::AlertManager,
    api_key::create_selector,
    config::GatewayConfig,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    oauth::OAuthManager,
    proxy::ProxyService,
    server::build_inner_router,
    storage::{ComboSloThreshold, NewUsageLog, Storage},
    tasks::TaskGateway,
    AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex};
use tower::ServiceExt;

async fn spawn_mock_http(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

struct TestHarness {
    app: Router,
    storage: Arc<Storage>,
    alerts: Arc<AlertManager>,
    gateways: Arc<GatewayRegistry>,
    oauth: Arc<OAuthManager>,
}

fn build_app_from_toml(toml: &str) -> TestHarness {
    let cfg = GatewayConfig::parse(toml).expect("alerts test TOML should parse");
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
        .with_cipher_key([0x55u8; 32]);
    let alerts = AlertManager::new(&cfg, storage.clone());
    alerts.update_runtime(&cfg, gateways.clone(), llm.clone());
    oauth.set_alerts(alerts.clone());

    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        Duration::from_secs(10),
    ));
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "alerts-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm: llm.clone(),
        mcp,
        tasks,
        gateways: gateways.clone(),
        live_logs,
        capture,
        oauth: oauth.clone(),
        alerts: alerts.clone(),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
    };
    TestHarness {
        app: build_inner_router(state, &cfg),
        storage,
        alerts,
        gateways,
        oauth,
    }
}

#[tokio::test]
async fn alerts_fire_cooldown_recover_and_redact_bot_token() {
    let tg_calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_crit_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let fail_tg = Arc::new(AtomicBool::new(false));
    let fail_hook = Arc::new(AtomicBool::new(false));
    let fail_upstream = Arc::new(AtomicBool::new(false));
    let fail_oauth = Arc::new(AtomicBool::new(false));

    let mock_server_url = spawn_mock_http(
        Router::new()
            .route(
                "/bot:token/sendMessage",
                post({
                    let tg_calls = tg_calls.clone();
                    let fail_tg = fail_tg.clone();
                    move |Path(token): Path<String>, Json(body): Json<Value>| async move {
                        tg_calls.lock().await.push((token, body));
                        if fail_tg.load(Ordering::SeqCst) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({ "ok": false, "description": "Forbidden: bot token rejected" })),
                            );
                        }
                        (StatusCode::OK, Json(json!({ "ok": true, "result": { "message_id": 1 } })))
                    }
                }),
            )
            .route(
                "/webhook",
                post({
                    let hook_calls = hook_calls.clone();
                    let fail_hook = fail_hook.clone();
                    move |Json(body): Json<Value>| {
                        let hook_calls = hook_calls.clone();
                        let fail_hook = fail_hook.clone();
                        async move {
                            if fail_hook.load(Ordering::SeqCst) {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false })));
                            }
                            hook_calls.lock().await.push(body);
                            (StatusCode::OK, Json(json!({ "ok": true })))
                        }
                    }
                }),
            )
            .route(
                "/webhook-crit",
                post({
                    let hook_crit_calls = hook_crit_calls.clone();
                    move |Json(body): Json<Value>| {
                        let hook_crit_calls = hook_crit_calls.clone();
                        async move {
                            hook_crit_calls.lock().await.push(body);
                            (StatusCode::OK, Json(json!({ "ok": true })))
                        }
                    }
                }),
            )
            .route(
                "/chat/completions",
                post({
                    let fail_upstream = fail_upstream.clone();
                    move || {
                        let fail_upstream = fail_upstream.clone();
                        async move {
                            if fail_upstream.load(Ordering::SeqCst) {
                                return (
                                    StatusCode::TOO_MANY_REQUESTS,
                                    Json(json!({ "error": { "message": "rate limit" } })),
                                );
                            }
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "id": "c1",
                                    "object": "chat.completion",
                                    "created": 1,
                                    "model": "gpt-4o-mini",
                                    "choices": [{
                                        "index": 0,
                                        "message": { "role": "assistant", "content": "ok" },
                                        "finish_reason": "stop"
                                    }],
                                    "usage": {
                                        "prompt_tokens": 900,
                                        "completion_tokens": 0,
                                        "total_tokens": 900
                                    }
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                post({
                    let fail_upstream = fail_upstream.clone();
                    move || {
                        let fail_upstream = fail_upstream.clone();
                        async move {
                            if fail_upstream.load(Ordering::SeqCst) {
                                return (
                                    StatusCode::TOO_MANY_REQUESTS,
                                    Json(json!({ "error": { "message": "rate limit" } })),
                                );
                            }
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "id": "c1",
                                    "object": "chat.completion",
                                    "created": 1,
                                    "model": "gpt-4o-mini",
                                    "choices": [{
                                        "index": 0,
                                        "message": { "role": "assistant", "content": "ok" },
                                        "finish_reason": "stop"
                                    }],
                                    "usage": {
                                        "prompt_tokens": 900,
                                        "completion_tokens": 0,
                                        "total_tokens": 900
                                    }
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/oauth-token",
                post({
                    let fail_oauth = fail_oauth.clone();
                    move || {
                        let fail_oauth = fail_oauth.clone();
                        async move {
                            if fail_oauth.load(Ordering::SeqCst) {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    Json(json!({
                                        "error": "invalid_grant",
                                        "error_description": "simulated refresh failure"
                                    })),
                                );
                            }
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "access_token": "tok_ok",
                                    "token_type": "Bearer",
                                    "expires_in": 3600
                                })),
                            )
                        }
                    }
                }),
            ),
    )
    .await;

    let tg_token_env = "OG_TEST_ALERT_TG_TOKEN_99";
    let tg_chat_env = "OG_TEST_ALERT_TG_CHAT_99";
    let secret_token = "987654:SECRET-BOT-TOKEN-VALUE";
    std::env::set_var(tg_token_env, secret_token);
    std::env::set_var(tg_chat_env, "-10012345");

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer alerts-master"]

[ui]
enabled = true

[oauth]
public_base_url = "https://gateway.example.com"

[oauth_pools.broken_oauth]
grant = "client_credentials"
token_url = "{mock_server_url}/oauth-token"
client_id = "cid"
client_secret = "csec"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa]
format = "openai"
base_url = "{mock_server_url}"
key_strategy = "round_robin"

[[gateways.llm.providers.oa.api_keys]]
label = "oa-k1"
key = "sk-upstream-1"
limits = {{ max_tokens = 1000 }}

[[gateways.llm.providers.oa.api_keys]]
label = "oa-k2"
key = "sk-upstream-2"

[[gateways.llm.combos]]
id = "smart"
strategy = "priority"
[[gateways.llm.combos.targets]]
provider = "oa"
model = "gpt-4o-mini"
priority = 1

[alerts]
enabled = true
check_interval_secs = 60
cooldown_secs = 1800

[[alerts.channels]]
id = "tg"
kind = "telegram"
bot_token = "${tg_token_env}"
chat_id = "${tg_chat_env}"
telegram_api_base = "{mock_server_url}"

[[alerts.channels]]
id = "hook"
kind = "webhook"
url = "{mock_server_url}/webhook"

[[alerts.channels]]
id = "hook_crit"
kind = "webhook"
url = "{mock_server_url}/webhook-crit"

[[alerts.rules]]
kind = "combo_slo_breach"
channels = ["tg", "hook"]
window_secs = 3600

[[alerts.rules]]
kind = "provider_keys_exhausted"
channels = ["hook"]

[[alerts.rules]]
kind = "quota_threshold"
channels = ["hook"]
threshold_pct = 80.0

[[alerts.rules]]
kind = "quota_threshold"
channels = ["hook_crit"]
threshold_pct = 95.0

[[alerts.rules]]
kind = "gateway_error_rate"
channels = ["hook"]
error_rate = 0.5
min_requests = 4
window_secs = 300

[[alerts.rules]]
kind = "oauth_refresh_failed"
channels = ["hook"]
"#
    );

    let TestHarness {
        app,
        storage,
        alerts,
        gateways,
        oauth,
    } = build_app_from_toml(&toml);

    // 1. Admin test endpoint works and returns Telegram HTML + UI link
    let test_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/alerts/test")
                .header("authorization", "Bearer alerts-master")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "channel": "tg" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_json: Value =
        serde_json::from_slice(&test_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(test_json["ok"], true);
    {
        let calls = tg_calls.lock().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, secret_token);
        let txt = calls[0].1["text"].as_str().unwrap();
        assert!(txt.contains("https://gateway.example.com/_gateway/observe/alerts"));
        assert_eq!(calls[0].1["parse_mode"], "HTML");
    }

    // 2. Combo SLO breach + Gateway error rate firing -> cooldown suppression -> resolved
    storage
        .upsert_combo_slo_threshold(&ComboSloThreshold {
            combo: "smart".into(),
            success_target_pct: 90.0,
            p95_target_ms: None,
            min_samples: 4,
            updated_at: None,
        })
        .unwrap();

    for i in 0..4 {
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: format!("fail_{}", i),
                gateway: "llm".into(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "oa".into(),
                resolved_model: "gpt-4o-mini".into(),
                upstream_key_label: Some("oa-k1".into()),
                fallback_count: 0,
                stream: false,
                status_code: 500,
                prompt_tokens: 10,
                completion_tokens: 0,
                total_tokens: 10,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: 40.0,
                ttft_ms: None,
                error_message: Some("upstream 500".into()),
            })
            .unwrap();
    }

    tg_calls.lock().await.clear();
    hook_calls.lock().await.clear();
    alerts.evaluate_once().await;

    // Telegram got 1 firing combo_slo_breach; webhook got both combo_slo_breach and gateway_error_rate
    {
        let tg = tg_calls.lock().await;
        assert_eq!(tg.len(), 1);
        let msg = tg[0].1["text"].as_str().unwrap();
        assert!(msg.contains("FIRING"));
        assert!(msg.contains("llm:smart"));
        assert!(msg.contains("https://gateway.example.com/_gateway/observe/slo"));

        let hooks = hook_calls.lock().await;
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "combo_slo_breach" && h["status"] == "firing"));
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "gateway_error_rate" && h["status"] == "firing"));
    }

    // Re-evaluating within cooldown must NOT re-send firing alerts
    tg_calls.lock().await.clear();
    hook_calls.lock().await.clear();
    alerts.evaluate_once().await;
    assert_eq!(tg_calls.lock().await.len(), 0);
    assert_eq!(hook_calls.lock().await.len(), 0);

    // Check GET /api/alerts/state reports active firing alerts
    let state_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/alerts/state")
                .header("authorization", "Bearer alerts-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_json: Value =
        serde_json::from_slice(&state_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert!(state_json["firing"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["kind"] == "combo_slo_breach"));

    // Recover SLO & error rate by logging 50 successful requests
    for i in 0..50 {
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: format!("ok_{}", i),
                gateway: "llm".into(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "oa".into(),
                resolved_model: "gpt-4o-mini".into(),
                upstream_key_label: Some("oa-k1".into()),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 10,
                completion_tokens: 10,
                total_tokens: 20,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: 25.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();
    }
    alerts.evaluate_once().await;
    {
        let tg = tg_calls.lock().await;
        assert_eq!(tg.len(), 1);
        assert!(tg[0].1["text"].as_str().unwrap().contains("RESOLVED"));

        let hooks = hook_calls.lock().await;
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "combo_slo_breach" && h["status"] == "resolved"));
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "gateway_error_rate" && h["status"] == "resolved"));
    }

    // 3. Provider keys exhausted -> recovered, and quota threshold >= 80%
    // Charge 900/1000 tokens (90% >= 80%) on oa-k1 quota via a real gateway request before marking keys failed
    let chat_req = Request::builder()
        .method(Method::POST)
        .uri("/llm/v1/chat/completions")
        .header("authorization", "Bearer alerts-master")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "smart",
                "messages": [{ "role": "user", "content": "hi" }]
            })
            .to_string(),
        ))
        .unwrap();
    let chat_resp = app.clone().oneshot(chat_req).await.unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);

    let gw_llm = gateways.llm_for("llm").unwrap();
    fail_upstream.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/llm/v1/chat/completions")
            .header("authorization", "Bearer alerts-master")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "model": "smart",
                    "messages": [{ "role": "user", "content": "hi" }]
                })
                .to_string(),
            ))
            .unwrap();
        let _ = app.clone().oneshot(req).await.unwrap();
    }

    // Failed delivery on all channels must NOT start cooldown:
    // fail webhook first -> next evaluation within cooldown retries & delivers
    hook_calls.lock().await.clear();
    hook_crit_calls.lock().await.clear();
    fail_hook.store(true, Ordering::SeqCst);
    alerts.evaluate_once().await;
    assert!(hook_calls.lock().await.is_empty());

    fail_hook.store(false, Ordering::SeqCst);
    alerts.evaluate_once().await;
    {
        let hooks = hook_calls.lock().await;
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "provider_keys_exhausted" && h["status"] == "firing"));
        assert!(hooks
            .iter()
            .any(|h| h["kind"] == "quota_threshold" && h["status"] == "firing"));
        // 90% usage must NOT trigger the independent 95% rule targeting hook_crit
        let crit = hook_crit_calls.lock().await;
        assert!(
            !crit
                .iter()
                .any(|h| h["kind"] == "quota_threshold" && h["status"] == "firing"),
            "95% rule channel must not receive 90% quota firing"
        );
    }

    // Immediate re-evaluation after successful delivery IS suppressed by cooldown
    hook_calls.lock().await.clear();
    alerts.evaluate_once().await;
    assert!(hook_calls.lock().await.is_empty());

    // Reset provider cooldown -> provider_keys_exhausted resolves
    gw_llm.reset_cooldown(Some("oa"), None);
    hook_calls.lock().await.clear();
    alerts.evaluate_once().await;
    assert!(hook_calls
        .lock()
        .await
        .iter()
        .any(|h| h["kind"] == "provider_keys_exhausted" && h["status"] == "resolved"));

    // 4. OAuth refresh failure push hook emits oauth_refresh_failed, then resolves on recovery
    let created = oauth
        .acquire_pool_candidates("broken_oauth")
        .await
        .expect("initial OAuth client_credentials connection should succeed");
    assert_eq!(created.len(), 1);
    alerts.start_background_tasks();

    hook_calls.lock().await.clear();
    fail_oauth.store(true, Ordering::SeqCst);
    let _ = oauth
        .force_refresh_connection(&created[0].connection_id, Some("test"), None)
        .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(hook_calls
        .lock()
        .await
        .iter()
        .any(|h| h["kind"] == "oauth_refresh_failed" && h["status"] == "firing"));

    hook_calls.lock().await.clear();
    fail_oauth.store(false, Ordering::SeqCst);
    let _ = oauth
        .force_refresh_connection(&created[0].connection_id, Some("test"), None)
        .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(hook_calls
        .lock()
        .await
        .iter()
        .any(|h| h["kind"] == "oauth_refresh_failed" && h["status"] == "resolved"));

    // 5. Failed Telegram delivery must NEVER leak bot_token in API response or stored DB row
    fail_tg.store(true, Ordering::SeqCst);
    let err_test_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/alerts/test")
                .header("authorization", "Bearer alerts-master")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "channel": "tg" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(err_test_resp.status(), StatusCode::OK);
    let err_txt = String::from_utf8(
        err_test_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!err_txt.contains(secret_token));

    let events_resp = app
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/alerts/events?limit=20")
                .header("authorization", "Bearer alerts-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(events_resp.status(), StatusCode::OK);
    let ev_txt = String::from_utf8(
        events_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!ev_txt.contains(secret_token));
    let ev_json: Value = serde_json::from_str(&ev_txt).unwrap();
    assert!(!ev_json["events"].as_array().unwrap().is_empty());

    std::env::remove_var(tg_token_env);
    std::env::remove_var(tg_chat_env);
}

#[tokio::test]
async fn scalar_provider_key_health_and_exhaustion_alert_recover_after_reset() {
    let mock_url = spawn_mock_http(
        Router::new()
            .route(
                "/v1/chat/completions",
                post(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer scalar-test-key");
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({ "error": { "message": "rate limit" } })),
                    )
                }),
            )
            .route("/webhook", post(|| async { StatusCode::OK })),
    )
    .await;

    let TestHarness {
        app,
        storage,
        alerts,
        ..
    } = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer alerts-master"]

[ui]
enabled = true

[gateways.llm]
kind = "llm"
[gateways.llm.providers.scalar]
format = "openai"
base_url = "{mock_url}/v1"
api_key = "scalar-test-key"

[[gateways.llm.combos]]
id = "chat"
targets = [{{ provider = "scalar", model = "mock-chat" }}]

[alerts]
enabled = true

[[alerts.channels]]
id = "hook"
kind = "webhook"
url = "{mock_url}/webhook"

[[alerts.rules]]
kind = "provider_keys_exhausted"
channels = ["hook"]
"#
    ));
    let send = |method: Method, path: &str, body: Value| {
        app.clone().oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", "Bearer alerts-master")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let health = || async {
        let response = send(
            Method::GET,
            "/_gateway/api/gateways/llm/provider-keys/health",
            Value::Null,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let rows: Vec<Value> =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap()
    };

    let before = health().await;
    assert_eq!(before["provider"], "scalar");
    assert_eq!(before["label"], "key#1");
    assert_eq!(before["key_index"], 0);
    assert_eq!(before["pool"], Value::Null);
    assert_eq!(before["enabled"], true);
    assert_eq!(before["healthy"], true);
    assert_ne!(before["key_hint"], "scalar-test-key");
    alerts.evaluate_once().await;
    assert!(storage.list_alert_events(10).unwrap().is_empty());

    let response = send(
        Method::POST,
        "/llm/v1/chat/completions",
        json!({"model":"chat","messages":[{"role":"user","content":"hi"}]}),
    )
    .await
    .unwrap();
    assert!(!response.status().is_success());
    let cooled = health().await;
    assert_eq!(cooled["healthy"], false);
    assert_eq!(cooled["last_status"], 429);
    assert_eq!(cooled["total_failures"], 1);
    assert!(cooled["cooldown_remaining_secs"].as_u64().unwrap() > 0);

    alerts.evaluate_once().await;
    let events = storage.list_alert_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "provider_keys_exhausted");
    assert_eq!(events[0].subject, "llm:scalar");
    assert_eq!(events[0].status, "firing");

    let reset = send(
        Method::POST,
        "/_gateway/api/gateways/llm/cooldown/reset",
        json!({"provider":"scalar"}),
    )
    .await
    .unwrap();
    assert_eq!(reset.status(), StatusCode::OK);
    assert_eq!(health().await["healthy"], true);

    alerts.evaluate_once().await;
    let events = storage.list_alert_events(10).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, "provider_keys_exhausted");
    assert_eq!(events[0].subject, "llm:scalar");
    assert_eq!(events[0].status, "resolved");
}
