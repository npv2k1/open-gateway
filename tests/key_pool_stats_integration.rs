//! Key pool statistics and per-key log drill-down for requests that fail on every pool key.

use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::IntoResponse,
    routing::post,
    Router,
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
    storage::{Storage, UsageLogFilter},
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::json;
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

fn build_app(toml: &str) -> (Router, Arc<Storage>) {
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
        config_path: "key-pool-stats-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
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
    (build_inner_router(state, &cfg), storage)
}

#[tokio::test]
async fn decision_failing_on_every_pool_key_is_logged_and_counted_per_key() {
    let mock = Router::new().route(
        "/v1beta/models/gemini-2.5-flash:generateContent",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":{"message":"quota"}}"#,
            )
                .into_response()
        }),
    );
    let base = spawn_mock_upstream(mock).await;
    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer kp-master"]

[api_key_pools.free]
keys = [{{ key = "k-one" }}, {{ key = "k-two" }}]

[gateways.decision]
kind = "decision"

[gateways.decision.providers.gem]
format = "gemini"
base_url = "{base}"
api_key_pool = "free"

[[gateways.decision.combos]]
id = "dec"
targets = [{{ provider = "gem", model = "gemini-2.5-flash", priority = 1 }}]
"#
    );
    let (app, storage) = build_app(&toml);

    let res = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/decision/v1/decisions")
                .header("authorization", "Bearer kp-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "dec",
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
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);

    // Both pool keys were tried and both returned 429.
    let stats = storage.get_key_pool_stats(24).unwrap();
    let per_key: Vec<_> = stats
        .keys
        .iter()
        .map(|k| (k.key_label.as_str(), k.requests, k.errors, k.rate_limited))
        .collect();
    assert_eq!(
        per_key,
        [("pool:free/1", 1, 1, 1), ("pool:free/2", 1, 1, 1)]
    );

    // The failed request is in the usage logs, so each key's error drill-down finds it.
    for label in ["pool:free/1", "pool:free/2"] {
        let page = storage
            .query_usage_logs(&UsageLogFilter {
                upstream_key: Some(label.into()),
                upstream_key_failed: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.total, 1, "{label}");
        assert_eq!(page.rows[0].status_code, 429);
        assert!(page.rows[0].error_message.is_some());
    }
}
