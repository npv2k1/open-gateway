use axum::{
    body::Body,
    extract::{Path, Request},
    http::{HeaderMap, Method, StatusCode},
    routing::post,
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
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex};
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
        config_path: "clef-test.toml".into(),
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
async fn cloudflare_clef_success_images_failover_and_multi_account() {
    let seen_cf_calls: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let rate_limit_acct_a = Arc::new(AtomicBool::new(false));
    let rate_limit_all_cf = Arc::new(AtomicBool::new(false));

    let cf_mock_url = spawn_mock_upstream(Router::new().route(
        "/accounts/:account_id/ai/run/@cf/cloudflare/:model",
        post({
            let seen_cf_calls = seen_cf_calls.clone();
            let rate_limit_acct_a = rate_limit_acct_a.clone();
            let rate_limit_all_cf = rate_limit_all_cf.clone();
            move |Path((account_id, model)): Path<(String, String)>,
                  headers: HeaderMap,
                  Json(body): Json<Value>| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                seen_cf_calls
                    .lock()
                    .await
                    .push((account_id.clone(), auth.clone(), body.clone()));

                if rate_limit_all_cf.load(Ordering::SeqCst)
                    || (rate_limit_acct_a.load(Ordering::SeqCst) && account_id == "acct_alpha_1111")
                {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({
                            "success": false,
                            "errors": [{ "code": 429, "message": "Rate limited" }],
                            "messages": []
                        })),
                    );
                }

                (
                    StatusCode::OK,
                    Json(json!({
                        "result": {
                            "model": model,
                            "answers": {
                                "route": {
                                    "type": "choice",
                                    "choice": "billing",
                                    "probabilities": { "billing": 0.92, "tech": 0.08 },
                                    "confidence": 0.92
                                },
                                "urgent": { "type": "noul", "noul": 0.85, "confidence": 0.85 }
                            },
                            "usage": { "input_tokens": 55, "output_tokens": 0 }
                        },
                        "success": true,
                        "errors": [],
                        "messages": []
                    })),
                )
            }
        }),
    ))
    .await;

    let gem_mock_url = spawn_mock_upstream(Router::new().route(
        "/v1beta/decisions",
        post(|Json(body): Json<Value>| async move {
            assert!(body["questions"]["urgent"].get("criteria").is_none());
            Json(json!({
                "answers": {
                    "route": { "type": "choice", "choice": "tech", "probabilities": { "billing": 0.1, "tech": 0.9 }, "confidence": 0.9 },
                    "urgent": { "type": "noul", "noul": 0.25, "confidence": 0.75 }
                },
                "usage": { "total_input_tokens": 30, "total_output_tokens": 0, "total_tokens": 30 }
            }))
        }),
    ))
    .await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer clef-master"]

[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true
enabled = true

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
base_url = "{cf_mock_url}"
account_id = "acct_default_9999"
key_strategy = "round_robin"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-alpha"
key = "tok-alpha"
account_id = "acct_alpha_1111"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-beta"
key = "tok-beta"
account_id = "acct_beta_2222"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-fallback-acct"
key = "tok-gamma"

[gateways.decision.providers.gem-dec]
format = "gemini_decision"
base_url = "{gem_mock_url}"
api_key = "gem-key"

[[gateways.decision.combos]]
id = "clef-fast"
strategy = "priority"
cooldown_seconds = 60
max_retries = 1

[[gateways.decision.combos.targets]]
provider = "cloudflare"
model = "@cf/cloudflare/clef-flash"
priority = 1
input_cost_per_million = 0.038

[[gateways.decision.combos.targets]]
provider = "gem-dec"
model = "gemini-decision-1"
priority = 2
input_cost_per_million = 0.10
"#
    );

    let app = build_app_from_toml(&toml);

    let make_req = |extra_images: Option<Value>, extra_score_levels: Option<Vec<String>>| {
        let mut questions = json!({
            "route": {
                "type": "choice",
                "instructions": "Which team?",
                "criteria": { "billing": "Payments", "tech": "Technical" }
            },
            "urgent": {
                "type": "noul",
                "instructions": "Needs immediate attention?",
                "criteria": { "true": "yes", "false": "no" }
            }
        });
        if let Some(levels) = extra_score_levels {
            questions["risk"] = json!({
                "type": "score",
                "instructions": "Rate risk",
                "criteria": levels
            });
        }
        let mut payload = json!({
            "model": "clef-fast",
            "input": "Customer was double charged and sent a photo.",
            "metadata": { "should_strip": true },
            "questions": questions
        });
        if let Some(imgs) = extra_images {
            payload["images"] = imgs;
        }
        Request::builder()
            .method(Method::POST)
            .uri("/decision/v1/decisions")
            .header("authorization", "Bearer clef-master")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap()
    };

    // 1. Round-robin across 3 keys/accounts (alpha, beta, default fallback acct) + images forwarded + metadata stripped
    for expected_acct in ["acct_alpha_1111", "acct_beta_2222", "acct_default_9999"] {
        let imgs = if expected_acct == "acct_alpha_1111" {
            Some(json!(["data:image/png;base64,iVBORw0KGgo="]))
        } else {
            None
        };
        let res = app.clone().oneshot(make_req(imgs, None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["provider"], "cloudflare");
        assert_eq!(body["answers"]["route"]["choice"], "billing");
        assert_eq!(body["usage"]["input_tokens"], 55);
        assert_eq!(body["usage"]["output_tokens"], 0);

        let calls = seen_cf_calls.lock().await;
        let last = calls.last().unwrap();
        assert_eq!(last.0, expected_acct);
        assert_eq!(last.2["model"], "clef-flash");
        assert!(last.2.get("metadata").is_none());
        if expected_acct == "acct_alpha_1111" {
            assert_eq!(
                last.2["images"],
                json!(["data:image/png;base64,iVBORw0KGgo="])
            );
        }
    }

    // 2. Account A returns 429 -> fails over to Account B in same provider & puts Account A on cooldown
    rate_limit_acct_a.store(true, Ordering::SeqCst);
    seen_cf_calls.lock().await.clear();
    let res = app.clone().oneshot(make_req(None, None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["provider"], "cloudflare");
    {
        let calls = seen_cf_calls.lock().await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "acct_alpha_1111");
        assert_eq!(calls[1].0, "acct_beta_2222");
    }

    // Subsequent requests skip cooled-down Account A completely
    seen_cf_calls.lock().await.clear();
    for _ in 0..3 {
        let r = app.clone().oneshot(make_req(None, None)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
    {
        let calls = seen_cf_calls.lock().await;
        assert!(!calls.iter().any(|(acct, _, _)| acct == "acct_alpha_1111"));
    }

    // 3. Score >10 levels fails Clef target limit check and fails over cleanly to Gemini Decision
    let eleven_levels: Vec<String> = (1..=11).map(|i| format!("l{i}")).collect();
    let res_11 = app
        .clone()
        .oneshot(make_req(None, Some(eleven_levels)))
        .await
        .unwrap();
    assert_eq!(res_11.status(), StatusCode::OK);
    let body_11: Value =
        serde_json::from_slice(&res_11.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body_11["provider"], "gem-dec");

    // 4. All Cloudflare keys/accounts 429 -> fails over to Gemini Decision
    rate_limit_all_cf.store(true, Ordering::SeqCst);
    let res_fo = app.clone().oneshot(make_req(None, None)).await.unwrap();
    assert_eq!(res_fo.status(), StatusCode::OK);
    let body_fo: Value =
        serde_json::from_slice(&res_fo.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body_fo["provider"], "gem-dec");
    assert_eq!(body_fo["answers"]["route"]["choice"], "tech");
}

#[test]
fn cloudflare_clef_account_id_validation_and_toml_roundtrip() {
    // Missing account_id on both key and provider must fail validation
    let missing_acct = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-missing"
key = "tok-1"
"#;
    let err = GatewayConfig::parse(missing_acct).unwrap_err().to_string();
    assert!(err.contains("cloudflare"));
    assert!(err.contains("cf-missing"));

    // Key without account_id uses provider.account_id and TOML round-trip does not add account_id to key
    let with_provider_acct = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
account_id = "acct_provider_only"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-defaulted"
key = "tok-1"
"#;
    let cfg =
        GatewayConfig::parse(with_provider_acct).expect("should validate with provider.account_id");
    let serialized = toml::to_string_pretty(&cfg).unwrap();
    // Provider has account_id once, key block must NOT have account_id emitted
    assert_eq!(serialized.matches("account_id =").count(), 1);

    // base_url containing /accounts/<id> with NO per-key account_id stays valid (single-account mode)
    let single_acct_url = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
base_url = "https://api.cloudflare.com/client/v4/accounts/acct_url_only"
api_key = "tok-1"
"#;
    assert!(GatewayConfig::parse(single_acct_url).is_ok());

    // base_url containing /accounts/<id> while inline key specifies account_id must fail validation
    let conflict_inline = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
base_url = "https://api.cloudflare.com/client/v4/accounts/acct_url_only"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-a"
key = "tok-a"
account_id = "acct_key_a"
"#;
    let err_inline = GatewayConfig::parse(conflict_inline)
        .unwrap_err()
        .to_string();
    assert!(err_inline.contains("/accounts/"));
    assert!(err_inline.contains("multi-account"));

    // base_url containing /accounts/<id> while pool key specifies account_id must fail validation
    let conflict_pool = r#"
[api_key_pools.cf_pool]
[[api_key_pools.cf_pool.keys]]
label = "pool-a"
key = "tok-a"
account_id = "acct_pool_a"

[gateways.decision]
kind = "decision"
path = "/decision/v1"

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
base_url = "https://api.cloudflare.com/client/v4/accounts/acct_url_only"
api_key_pool = "cf_pool"
"#;
    let err_pool = GatewayConfig::parse(conflict_pool).unwrap_err().to_string();
    assert!(err_pool.contains("/accounts/"));
}

#[tokio::test]
async fn cloudflare_clef_non_retryable_success_false_does_not_retry_or_cooldown() {
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let return_validation_err = Arc::new(AtomicBool::new(true));

    let cf_mock_url = spawn_mock_upstream(Router::new().route(
        "/accounts/:account_id/ai/run/@cf/cloudflare/:model",
        post({
            let calls = calls.clone();
            let return_validation_err = return_validation_err.clone();
            move |Path((account_id, model)): Path<(String, String)>, Json(_body): Json<Value>| async move {
                calls.lock().await.push(account_id);
                if return_validation_err.load(Ordering::SeqCst) {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "result": null,
                            "success": false,
                            "errors": [{ "code": 5006, "message": "Invalid schema in request" }],
                            "messages": []
                        })),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "result": {
                            "model": model,
                            "answers": {
                                "route": {
                                    "type": "choice",
                                    "choice": "billing",
                                    "probabilities": { "billing": 0.9, "tech": 0.1 },
                                    "confidence": 0.9
                                }
                            },
                            "usage": { "input_tokens": 10, "output_tokens": 0 }
                        },
                        "success": true,
                        "errors": [],
                        "messages": []
                    })),
                )
            }
        }),
    ))
    .await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer clef-master"]

[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true

[gateways.decision.providers.cloudflare]
format = "cloudflare_clef"
base_url = "{cf_mock_url}"
key_strategy = "round_robin"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-1"
key = "tok-1"
account_id = "acct_1"

[[gateways.decision.providers.cloudflare.api_keys]]
label = "cf-2"
key = "tok-2"
account_id = "acct_2"

[[gateways.decision.combos]]
id = "clef-fast"
strategy = "priority"
cooldown_seconds = 60

[[gateways.decision.combos.targets]]
provider = "cloudflare"
model = "clef"
priority = 1
"#
    );

    let app = build_app_from_toml(&toml);
    let make_req = || {
        Request::builder()
            .method(Method::POST)
            .uri("/decision/v1/decisions")
            .header("authorization", "Bearer clef-master")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "model": "clef-fast",
                    "input": "hello",
                    "questions": {
                        "route": {
                            "type": "choice",
                            "instructions": "Which team?",
                            "criteria": { "billing": "Payments", "tech": "Technical" }
                        }
                    }
                })
                .to_string(),
            ))
            .unwrap()
    };

    // Validation error from acct_1 returns 400 immediately without failing over to acct_2
    let resp = app.clone().oneshot(make_req()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body_txt = String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(body_txt.contains("Invalid schema in request"));
    assert_eq!(*calls.lock().await, vec!["acct_1".to_string()]);

    // Because acct_1 was NOT cooled down, subsequent round-robin turns still visit acct_1
    return_validation_err.store(false, Ordering::SeqCst);
    calls.lock().await.clear();
    for _ in 0..2 {
        let ok_resp = app.clone().oneshot(make_req()).await.unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
    }
    let seen = calls.lock().await.clone();
    assert!(seen.contains(&"acct_1".to_string()));
    assert!(seen.contains(&"acct_2".to_string()));
}
