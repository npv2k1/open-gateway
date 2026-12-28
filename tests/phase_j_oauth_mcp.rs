use axum::{
    body::Body,
    extract::{Form, Request},
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose, Engine as _};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector, config::GatewayConfig, gateways::GatewayRegistry,
    health::HealthChecker, live_logs::LiveLogHub, llm::LlmRouter, mcp::McpGateway,
    metrics::GatewayMetrics, oauth::OAuthManager, proxy::ProxyService, server::build_inner_router,
    storage::Storage, tasks::TaskGateway, AppState,
};
use ring::digest::{digest, SHA256};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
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

fn build_app(
    toml: &str,
    key: [u8; 32],
) -> (Router, Arc<Storage>, Arc<OAuthManager>, Arc<McpGateway>) {
    let cfg = GatewayConfig::parse(toml).expect("test TOML should parse");
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(LiveLogHub::new());
    let oauth = OAuthManager::new(&cfg, storage.clone(), metrics.clone(), live_logs.clone())
        .with_cipher_key(key);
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
    let mcp =
        Arc::new(McpGateway::new(cfg.mcp.clone(), selectors.clone()).with_oauth(oauth.clone()));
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
    let (reload_tx, _) = watch::channel(false);
    let proxy = Arc::new(
        ProxyService::new(vec![], metrics.clone(), std::time::Duration::from_secs(10))
            .with_oauth(oauth.clone()),
    );
    let state = AppState {
        proxy,
        metrics,
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "phase-j-test.toml".into(),
        reload_tx,
        storage: storage.clone(),
        llm,
        mcp: mcp.clone(),
        tasks,
        gateways,
        live_logs,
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
    (build_inner_router(state, &cfg), storage, oauth, mcp)
}

#[tokio::test]
async fn mcp_discovery_dcr_pkce_callback_mcp_401_refresh_and_revoke() {
    let expected_challenge = Arc::new(Mutex::new(String::new()));
    let revoked_calls = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
    let token_grants = Arc::new(Mutex::new(Vec::<String>::new()));

    // Spawn a minimal placeholder for auth server URL, then bind auth & mcp servers cleanly.
    let auth_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_base = format!("http://{}", auth_listener.local_addr().unwrap());

    let mcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_base = format!("http://{}", mcp_listener.local_addr().unwrap());
    let mcp_url = format!("{}/mcp", mcp_base);

    let auth_app = {
        let auth_base = auth_base.clone();
        let mcp_url = mcp_url.clone();
        let expected_challenge = expected_challenge.clone();
        let revoked_calls = revoked_calls.clone();
        let token_grants = token_grants.clone();
        Router::new()
            .route(
                "/.well-known/oauth-authorization-server",
                get({
                    let auth_base = auth_base.clone();
                    move || {
                        let auth_base = auth_base.clone();
                        async move {
                            Json(json!({
                                "issuer": auth_base,
                                "authorization_endpoint": format!("{}/authorize", auth_base),
                                "token_endpoint": format!("{}/token", auth_base),
                                "registration_endpoint": format!("{}/register", auth_base),
                                "revocation_endpoint": format!("{}/revoke", auth_base),
                                "userinfo_endpoint": format!("{}/userinfo", auth_base),
                                "scopes_supported": ["mcp:read", "mcp:tools"],
                                "code_challenge_methods_supported": ["S256"]
                            }))
                        }
                    }
                }),
            )
            .route(
                "/register",
                post(|Json(body): Json<Value>| async move {
                    let uris = body["redirect_uris"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    assert_eq!(
                        uris.first().and_then(Value::as_str),
                        Some("http://gateway.local:28080/_gateway/oauth/callback")
                    );
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "client_id": "dcr-client-1",
                            "client_secret": "dcr-secret-1"
                        })),
                    )
                }),
            )
            .route(
                "/userinfo",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert_eq!(auth, "Bearer mcp-expired-1");
                    Json(json!({
                        "sub": "usr-42",
                        "email": "alice@example.com"
                    }))
                }),
            )
            .route(
                "/token",
                post({
                    let mcp_url = mcp_url.clone();
                    let expected_challenge = expected_challenge.clone();
                    let token_grants = token_grants.clone();
                    move |Form(form): Form<HashMap<String, String>>| {
                        let mcp_url = mcp_url.clone();
                        let expected_challenge = expected_challenge.clone();
                        let token_grants = token_grants.clone();
                        async move {
                            let gt = form.get("grant_type").cloned().unwrap_or_default();
                            token_grants.lock().unwrap().push(gt.clone());
                            assert_eq!(
                                form.get("resource").map(String::as_str),
                                Some(mcp_url.as_str()),
                                "RFC 8707 resource missing: {:?}",
                                form
                            );
                            if gt == "authorization_code" {
                                assert_eq!(
                                    form.get("code").map(String::as_str),
                                    Some("auth-code-1")
                                );
                                assert_eq!(
                                    form.get("client_id").map(String::as_str),
                                    Some("dcr-client-1")
                                );
                                assert_eq!(
                                    form.get("client_secret").map(String::as_str),
                                    Some("dcr-secret-1")
                                );
                                assert_eq!(
                                    form.get("redirect_uri").map(String::as_str),
                                    Some("http://gateway.local:28080/_gateway/oauth/callback")
                                );
                                let verifier = form.get("code_verifier").expect("code_verifier");
                                let computed = general_purpose::URL_SAFE_NO_PAD
                                    .encode(digest(&SHA256, verifier.as_bytes()).as_ref());
                                assert_eq!(computed, *expected_challenge.lock().unwrap());
                                Json(json!({
                                    "access_token": "mcp-expired-1",
                                    "refresh_token": "mcp-rt-1",
                                    "token_type": "Bearer",
                                    "expires_in": 3600,
                                    "scope": "mcp:read mcp:tools"
                                }))
                            } else if gt == "refresh_token" {
                                assert_eq!(
                                    form.get("refresh_token").map(String::as_str),
                                    Some("mcp-rt-1")
                                );
                                assert_eq!(
                                    form.get("client_id").map(String::as_str),
                                    Some("dcr-client-1")
                                );
                                assert_eq!(
                                    form.get("client_secret").map(String::as_str),
                                    Some("dcr-secret-1")
                                );
                                Json(json!({
                                    "access_token": "mcp-fresh-2",
                                    "refresh_token": "mcp-rt-2",
                                    "token_type": "Bearer",
                                    "expires_in": 3600
                                }))
                            } else {
                                panic!("unexpected grant_type: {gt}");
                            }
                        }
                    }
                }),
            )
            .route(
                "/revoke",
                post({
                    let revoked_calls = revoked_calls.clone();
                    move |Form(form): Form<HashMap<String, String>>| {
                        let revoked_calls = revoked_calls.clone();
                        async move {
                            revoked_calls.lock().unwrap().push(form);
                            StatusCode::OK
                        }
                    }
                }),
            )
    };
    tokio::spawn(async move { axum::serve(auth_listener, auth_app).await.unwrap() });

    let mcp_calls = Arc::new(AtomicUsize::new(0));
    let mcp_app = {
        let auth_base = auth_base.clone();
        let mcp_base = mcp_base.clone();
        let mcp_url = mcp_url.clone();
        let mcp_calls = mcp_calls.clone();
        Router::new()
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get({
                    let auth_base = auth_base.clone();
                    let mcp_url = mcp_url.clone();
                    move || {
                        let auth_base = auth_base.clone();
                        let mcp_url = mcp_url.clone();
                        async move {
                            Json(json!({
                                "resource": mcp_url,
                                "authorization_servers": [auth_base],
                                "scopes_supported": ["mcp:read", "mcp:tools"]
                            }))
                        }
                    }
                }),
            )
            .route(
                "/mcp",
                post({
                    let mcp_base = mcp_base.clone();
                    let mcp_calls = mcp_calls.clone();
                    move |headers: HeaderMap, Json(body): Json<Value>| {
                        let mcp_base = mcp_base.clone();
                        let mcp_calls = mcp_calls.clone();
                        async move {
                            let auth = headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            if auth != "Bearer mcp-fresh-2" {
                                let www_auth = format!(
                                    "Bearer realm=\"mcp\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", scope=\"mcp:read mcp:tools\"",
                                    mcp_base
                                );
                                return (
                                    StatusCode::UNAUTHORIZED,
                                    [("www-authenticate", www_auth)],
                                    Json(json!({ "error": "unauthorized" })),
                                )
                                    .into_response();
                            }
                            mcp_calls.fetch_add(1, Ordering::SeqCst);
                            let id = body.get("id").cloned().unwrap_or(json!(1));
                            let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                            let result = match method {
                                "initialize" => json!({
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "mock-notion", "version": "1.0" }
                                }),
                                "tools/list" => json!({
                                    "tools": [{
                                        "name": "search",
                                        "description": "Search workspace",
                                        "inputSchema": { "type": "object" }
                                    }]
                                }),
                                "tools/call" => json!({
                                    "content": [{ "type": "text", "text": "ok-from-oauth-mcp" }]
                                }),
                                _ => json!({}),
                            };
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": result
                                })),
                            )
                                .into_response()
                        }
                    }
                }),
            )
    };
    tokio::spawn(async move { axum::serve(mcp_listener, mcp_app).await.unwrap() });

    let toml = format!(
        r#"
[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["master-tok"]

[ui]
enabled = true
path = "/_gateway"

[oauth]
public_base_url = "http://gateway.local:28080"

[oauth_pools.notion-mcp]
grant = "mcp_discovery"
resource = "{mcp_url}"
strategy = "failover"

[mcp]
enabled = true
path = "/mcp"

[mcp.servers.notion]
url = "{mcp_url}"
oauth_pool = "notion-mcp"
"#
    );

    let key = [0x42u8; 32];
    let (app, storage, _oauth, _mcp) = build_app(&toml, key);

    // 1. Inspect an unconfigured MCP server returning 401 -> surfaces oauth_discovery metadata!
    let inspect_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/mcp/servers/inspect")
                .header("authorization", "master-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "server": "probe-notion",
                        "config": {
                            "url": mcp_url,
                            "enabled": true
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inspect_resp.status(), StatusCode::OK);
    let inspect_json: Value =
        serde_json::from_slice(&inspect_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(inspect_json["ok"], false);
    assert_eq!(inspect_json["oauth_discovery"]["requires_oauth"], true);
    assert_eq!(inspect_json["oauth_discovery"]["supports_dcr"], true);
    assert_eq!(
        inspect_json["oauth_discovery"]["token_endpoint"],
        format!("{}/token", auth_base)
    );

    // 2. Start Connect flow -> performs RFC 9728 + RFC 8414 + RFC 7591 DCR + PKCE S256 + RFC 8707
    let conn_start = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/oauth/pools/notion-mcp/connect")
                .header("authorization", "master-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conn_start.status(), StatusCode::OK);
    let conn_json: Value =
        serde_json::from_slice(&conn_start.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let authorize_url = conn_json["authorize_url"].as_str().unwrap();
    let parsed_auth = reqwest::Url::parse(authorize_url).unwrap();
    let qmap: HashMap<String, String> = parsed_auth
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(qmap.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(
        qmap.get("client_id").map(String::as_str),
        Some("dcr-client-1")
    );
    assert_eq!(
        qmap.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        qmap.get("resource").map(String::as_str),
        Some(mcp_url.as_str())
    );
    assert_eq!(
        qmap.get("scope").map(String::as_str),
        Some("mcp:read mcp:tools")
    );
    let state_val = qmap.get("state").unwrap().clone();
    *expected_challenge.lock().unwrap() = qmap.get("code_challenge").unwrap().clone();

    // 3. Unauthenticated browser GET /_gateway/oauth/callback succeeds & stores encrypted connection
    let cb_uri = format!(
        "/_gateway/oauth/callback?code=auth-code-1&state={}",
        state_val
    );
    let cb_resp = app
        .clone()
        .oneshot(Request::builder().uri(&cb_uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(cb_resp.status(), StatusCode::OK);
    let cb_html = String::from_utf8(
        cb_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(cb_html.contains("Connected"), "html={cb_html}");

    // Replay of single-use state must be rejected cleanly
    let replay_resp = app
        .clone()
        .oneshot(Request::builder().uri(&cb_uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::BAD_REQUEST);

    let conns = storage.list_oauth_connections(Some("notion-mcp")).unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].email.as_deref(), Some("alice@example.com"));
    let cid = conns[0].id.clone();

    // 4. Hit aggregated /mcp tools/list & tools/call -> 401 with expired token triggers force refresh + retry!
    let list_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("authorization", "master-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list", "params": {} })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&list_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list_json["result"]["tools"][0]["name"], "notion__search");
    assert!(token_grants
        .lock()
        .unwrap()
        .iter()
        .any(|g| g == "refresh_token"));

    let call_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header("authorization", "master-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 11,
                        "method": "tools/call",
                        "params": { "name": "notion__search", "arguments": {} }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(call_res.status(), StatusCode::OK);
    let call_json: Value =
        serde_json::from_slice(&call_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        call_json["result"]["content"][0]["text"],
        "ok-from-oauth-mcp"
    );

    // 5. Pool test runs MCP tools/list directly
    let test_pool_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/oauth/pools/notion-mcp/test")
                .header("authorization", "master-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(test_pool_resp.status(), StatusCode::OK);
    let test_pool_json: Value = serde_json::from_slice(
        &test_pool_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(test_pool_json["ok"], true, "test_pool={test_pool_json}");

    // 6. Revoke & delete connection calls RFC 7009 /revoke endpoint and writes audit entry
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/_gateway/api/oauth/connections/{}", cid))
                .header("authorization", "master-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(storage
        .list_oauth_connections(Some("notion-mcp"))
        .unwrap()
        .is_empty());
    let revoked = revoked_calls.lock().unwrap();
    assert_eq!(revoked.len(), 1);
    assert_eq!(
        revoked[0].get("token").map(String::as_str),
        Some("mcp-rt-2")
    );
    assert_eq!(
        revoked[0].get("client_id").map(String::as_str),
        Some("dcr-client-1")
    );
    let audits = storage.list_oauth_audit(Some("notion-mcp"), 20).unwrap();
    let actions: Vec<&str> = audits.iter().map(|a| a.action.as_str()).collect();
    assert!(actions.contains(&"connect"));
    assert!(actions.contains(&"revoke"));
}

#[tokio::test]
async fn connect_requires_public_base_url_and_mcp_failover_switches_connection() {
    let mcp_upstream = spawn_mock(Router::new().route(
        "/mcp",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if auth != "Bearer mcp-good-2" {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "expired" })),
                )
                    .into_response();
            }
            let id = body.get("id").cloned().unwrap_or(json!(1));
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [{ "name": "ping", "inputSchema": { "type": "object" } }]
                }
            }))
            .into_response()
        }),
    ))
    .await;

    // 1. Without oauth.public_base_url, browser Connect returns clear 400 error
    let toml_no_base = format!(
        r#"
[master_access_token]
enabled = false

[ui]
enabled = true
path = "/_gateway"

[oauth_pools.gh]
grant = "authorization_code"
preset = "github"
client_id = "cid-1"

[oauth_pools.static_mcp]
grant = "static_token"
strategy = "failover"

[mcp]
enabled = true

[mcp.servers.demo]
url = "{mcp_upstream}/mcp"
oauth_pool = "static_mcp"
"#
    );

    let (app, _storage, oauth, mcp) = build_app(&toml_no_base, [0x11u8; 32]);
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/_gateway/api/oauth/pools/gh/connect")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(body.contains("public_base_url"), "body={body}");

    // 2. Add two static tokens in pool -> conn1 triggers 401 -> fails over to conn2 cleanly
    oauth
        .create_connection(
            "static_mcp",
            open_gateway::oauth::CreateOAuthConnectionRequest {
                label: Some("bad-acct".into()),
                access_token: Some("mcp-bad-1".into()),
                expires_in: Some(3600),
                ..Default::default()
            },
            "test",
        )
        .await
        .unwrap();
    oauth
        .create_connection(
            "static_mcp",
            open_gateway::oauth::CreateOAuthConnectionRequest {
                label: Some("good-acct".into()),
                access_token: Some("mcp-good-2".into()),
                expires_in: Some(3600),
                ..Default::default()
            },
            "test",
        )
        .await
        .unwrap();

    let snap = mcp.aggregated_tools_snapshot().await;
    assert_eq!(snap.servers.len(), 1);
    assert!(snap.servers[0].ok, "server={:?}", snap.servers[0]);
    assert_eq!(snap.tools.len(), 1);
    assert_eq!(snap.tools[0].name, "demo__ping");
}

/// The dashboard saves the discovered endpoints into the pool, so a pool without a
/// client ID still has to discover the registration endpoint.
#[tokio::test]
async fn mcp_discovery_registers_client_when_endpoints_are_already_saved() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let prm = json!({ "resource": format!("{base}/mcp"), "authorization_servers": [&base] });
    let metadata = json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register")
    });
    let registrations = Arc::new(AtomicUsize::new(0));
    let calls = registrations.clone();
    let upstream = Router::new()
        .route("/mcp", post(|| async { StatusCode::UNAUTHORIZED }))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(move || async move { Json(prm) }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(move || async move { Json(metadata) }),
        )
        .route(
            "/register",
            post(move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "client_id": "dcr-client-1" }))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let toml = format!(
        r#"
[oauth]
public_base_url = "http://gateway.local:28080"

[oauth_pools.saved]
grant = "mcp_discovery"
resource = "{base}/mcp"
authorize_url = "{base}/saved-authorize"
token_url = "{base}/token"

[oauth_pools.static_client]
grant = "mcp_discovery"
resource = "{base}/mcp"
authorize_url = "{base}/saved-authorize"
token_url = "{base}/token"
client_id = "my-client"
"#
    );
    let (_app, _storage, oauth, _mcp) = build_app(&toml, [0x11u8; 32]);

    let flow = oauth
        .start_connect_flow("saved", "test", None)
        .await
        .unwrap();
    assert!(flow
        .authorize_url
        .starts_with(&format!("{base}/saved-authorize?")));
    assert!(flow.authorize_url.contains("client_id=dcr-client-1"));
    assert_eq!(registrations.load(Ordering::SeqCst), 1);

    // A configured client ID is used as is
    let flow = oauth
        .start_connect_flow("static_client", "test", None)
        .await
        .unwrap();
    assert!(flow.authorize_url.contains("client_id=my-client"));
    assert_eq!(registrations.load(Ordering::SeqCst), 1);
}
