use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use open_gateway::{config::GatewayConfig, server::LiveGateway};
use serde_json::{json, Value};
use std::{fs, path::Path};
use tokio::sync::watch;
use tower::ServiceExt;

fn gateway(dir: &Path) -> (Router, GatewayConfig, String) {
    let config: GatewayConfig = serde_json::from_value(json!({
        "admin": {"enabled": true, "path": "/control"},
        "api_key_pools": {"shared": {"keys": [{"key":"old-private-key"}]}},
        "routes": [{"path":"/data", "target":"https://example.org", "api_key_pool":"shared"}],
        "llm": {
            "db_path": ":memory:",
            "providers": {"vendor":{"base_url":"https://example.org", "format":"openai", "api_key_pool":"shared"}},
            "models":[{"id":"public", "targets":[{"provider":"vendor","model":"upstream"}]}]
        }
    })).unwrap();
    let text = toml::to_string(&config).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, &text).unwrap();
    let live = LiveGateway::new(
        path.to_str().unwrap().into(),
        config.clone(),
        Some(text.clone()),
        watch::channel(false).0,
    )
    .unwrap();
    (live.outer_router(), config, text)
}

fn request(path: &str, body: &Value, revision: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(tag) = revision {
        req = req.header(header::IF_MATCH, tag);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

async fn revision(app: &Router) -> String {
    let response = app
        .clone()
        .oneshot(Request::get("/control").body(Body::empty()).unwrap())
        .await
        .unwrap();
    response.headers()[header::ETAG].to_str().unwrap().into()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_is_redacted_read_only_and_saves_detect_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let (app, config, original) = gateway(dir.path());
    let tag = revision(&app).await;
    let mut draft = json!(config);
    draft["api_key_pools"]["shared"]["keys"][0]["key"] = json!("new-private-key");
    let response = app
        .clone()
        .oneshot(request("/control/preview", &draft, Some(&tag)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(!std::str::from_utf8(&bytes).unwrap().contains("private-key"));
    let preview: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(preview["revision"], tag);
    assert_eq!(preview["impacted_routes"], json!(["/data"]));
    assert_eq!(preview["impacted_models"], json!(["public"]));
    assert_eq!(
        preview["changes"],
        json!([{"section":"api_key_pools","name":"shared","action":"modified"}])
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        original
    );
    let mut second = draft.clone();
    second["server"]["timeout"] = json!(777);
    let first_save = tokio::spawn(app.clone().oneshot(request("/control", &draft, Some(&tag))));
    let second_save = tokio::spawn(
        app.clone()
            .oneshot(request("/control", &second, Some(&tag))),
    );
    let mut statuses = [
        first_save.await.unwrap().unwrap().status(),
        second_save.await.unwrap().unwrap().status(),
    ];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_ne!(revision(&app).await, tag);
    assert_eq!(
        app.clone()
            .oneshot(request("/control/preview", &draft, Some(&tag)))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.oneshot(request("/control", &draft, None))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn invalid_preview_and_failed_apply_preserve_disk_and_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (app, config, original) = gateway(dir.path());
    let tag = revision(&app).await;
    let mut draft = json!(config);
    draft["llm"]["providers"]["vendor"]["base_url"] = json!("private-invalid-url");
    let response = app
        .clone()
        .oneshot(request("/control/preview", &draft, Some(&tag)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(!std::str::from_utf8(&bytes)
        .unwrap()
        .contains("private-invalid-url"));
    let mut draft = json!(config);
    draft["llm"]["db_path"] = json!(dir.path());
    assert_eq!(
        app.clone()
            .oneshot(request("/control", &draft, Some(&tag)))
            .await
            .unwrap()
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        original
    );
    assert_eq!(revision(&app).await, tag);
}
