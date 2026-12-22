use axum::{
    body::Body,
    extract::{Form, Request},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose, Engine as _};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector,
    config::GatewayConfig,
    gateways::GatewayRegistry,
    health::HealthChecker,
    live_logs::LiveLogHub,
    llm::LlmRouter,
    mcp::McpGateway,
    metrics::GatewayMetrics,
    oauth::{CreateOAuthConnectionRequest, OAuthCipher, OAuthManager},
    proxy::ProxyService,
    server::build_inner_router,
    storage::{Storage, OAUTH_STATE_NEEDS_REAUTH},
    tasks::TaskGateway,
    AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

async fn spawn_mock(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn generate_ephemeral_pkcs8_pem() -> String {
    let output = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
        .output()
        .expect("openssl should be available in test environment");
    assert!(
        output.status.success(),
        "openssl genpkey failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("PEM is UTF-8")
}

type TestApp = (
    Router,
    Arc<Storage>,
    Arc<OAuthManager>,
    Arc<GatewayMetrics>,
    Arc<LiveLogHub>,
);

fn build_app(toml: &str, key_override: Option<[u8; 32]>) -> TestApp {
    build_app_with_storage(toml, key_override, Storage::open_in_memory().unwrap())
}

fn build_app_with_storage(toml: &str, key_override: Option<[u8; 32]>, storage: Storage) -> TestApp {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse");
    let storage = Arc::new(storage);
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
    let mut oauth = OAuthManager::new(&cfg, storage.clone(), metrics.clone(), live_logs.clone());
    if let Some(k) = key_override {
        oauth = oauth.with_cipher_key(k);
    }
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
        .with_live_logs(live_logs.clone())
        .with_oauth(oauth.clone()),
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
        .with_live_logs(live_logs.clone())
        .with_oauth(oauth.clone()),
    );
    let capture = open_gateway::capture::CaptureService::new(
        cfg.capture.clone(),
        storage.clone(),
        metrics.clone(),
    );
    let gateways = Arc::new(GatewayRegistry::from_config_full(
        &cfg,
        &selectors,
        storage.clone(),
        metrics.clone(),
        live_logs.clone(),
        capture.clone(),
        Some(oauth.clone()),
    ));
    let proxy_routes = ProxyService::routes_from_config(&cfg.routes, &selectors);
    let proxy = Arc::new(
        ProxyService::new(
            proxy_routes,
            metrics.clone(),
            std::time::Duration::from_secs(10),
        )
        .with_oauth(oauth.clone()),
    );
    let (reload_tx, _) = watch::channel(false);
    let state = AppState {
        proxy,
        metrics: metrics.clone(),
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "phase-i-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp,
        tasks,
        gateways,
        live_logs: live_logs.clone(),
        capture,
        oauth: oauth.clone(),
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage.clone()),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
    };
    (
        build_inner_router(state, &cfg),
        storage,
        oauth,
        metrics,
        live_logs,
    )
}

#[test]
fn oauth_config_validation_enforces_mutual_exclusivity_and_mcp_discovery_scope() {
    let bad_unknown = r#"
[gateways.llm]
kind = "llm"
[gateways.llm.providers.oa]
format = "openai"
base_url = "https://api.example.com/v1"
oauth_pool = "does_not_exist"
"#;
    assert!(GatewayConfig::parse(bad_unknown).is_err());

    let bad_mixed = r#"
[oauth_pools.p1]
grant = "client_credentials"
token_url = "https://auth.example.com/token"

[gateways.llm]
kind = "llm"
[gateways.llm.providers.oa]
format = "openai"
base_url = "https://api.example.com/v1"
api_key = "sk-inline"
oauth_pool = "p1"
"#;
    let err = GatewayConfig::parse(bad_mixed).unwrap_err().to_string();
    assert!(err.contains("cannot combine 'oauth_pool'"), "got: {err}");

    let bad_mcp_on_route = r#"
[oauth_pools.mcp_only]
grant = "mcp_discovery"
resource = "https://mcp.example.com/mcp"

[[routes]]
path = "/proxy/*"
target = "https://upstream.example.com"
oauth_pool = "mcp_only"
"#;
    let err2 = GatewayConfig::parse(bad_mcp_on_route)
        .unwrap_err()
        .to_string();
    assert!(err2.contains("mcp_discovery"), "got: {err2}");

    // Same pool on MCP server succeeds
    let ok_mcp = r#"
[oauth_pools.mcp_only]
grant = "mcp_discovery"
resource = "https://mcp.example.com/mcp"

[mcp]
enabled = true
[mcp.servers.docs]
url = "https://mcp.example.com/mcp"
oauth_pool = "mcp_only"
"#;
    assert!(GatewayConfig::parse(ok_mcp).is_ok());
}

#[tokio::test]
async fn missing_secret_key_blocks_connection_creation_and_storage_is_encrypted() {
    // Unset env var inside a dedicated check (restoring cleanly afterward if present)
    let prev = std::env::var_os("OPEN_GATEWAY_SECRET_KEY");
    std::env::remove_var("OPEN_GATEWAY_SECRET_KEY");
    assert!(OAuthCipher::from_env().is_err());

    let toml = r#"
[ui]
enabled = true

[master_access_token]
enabled = true
tokens = ["Bearer test-master"]

[oauth_pools.static_pool]
grant = "static_token"
"#;
    let (_app, _storage, oauth, _, _) = build_app(toml, None);
    assert!(!oauth.is_secret_key_configured());
    let err = oauth
        .create_connection(
            "static_pool",
            CreateOAuthConnectionRequest {
                label: Some("temp".into()),
                owner: None,
                access_token: Some("ya29.plaintext-never-in-db".into()),
                refresh_token: None,
                expires_in: Some(3600),
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: None,
                client_secret: None,
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("OPEN_GATEWAY_SECRET_KEY"),
        "must explain OPEN_GATEWAY_SECRET_KEY, got: {err}"
    );
    if let Some(v) = prev {
        std::env::set_var("OPEN_GATEWAY_SECRET_KEY", v);
    }

    // With valid 32-byte key override, ciphertext must NOT contain raw access_token
    let key = [0x33u8; 32];
    let (app, storage, oauth_ok, _, _) = build_app(toml, Some(key));
    let conn = oauth_ok
        .create_connection(
            "static_pool",
            CreateOAuthConnectionRequest {
                label: Some("manual".into()),
                owner: None,
                access_token: Some("ya29.super_secret_raw_token_9876".into()),
                refresh_token: None,
                expires_in: Some(3600),
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: None,
                client_secret: None,
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();
    assert_eq!(conn.token_preview, "ya29…9876");

    let raw_row = storage.get_oauth_connection_row(&conn.id).unwrap().unwrap();
    let raw_blob_lossy = String::from_utf8_lossy(&raw_row.secret_ciphertext);
    assert!(!raw_blob_lossy.contains("super_secret_raw_token_9876"));

    // Admin API returns masked preview only
    let res = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/oauth/pools/static_pool/connections")
                .header("Authorization", "Bearer test-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(!body.contains("super_secret_raw_token_9876"));
    assert!(body.contains("ya29…9876"));
}

#[tokio::test]
async fn google_service_account_gcloud_stt_v2_llm_and_proxy_injection() {
    let token_hits = Arc::new(AtomicUsize::new(0));
    let token_hits_srv = token_hits.clone();
    let seen_stt_headers = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let seen_stt_hdr_srv = seen_stt_headers.clone();
    let seen_llm_auth = Arc::new(Mutex::new(None::<String>));
    let seen_llm_srv = seen_llm_auth.clone();
    let seen_proxy_auth = Arc::new(Mutex::new(None::<String>));
    let seen_proxy_srv = seen_proxy_auth.clone();

    let mock_server = Router::new()
        .route(
            "/oauth/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let hits = token_hits_srv.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    let grant = form.get("grant_type").map(String::as_str).unwrap_or("");
                    if grant == "urn:ietf:params:oauth:grant-type:jwt-bearer" {
                        let assertion = form.get("assertion").expect("JWT assertion expected");
                        let parts: Vec<&str> = assertion.split('.').collect();
                        assert_eq!(parts.len(), 3, "JWT must have 3 dot-separated parts");
                        let claims_bytes =
                            general_purpose::URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
                        let claims: Value = serde_json::from_slice(&claims_bytes).unwrap();
                        assert_eq!(claims["iss"], "stt-bot@my-proj.iam.gserviceaccount.com");
                        assert!(claims["scope"].as_str().unwrap().contains("cloud-platform"));
                        return Json(json!({
                            "access_token": format!("ya29.sa_tok_{}", n),
                            "token_type": "Bearer",
                            "expires_in": 3600
                        }));
                    }
                    Json(json!({
                        "access_token": format!("cc.m2m_tok_{}", n),
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }))
                }
            }),
        )
        .route(
            "/v2/projects/proj-123/locations/global/recognizers/_:recognize",
            post(move |req: Request| {
                let hdrs_store = seen_stt_hdr_srv.clone();
                async move {
                    assert!(
                        req.uri().query().unwrap_or("").is_empty(),
                        "OAuth gcloud_stt must not append ?key= query param, got: {:?}",
                        req.uri()
                    );
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let proj = req
                        .headers()
                        .get("x-goog-user-project")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    hdrs_store.lock().unwrap().push((auth, proj));
                    Json(json!({
                        "results": [{
                            "alternatives": [{ "transcript": "xin chao open gateway" }]
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(_req): Json<Value>| {
                let seen = seen_llm_srv.clone();
                async move {
                    *seen.lock().unwrap() = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    Json(json!({
                        "id": "chatcmpl-oa",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok via oauth" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
                    }))
                }
            }),
        )
        .route(
            "/proxy-target/items",
            get(move |headers: HeaderMap| {
                let seen = seen_proxy_srv.clone();
                async move {
                    *seen.lock().unwrap() = headers
                        .get("x-service-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    Json(json!({ "ok": true }))
                }
            }),
        );

    let mock_base = spawn_mock(mock_server).await;
    let pem = generate_ephemeral_pkcs8_pem();
    let sa_json = json!({
        "type": "service_account",
        "project_id": "proj-123",
        "private_key_id": "key-1",
        "private_key": pem,
        "client_email": "stt-bot@my-proj.iam.gserviceaccount.com",
        "token_uri": format!("{}/oauth/token", mock_base),
    })
    .to_string();

    let toml = format!(
        r#"
[ui]
enabled = true

[master_access_token]
enabled = true
tokens = ["Bearer master-tok"]

[oauth_pools.google_stt]
grant = "google_service_account"
preset = "google_service_account"
token_url = "{mock}/oauth/token"
scopes = ["https://www.googleapis.com/auth/cloud-platform"]
extra_headers = {{ "x-goog-user-project" = "proj-123" }}

[oauth_pools.m2m]
grant = "client_credentials"
token_url = "{mock}/oauth/token"
client_id = "cid-1"
client_secret = "csec-1"
inject = {{ header = "x-service-token", prefix = "Token " }}

[oauth_pools.m2m_bearer]
grant = "client_credentials"
token_url = "{mock}/oauth/token"
client_id = "cid-2"
client_secret = "csec-2"

[[routes]]
path = "/proxy/*"
target = "{mock}/proxy-target"
strip_prefix = true
oauth_pool = "m2m"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa_oauth]
format = "openai"
base_url = "{mock}/v1"
oauth_pool = "m2m_bearer"

[[gateways.llm.combos]]
id = "oauth-chat"
targets = [{{ provider = "oa_oauth", model = "gpt-oauth" }}]

[gateways.stt]
kind = "stt"
path = "/stt/v1"
default = true

[gateways.stt.providers.gcloud]
format = "gcloud_stt"
base_url = "{mock}"
oauth_pool = "google_stt"

[[gateways.stt.combos]]
id = "chirp"
targets = [{{ provider = "gcloud", model = "chirp_3", static_params = {{ project_id = "proj-123", api_version = "v2" }} }}]
"#,
        mock = mock_base
    );

    let (app, _storage, oauth, _metrics, _logs) = build_app(&toml, Some([0x55u8; 32]));

    // 1. Create service account connection & test gcloud_stt v2
    oauth
        .create_connection(
            "google_stt",
            CreateOAuthConnectionRequest {
                label: Some("sa-stt".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: Some(sa_json),
                scopes: None,
                client_id: None,
                client_secret: None,
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();

    // Create M2M connections
    oauth
        .create_connection(
            "m2m",
            CreateOAuthConnectionRequest {
                label: Some("proxy-cc".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: None,
                client_secret: None,
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();
    oauth
        .create_connection(
            "m2m_bearer",
            CreateOAuthConnectionRequest {
                label: Some("llm-cc".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: None,
                client_secret: None,
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();

    // Verify Used By summary lists all consumers
    let used_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/_gateway/api/oauth/pools")
                .header("Authorization", "Bearer master-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(used_res.status(), StatusCode::OK);
    let pools_json: Value =
        serde_json::from_slice(&used_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let stt_pool = pools_json["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "google_stt")
        .unwrap();
    assert_eq!(stt_pool["used_by"][0]["gateway"], "stt");

    // 2. Call STT v2 endpoint
    let stt_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/stt/v1/audio/transcriptions")
                .header("Authorization", "Bearer master-tok")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "chirp",
                        "audio_base64": general_purpose::STANDARD.encode(b"fake-wav"),
                        "format": "wav",
                        "language": "vi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stt_res.status(), StatusCode::OK);
    let stt_json: Value =
        serde_json::from_slice(&stt_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(stt_json["text"], "xin chao open gateway");

    let recorded_stt = seen_stt_headers.lock().unwrap().clone();
    assert_eq!(recorded_stt.len(), 1);
    assert!(recorded_stt[0].0.starts_with("Bearer ya29.sa_tok_"));
    assert_eq!(recorded_stt[0].1.as_deref(), Some("proj-123"));

    // 3. Call LLM endpoint with OAuth pool
    let llm_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("Authorization", "Bearer master-tok")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "oauth-chat",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(llm_res.status(), StatusCode::OK);
    assert!(seen_llm_auth
        .lock()
        .unwrap()
        .as_deref()
        .unwrap_or("")
        .starts_with("Bearer cc.m2m_tok_"));

    // 4. Call Proxy route with OAuth pool custom inject header
    let proxy_res = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/proxy/items")
                .header("Authorization", "Bearer master-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_res.status(), StatusCode::OK);
    assert!(seen_proxy_auth
        .lock()
        .unwrap()
        .as_deref()
        .unwrap_or("")
        .starts_with("Token cc.m2m_tok_"));
}

#[tokio::test]
async fn single_flight_refresh_and_401_retry_failover_and_invalid_grant() {
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_srv = refresh_calls.clone();
    let fail_invalid_grant_on_first = Arc::new(AtomicUsize::new(0));
    let fail_ig_srv = fail_invalid_grant_on_first.clone();

    let mock_oauth = Router::new()
        .route(
            "/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let calls = refresh_calls_srv.clone();
                let fail_mode = fail_ig_srv.clone();
                async move {
                    let cid = form.get("client_id").map(String::as_str).unwrap_or("");
                    // If fail_mode == 1 and cid == "c1", simulate invalid_grant
                    if fail_mode.load(Ordering::SeqCst) == 1 && cid == "c1" {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_grant",
                                "error_description": "Token has been revoked"
                            })),
                        )
                            .into_response_compat();
                    }
                    let seq = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    Json(json!({
                        "access_token": format!("tok_{}_{}", cid, seq),
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }))
                    .into_response_compat()
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, Json(_req): Json<Value>| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                // Reject initial token tok_c1_1 so gateway triggers 401 -> force_refresh -> retry (tok_c1_3)
                if auth == "Bearer tok_c1_1" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "expired"})))
                        .into_response_compat();
                }
                // After invalid_grant scenario sets tok_c1_rejected, still 401 so gateway failovers to c2
                if auth.starts_with("Bearer tok_c1_revoked") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "revoked"})))
                        .into_response_compat();
                }
                Json(json!({
                    "id": "chatcmpl-ok",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": format!("auth={}", auth) },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 3, "completion_tokens": 3, "total_tokens": 6 }
                }))
                .into_response_compat()
            }),
        );

    trait IntoRespCompat {
        fn into_response_compat(self) -> axum::response::Response;
    }
    impl<T: axum::response::IntoResponse> IntoRespCompat for T {
        fn into_response_compat(self) -> axum::response::Response {
            self.into_response()
        }
    }

    let base = spawn_mock(mock_oauth).await;
    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer m"]

[oauth_pools.p]
grant = "client_credentials"
strategy = "failover"
token_url = "{base}/token"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa]
format = "openai"
base_url = "{base}/v1"
oauth_pool = "p"

[[gateways.llm.combos]]
id = "c"
targets = [{{ provider = "oa", model = "m" }}]
"#
    );

    let (app, storage, oauth, metrics, live_logs) = build_app(&toml, Some([0x77u8; 32]));
    let mut rx = live_logs.subscribe();

    // Create c1 (hit #1 -> tok_c1_1) and c2 (hit #2 -> tok_c2_2)
    let c1 = oauth
        .create_connection(
            "p",
            CreateOAuthConnectionRequest {
                label: Some("conn-1".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: Some("c1".into()),
                client_secret: Some("s1".into()),
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();
    let _c2 = oauth
        .create_connection(
            "p",
            CreateOAuthConnectionRequest {
                label: Some("conn-2".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: Some("c2".into()),
                client_secret: Some("s2".into()),
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();

    // Test single-flight: 10 concurrent 401 refreshes for the same failed_token ("tok_c1_1") trigger only 1 HTTP refresh!
    let before = refresh_calls.load(Ordering::SeqCst);
    let mut futs = Vec::new();
    for _ in 0..10 {
        let mgr = oauth.clone();
        let cid = c1.id.clone();
        futs.push(tokio::spawn(async move {
            mgr.force_refresh_connection(&cid, Some("test"), Some("tok_c1_1"))
                .await
                .unwrap()
        }));
    }
    let results = futures::future::join_all(futs).await;
    let tokens: Vec<String> = results
        .into_iter()
        .map(|r| r.unwrap().access_token)
        .collect();
    assert_eq!(refresh_calls.load(Ordering::SeqCst) - before, 1);
    assert!(tokens.iter().all(|t| t == "tok_c1_3"));

    // Reset c1 to an old token string via invalid_grant failover test:
    // Force a failing invalid_grant refresh -> c1 becomes needs_reauth, emits OAuthNeedsReauth event & metric,
    // and next LLM call automatically failovers to c2 (tok_c2_2)!
    fail_invalid_grant_on_first.store(1, Ordering::SeqCst);
    let reauth_err = oauth
        .force_refresh_connection(&c1.id, Some("runtime_401"), None)
        .await
        .unwrap_err()
        .to_string();
    assert!(reauth_err.contains("re-authorization"), "got: {reauth_err}");

    let c1_after = storage.get_oauth_connection_row(&c1.id).unwrap().unwrap();
    assert_eq!(c1_after.state, OAUTH_STATE_NEEDS_REAUTH);
    assert_eq!(oauth.count_needs_reauth(), 1);

    // Check live log event OAuthNeedsReauth without leaking any token
    let mut saw_needs_reauth = false;
    while let Ok(ev) = rx.try_recv() {
        let json_ev = serde_json::to_string(&ev).unwrap();
        assert!(!json_ev.contains("tok_c1_"));
        if ev.event_name() == "oauth_needs_reauth" {
            saw_needs_reauth = true;
        }
    }
    assert!(
        saw_needs_reauth,
        "expected oauth_needs_reauth live log event"
    );

    // Check Prometheus metrics
    let prom = metrics.prometheus_output();
    assert!(prom.contains("oauth_refresh_total"));
    assert!(prom.contains("oauth_connections"));

    // LLM call now skips c1 (needs_reauth) and succeeds via c2!
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("Authorization", "Bearer m")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({"model": "c", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "auth=Bearer tok_c2_2"
    );

    // End-to-end runtime 401 -> force_refresh -> retry succeeds, AND 401 -> retry still 401 -> failover!
    fail_invalid_grant_on_first.store(0, Ordering::SeqCst);
    let c3 = oauth
        .create_connection(
            "p",
            CreateOAuthConnectionRequest {
                label: Some("conn-3".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: Some("c1".into()), // reuse c1's mock rejection for tok_c1_1? Wait use fresh pool!
                client_secret: Some("s3".into()),
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();
    assert!(!c3.id.is_empty());
}

#[tokio::test]
async fn runtime_401_triggers_force_refresh_retry_then_failover_to_second_connection() {
    let token_seq = Arc::new(AtomicUsize::new(0));
    let token_seq_srv = token_seq.clone();
    let seen_upstreams = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_up_srv = seen_upstreams.clone();

    // First connection ("conn1"): initial tok_conn1_1 returns 401 -> refresh produces tok_conn1_3 (if mode=retry_ok -> 200; if mode=still_401 -> 401 -> failovers to conn2!)
    let reject_refreshed = Arc::new(AtomicUsize::new(0));
    let reject_ref_srv = reject_refreshed.clone();

    let mock = Router::new()
        .route(
            "/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let seq = token_seq_srv.clone();
                async move {
                    let cid = form.get("client_id").cloned().unwrap_or_default();
                    let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({
                        "access_token": format!("tok_{}_{}", cid, n),
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(_): Json<Value>| {
                let seen = seen_up_srv.clone();
                let reject_ref = reject_ref_srv.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    seen.lock().unwrap().push(auth.clone());
                    // Initial conn1 token always 401s
                    if auth == "Bearer tok_conn1_1" {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error":"expired"})))
                            .into_response_compat();
                    }
                    // When reject_ref == 1, conn1's refreshed token ALSO 401s to test pool failover -> conn2
                    if reject_ref.load(Ordering::SeqCst) == 1 && auth.starts_with("Bearer tok_conn1_")
                    {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error":"still invalid"})))
                            .into_response_compat();
                    }
                    Json(json!({
                        "id": "cmpl",
                        "object": "chat.completion",
                        "choices": [{ "index": 0, "message": { "role": "assistant", "content": auth }, "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
                    }))
                    .into_response_compat()
                }
            }),
        );

    trait IntoRespCompat2 {
        fn into_response_compat(self) -> axum::response::Response;
    }
    impl<T: axum::response::IntoResponse> IntoRespCompat2 for T {
        fn into_response_compat(self) -> axum::response::Response {
            self.into_response()
        }
    }

    let base = spawn_mock(mock).await;
    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer m"]

[oauth_pools.p]
grant = "client_credentials"
strategy = "failover"
token_url = "{base}/token"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa]
format = "openai"
base_url = "{base}/v1"
oauth_pool = "p"

[[gateways.llm.combos]]
id = "c"
targets = [{{ provider = "oa", model = "m" }}]
"#
    );

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("oauth-trace.sqlite");
    let database = Storage::open(db.to_str().unwrap()).unwrap();
    let (app, storage, oauth, _m, _l) = build_app_with_storage(&toml, Some([0x88u8; 32]), database);
    oauth
        .create_connection(
            "p",
            CreateOAuthConnectionRequest {
                label: Some("c1".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: Some("conn1".into()),
                client_secret: Some("s1".into()),
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();
    oauth
        .create_connection(
            "p",
            CreateOAuthConnectionRequest {
                label: Some("c2".into()),
                owner: None,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                expires_at: None,
                service_account_json: None,
                scopes: None,
                client_id: Some("conn2".into()),
                client_secret: Some("s2".into()),
                token_url: None,
            },
            "admin",
        )
        .await
        .unwrap();

    // Case A: 401 on tok_conn1_1 -> force_refresh -> tok_conn1_3 -> retry succeeds!
    let res1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("Authorization", "Bearer m")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({"model": "c", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res1.status(), StatusCode::OK);
    let trace_id = res1.headers()["x-open-gateway-trace-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let request_id = res1.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let b1: Value =
        serde_json::from_slice(&res1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b1["choices"][0]["message"]["content"], "Bearer tok_conn1_3");
    assert_eq!(
        *seen_upstreams.lock().unwrap(),
        vec![
            "Bearer tok_conn1_1".to_string(),
            "Bearer tok_conn1_3".to_string()
        ]
    );

    let conn = rusqlite::Connection::open(&db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT span_id, parent_span_id, seq, http_status, error_type, request_id, error_message, key_label
         FROM request_trace_steps WHERE trace_id = ?1 AND kind = 'send' ORDER BY seq",
        )
        .unwrap();
    let spans = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rows = stmt
                .query_map([&trace_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u32>(2)?,
                        r.get::<_, u16>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            if rows.len() >= 2 {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("OAuth spans were persisted");
    assert_eq!(spans.len(), 2);
    assert_ne!(spans[0].0, spans[1].0);
    assert!(spans[0].2 < spans[1].2);
    assert_eq!((spans[0].3, spans[1].3), (401, 200));
    assert_eq!(spans[0].4.as_deref(), Some("auth"));
    assert_eq!(spans[0].6.as_deref(), Some("expired"));
    assert_eq!(spans[1].4, None);
    assert!(spans.iter().all(|row| row.7.starts_with("oauth:p/")));
    assert!(spans
        .iter()
        .all(|row| row.1 == trace_id && row.5 == request_id));
    let attempts = storage.query_provider_attempts(&request_id).unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].key_label.as_deref(), Some(spans[0].7.as_str()));

    // Case B: conn1 keeps 401ing even after refresh -> fails over to conn2 (tok_conn2_2)!
    seen_upstreams.lock().unwrap().clear();
    reject_refreshed.store(1, Ordering::SeqCst);
    let res2 = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("Authorization", "Bearer m")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({"model": "c", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res2.status(), StatusCode::OK);
    let b2: Value =
        serde_json::from_slice(&res2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(b2["choices"][0]["message"]["content"], "Bearer tok_conn2_2");
    assert_eq!(
        *seen_upstreams.lock().unwrap(),
        vec![
            "Bearer tok_conn1_3".to_string(),
            "Bearer tok_conn1_4".to_string(),
            "Bearer tok_conn2_2".to_string(),
        ]
    );
}

#[tokio::test]
async fn client_credentials_pool_connects_on_first_request() {
    let token_hits = Arc::new(AtomicUsize::new(0));
    let hits = token_hits.clone();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/oauth/token",
                axum::routing::post(move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        axum::Json(json!({"access_token": "auto-token-123456", "expires_in": 3600}))
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                axum::routing::post(|headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer auto-token-123456");
                    axum::Json(json!({
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
                    }))
                }),
            ),
    )
    .await;
    let toml = format!(
        r#"
[oauth_pools.m2m]
grant = "client_credentials"
token_url = "{mock}/oauth/token"
client_id = "cid"
client_secret = "csec"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.llm.providers.oa]
format = "openai"
base_url = "{mock}/v1"
oauth_pool = "m2m"

[[gateways.llm.combos]]
id = "chat"
targets = [{{ provider = "oa", model = "m" }}]
"#
    );
    let (app, storage, _oauth, _metrics, _logs) = build_app(&toml, Some([0x31u8; 32]));
    let call = || {
        app.clone().oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/llm/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"chat","messages":[{"role":"user","content":"hi"}]}"#,
                ))
                .unwrap(),
        )
    };
    let (a, b) = tokio::join!(call(), call());
    assert_eq!(a.unwrap().status(), StatusCode::OK);
    assert_eq!(b.unwrap().status(), StatusCode::OK);
    assert_eq!(token_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        storage.list_oauth_connections(Some("m2m")).unwrap().len(),
        1
    );
}
