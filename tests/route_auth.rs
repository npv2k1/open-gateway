//! Reverse proxy routes are public unless the route asks for authentication; the gateway's own
//! endpoints keep requiring the master access token.

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::{Json, Router};
use open_gateway::server::LiveGateway;
use open_gateway::storage::{CreateVirtualKeyRequest, Storage};
use open_gateway::GatewayConfig;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;

/// Upstream that answers every request with the credential headers it received.
async fn spawn_echo() -> String {
    let app = Router::new().fallback(|headers: HeaderMap| async move {
        let get = |name| headers.get(name).and_then(|v| v.to_str().ok());
        Json(json!({
            "authorization": get("authorization"),
            "x-api-key": get("x-api-key"),
            "x-master": get("x-master"),
        }))
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Gateway {
    app: Router,
    key: String,
    _dir: tempfile::TempDir,
}

async fn gateway(master_enabled: bool) -> Gateway {
    let target = spawn_echo().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("routes.db").display().to_string();
    let config = GatewayConfig::parse(&format!(
        r#"
[admin]
enabled = true
path = "/admin/config"
[ui]
enabled = true
[llm]
db_path = "{db}"
[master_access_token]
enabled = {master_enabled}
header_name = "X-Master"
tokens = ["Bearer master"]
[[routes]]
path = "/keyed/*"
target = "{target}"
auth = "virtual_key"
[[routes]]
path = "/*"
target = "{target}"
"#
    ))
    .unwrap();
    let (tx, _) = watch::channel(false);
    let app = LiveGateway::new("route-auth.toml".into(), config, None, tx)
        .unwrap()
        .outer_router();
    let req: CreateVirtualKeyRequest = serde_json::from_value(json!({
        "name": "k", "rpm_limit": 2
    }))
    .unwrap();
    let key = Storage::open(&db)
        .unwrap()
        .create_virtual_key(req)
        .unwrap()
        .raw_key;
    Gateway {
        app,
        key,
        _dir: dir,
    }
}

impl Gateway {
    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let mut req = Request::get(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn routes_are_public_and_pass_client_credentials_to_the_upstream() {
    let gw = gateway(true).await;
    assert_eq!(gw.get("/svc/users", &[]).await.0, StatusCode::OK);

    let (status, seen) = gw
        .get(
            "/svc/users",
            &[
                ("authorization", "Bearer upstream-token"),
                ("x-api-key", "k"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["authorization"], "Bearer upstream-token");
    assert_eq!(seen["x-api-key"], "k");
}

#[tokio::test]
async fn a_catch_all_route_does_not_open_the_gateway_endpoints() {
    let gw = gateway(true).await;
    for path in ["/admin/config", "/metrics", "/_gateway/api/config"] {
        assert_eq!(
            gw.get(path, &[]).await.0,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    let master = [("x-master", "Bearer master")];
    assert_eq!(gw.get("/admin/config", &master).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_virtual_key_route_checks_the_key_and_keeps_it_from_the_upstream() {
    let gw = gateway(true).await;
    let bearer = format!("Bearer {}", gw.key);
    for headers in [
        &[][..],
        &[(header::AUTHORIZATION.as_str(), "Bearer sk-og-wrong")][..],
    ] {
        assert_eq!(
            gw.get("/keyed/x", headers).await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    // `x-api-key` beside a bearer key belongs to the upstream
    let (status, seen) = gw
        .get(
            "/keyed/x",
            &[("authorization", &bearer), ("x-api-key", "upstream")],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["authorization"], Value::Null);
    assert_eq!(seen["x-api-key"], "upstream");

    let (status, seen) = gw.get("/keyed/x", &[("x-api-key", &gw.key)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["x-api-key"], Value::Null);

    // rpm_limit = 2
    let (status, _) = gw.get("/keyed/x", &[("authorization", &bearer)]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_virtual_key_route_accepts_the_master_token_and_keeps_it_from_the_upstream() {
    let gw = gateway(true).await;
    let (status, seen) = gw.get("/keyed/x", &[("x-master", "Bearer master")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["x-master"], Value::Null);
}

#[tokio::test]
async fn a_virtual_key_route_stays_closed_without_a_master_token_guard() {
    let gw = gateway(false).await;
    assert_eq!(gw.get("/keyed/x", &[]).await.0, StatusCode::UNAUTHORIZED);
}
