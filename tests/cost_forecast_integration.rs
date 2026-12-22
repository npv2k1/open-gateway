use axum::{body::Body, extract::Request, http::StatusCode, Router};
use chrono::{Datelike, Duration, Utc};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    config::GatewayConfig,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
    llm::{
        types::{PromptCacheAccounting, PromptCacheUsage},
        LlmRouter,
    },
    mcp::McpGateway,
    metrics::GatewayMetrics,
    oauth::OAuthManager,
    proxy::ProxyService,
    server::build_inner_router,
    storage::{NewUsageLog, Storage},
    tasks::TaskGateway,
    AppState,
};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;
use tower::ServiceExt;

fn build_app_with_storage(toml: &str, storage: Arc<Storage>) -> Router {
    let cfg = GatewayConfig::parse(toml).expect("forecast test TOML parses");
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
        .with_cipher_key([0x33u8; 32]);

    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(ProxyService::new(
        vec![],
        metrics.clone(),
        std::time::Duration::from_secs(10),
    ));
    let alerts = open_gateway::alerts::AlertManager::new(&cfg, storage.clone());
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "forecast-test.toml".into(),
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
async fn forecast_endpoint_aggregates_mtd_movers_cache_savings_and_budgets() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("forecast.db");
    let storage = Arc::new(Storage::open(db_path.to_str().unwrap()).unwrap());

    let today = Utc::now().date_naive();
    let month_str = format!("{:04}-{:02}", today.year(), today.month());

    // Seed usage across the last 8 calendar days ending today (handles start-of-month across month boundary too).
    let mut expected_mtd = 0.0;
    let mut expected_requests = 1;
    for (offset, cost) in [(7i64, 1.50f64), (6, 2.00), (4, 2.50), (2, 3.00), (0, 4.00)] {
        let day = today - Duration::days(offset);
        if day.month() == today.month() && day.year() == today.year() {
            expected_mtd += cost;
            expected_requests += 1;
        }
        let req_id = format!("req_fc_{}", offset);
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: req_id.clone(),
                gateway: "llm".into(),
                virtual_key_id: Some("vk_team_a".into()),
                virtual_key_name: Some("team-a".into()),
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "oa".into(),
                resolved_model: "gpt-4o".into(),
                upstream_key_label: Some("k1".into()),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                cost_usd: cost,
                latency_ms: 120.0,
                ttft_ms: None,
                error_message: None,
                grounded: false,
                prompt_cache: Some(PromptCacheAccounting {
                    usage: PromptCacheUsage {
                        uncached_input_tokens: 50,
                        cache_read_input_tokens: 50,
                        cache_write_input_tokens: 0,
                        cache_write_long_input_tokens: None,
                    },
                    upstream_cost_estimate_usd: Some(cost),
                    cache_savings_estimate_usd: Some(0.40),
                }),
            })
            .unwrap();
        // Rewrite timestamp to exact UTC day
        let conn = Connection::open(&db_path).unwrap();
        let ts = format!("{}T12:00:00+00:00", day.format("%Y-%m-%d"));
        conn.execute(
            "UPDATE llm_usage_logs SET timestamp = ?1 WHERE request_id = ?2",
            rusqlite::params![ts, req_id],
        )
        .unwrap();
    }

    let conn = Connection::open(&db_path).unwrap();
    let ts = format!("{today}T12:00:00+00:00");
    conn.execute(
        "INSERT INTO llm_usage_logs (
            request_id, gateway, timestamp, virtual_key_id, virtual_key_name,
            ingress_format, requested_model, resolved_provider, resolved_model,
            status_code, cost_usd, latency_ms, saved_cost_usd
         ) VALUES
            ('req_fc_cache', 'llm', ?1, 'vk_team_a', 'team-a',
             'openai', 'smart', 'cache', 'gpt-4o', 200, 0.0, 1.0, 1.25),
            ('req_arena_fc_judge', 'arena-gateway', ?1, 'vk_arena', 'arena-only',
             'openai', 'arena-only', 'arena-provider', 'gpt-4o', 200, 999.0, 100.0, NULL)",
        [&ts],
    )
    .unwrap();

    let toml = r#"
[master_access_token]
enabled = true
tokens = ["Bearer fc-master"]

[ui]
enabled = true

[budget]
monthly_usd = 10.0
warn_pct = 80

[[budget.scopes]]
kind = "virtual_key"
id = "team-a"
monthly_usd = 8.0

[[budget.scopes]]
kind = "combo"
id = "smart"
monthly_usd = 100.0
"#;
    let app = build_app_with_storage(toml, storage);

    // Unauthorized without master token
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/forecast")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Invalid month rejected cleanly with 400
    let bad_month = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_gateway/api/forecast?month=not-a-month")
                .header("authorization", "Bearer fc-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_month.status(), StatusCode::BAD_REQUEST);

    // Valid forecast query
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/_gateway/api/forecast?month={}", month_str))
                .header("authorization", "Bearer fc-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();

    assert_eq!(json["month"], month_str);
    assert_eq!(json["timezone"], "UTC");

    let mtd = json["totals"]["mtd_usd"].as_f64().unwrap();
    let proj = json["totals"]["projected_usd"].as_f64().unwrap();
    let low = json["totals"]["band_low_usd"].as_f64().unwrap();
    let high = json["totals"]["band_high_usd"].as_f64().unwrap();
    assert_eq!(mtd, expected_mtd, "Arena costs must not enter the forecast");
    assert_eq!(json["totals"]["requests_mtd"], expected_requests);
    let savings = json["totals"]["saved_cost_mtd_usd"].as_f64().unwrap();
    assert!((savings - (1.25 + 0.40 * f64::from(expected_requests - 1))).abs() < 1e-6);
    assert!(proj >= mtd);
    assert!(low >= mtd && low <= proj && proj <= high);

    let days_in_mo = json["totals"]["days_in_month"].as_u64().unwrap() as usize;
    assert_eq!(json["series"].as_array().unwrap().len(), days_in_mo);

    // Breakdown dimensions populated
    assert_eq!(json["breakdowns"]["combos"][0]["id"], "smart");
    assert_eq!(json["breakdowns"]["gateways"][0]["id"], "llm");
    assert_eq!(json["breakdowns"]["providers"][0]["id"], "oa");
    assert_eq!(json["breakdowns"]["virtual_keys"][0]["label"], "team-a");
    assert!(
        json["breakdowns"]["combos"][0]["last_7d_usd"]
            .as_f64()
            .unwrap()
            >= 9.0
    );

    for (dimension, omitted) in [
        ("gateways", "arena-gateway"),
        ("combos", "arena-only"),
        ("providers", "arena-provider"),
        ("virtual_keys", "vk_arena"),
    ] {
        assert!(json["breakdowns"][dimension]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != omitted));
    }
    let providers = json["breakdowns"]["providers"].as_array().unwrap();
    let cache = providers.iter().find(|row| row["id"] == "cache").unwrap();
    assert_eq!(cache["saved_cost_usd"], 1.25);
    assert_eq!(cache["requests"], 1);

    // Global & scoped budgets present
    assert!(json["budgets"]["global"].is_object());
    assert_eq!(json["budgets"]["scopes"].as_array().unwrap().len(), 2);
}
