use axum::{
    body::Body,
    extract::{Path, Request as AxumReq, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use open_gateway::{
    api_key::create_selector,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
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
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex};
use tower::ServiceExt;

async fn spawn_tcp_router(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr.to_string()
}

fn build_app_from_toml(toml: &str) -> (Router, Arc<Storage>) {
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
        Duration::from_secs(10),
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
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "antigravity-test.toml".into(),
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
    (build_inner_router(state, &cfg), storage)
}

#[derive(Clone, Default)]
struct InteractionEntry {
    polls: usize,
    scenario: String,
    owner_key: String,
    cancelled: bool,
}

type CapturedReqs = Arc<Mutex<Vec<(String, Option<String>, Option<String>, Value)>>>;
type CapturedKeyCalls = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[derive(Clone, Default)]
struct MockAntigravityState {
    next_id: Arc<AtomicUsize>,
    fail_key1_429: Arc<AtomicBool>,
    create_requests: CapturedReqs,
    poll_keys: CapturedKeyCalls,
    cancel_keys: CapturedKeyCalls,
    entries: Arc<Mutex<HashMap<String, InteractionEntry>>>,
}

fn mock_antigravity_server(state: MockAntigravityState) -> Router {
    Router::new()
        .route(
            "/v1beta/interactions",
            post(
                |State(st): State<MockAntigravityState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    let api_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let api_rev = headers
                        .get("api-revision")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);

                    if st.fail_key1_429.load(Ordering::SeqCst)
                        && api_key.as_deref() == Some("ag-key-1")
                    {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({ "error": { "code": 429, "message": "key-1 rate limited" } })),
                        )
                            .into_response();
                    }

                    let seq = st.next_id.fetch_add(1, Ordering::SeqCst) + 1;
                    let scenario = if body
                        .get("previous_interaction_id")
                        .and_then(Value::as_str)
                        .is_some()
                    {
                        "tool_followup".to_string()
                    } else if let Some(hint) = body.get("test_scenario").and_then(Value::as_str) {
                        hint.to_string()
                    } else if body
                        .get("tools")
                        .and_then(Value::as_array)
                        .is_some_and(|t| t.iter().any(|x| x.get("name").and_then(Value::as_str) == Some("read_ticket")))
                    {
                        "requires_action".to_string()
                    } else {
                        "normal".to_string()
                    };

                    let id = format!("int_{seq}");
                    st.create_requests.lock().await.push((
                        id.clone(),
                        api_key.clone(),
                        api_rev,
                        body,
                    ));
                    st.entries.lock().await.insert(
                        id.clone(),
                        InteractionEntry {
                            polls: 0,
                            scenario: scenario.clone(),
                            owner_key: api_key.unwrap_or_default(),
                            cancelled: false,
                        },
                    );
                    Json(json!({
                        "id": id,
                        "status": "in_progress",
                        "environment_id": "env_remote_1",
                        "steps": []
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/v1beta/interactions/:id",
            get(
                |State(st): State<MockAntigravityState>,
                 Path(id): Path<String>,
                 headers: HeaderMap| async move {
                    let api_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    st.poll_keys.lock().await.push((id.clone(), api_key.clone()));

                    let mut map = st.entries.lock().await;
                    let Some(entry) = map.get_mut(&id) else {
                        return (StatusCode::NOT_FOUND, "not found").into_response();
                    };
                    if entry.owner_key != api_key.unwrap_or_default() {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": { "message": "wrong key for interaction" } })),
                        )
                            .into_response();
                    }
                    entry.polls += 1;
                    if entry.cancelled {
                        return Json(json!({
                            "id": id,
                            "status": "cancelled",
                            "environment_id": "env_remote_1",
                        }))
                        .into_response();
                    }

                    match entry.scenario.as_str() {
                        "never_finish" => Json(json!({
                            "id": id,
                            "status": "in_progress",
                            "environment_id": "env_remote_1",
                            "steps": [{ "type": "thought", "thought": "still working" }]
                        }))
                        .into_response(),
                        "fail" => Json(json!({
                            "id": id,
                            "status": "failed",
                            "environment_id": "env_remote_1",
                            "error": { "message": "agent sandbox crashed" },
                            "usage": { "total_input_tokens": 50, "total_output_tokens": 10, "total_tokens": 60 }
                        }))
                        .into_response(),
                        "requires_action" => {
                            if entry.polls == 1 {
                                Json(json!({
                                    "id": id,
                                    "status": "requires_action",
                                    "environment_id": "env_remote_1",
                                    "steps": [{
                                        "type": "function_call",
                                        "id": "call_read_1",
                                        "name": "read_ticket",
                                        "arguments": { "ticket": "ABC-9" }
                                    }],
                                    "usage": { "total_input_tokens": 40, "total_output_tokens": 20, "total_tokens": 60 }
                                }))
                                .into_response()
                            } else {
                                Json(json!({
                                    "id": id,
                                    "status": "completed",
                                    "environment_id": "env_remote_1",
                                    "output_text": "Done",
                                    "usage": { "total_input_tokens": 40, "total_output_tokens": 30, "total_tokens": 70 }
                                }))
                                .into_response()
                            }
                        }
                        "tool_followup" => Json(json!({
                            "id": id,
                            "status": "completed",
                            "environment_id": "env_remote_1",
                            "output_text": "Ticket ABC-9 is fixed and verified.",
                            "steps": [{ "type": "thought", "thought": "Analyzed tool result" }],
                            "usage": { "total_input_tokens": 90, "total_output_tokens": 35, "total_tokens": 125 }
                        }))
                        .into_response(),
                        _ => {
                            if entry.polls == 1 {
                                Json(json!({
                                    "id": id,
                                    "status": "in_progress",
                                    "environment_id": "env_remote_1",
                                    "steps": [{ "type": "thought", "thought": "Reading repository" }]
                                }))
                                .into_response()
                            } else {
                                Json(json!({
                                    "id": id,
                                    "status": "completed",
                                    "environment_id": "env_remote_1",
                                    "steps": [
                                        { "type": "thought", "thought": "Reading repository" },
                                        { "type": "code_execution", "thought": "Running cargo test" }
                                    ],
                                    "output_text": "All checks passed cleanly.",
                                    "usage": { "total_input_tokens": 1000, "total_output_tokens": 500, "total_tokens": 1500 }
                                }))
                                .into_response()
                            }
                        }
                    }
                },
            )
            .post(
                |State(st): State<MockAntigravityState>,
                 Path(id_action): Path<String>,
                 headers: HeaderMap| async move {
                    let Some(id) = id_action.strip_suffix(":cancel") else {
                        return (StatusCode::NOT_FOUND, "missing :cancel").into_response();
                    };
                    let api_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    st.cancel_keys
                        .lock()
                        .await
                        .push((id.to_string(), api_key.clone()));
                    let mut map = st.entries.lock().await;
                    if let Some(entry) = map.get_mut(id) {
                        if entry.owner_key != api_key.unwrap_or_default() {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(json!({ "error": { "message": "wrong key for cancel" } })),
                            )
                                .into_response();
                        }
                        entry.cancelled = true;
                        Json(json!({
                            "id": id,
                            "status": "cancelled",
                            "environment_id": "env_remote_1"
                        }))
                        .into_response()
                    } else {
                        (StatusCode::NOT_FOUND, "not found").into_response()
                    }
                },
            ),
        )
        .with_state(state)
}

#[tokio::test]
async fn native_passthrough_key_affinity_preexec_failover_and_ui_api() {
    let mock_state = MockAntigravityState::default();
    mock_state.fail_key1_429.store(true, Ordering::SeqCst);
    let mock_addr = spawn_tcp_router(mock_antigravity_server(mock_state.clone())).await;

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 18840

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = true
tokens = ["Bearer master-ag"]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.antigravity]
format = "gemini_interactions"
base_url = "http://{mock_addr}/v1beta"
api_revision = "2026-05-20"
poll_interval_ms = 20
max_poll_timeout_seconds = 5
key_strategy = "round_robin"

[[gateways.llm.providers.antigravity.api_keys]]
label = "ag-k1"
key = "ag-key-1"

[[gateways.llm.providers.antigravity.api_keys]]
label = "ag-k2"
key = "ag-key-2"

[[gateways.llm.combos]]
id = "agent"
strategy = "priority"

[[gateways.llm.combos.targets]]
provider = "antigravity"
model = "antigravity-preview-09-2026"
input_cost_per_million = 1.25
output_cost_per_million = 10.0
priority = 1
"#
    );
    let (app, storage) = build_app_from_toml(&toml);

    // 1. Native create hits 429 on ag-k1 -> pre-execution failover selects ag-k2 & forwards Api-Revision
    let c_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/v1beta/interactions")
        .header("authorization", "Bearer master-ag")
        .header("api-revision", "2026-06-01")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "agent": "antigravity-preview-09-2026",
                "input": "Hello native Antigravity!",
                "background": true
            })
            .to_string(),
        ))
        .unwrap();
    let c_resp = app.clone().oneshot(c_req).await.unwrap();
    assert_eq!(c_resp.status(), StatusCode::OK);
    let c_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(c_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let id = c_json["id"].as_str().unwrap().to_string();
    assert_eq!(c_json["status"], "in_progress");

    {
        let created = mock_state.create_requests.lock().await;
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].1.as_deref(), Some("ag-key-2"));
        assert_eq!(created[0].2.as_deref(), Some("2026-06-01"));
    }

    // Clear 429 flag so ag-k1 is healthy again; key affinity must STILL pin polls & cancel to ag-k2!
    mock_state.fail_key1_429.store(false, Ordering::SeqCst);

    for _ in 0..2 {
        let p_req = AxumReq::builder()
            .method("GET")
            .uri(format!("/v1beta/interactions/{id}"))
            .header("authorization", "Bearer master-ag")
            .body(Body::empty())
            .unwrap();
        let p_resp = app.clone().oneshot(p_req).await.unwrap();
        assert_eq!(p_resp.status(), StatusCode::OK);
    }

    let polls = mock_state.poll_keys.lock().await;
    assert_eq!(polls.len(), 2);
    assert!(polls.iter().all(|(_, k)| k.as_deref() == Some("ag-key-2")));
    drop(polls);

    // Terminal usage logged ONCE despite 2 polls (only the second poll reached completed)
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("llm".into()),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(logs.rows.len(), 1);
    assert_eq!(logs.rows[0].total_tokens, 1500);

    // UI endpoints list, detail, poll, cancel
    let ui_list_req = AxumReq::builder()
        .method("GET")
        .uri("/_gateway/api/agents/interactions")
        .header("authorization", "Bearer master-ag")
        .body(Body::empty())
        .unwrap();
    let ui_list_resp = app.clone().oneshot(ui_list_req).await.unwrap();
    assert_eq!(ui_list_resp.status(), StatusCode::OK);
    let ui_list_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ui_list_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ui_list_json["interactions"][0]["id"], id);
    assert_eq!(ui_list_json["interactions"][0]["key_id"], "ag-k2");

    let ui_cancel_req = AxumReq::builder()
        .method("POST")
        .uri(format!("/_gateway/api/agents/interactions/{id}/cancel"))
        .header("authorization", "Bearer master-ag")
        .body(Body::empty())
        .unwrap();
    let ui_cancel_resp = app.clone().oneshot(ui_cancel_req).await.unwrap();
    assert_eq!(ui_cancel_resp.status(), StatusCode::OK);
    let cancels = mock_state.cancel_keys.lock().await;
    assert_eq!(cancels[0].1.as_deref(), Some("ag-key-2"));
}

#[tokio::test]
async fn openai_wrapper_nonstream_stream_tools_failed_and_timeout_cancel() {
    let mock_state = MockAntigravityState::default();
    let mock_addr = spawn_tcp_router(mock_antigravity_server(mock_state.clone())).await;

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 18841

[master_access_token]
enabled = false

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.antigravity]
format = "gemini_interactions"
base_url = "http://{mock_addr}/v1beta"
api_revision = "2026-05-20"
poll_interval_ms = 20
max_poll_timeout_seconds = 5
api_key = "ag-single-key"

[gateways.llm.providers.antigravity_short_timeout]
format = "gemini_interactions"
base_url = "http://{mock_addr}/v1beta"
poll_interval_ms = 20
max_poll_timeout_seconds = 1
api_key = "ag-single-key"

[[gateways.llm.combos]]
id = "agent"
strategy = "priority"
cache = {{ enabled = true, allow_nonzero_temperature = true }}

[[gateways.llm.combos.targets]]
provider = "antigravity"
model = "antigravity-preview-09-2026"
input_cost_per_million = 1.25
output_cost_per_million = 10.0
priority = 1

[[gateways.llm.combos]]
id = "agent-short"
strategy = "priority"

[[gateways.llm.combos.targets]]
provider = "antigravity_short_timeout"
model = "antigravity-preview-09-2026"
priority = 1
"#
    );
    let (app, storage) = build_app_from_toml(&toml);

    let vk = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "ag-team".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: Some(5.0),
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();

    // 1. Non-stream OpenAI wrapper + unsupported param stripping + extension headers + VK spend
    let chat_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/chat/completions")
        .header("authorization", format!("Bearer {}", vk.raw_key))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent",
                "temperature": 0.8,
                "top_p": 0.9,
                "top_k": 40,
                "stop_sequences": ["DONE"],
                "max_output_tokens": 500,
                "thinking_budget": 1024,
                "messages": [{"role": "user", "content": "Run full suite"}],
                "tools": [{"type": "web_search"}],
                "web_search_options": {},
                "antigravity": {
                    "environment": "remote",
                    "tools": [{"type": "code_execution"}]
                }
            })
            .to_string(),
        ))
        .unwrap();
    let chat_resp = app.clone().oneshot(chat_req).await.unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);
    assert_eq!(
        chat_resp
            .headers()
            .get("x-open-gateway-interaction-id")
            .and_then(|v| v.to_str().ok()),
        Some("int_1")
    );
    assert_eq!(
        chat_resp
            .headers()
            .get("x-open-gateway-environment-id")
            .and_then(|v| v.to_str().ok()),
        Some("env_remote_1")
    );
    let chat_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(chat_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        chat_json["choices"][0]["message"]["content"],
        "All checks passed cleanly."
    );
    assert_eq!(chat_json["antigravity"]["interaction_id"], "int_1");
    assert_eq!(chat_json["usage"]["total_tokens"], 1500);

    {
        let creates = mock_state.create_requests.lock().await;
        assert_eq!(creates[0].2.as_deref(), Some("2026-05-20"));
        let sent_body = &creates[0].3;
        assert_eq!(sent_body["background"], true);
        assert_eq!(
            sent_body["tools"],
            json!([{"type":"code_execution"},{"type":"google_search"}])
        );
        assert!(sent_body.get("web_search_options").is_none());
        assert!(sent_body.get("temperature").is_none());
        assert!(sent_body.get("top_p").is_none());
        assert!(sent_body.get("top_k").is_none());
        assert!(sent_body.get("stop_sequences").is_none());
        assert!(sent_body.get("max_output_tokens").is_none());
        assert!(sent_body.get("thinking_budget").is_none());
    }

    // Virtual key spend deducted cleanly: (1000 * 1.25 + 500 * 10.0) / 1e6 = 0.00625
    let vk_after = storage.get_virtual_key(&vk.record.id).unwrap().unwrap();
    assert!((vk_after.spend_usd - 0.00625).abs() < 1e-6);
    let usage_logs = storage.query_usage_logs(&Default::default()).unwrap();
    let usage_row = usage_logs
        .rows
        .iter()
        .find(|row| row.request_id == "int_int_1")
        .unwrap();
    assert_eq!(usage_row.total_tokens, 1500);
    assert_eq!(usage_row.ingress_format, "gemini_interactions");
    assert!(usage_row.split_parent_id.is_none());
    assert!(!usage_row.grounded);

    // 2. Streaming SSE emits reasoning_content progress chunks + final content + [DONE]
    let sse_req = AxumReq::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent",
                "stream": true,
                "messages": [{"role": "user", "content": "Stream steps"}]
            })
            .to_string(),
        ))
        .unwrap();
    let sse_resp = app.clone().oneshot(sse_req).await.unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(!sse_resp.headers().contains_key("x-og-cache"));
    let sse_bytes = axum::body::to_bytes(sse_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("reasoning_content"));
    assert!(sse_text.contains("All checks passed cleanly."));
    assert!(sse_text.contains("data: [DONE]"));

    // 3. `requires_action` -> OpenAI tool_calls -> follow-up with `previous_interaction_id`
    let tool_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent",
                "messages": [{"role": "user", "content": "Inspect ticket ABC-9"}],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "read_ticket",
                        "description": "Fetch ticket",
                        "parameters": {"type": "object"}
                    }
                }]
            })
            .to_string(),
        ))
        .unwrap();
    let tool_resp = app.clone().oneshot(tool_req).await.unwrap();
    assert_eq!(tool_resp.status(), StatusCode::OK);
    let tool_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(tool_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tool_json["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        tool_json["choices"][0]["message"]["tool_calls"][0]["id"],
        "call_read_1"
    );
    let prev_id = tool_json["antigravity"]["interaction_id"]
        .as_str()
        .unwrap()
        .to_string();

    let follow_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent",
                "messages": [
                    {"role": "user", "content": "Inspect ticket ABC-9"},
                    tool_json["choices"][0]["message"].clone(),
                    {"role": "tool", "tool_call_id": "call_read_1", "content": "{\"status\":\"ok\"}"}
                ],
                "antigravity": { "previous_interaction_id": prev_id }
            })
            .to_string(),
        ))
        .unwrap();
    let follow_resp = app.clone().oneshot(follow_req).await.unwrap();
    assert_eq!(follow_resp.status(), StatusCode::OK);
    let follow_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(follow_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        follow_json["choices"][0]["message"]["content"],
        "Ticket ABC-9 is fixed and verified."
    );

    // 4. Failed interaction -> HTTP 502
    let fail_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent",
                "messages": [{"role": "user", "content": "Crash test"}],
                "antigravity": { "test_scenario": "fail" }
            })
            .to_string(),
        ))
        .unwrap();
    let fail_resp = app.clone().oneshot(fail_req).await.unwrap();
    assert_eq!(fail_resp.status(), StatusCode::BAD_GATEWAY);

    // 5. Timeout cancellation sends `:cancel` upstream and returns 504
    let timeout_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "agent-short",
                "messages": [{"role": "user", "content": "Hang forever"}],
                "antigravity": { "test_scenario": "never_finish" }
            })
            .to_string(),
        ))
        .unwrap();
    let timeout_resp = app.clone().oneshot(timeout_req).await.unwrap();
    assert_eq!(timeout_resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let cancels = mock_state.cancel_keys.lock().await;
    assert_eq!(cancels.len(), 1);
    assert_eq!(cancels[0].1.as_deref(), Some("ag-single-key"));
}

#[tokio::test]
async fn virtual_key_ownership_enforced_on_native_get_and_cancel() {
    let mock_state = MockAntigravityState::default();
    let mock_addr = spawn_tcp_router(mock_antigravity_server(mock_state.clone())).await;

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 18842

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = true
tokens = ["Bearer master-ag"]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.antigravity]
format = "gemini_interactions"
base_url = "http://{mock_addr}/v1beta"
poll_interval_ms = 20
max_poll_timeout_seconds = 5

[[gateways.llm.providers.antigravity.api_keys]]
label = "ag-single"
key = "ag-single-key"

[[gateways.llm.combos]]
id = "agent"
strategy = "priority"

[[gateways.llm.combos.targets]]
provider = "antigravity"
model = "antigravity-preview-09-2026"
input_cost_per_million = 2.0
output_cost_per_million = 12.0
priority = 1
"#
    );
    let (app, storage) = build_app_from_toml(&toml);

    // Intentionally give both keys the same display name so we prove ownership uses immutable key ID.
    let key_a = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "shared-team".into(),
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
    let key_b = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "shared-team".into(),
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

    // 1. Key A creates an interaction -> 200
    let c_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/v1beta/interactions")
        .header("authorization", format!("Bearer {}", key_a.raw_key))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "agent": "antigravity-preview-09-2026",
                "background": true,
                "test_scenario": "never_finish",
                "input": [{ "type": "text", "text": "Owned by A" }]
            })
            .to_string(),
        ))
        .unwrap();
    let c_resp = app.clone().oneshot(c_req).await.unwrap();
    assert_eq!(c_resp.status(), StatusCode::OK);
    let c_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(c_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let id_a = c_json["id"].as_str().unwrap().to_string();

    // 2. Key B tries to GET Key A's interaction -> 404 without touching upstream
    let b_get = AxumReq::builder()
        .method("GET")
        .uri(format!("/llm/v1/v1beta/interactions/{id_a}"))
        .header("authorization", format!("Bearer {}", key_b.raw_key))
        .body(Body::empty())
        .unwrap();
    let b_get_resp = app.clone().oneshot(b_get).await.unwrap();
    assert_eq!(b_get_resp.status(), StatusCode::NOT_FOUND);
    assert!(mock_state.poll_keys.lock().await.is_empty());

    // 3. Key B tries to :cancel Key A's interaction -> 404 without touching upstream
    let b_cancel = AxumReq::builder()
        .method("POST")
        .uri(format!("/llm/v1/v1beta/interactions/{id_a}:cancel"))
        .header("authorization", format!("Bearer {}", key_b.raw_key))
        .body(Body::empty())
        .unwrap();
    let b_cancel_resp = app.clone().oneshot(b_cancel).await.unwrap();
    assert_eq!(b_cancel_resp.status(), StatusCode::NOT_FOUND);
    assert!(mock_state.cancel_keys.lock().await.is_empty());

    // 4. Key A can GET its own interaction -> 200
    let a_get = AxumReq::builder()
        .method("GET")
        .uri(format!("/llm/v1/v1beta/interactions/{id_a}"))
        .header("authorization", format!("Bearer {}", key_a.raw_key))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(a_get).await.unwrap().status(),
        StatusCode::OK
    );

    // 5. Master token can also GET Key A's interaction -> 200
    let m_get = AxumReq::builder()
        .method("GET")
        .uri(format!("/llm/v1/v1beta/interactions/{id_a}"))
        .header("authorization", "Bearer master-ag")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(m_get).await.unwrap().status(),
        StatusCode::OK
    );

    // 6. Key A can :cancel its own interaction -> 200 (status = cancelled)
    let a_cancel = AxumReq::builder()
        .method("POST")
        .uri(format!("/llm/v1/v1beta/interactions/{id_a}:cancel"))
        .header("authorization", format!("Bearer {}", key_a.raw_key))
        .body(Body::empty())
        .unwrap();
    let a_cancel_resp = app.clone().oneshot(a_cancel).await.unwrap();
    assert_eq!(a_cancel_resp.status(), StatusCode::OK);
    let a_cancel_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(a_cancel_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(a_cancel_json["status"], "cancelled");

    // 7. Master creates another interaction -> Key A gets 404 on GET & :cancel; Master gets 200
    let mc_req = AxumReq::builder()
        .method("POST")
        .uri("/llm/v1/v1beta/interactions")
        .header("authorization", "Bearer master-ag")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "agent": "antigravity-preview-09-2026",
                "background": true,
                "test_scenario": "never_finish",
                "input": [{ "type": "text", "text": "Owned by master" }]
            })
            .to_string(),
        ))
        .unwrap();
    let mc_resp = app.clone().oneshot(mc_req).await.unwrap();
    assert_eq!(mc_resp.status(), StatusCode::OK);
    let mc_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(mc_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let id_m = mc_json["id"].as_str().unwrap().to_string();

    let a_get_m = AxumReq::builder()
        .method("GET")
        .uri(format!("/llm/v1/v1beta/interactions/{id_m}"))
        .header("authorization", format!("Bearer {}", key_a.raw_key))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(a_get_m).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let a_cancel_m = AxumReq::builder()
        .method("POST")
        .uri(format!("/llm/v1/v1beta/interactions/{id_m}:cancel"))
        .header("authorization", format!("Bearer {}", key_a.raw_key))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(a_cancel_m).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let m_get_m = AxumReq::builder()
        .method("GET")
        .uri(format!("/llm/v1/v1beta/interactions/{id_m}"))
        .header("authorization", "Bearer master-ag")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(m_get_m).await.unwrap().status(),
        StatusCode::OK
    );

    let m_cancel_m = AxumReq::builder()
        .method("POST")
        .uri(format!("/llm/v1/v1beta/interactions/{id_m}:cancel"))
        .header("authorization", "Bearer master-ag")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(m_cancel_m).await.unwrap().status(),
        StatusCode::OK
    );

    // 8. Admin UI API is master-only -> virtual key receives 401
    let ui_req = AxumReq::builder()
        .method("GET")
        .uri(format!("/_gateway/api/agents/interactions/{id_a}"))
        .header("authorization", format!("Bearer {}", key_b.raw_key))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(ui_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}
