use axum::{
    body::Body,
    extract::{Query, Request},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector, gateways::GatewayRegistry, health::HealthChecker,
    live_logs::LiveLogHub, llm::LlmRouter, mcp::McpGateway, metrics::GatewayMetrics,
    proxy::ProxyService, server::build_inner_router, storage::Storage, tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn bind_loopback_range() -> (TcpListener, String) {
    for port in 18820..=18899 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            let addr = listener.local_addr().unwrap();
            return (listener, format!("http://{}", addr));
        }
    }
    panic!("No free loopback port in 18820..=18899");
}

fn build_app(toml_str: &str) -> Router {
    let cfg = GatewayConfig::parse(toml_str).unwrap();
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let hub = Arc::new(LiveLogHub::new());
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
        config_path: "provider-presets-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp,
        tasks,
        gateways,
        live_logs: hub,
        capture,
        oauth,
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
    };
    build_inner_router(state, &cfg)
}

/// (path, api-version query, api-key header, authorization header)
type SeenCall = (String, Option<String>, Option<String>, Option<String>);

#[tokio::test]
async fn catalog_env_endpoint_and_azure_api_key_and_test_fallback() {
    let seen_calls: Arc<Mutex<Vec<SeenCall>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_calls.clone();

    let (up_listener, up_url) = bind_loopback_range().await;
    let mock_upstream = Router::new()
        .route(
            "/openai/deployments/dep-gpt4/chat/completions",
            post({
                let seen = seen_clone.clone();
                move |headers: HeaderMap, Query(qp): Query<HashMap<String, String>>| async move {
                    let api_key = headers
                        .get("api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    seen.lock().unwrap().push((
                        "/openai/deployments/dep-gpt4/chat/completions".to_string(),
                        qp.get("api-version").cloned(),
                        api_key,
                        auth,
                    ));
                    Json(json!({
                        "id": "chatcmpl_az_1",
                        "object": "chat.completion",
                        "created": 1700000000,
                        "model": "gpt-4.1",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "azure ok"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 2, "completion_tokens": 2, "total_tokens": 4}
                    }))
                }
            }),
        )
        .route(
            "/no-models/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "chatcmpl_fallback_1",
                    "object": "chat.completion",
                    "created": 1700000000,
                    "model": "sonar",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                }))
            }),
        )
        .route(
            "/no-models/models",
            get(|| async { (StatusCode::NOT_FOUND, "not found") }),
        );

    tokio::spawn(async move {
        axum::serve(up_listener, mock_upstream).await.unwrap();
    });

    // Set a known catalog env var briefly and confirm /api/llm/catalog/env never returns its secret value.
    const TEST_ENV_KEY: &str = "PERPLEXITY_API_KEY";
    const TEST_ENV_SECRET: &str = "pplx-do-not-expose-this-value-9999";
    let prev_env = std::env::var(TEST_ENV_KEY).ok();
    std::env::set_var(TEST_ENV_KEY, TEST_ENV_SECRET);

    let toml_cfg = format!(
        r#"
[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = true
tokens = ["Bearer master-presets"]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true
enabled = true

[gateways.llm.providers.azure-openai]
format = "openai"
base_url = "{up_url}/openai/deployments/dep-gpt4?api-version=2025-04-01-preview"
api_key = "az-secret-key"
auth_header = "api-key"
auth_prefix = ""
enabled = true

[[gateways.llm.combos]]
id = "smart"
targets = [{{ provider = "azure-openai", model = "gpt-4.1", priority = 1 }}]
"#
    );

    let app = build_app(&toml_cfg);

    // 1. /api/llm/catalog includes refreshed and newly added presets with url_fields/auth_header
    let cat_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/catalog")
                .header("authorization", "Bearer master-presets")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cat_res.status(), StatusCode::OK);
    let cat_json: Vec<Value> =
        serde_json::from_slice(&cat_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let azure = cat_json
        .iter()
        .find(|p| p["id"] == "azure-openai")
        .expect("azure-openai preset");
    assert_eq!(azure["auth_header"], "api-key");
    assert_eq!(azure["url_fields"].as_array().unwrap().len(), 3);
    assert!(cat_json.iter().any(|p| p["id"] == "aws-bedrock"));
    assert!(cat_json.iter().any(|p| p["id"] == "vertex-ai"));
    assert!(cat_json.iter().any(|p| p["id"] == "perplexity"));

    // 2. /api/llm/catalog/env returns names only, never values
    let env_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/llm/catalog/env")
                .header("authorization", "Bearer master-presets")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(env_res.status(), StatusCode::OK);
    let env_bytes = env_res.into_body().collect().await.unwrap().to_bytes();
    let env_text = String::from_utf8_lossy(&env_bytes);
    if let Some(prev) = prev_env {
        std::env::set_var(TEST_ENV_KEY, prev);
    } else {
        std::env::remove_var(TEST_ENV_KEY);
    }
    assert!(
        !env_text.contains(TEST_ENV_SECRET),
        "env detection endpoint leaked a secret value"
    );
    let env_json: Value = serde_json::from_slice(&env_bytes).unwrap();
    assert!(env_json["present_env_vars"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == TEST_ENV_KEY));
    assert!(env_json["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "perplexity"));

    // 3. Azure OpenAI request forwards `api-key` header (not Bearer) and preserves `?api-version=`
    let chat_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("authorization", "Bearer master-presets")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "smart",
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_res.status(), StatusCode::OK);
    {
        let calls = seen_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/openai/deployments/dep-gpt4/chat/completions");
        assert_eq!(calls[0].1.as_deref(), Some("2025-04-01-preview"));
        assert_eq!(calls[0].2.as_deref(), Some("az-secret-key"));
        assert_eq!(calls[0].3, None);
    }

    // 4. Draft provider test falls back to tiny chat when /models returns 404 and test_model is given
    let test_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/gateways/llm/providers/test")
                .header("authorization", "Bearer master-presets")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "provider": "perplexity",
                        "test_model": "sonar",
                        "provider_config": {
                            "format": "openai",
                            "base_url": format!("{up_url}/no-models"),
                            "api_key": "pplx-test",
                            "enabled": true
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(test_res.status(), StatusCode::OK);
    let test_body: Value =
        serde_json::from_slice(&test_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(test_body["ok"], true);
}
