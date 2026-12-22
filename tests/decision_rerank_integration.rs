use axum::{
    body::Body,
    extract::{Path, Request},
    http::{Method, StatusCode},
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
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
        config_path: "decision-rerank-test.toml".into(),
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

#[test]
fn decision_rerank_config_validation_rejects_missing_or_invalid_targets() {
    // Missing decision gateway
    let no_dec_gw = r#"
[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"

[gateways.rerank.providers.dec]
format = "decision"

[[gateways.rerank.combos]]
id = "dec-rerank"
strategy = "priority"
[[gateways.rerank.combos.targets]]
provider = "dec"
model = "clef-fast"
priority = 1
"#;
    assert!(GatewayConfig::parse(no_dec_gw).is_err());

    // Wrong gateway kind referenced by decision_gateway
    let wrong_kind = r#"
[gateways.llm]
kind = "llm"
path = "/llm/v1"

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"

[gateways.rerank.providers.dec]
format = "decision"
decision_gateway = "llm"
"#;
    assert!(GatewayConfig::parse(wrong_kind).is_err());

    // Target model missing from decision gateway combos
    let missing_combo = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true

[gateways.decision.providers.cf]
format = "cloudflare_clef"
account_id = "acct_1"
api_key = "tok"

[[gateways.decision.combos]]
id = "clef-fast"
strategy = "priority"
[[gateways.decision.combos.targets]]
provider = "cf"
model = "clef-flash"
priority = 1

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"

[gateways.rerank.providers.dec]
format = "decision"
decision_gateway = "decision"

[[gateways.rerank.combos]]
id = "dec-rerank"
strategy = "priority"
[[gateways.rerank.combos.targets]]
provider = "dec"
model = "does-not-exist"
priority = 1
"#;
    assert!(GatewayConfig::parse(missing_combo).is_err());
}

fn score_doc_by_text(text: &str) -> f64 {
    if text.contains("exact_match") {
        0.95
    } else if text.contains("very_close") {
        0.82
    } else if text.contains("partial") {
        0.61
    } else if text.contains("weak") {
        0.24
    } else {
        0.05
    }
}

#[tokio::test]
async fn decision_rerank_per_document_batch_fallback_and_single_vk_spend() {
    let cf_calls = Arc::new(AtomicUsize::new(0));
    let fail_cf = Arc::new(AtomicBool::new(false));
    let jina_calls = Arc::new(AtomicUsize::new(0));

    let cf_mock_url = spawn_mock_upstream(Router::new().route(
        "/accounts/:account_id/ai/run/@cf/cloudflare/:model",
        post({
            let cf_calls = cf_calls.clone();
            let fail_cf = fail_cf.clone();
            move |Path((_acct, model)): Path<(String, String)>, Json(body): Json<Value>| async move {
                cf_calls.fetch_add(1, Ordering::SeqCst);
                if fail_cf.load(Ordering::SeqCst) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "success": false,
                            "errors": [{ "code": 500, "message": "Clef upstream down" }],
                            "messages": []
                        })),
                    );
                }

                // Mirrors the real upstream: `state` is plain text and graded
                // probabilities are keyed by level index ("0".."n-1").
                let state = body["state"].as_str().unwrap_or("").to_string();
                let mut answers = serde_json::Map::new();
                let questions = body["questions"].as_object().cloned().unwrap_or_default();
                if questions.contains_key("relevant") {
                    let doc = state.split("Document:\n").nth(1).unwrap_or("");
                    let s = score_doc_by_text(doc);
                    answers.insert(
                        "relevant".to_string(),
                        json!({ "type": "noul", "noul": s, "confidence": s }),
                    );
                } else {
                    for k in questions.keys() {
                        let marker = format!("[{}]\n", k);
                        let doc = state
                            .split(&marker)
                            .nth(1)
                            .and_then(|rest| rest.split("\n[d").next())
                            .unwrap_or("");
                        let s = score_doc_by_text(doc);
                        let probs = json!({ "0": 1.0 - s, "1": 0.0, "2": 0.0, "3": s });
                        answers.insert(
                            k.clone(),
                            json!({ "type": "score", "score": 3.0 * s, "probabilities": probs }),
                        );
                    }
                }

                (
                    StatusCode::OK,
                    Json(json!({
                        "result": {
                            "model": model,
                            "answers": answers,
                            "usage": { "input_tokens": 100, "output_tokens": 0 }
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

    let jina_mock_url = spawn_mock_upstream(Router::new().route(
        "/rerank",
        post({
            let jina_calls = jina_calls.clone();
            move |Json(body): Json<Value>| async move {
                jina_calls.fetch_add(1, Ordering::SeqCst);
                let docs_len = body["documents"].as_array().map(Vec::len).unwrap_or(0);
                let results: Vec<Value> = (0..docs_len)
                    .map(|i| json!({ "index": i, "relevance_score": 0.5 }))
                    .collect();
                Json(json!({ "results": results, "usage": { "total_tokens": 50 } }))
            }
        }),
    ))
    .await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer rerank-master"]

[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true

[gateways.decision.providers.cf]
format = "cloudflare_clef"
base_url = "{cf_mock_url}"
account_id = "acct_mock"
api_key = "cf-secret"

[[gateways.decision.combos]]
id = "clef-fast"
strategy = "priority"
cooldown_seconds = 1
max_retries = 0
[[gateways.decision.combos.targets]]
provider = "cf"
model = "clef-flash"
priority = 1
input_cost_per_million = 10.0
output_cost_per_million = 0.0

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
default = true

[gateways.rerank.providers.decision]
format = "decision"
decision_gateway = "decision"

[gateways.rerank.providers.decision.decision_rerank]
mode = "binary"
isolation = "per_document"
concurrency = 4

[gateways.rerank.providers.decision_batch]
format = "decision"
decision_gateway = "decision"

[gateways.rerank.providers.decision_batch.decision_rerank]
mode = "graded"
isolation = "batch"
batch_max_questions = 2
concurrency = 2

[gateways.rerank.providers.jina]
format = "jina_rerank"
base_url = "{jina_mock_url}"
api_key = "jina-secret"

[[gateways.rerank.combos]]
id = "dec-rerank"
strategy = "priority"
cooldown_seconds = 1
max_retries = 1
[[gateways.rerank.combos.targets]]
provider = "decision"
model = "clef-fast"
priority = 1
[[gateways.rerank.combos.targets]]
provider = "jina"
model = "jina-reranker-v3"
priority = 2

[[gateways.rerank.combos]]
id = "dec-batch-graded"
strategy = "priority"
[[gateways.rerank.combos.targets]]
provider = "decision_batch"
model = "clef-fast"
priority = 1
"#
    );

    let (app, storage) = build_app_from_toml(&toml);
    let vk = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "vk-rerank".into(),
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

    let docs = json!([
        "unrelated fluff",
        "partial note",
        "exact_match answer",
        "weak hint",
        "very_close passage"
    ]);

    // 1. per_document + binary on 5 docs -> 5 Decision sub-calls, sorted [2, 4, 1, 3, 0], top_n=3
    cf_calls.store(0, Ordering::SeqCst);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/rerank/v1/rerank")
                .header("authorization", format!("Bearer {}", vk.raw_key))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "dec-rerank",
                        "query": "where is the match?",
                        "documents": docs,
                        "top_n": 3,
                        "return_documents": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-open-gateway-provider"], "decision");
    assert_eq!(resp.headers()["x-open-gateway-model"], "clef-fast");
    assert_eq!(resp.headers()["x-open-gateway-decision-calls"], "5");
    assert_eq!(cf_calls.load(Ordering::SeqCst), 5);

    let req_id = resp.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_string();
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["index"], 2);
    assert_eq!(results[0]["document"], "exact_match answer");
    assert_eq!(results[1]["index"], 4);
    assert_eq!(results[2]["index"], 1);
    assert_eq!(body["usage"]["total_tokens"], 500);

    // Spend deducted once at rerank (5 * 100 tokens * $10/1M = $0.005), NOT doubled by Decision sub-calls
    let updated_vk = storage.get_virtual_key(&vk.record.id).unwrap().unwrap();
    assert!((updated_vk.spend_usd - 0.005).abs() < 1e-9);

    let rerank_logs = storage
        .query_usage_logs(&UsageLogFilter {
            ingress: None,
            tool_loop_parent_id: None,
            split_parent_id: None,
            gateway: Some("rerank".into()),
            limit: Some(10),
            offset: Some(0),
            model: None,
            provider: None,
            virtual_key_id: Some(vk.record.id.clone()),
            upstream_key: None,
            upstream_key_failed: false,
            status_class: None,
            search: None,
            from: None,
            to: None,
        })
        .unwrap();
    assert_eq!(rerank_logs.rows.len(), 1);
    assert_eq!(rerank_logs.rows[0].total_tokens, 500);
    assert!((rerank_logs.rows[0].cost_usd - 0.005).abs() < 1e-9);

    let dec_logs = storage
        .query_usage_logs(&UsageLogFilter {
            ingress: None,
            tool_loop_parent_id: None,
            split_parent_id: None,
            gateway: Some("decision".into()),
            limit: Some(20),
            offset: Some(0),
            model: None,
            provider: None,
            virtual_key_id: None,
            upstream_key: None,
            upstream_key_failed: false,
            status_class: None,
            search: Some(format!("{}_d", req_id)),
            from: None,
            to: None,
        })
        .unwrap();
    assert_eq!(dec_logs.rows.len(), 5);
    assert!(dec_logs.rows.iter().all(|r| r.virtual_key_id.is_none()));

    // 2. batch (batch_max_questions = 2) + graded on 5 docs -> ceil(5/2) = 3 sub-calls
    cf_calls.store(0, Ordering::SeqCst);
    let batch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/rerank/v1/rerank")
                .header("authorization", "Bearer rerank-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "dec-batch-graded",
                        "query": "where is the match?",
                        "documents": docs,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(batch_resp.status(), StatusCode::OK);
    assert_eq!(batch_resp.headers()["x-open-gateway-decision-calls"], "3");
    assert_eq!(cf_calls.load(Ordering::SeqCst), 3);
    let batch_body: Value =
        serde_json::from_slice(&batch_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let batch_indices: Vec<u64> = batch_body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["index"].as_u64().unwrap())
        .collect();
    assert_eq!(batch_indices, vec![2, 4, 1, 3, 0]);

    // 3. Decision failure falls back to Jina target cleanly
    fail_cf.store(true, Ordering::SeqCst);
    let fo_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/rerank/v1/rerank")
                .header("authorization", "Bearer rerank-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "dec-rerank",
                        "query": "fallback check",
                        "documents": ["doc a", "doc b"],
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fo_resp.status(), StatusCode::OK);
    assert_eq!(fo_resp.headers()["x-open-gateway-provider"], "jina");
    assert_eq!(jina_calls.load(Ordering::SeqCst), 1);
}
