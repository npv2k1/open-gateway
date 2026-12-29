//! MCP OAuth authorization server: discovery, DCR, consent, PKCE, refresh
//! rotation with reuse detection, revocation, pre-registered clients.

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use http_body_util::BodyExt;
use open_gateway::{
    api_key::create_selector, config::GatewayConfig, gateways::GatewayRegistry,
    health::HealthChecker, live_logs::LiveLogHub, llm::LlmRouter, mcp::McpGateway,
    metrics::GatewayMetrics, oauth::OAuthManager, proxy::ProxyService, server::build_inner_router,
    storage::Storage, tasks::TaskGateway, AppState,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;
use tower::ServiceExt;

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
        config_path: "mcp-oauth-test.toml".into(),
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

const CONFIG: &str = r#"
[admin]
enabled = true
path = "/admin/config"

[master_access_token]
enabled = true
tokens = ["master-secret"]

[mcp]
enabled = true
path = "/mcp"

[mcp.oauth]
enabled = true
issuer = "https://og.test"

[[mcp.oauth.clients]]
client_id = "gemini"
client_secret = "static-secret"
name = "Gemini"
redirect_uris = ["https://gemini.example/callback"]
"#;

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    fn location(&self) -> reqwest::Url {
        reqwest::Url::parse(self.headers[header::LOCATION].to_str().unwrap()).unwrap()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://x/").unwrap();
    url.query_pairs_mut().extend_pairs(pairs);
    url.query().unwrap_or_default().to_string()
}

async fn post_form(app: &Router, uri: &str, pairs: &[(&str, &str)], basic: Option<&str>) -> Resp {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(basic) = basic {
        req = req.header(
            header::AUTHORIZATION,
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(basic)
            ),
        );
    }
    send(app, req.body(Body::from(form(pairs))).unwrap()).await
}

async fn mcp_call(app: &Router, bearer: Option<&str>) -> Resp {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    send(
        app,
        req.body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
        ))
        .unwrap(),
    )
    .await
}

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

fn challenge() -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()))
}

/// Approve `client_id` on the consent page and return the authorization code.
async fn approve(app: &Router, client_id: &str, redirect: &str, subject: &str) -> String {
    let challenge = challenge();
    let params = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("state", "xyz"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("resource", "https://og.test/mcp"),
    ];
    let page = get(app, &format!("/oauth/authorize?{}", form(&params))).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let mut pairs = params.to_vec();
    pairs.extend([
        ("credential", "master-secret"),
        ("subject", subject),
        ("decision", "approve"),
    ]);
    let resp = post_form(app, "/oauth/authorize", &pairs, None).await;
    assert_eq!(resp.status, StatusCode::FOUND, "{}", resp.body);
    let loc = resp.location();
    assert!(loc.as_str().starts_with(redirect));
    let q: HashMap<_, _> = loc.query_pairs().into_owned().collect();
    assert_eq!(q["state"], "xyz");
    assert_eq!(q["iss"], "https://og.test");
    q["code"].clone()
}

#[tokio::test]
async fn mcp_oauth_full_flow() {
    let (app, storage, _, _) = build_app(CONFIG, [7u8; 32]);

    // 401 from the MCP endpoint points at the protected resource metadata.
    let resp = mcp_call(&app, None).await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
    let www = resp.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert!(
        www.contains(
            "resource_metadata=\"https://og.test/.well-known/oauth-protected-resource/mcp\""
        ),
        "{www}"
    );

    // Discovery is public even though the master token guard is on.
    let prm = get(&app, "/.well-known/oauth-protected-resource/mcp").await;
    assert_eq!(prm.status, StatusCode::OK);
    assert_eq!(prm.json()["resource"], "https://og.test/mcp");
    assert_eq!(prm.json()["authorization_servers"][0], "https://og.test");
    let asm = get(&app, "/.well-known/oauth-authorization-server")
        .await
        .json();
    assert_eq!(asm["issuer"], "https://og.test");
    assert_eq!(
        asm["registration_endpoint"],
        "https://og.test/oauth/register"
    );
    assert_eq!(asm["code_challenge_methods_supported"][0], "S256");

    // Dynamic client registration.
    let bad = send(
        &app,
        Request::post("/oauth/register")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"redirect_uris":["http://evil.example/cb"]}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.json()["error"], "invalid_redirect_uri");
    let reg = send(
        &app,
        Request::post("/oauth/register")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "redirect_uris": ["https://client.example/cb"],
                    "client_name": "Test <App>",
                    "token_endpoint_auth_method": "none"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(reg.status, StatusCode::CREATED, "{}", reg.body);
    let client_id = reg.json()["client_id"].as_str().unwrap().to_string();
    assert!(reg.json().get("client_secret").is_none());

    // Consent page escapes the client name; an unregistered redirect is refused without redirecting.
    let page = get(
        &app,
        &format!(
            "/oauth/authorize?{}",
            form(&[
                ("response_type", "code"),
                ("client_id", &client_id),
                ("redirect_uri", "https://client.example/cb"),
                ("code_challenge", &challenge()),
                ("code_challenge_method", "S256"),
            ])
        ),
    )
    .await;
    assert!(page.body.contains("Test &lt;App&gt;"));
    assert_eq!(page.headers[header::X_FRAME_OPTIONS], "DENY");
    let evil = get(
        &app,
        &format!(
            "/oauth/authorize?{}",
            form(&[
                ("response_type", "code"),
                ("client_id", &client_id),
                ("redirect_uri", "https://evil.example/cb"),
                ("code_challenge", &challenge()),
                ("code_challenge_method", "S256"),
            ])
        ),
    )
    .await;
    assert_eq!(evil.status, StatusCode::BAD_REQUEST);
    assert!(!evil.headers.contains_key(header::LOCATION));

    // Missing PKCE goes back to the client as an error.
    let no_pkce = get(
        &app,
        &format!(
            "/oauth/authorize?{}",
            form(&[
                ("response_type", "code"),
                ("client_id", &client_id),
                ("redirect_uri", "https://client.example/cb"),
                ("state", "s1"),
            ])
        ),
    )
    .await;
    assert_eq!(no_pkce.status, StatusCode::FOUND);
    let q: HashMap<_, _> = no_pkce.location().query_pairs().into_owned().collect();
    assert_eq!(q["error"], "invalid_request");
    assert_eq!(q["state"], "s1");

    // Wrong credential re-renders the page.
    let wrong = post_form(
        &app,
        "/oauth/authorize",
        &[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://client.example/cb"),
            ("code_challenge", &challenge()),
            ("code_challenge_method", "S256"),
            ("credential", "nope"),
            ("subject", "master"),
            ("decision", "approve"),
        ],
        None,
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(wrong.body.contains("Wrong access token"));

    // A code fails with a wrong verifier and cannot be retried.
    let code = approve(&app, &client_id, "https://client.example/cb", "master").await;
    let r = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &code),
            ("redirect_uri", "https://client.example/cb"),
            ("code_verifier", "x".repeat(43).as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(r.json()["error"], "invalid_grant");
    let r = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &code),
            ("code_verifier", VERIFIER),
        ],
        None,
    )
    .await;
    assert_eq!(r.json()["error"], "invalid_grant");

    // A good exchange returns tokens that work on the MCP endpoint only.
    let code = approve(&app, &client_id, "https://client.example/cb", "master").await;
    let tok = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &code),
            ("redirect_uri", "https://client.example/cb"),
            ("code_verifier", VERIFIER),
        ],
        None,
    )
    .await;
    assert_eq!(tok.status, StatusCode::OK, "{}", tok.body);
    assert_eq!(tok.headers[header::CACHE_CONTROL], "no-store");
    let access1 = tok.json()["access_token"].as_str().unwrap().to_string();
    let refresh1 = tok.json()["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(tok.json()["token_type"], "Bearer");
    assert_eq!(mcp_call(&app, Some(&access1)).await.status, StatusCode::OK);
    let admin = send(
        &app,
        Request::get("/admin/config")
            .header(header::AUTHORIZATION, format!("Bearer {access1}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(admin.status, StatusCode::UNAUTHORIZED);

    // Refresh rotates both tokens.
    let tok2 = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &refresh1),
        ],
        None,
    )
    .await;
    assert_eq!(tok2.status, StatusCode::OK, "{}", tok2.body);
    let access2 = tok2.json()["access_token"].as_str().unwrap().to_string();
    let refresh2 = tok2.json()["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(
        mcp_call(&app, Some(&access1)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(mcp_call(&app, Some(&access2)).await.status, StatusCode::OK);

    // Reusing the rotated-out refresh token revokes the whole grant.
    let reuse = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &refresh1),
        ],
        None,
    )
    .await;
    assert_eq!(reuse.json()["error"], "invalid_grant");
    let denied = mcp_call(&app, Some(&access2)).await;
    assert_eq!(denied.status, StatusCode::UNAUTHORIZED);
    assert!(denied.headers[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap()
        .contains("invalid_token"));
    let r = post_form(
        &app,
        "/oauth/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &refresh2),
        ],
        None,
    )
    .await;
    assert_eq!(r.json()["error"], "invalid_grant");

    // Pre-registered confidential client, acting as a virtual key.
    let vk = storage
        .create_virtual_key(serde_json::from_value(json!({"name": "gemini-mcp"})).unwrap())
        .unwrap();
    let subject = format!("vk:{}", vk.record.id);
    let code = approve(&app, "gemini", "https://gemini.example/callback", &subject).await;
    let pairs = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", "https://gemini.example/callback"),
        ("code_verifier", VERIFIER),
    ];
    let bad_secret = post_form(&app, "/oauth/token", &pairs, Some("gemini:wrong")).await;
    assert_eq!(bad_secret.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bad_secret.json()["error"], "invalid_client");
    let tok = post_form(&app, "/oauth/token", &pairs, Some("gemini:static-secret")).await;
    assert_eq!(tok.status, StatusCode::OK, "{}", tok.body);
    let access = tok.json()["access_token"].as_str().unwrap().to_string();
    let refresh = tok.json()["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(mcp_call(&app, Some(&access)).await.status, StatusCode::OK);

    // Disabling the virtual key cuts the grant off.
    storage
        .update_virtual_key(
            &vk.record.id,
            serde_json::from_value(json!({"enabled": false})).unwrap(),
        )
        .unwrap();
    assert_eq!(
        mcp_call(&app, Some(&access)).await.status,
        StatusCode::UNAUTHORIZED
    );
    storage
        .update_virtual_key(
            &vk.record.id,
            serde_json::from_value(json!({"enabled": true})).unwrap(),
        )
        .unwrap();

    // Revocation (RFC 7009) ends the grant.
    let r = post_form(
        &app,
        "/oauth/revoke",
        &[("token", refresh.as_str())],
        Some("gemini:static-secret"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        mcp_call(&app, Some(&access)).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Static master token still works on the MCP endpoint.
    assert_eq!(
        mcp_call(&app, Some("master-secret")).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn mcp_oauth_routes_absent_when_disabled() {
    let toml = CONFIG.replace(
        "[mcp.oauth]\nenabled = true",
        "[mcp.oauth]\nenabled = false",
    );
    let (app, _, _, _) = build_app(&toml, [7u8; 32]);
    let resp = mcp_call(&app, None).await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
    assert!(!resp.headers.contains_key(header::WWW_AUTHENTICATE));
    let meta = get(&app, "/.well-known/oauth-authorization-server").await;
    assert_ne!(meta.status, StatusCode::OK);
}

#[tokio::test]
async fn mcp_streamable_http_compat() {
    let (app, _, _, _) = build_app(CONFIG, [7u8; 32]);
    let sse = send(
        &app,
        Request::get("/mcp")
            .header(header::ACCEPT, "text/event-stream")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(sse.status, StatusCode::METHOD_NOT_ALLOWED);
    for (asked, answered) in [("2025-06-18", "2025-06-18"), ("1999-01-01", "2025-11-25")] {
        let resp = send(
            &app,
            Request::post("/mcp")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "master-secret")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion": asked}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(resp.json()["result"]["protocolVersion"], answered);
    }
}
