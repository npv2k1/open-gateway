use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    routing::post,
    Json, Router,
};
use futures::StreamExt;
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    capture::{redact, CaptureService, CreateCaptureSessionRequest},
    config::CaptureConfig,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    proxy::ProxyService,
    server::build_inner_router,
    storage::{
        captures::{
            compress_body, decompress_body, CaptureFilter, CapturePartRecord, CaptureRecordInput,
            CaptureSummary,
        },
        CreateVirtualKeyRequest, Storage,
    },
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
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

fn build_app_from_toml(
    toml: &str,
) -> (
    Router,
    Arc<Storage>,
    Arc<CaptureService>,
    Arc<GatewayMetrics>,
) {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse cleanly");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
    let capture = CaptureService::new(cfg.capture.clone(), storage.clone(), metrics.clone());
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
        .with_live_logs(live_logs.clone())
        .with_capture(capture.clone()),
    );
    let mcp = Arc::new(McpGateway::new(cfg.mcp.clone(), api_key_selectors.clone()));
    let tasks = Arc::new(
        TaskGateway::new(
            cfg.tasks.clone(),
            cfg.llm.clone(),
            api_key_selectors.clone(),
            storage.clone(),
            metrics.clone(),
        )
        .with_live_logs(live_logs.clone())
        .with_capture(capture.clone()),
    );
    let gateways = Arc::new(GatewayRegistry::from_config_with_capture(
        &cfg,
        &api_key_selectors,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
        capture.clone(),
    ));
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        Duration::from_secs(10),
    ));
    let oauth = open_gateway::oauth::OAuthManager::new(
        &cfg,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
    );
    let state = AppState {
        proxy,
        metrics: metrics.clone(),
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "phase-g-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp,
        tasks,
        gateways,
        live_logs,
        capture: capture.clone(),
        oauth,
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage.clone()),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
    };
    (build_inner_router(state, &cfg), storage, capture, metrics)
}

async fn wait_for_capture_count(storage: &Storage, min_count: usize) {
    for _ in 0..60 {
        let page = storage.list_captures(&CaptureFilter::default()).unwrap();
        if page.items.len() >= min_count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn test_redaction_truncation_and_zstd_roundtrip() {
    let cfg = CaptureConfig {
        redact_headers: vec![],
        redact_json_paths: vec![
            "$.metadata.secret".to_string(),
            "$.users[*].token".to_string(),
        ],
        redact_patterns: vec![
            "email".to_string(),
            "phone".to_string(),
            "card".to_string(),
            r"secret_[a-z0-9]+".to_string(),
        ],
        max_body_kb: 1,
        ..Default::default()
    };

    // 1. Mandatory secret headers are always redacted even when redact_headers = []
    let hdr_val = redact::redact_headers(
        [
            ("Authorization", "Bearer sk-upstream-super-secret"),
            ("x-api-key", "sk-ant-123"),
            ("X-Goog-Api-Key", "AIza-secret"),
            ("Cookie", "sid=abc"),
            ("content-type", "application/json"),
        ],
        &cfg.redact_headers,
    );
    assert_eq!(hdr_val["authorization"], json!("[REDACTED]"));
    assert_eq!(hdr_val["x-api-key"], json!("[REDACTED]"));
    assert_eq!(hdr_val["x-goog-api-key"], json!("[REDACTED]"));
    assert_eq!(hdr_val["cookie"], json!("[REDACTED]"));
    assert_eq!(hdr_val["content-type"], json!("application/json"));

    // 2. JSONPath + pattern redaction
    let payload = json!({
        "metadata": { "secret": "top-secret-value", "keep": "ok" },
        "users": [{ "token": "tok-1", "email": "alice@example.com" }],
        "note": "call +1-415-555-0199 card 4111-1111-1111-1111 custom secret_abc123"
    });
    let (redacted_bytes, mime, truncated) = redact::redact_and_bound_body(
        serde_json::to_vec(&payload).unwrap().as_slice(),
        "application/json",
        &cfg,
        false,
    );
    assert!(!truncated);
    assert_eq!(mime, "application/json");
    let parsed: Value = serde_json::from_slice(&redacted_bytes).unwrap();
    assert_eq!(parsed["metadata"]["secret"], json!("[REDACTED]"));
    assert_eq!(parsed["metadata"]["keep"], json!("ok"));
    assert_eq!(parsed["users"][0]["token"], json!("[REDACTED]"));
    let email_str = parsed["users"][0]["email"].as_str().unwrap();
    assert!(email_str.contains("[REDACTED:email]"), "got {}", email_str);
    let note_str = parsed["note"].as_str().unwrap();
    assert!(note_str.contains("[REDACTED:phone]"));
    assert!(note_str.contains("[REDACTED:card]"));
    assert!(note_str.contains("[REDACTED]"));
    assert!(!note_str.contains("secret_abc123"));

    // 3. Body truncation at max_body_kb = 1 + zstd roundtrip
    let oversized = "a".repeat(2500);
    let (bounded, _, was_truncated) =
        redact::redact_and_bound_body(oversized.as_bytes(), "text/plain", &cfg, false);
    assert!(was_truncated);
    assert!(bounded.len() <= 1024);
    let compressed = compress_body(&bounded).unwrap();
    let decompressed = decompress_body(&compressed).unwrap();
    assert_eq!(decompressed, bounded);
}

#[tokio::test]
async fn test_bounded_queue_drops_nonblocking_and_updates_metric() {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let cfg = CaptureConfig {
        enabled: true,
        queue_size: 1,
        ..Default::default()
    };

    // Never drain rx so the bounded channel (capacity 1) saturates immediately
    let (svc, _rx) = CaptureService::new_with_manual_queue(cfg, storage, metrics.clone());

    let mk = |idx: usize| CaptureRecordInput {
        summary: CaptureSummary {
            id: format!("cap_{}", idx),
            request_id: format!("req_{}", idx),
            created_at: "2026-12-05T00:00:00Z".into(),
            gateway: "llm".into(),
            combo: "chat".into(),
            virtual_key_id: None,
            status: 200,
            latency_ms: 12.0,
            fallback_count: 0,
            size_bytes: 0,
            truncated: false,
            session_id: None,
            attempt_count: 0,
            traffic_type: "chat".into(),
            split_parent_id: None,
        },
        parts: vec![],
    };

    assert!(svc.try_enqueue(mk(1)));
    assert!(!svc.try_enqueue(mk(2)));
    assert!(!svc.try_enqueue(mk(3)));

    let prom = metrics.prometheus_output();
    assert!(
        prom.contains("capture_dropped_total 2") || prom.contains("capture_dropped_total{"),
        "expected capture_dropped_total = 2 in:\n{}",
        prom
    );
}

#[tokio::test]
async fn test_rules_vk_policy_sessions_and_retention() {
    let toml = r#"
[server]
host = "127.0.0.1"
port = 0

[ui]
enabled = true
path = "/_gateway"

[capture]
enabled = true
retention_days = 7
max_storage_mb = 1024

[[capture.rules]]
gateway = "llm"
combo = "err-combo"
only_errors = true
sample_rate = 1.0

[[capture.rules]]
gateway = "llm"
combo = "zero-sample"
sample_rate = 0.0
"#;
    let cfg = GatewayConfig::parse(toml).unwrap();
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let svc = CaptureService::new(cfg.capture.clone(), storage.clone(), metrics.clone());

    let hdrs_none = axum::http::HeaderMap::new();
    let mut hdrs_debug = axum::http::HeaderMap::new();
    hdrs_debug.insert("x-og-capture", "1".parse().unwrap());

    // rule with sample_rate = 0.0 does not match
    let c_zero = svc.begin_request("r0", "llm", "zero-sample", None, Some("allow"), &hdrs_none);
    assert!(!c_zero.is_active());

    // only_errors skips 200 and keeps 500
    let mut c_ok = svc.begin_request("r_ok", "llm", "err-combo", None, Some("allow"), &hdrs_none);
    c_ok.record_ingress_request(
        "POST",
        "/v1/chat/completions",
        &hdrs_none,
        b"{}",
        "application/json",
    );
    assert!(c_ok.finish(&svc, 200, 10.0, 0).is_none());

    let mut c_err = svc.begin_request("r_err", "llm", "err-combo", None, Some("allow"), &hdrs_none);
    c_err.record_ingress_request(
        "POST",
        "/v1/chat/completions",
        &hdrs_none,
        b"{}",
        "application/json",
    );
    assert!(c_err.finish(&svc, 500, 10.0, 0).is_some());

    // VK capture = "never" overrides x-og-capture: 1 and active session
    let session = svc
        .create_session(CreateCaptureSessionRequest {
            gateway: Some("llm".into()),
            combo: None,
            vk: None,
            duration_minutes: 5,
            max_requests: 2,
            include_stream_chunks: false,
            include_binary: false,
        })
        .unwrap();
    assert!(svc.is_capturing());
    assert_eq!(svc.active_session_count(), 1);

    let c_never = svc.begin_request(
        "r_never",
        "llm",
        "any-combo",
        Some("vk-1"),
        Some("never"),
        &hdrs_debug,
    );
    assert!(!c_never.is_active());

    // Session max_requests = 2 exhaustion
    let mut s1 = svc.begin_request("r_s1", "llm", "any-combo", None, Some("allow"), &hdrs_none);
    s1.record_ingress_request(
        "POST",
        "/v1/chat/completions",
        &hdrs_none,
        b"{}",
        "application/json",
    );
    assert!(s1.finish(&svc, 200, 5.0, 0).is_some());
    assert_eq!(svc.active_session_count(), 1);

    let mut s2 = svc.begin_request("r_s2", "llm", "any-combo", None, Some("allow"), &hdrs_none);
    s2.record_ingress_request(
        "POST",
        "/v1/chat/completions",
        &hdrs_none,
        b"{}",
        "application/json",
    );
    assert!(s2.finish(&svc, 200, 5.0, 0).is_some());
    assert_eq!(svc.active_session_count(), 0);
    // Config capture.enabled = true remains active even after session exhaustion
    assert!(svc.is_capturing());
    let temp_sess = svc
        .create_session(CreateCaptureSessionRequest {
            gateway: Some("llm".into()),
            combo: None,
            vk: None,
            duration_minutes: 5,
            max_requests: 5,
            include_stream_chunks: false,
            include_binary: false,
        })
        .unwrap();
    assert!(svc.delete_session(&temp_sess.id));
    let _ = session;

    // Retention cleanup by age
    let old_ts = (chrono::Utc::now() - chrono::Duration::days(10)).to_rfc3339();
    storage
        .insert_capture_batch(&[CaptureRecordInput {
            summary: CaptureSummary {
                id: "cap_old".into(),
                request_id: "req_old".into(),
                created_at: old_ts,
                gateway: "llm".into(),
                combo: "chat".into(),
                virtual_key_id: None,
                status: 200,
                latency_ms: 5.0,
                fallback_count: 0,
                size_bytes: 14,
                truncated: false,
                session_id: None,
                attempt_count: 1,
                traffic_type: "chat".into(),
                split_parent_id: None,
            },
            parts: vec![CapturePartRecord {
                seq: 1,
                kind: "ingress_request".into(),
                attempt_no: 0,
                provider: Some("POST".into()),
                model: Some("/v1/chat/completions".into()),
                status: None,
                headers_json: "{}".into(),
                body_bytes: b"{\"hello\":true}".to_vec(),
                body_mime: "application/json".into(),
                truncated: false,
            }],
        }])
        .unwrap();
    wait_for_capture_count(&storage, 3).await;
    let deleted = svc.run_cleanup().unwrap();
    assert!(deleted >= 1, "expected expired capture to be deleted");
    assert!(storage.get_capture("cap_old").unwrap().is_none());
}

#[tokio::test]
async fn test_e2e_fallback_capture_sessions_export_replay_and_sse() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = calls.clone();

    let mock_upstream = spawn_mock_upstream(Router::new().route(
        "/v1/chat/completions",
        post(move |_req: Request| {
            let c = calls_srv.clone();
            async move {
                let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": { "message": "upstream boom" } })),
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "chatcmpl-1",
                            "object": "chat.completion",
                            "model": "gpt-good",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "ok fallback reply" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
                        })),
                    )
                        .into_response()
                }
            }
        }),
    ))
    .await;

    use axum::response::IntoResponse;

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 0

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["Bearer master-secret-token"]

[capture]
enabled = false
retention_days = 7
max_storage_mb = 256
max_body_kb = 128

[gateways.llm]
kind = "llm"
path = "/llm/v1"
enabled = true
default = true

[gateways.llm.providers.prov_fail]
format = "openai"
base_url = "{upstream}/v1"
api_key = "UPSTREAM_FAIL_SECRET_XYZ"

[gateways.llm.providers.prov_ok]
format = "openai"
base_url = "{upstream}/v1"
api_key = "UPSTREAM_OK_SECRET_ABC"

[[gateways.llm.combos]]
id = "smart-chat"
strategy = "priority"

  [[gateways.llm.combos.targets]]
  provider = "prov_fail"
  model = "bad-m"

  [[gateways.llm.combos.targets]]
  provider = "prov_ok"
  model = "good-m"
"#,
        upstream = mock_upstream
    );

    let (app, storage, capture, _metrics) = build_app_from_toml(&toml);

    // Subscribe to live logs SSE BEFORE sending traffic
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/logs/stream")
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.into_body().into_data_stream();

    // 1. Create a capture session via UI API and verify UiStatus.capturing == true
    let create_sess = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/captures/sessions")
                .header("Authorization", "Bearer master-secret-token")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "gateway": "llm",
                        "duration_minutes": 10,
                        "max_requests": 10
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_sess.status(), StatusCode::CREATED);
    assert!(capture.is_capturing());

    let status_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/status")
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status_json: Value =
        serde_json::from_slice(&status_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(status_json["capturing"], json!(true));
    assert_eq!(status_json["active_capture_sessions"], json!(1));

    // Create a VK with policy = "never" to verify it bypasses capture
    let vk_never = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "vk-never".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: Some("never".into()),
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();
    let never_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("Authorization", format!("Bearer {}", vk_never.raw_key))
                .header("x-og-capture", "1")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "model": "smart-chat",
                        "messages": [{ "role": "user", "content": "should not capture" }]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(never_resp.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        storage
            .list_captures(&CaptureFilter::default())
            .unwrap()
            .items
            .len(),
        0,
        "VK capture=never must never capture even with session + x-og-capture"
    );

    // 2. Send real request triggering fallback (fail #1 -> succeed #2) with sensitive query param
    calls.store(0, Ordering::SeqCst);
    let chat_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions?key=supersecret&foo=bar")
                .header("Authorization", "Bearer master-secret-token")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "model": "smart-chat",
                        "messages": [{ "role": "user", "content": "UNIQUE_PROMPT_SECRET_CHECK" }]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);

    wait_for_capture_count(&storage, 1).await;

    // Inspect SSE frames for request_finished containing captured: true & capture_id & NO body leak
    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut found_finished = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), sse_stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("request_finished") && sse_buf.contains("\"capture_id\"") {
                found_finished = true;
                break;
            }
        }
    }
    assert!(
        found_finished,
        "expected request_finished SSE with capture_id, got:\n{}",
        sse_buf
    );
    assert!(!sse_buf.contains("UNIQUE_PROMPT_SECRET_CHECK"));
    assert!(!sse_buf.contains("ok fallback reply"));

    // Fetch Capture detail via API and verify parts
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/captures?q=UNIQUE_PROMPT_SECRET_CHECK")
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let cap_id = list_json["items"][0]["id"].as_str().unwrap().to_string();

    let detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/_gateway/api/captures/{}", cap_id))
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let detail_raw = String::from_utf8(
        detail_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!detail_raw.contains("UPSTREAM_FAIL_SECRET_XYZ"));
    assert!(!detail_raw.contains("UPSTREAM_OK_SECRET_ABC"));
    assert!(!detail_raw.contains("master-secret-token"));
    let detail: Value = serde_json::from_str(&detail_raw).unwrap();
    let kinds: Vec<&str> = detail["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "ingress_request",
            "attempt_request",
            "attempt_response",
            "attempt_request",
            "attempt_response",
            "ingress_response",
        ]
    );
    assert_eq!(detail["parts"][2]["status"], json!(500));
    assert_eq!(detail["parts"][4]["status"], json!(200));
    assert_eq!(
        detail["parts"][0]["model"],
        json!("/llm/v1/chat/completions?key=%5BREDACTED%5D&foo=bar")
    );
    assert!(!detail_raw.contains("supersecret"));

    // Unauthenticated detail API returns 401 cleanly
    let unauth_detail = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/_gateway/api/captures/{}", cap_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_detail.status(), StatusCode::UNAUTHORIZED);

    // Export curl: replaces auth with $OPEN_GATEWAY_KEY and leaks zero upstream keys
    let curl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/_gateway/api/captures/{}/export?format=curl",
                    cap_id
                ))
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(curl_resp.status(), StatusCode::OK);
    let curl_txt = String::from_utf8(
        curl_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        curl_txt.contains("$OPEN_GATEWAY_KEY"),
        "curl output:\n{}",
        curl_txt
    );
    assert!(
        curl_txt.contains("/llm/v1/chat/completions"),
        "curl output:\n{}",
        curl_txt
    );
    assert!(
        !curl_txt.contains("supersecret"),
        "curl output leaked query secret:\n{}",
        curl_txt
    );
    assert!(!curl_txt.contains("UPSTREAM_OK_SECRET_ABC"));
    assert!(!curl_txt.contains("master-secret-token"));

    // Export HAR & JSONL
    let har_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/_gateway/api/captures/{}/export?format=har",
                    cap_id
                ))
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let har_json: Value =
        serde_json::from_slice(&har_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(har_json["log"]["version"], json!("1.2"));

    let jsonl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/captures/export")
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let jsonl_txt = String::from_utf8(
        jsonl_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(jsonl_txt.lines().count(), 1);

    // Replay combo: succeeds and does NOT self-capture without x-og-capture: 1
    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!(
                    "/_gateway/api/captures/{}/replay?target=combo",
                    cap_id
                ))
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    let replay_json: Value =
        serde_json::from_slice(&replay_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(replay_json["status"], json!(200));

    tokio::time::sleep(Duration::from_millis(50)).await;
    let count_after_replay = storage
        .list_captures(&CaptureFilter::default())
        .unwrap()
        .items
        .len();
    assert_eq!(
        count_after_replay, 1,
        "replay without x-og-capture must not create new capture"
    );

    // Delete single capture & confirm gone
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/_gateway/api/captures/{}", cap_id))
                .header("Authorization", "Bearer master-secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(storage.get_capture(&cap_id).unwrap().is_none());
}
