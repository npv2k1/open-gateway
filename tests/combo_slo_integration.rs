//! Combo SLO end to end: real LLM routing with mock upstreams writes usage logs,
//! then `/api/llm/slo` reports one sample per request from its final outcome.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    middleware,
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    config::GatewayConfig,
    handlers::master_access_token_guard,
    health::HealthChecker,
    llm::{add_llm_routes, LlmRouter},
    mcp::McpGateway,
    metrics::GatewayMetrics,
    proxy::ProxyService,
    storage::Storage,
    tasks::TaskGateway,
    ui::add_ui_routes,
    AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

const AUTH: &str = "Bearer master-secret";

async fn spawn_mock(status: StatusCode) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            if status.is_success() {
                (status, Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
                })))
            } else {
                (status, Json(json!({"error": {"message": "upstream down"}})))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{}/v1", addr)
}

fn provider(name: &str, url: &str) -> String {
    format!(
        "[llm.providers.{name}]\nformat = \"openai\"\nbase_url = \"{url}\"\napi_key = \"k-{name}\"\ntimeout_seconds = 5\n\n"
    )
}

fn combo(id: &str, aliases: &[&str], providers: &[&str]) -> String {
    let aliases = aliases
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = format!(
        "[[llm.models]]\nid = \"{id}\"\naliases = [{aliases}]\nstrategy = \"priority\"\n\n"
    );
    for (i, p) in providers.iter().enumerate() {
        out += &format!(
            "[[llm.models.targets]]\nprovider = \"{p}\"\nmodel = \"m-{p}\"\npriority = {}\n\n",
            i + 1
        );
    }
    out
}

async fn build_app() -> (Router, Arc<Storage>) {
    let down_a = spawn_mock(StatusCode::TOO_MANY_REQUESTS).await;
    let down_b = spawn_mock(StatusCode::SERVICE_UNAVAILABLE).await;
    let down_c = spawn_mock(StatusCode::SERVICE_UNAVAILABLE).await;
    let up = spawn_mock(StatusCode::OK).await;
    let toml = format!(
        "[master_access_token]\nenabled = true\nheader_name = \"Authorization\"\ntokens = [\"{AUTH}\"]\n\n\
         [ui]\nenabled = true\npath = \"/_gateway\"\n\n\
         [llm]\nenabled = true\npath_prefix = \"/v1\"\ndb_path = \":memory:\"\ndefault_max_retries = 3\n\n{}{}{}{}{}{}{}",
        provider("down_a", &down_a),
        provider("down_b", &down_b),
        provider("down_c", &down_c),
        provider("up", &up),
        combo("rescued", &["rescued-alias"], &["down_a", "up"]),
        combo("doomed", &[], &["down_b", "down_c"]),
        combo("idle", &[], &["up"]),
    );
    let cfg = GatewayConfig::parse(&toml).expect("test config");

    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let llm = Arc::new(LlmRouter::new(
        cfg.llm.clone(),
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
        proxy: Arc::new(ProxyService::new(
            ProxyService::routes_from_config(&[], &HashMap::new()),
            metrics.clone(),
            std::time::Duration::from_secs(10),
        )),
        metrics: metrics.clone(),
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "test.toml".into(),
        reload_tx: watch::channel(false).0,
        storage: storage.clone(),
        llm,
        mcp: Arc::new(McpGateway::new(cfg.mcp.clone(), HashMap::new())),
        tasks: Arc::new(TaskGateway::new(
            cfg.tasks.clone(),
            cfg.llm.clone(),
            HashMap::new(),
            storage.clone(),
            metrics,
        )),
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
    let app = add_ui_routes(add_llm_routes(Router::new(), &cfg), &cfg)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            master_access_token_guard,
        ))
        .with_state(state);
    (app, storage)
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", AUTH);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let resp = app
        .clone()
        .oneshot(
            req.body(
                body.map(|b| Body::from(b.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn chat(app: &Router, model: &str) -> StatusCode {
    call(
        app,
        Method::POST,
        "/v1/chat/completions",
        Some(json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await
    .0
}

fn combo_row<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["combos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["combo"] == id)
        .unwrap()
}

#[tokio::test]
async fn fallback_success_and_exhausted_failure_each_count_once() {
    let (app, storage) = build_app().await;

    // Success after one fallback (429 → 200), sent through an alias.
    assert_eq!(chat(&app, "rescued-alias").await, StatusCode::OK);
    // Every target fails: the user sees an error.
    assert!(!chat(&app, "doomed").await.is_success());

    // The router really made two provider attempts per request.
    let logs = storage.query_usage_logs(&Default::default()).unwrap();
    assert_eq!(logs.total, 2);
    for row in &logs.rows {
        let attempts = storage.query_provider_attempts(&row.request_id).unwrap();
        assert_eq!(
            attempts.len(),
            2,
            "{} should have 2 attempts",
            row.requested_model
        );
    }

    // Default thresholds need 20 samples → no verdict yet.
    let (status, report) = call(&app, Method::GET, "/_gateway/api/llm/slo?hours=1", None).await;
    assert_eq!(status, StatusCode::OK);
    let rescued = combo_row(&report, "rescued");
    assert_eq!(rescued["samples"], 1);
    assert_eq!(rescued["successes"], 1);
    assert_eq!(rescued["failures"], 0);
    assert_eq!(rescued["fallback_successes"], 1);
    assert_eq!(rescued["success_rate_pct"], 100.0);
    assert_eq!(rescued["status"], "insufficient_data");
    let doomed = combo_row(&report, "doomed");
    assert_eq!(doomed["samples"], 1);
    assert_eq!(doomed["failures"], 1);
    assert_eq!(doomed["success_rate_pct"], 0.0);
    assert_eq!(combo_row(&report, "idle")["samples"], 0);
    assert!(report["method"]["p95"]
        .as_str()
        .unwrap()
        .contains("ceil(0.95"));

    // Save a default threshold that needs only one sample, plus a stricter override for "rescued".
    let (status, _) = call(
        &app,
        Method::PUT,
        "/_gateway/api/llm/slo/thresholds/*",
        Some(json!({"success_target_pct": 95.0, "p95_target_ms": null, "min_samples": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, saved) = call(
        &app,
        Method::PUT,
        "/_gateway/api/llm/slo/thresholds/rescued",
        Some(json!({"success_target_pct": 99.0, "p95_target_ms": 60000, "min_samples": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["combo"], "rescued");
    let (status, _) = call(
        &app,
        Method::PUT,
        "/_gateway/api/llm/slo/thresholds/rescued",
        Some(json!({"success_target_pct": 120.0, "min_samples": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A fresh read (as after a page reload) applies the saved thresholds.
    let (_, thresholds) = call(&app, Method::GET, "/_gateway/api/llm/slo/thresholds", None).await;
    assert_eq!(thresholds["default"]["min_samples"], 1);
    assert_eq!(thresholds["combos"][0]["combo"], "rescued");
    let (_, report) = call(&app, Method::GET, "/_gateway/api/llm/slo?hours=1", None).await;
    let rescued = combo_row(&report, "rescued");
    assert_eq!(rescued["status"], "ok");
    assert_eq!(rescued["threshold"]["source"], "combo");
    assert_eq!(rescued["threshold"]["success_target_pct"], 99.0);
    let doomed = combo_row(&report, "doomed");
    assert_eq!(doomed["status"], "breach");
    assert_eq!(doomed["breaches"], json!(["success_rate"]));
    assert_eq!(doomed["threshold"]["source"], "default");
    assert_eq!(combo_row(&report, "idle")["status"], "insufficient_data");

    // Combo filter and an empty earlier window.
    let (_, only) = call(
        &app,
        Method::GET,
        "/_gateway/api/llm/slo?hours=1&combo=doomed",
        None,
    )
    .await;
    assert_eq!(only["combos"].as_array().unwrap().len(), 1);
    let (status, _) = call(&app, Method::GET, "/_gateway/api/llm/slo?combo=nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, old) = call(
        &app,
        Method::GET,
        "/_gateway/api/llm/slo?from=2020-01-01&to=2020-01-02",
        None,
    )
    .await;
    assert_eq!(combo_row(&old, "rescued")["samples"], 0);
    let (status, _) = call(
        &app,
        Method::GET,
        "/_gateway/api/llm/slo?from=2020-01-02&to=2020-01-01",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Without a token the report is not served.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/llm/slo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Removing the override falls back to the default.
    let (status, _) = call(
        &app,
        Method::DELETE,
        "/_gateway/api/llm/slo/thresholds/rescued",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, report) = call(&app, Method::GET, "/_gateway/api/llm/slo?hours=1", None).await;
    assert_eq!(
        combo_row(&report, "rescued")["threshold"]["source"],
        "default"
    );
}
