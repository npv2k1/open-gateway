use super::*;
use crate::{
    capture::redact::LogBodyRedactor,
    config::{CaptureConfig, GatewayConfig},
    server::LiveGateway,
    storage::{CreateVirtualKeyRequest, Storage},
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

#[test]
fn strict_redaction_requires_a_complete_bounded_document() {
    let cfg = CaptureConfig {
        redact_json_paths: vec!["$.messages[*].secretNote".into()],
        redact_patterns: vec!["[0-9]{3}-[0-9]{2}-[0-9]{4}".into()],
        ..Default::default()
    };
    let redactor = LogBodyRedactor::new(&cfg);
    let body = br#"{"messages":[{"secretNote":"hidden-note"}],"api_key":"plain-opaque","text":"Bearer fixture-bearer https://example.invalid?a=fixture-query 111-22-3333 fixture-credential","image_url":{"url":"data:image/png;base64,AAAAAAAA"}}"#;
    let credentials = ["fixture-credential".to_owned()];
    let result = redactor.redact(body, 1024, &credentials).unwrap();
    let result = result.to_string();
    for raw in [
        "hidden-note",
        "plain-opaque",
        "fixture-bearer",
        "fixture-query",
        "111-22-3333",
        "fixture-credential",
        "AAAAAAAA",
    ] {
        assert!(!result.contains(raw));
    }
    assert!(redactor
        .redact(body, body.len() - 1, &credentials)
        .is_none());
    assert!(redactor
        .redact(b"{\"api_key\":", 1024, &credentials)
        .is_none());
    assert!(redactor
        .redact(b"data: {\"text\":\"a\"}\n\n", 1024, &credentials)
        .is_none());
}

#[test]
fn invalid_log_store_settings_are_rejected_without_connecting() {
    let settings = [
        "enabled = true",
        "max_body_kb = 0",
        "queue_max_mb = 513",
        "spool_max_mb = 0",
        "url_env = 'contains a space'",
    ];
    for setting in settings {
        let result = GatewayConfig::parse(&format!("[log_store]\n{setting}\n"));
        assert!(result.is_err());
    }
    assert!(!GatewayConfig::default().log_store.enabled);
}

struct DockerDb {
    name: String,
    addr: SocketAddr,
}

impl DockerDb {
    fn start() -> Option<Self> {
        let docker_available = Command::new("docker")
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
            .is_ok_and(|result| result.status.success());
        if !docker_available {
            eprintln!("Skipping Timescale integration: Docker is unavailable");
            return None;
        }

        let mut db = Self {
            name: format!("og-trace-test-{}", Uuid::new_v4().simple()),
            addr: "127.0.0.1:0".parse().unwrap(),
        };
        let output = Command::new("docker")
            .args([
                "run",
                "--rm",
                "-d",
                "--name",
                &db.name,
                "-p",
                "127.0.0.1::5432",
                "-e",
                "POSTGRES_PASSWORD=fixture-local-only",
                "timescale/timescaledb:2.17.2-pg16",
            ])
            .output()
            .expect("start isolated TimescaleDB");
        assert!(
            output.status.success(),
            "could not start the isolated TimescaleDB container"
        );
        let port = Command::new("docker")
            .args(["port", &db.name, "5432/tcp"])
            .output()
            .unwrap();
        assert!(port.status.success());
        db.addr = String::from_utf8(port.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(db.addr.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert_ne!(db.addr.port(), 5432);
        Some(db)
    }
}

impl Drop for DockerDb {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.name])
            .output();
    }
}

struct FixtureEnv(String);
impl FixtureEnv {
    fn new(prefix: &str, value: &str) -> Self {
        let name = format!("{prefix}_{}", Uuid::new_v4().simple());
        // Each fixture owns distinct variable names for the lifetime of its gateway.
        std::env::set_var(&name, value);
        Self(name)
    }
}

impl Drop for FixtureEnv {
    fn drop(&mut self) {
        std::env::remove_var(&self.0);
    }
}

async fn wait_for<T, F: Future<Output = Option<T>>>(mut poll: impl FnMut() -> F) -> T {
    tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            if let Some(value) = poll().await {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("expected local log store state")
}

fn get_spooled(directory: &Path) -> Option<PathBuf> {
    std::fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .map(|file| file.path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "ogbody")
        })
}

fn admin(method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", "Bearer fixture-admin")
        .body(Body::empty())
        .unwrap()
}

fn chat(path: &str, authorized: bool, body: Value) -> Request<Body> {
    let mut request = Request::post(path).header("content-type", "application/json");
    if authorized {
        request = request.header("authorization", "Bearer fixture-admin");
    }
    request.body(Body::from(body.to_string())).unwrap()
}

#[tokio::test]
async fn timescale_http_bodies_spool_and_replay_with_original_identity() {
    let Some(docker) = DockerDb::start() else {
        return;
    };
    let direct = format!(
        "postgres://postgres:fixture-local-only@{}/postgres?sslmode=disable",
        docker.addr
    );
    let pg = db::pool(direct.parse().unwrap());
    wait_for(|| async { sqlx::query("SELECT 1").execute(&pg).await.ok() }).await;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS timescaledb")
        .execute(&pg)
        .await
        .unwrap();
    sqlx::query("CREATE ROLE fixture_log_app LOGIN PASSWORD 'fixture-role-only' NOSUPERUSER")
        .execute(&pg)
        .await
        .unwrap();
    sqlx::query("GRANT CREATE, USAGE ON SCHEMA public TO fixture_log_app")
        .execute(&pg)
        .await
        .unwrap();

    // The relay drops test-only connections until the outage is lifted.
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let connected = Arc::new(AtomicBool::new(false));
    let flag = connected.clone();
    let destination = docker.addr;
    let relay_task = tokio::spawn(async move {
        while let Ok((mut ingress, _)) = relay.accept().await {
            if flag.load(Relaxed) {
                tokio::spawn(async move {
                    if let Ok(mut egress) = TcpStream::connect(destination).await {
                        let _ = tokio::io::copy_bidirectional(&mut ingress, &mut egress).await;
                    }
                });
            }
        }
    });

    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    let mock = Router::new().route("/v1/chat/completions", post(|| async {
        Json(json!({
            "id":"fixture","object":"chat.completion","model":"mock",
            "choices":[{"index":0,"message":{"role":"assistant","content":"safe output fixture-provider-key Bearer fixture-upstream-bearer"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}
        }))
    })).route("/v1/embeddings", post(|| async {
        Json(json!({
            "object":"list","model":"mock-embed",
            "data":[{"index":0,"object":"embedding","embedding":[0.1,0.2]}],
            "usage":{"prompt_tokens":2,"total_tokens":2}
        }))
    }));
    let provider = tokio::spawn(async move { axum::serve(upstream, mock).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let sqlite = dir.path().join("usage.sqlite");
    let spool_path = dir.path().join("spool");
    let spool_key = [42; 32];
    let db_url = FixtureEnv::new(
        "OG_TRACE_TEST_PG",
        &format!(
            "postgres://fixture_log_app:fixture-role-only@{relay_addr}/postgres?sslmode=disable"
        ),
    );
    let key_env = FixtureEnv::new(
        "OG_TRACE_TEST_KEY",
        &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, spool_key),
    );
    let config = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = {:?}
[ui]
enabled = true
[master_access_token]
enabled = true
tokens = ["Bearer fixture-admin"]
[log_store]
enabled = true
gateways = ["chat", "embedding"]
url_env = "{}"
spool_key_env = "{}"
spool_dir = {:?}
[gateways.chat]
kind = "llm"
default = true
path = "/chat/v1"
[gateways.chat.providers.mock]
format = "openai"
base_url = "http://{address}/v1"
api_key = "fixture-provider-key"
[[gateways.chat.combos]]
id = "demo"
targets = [{{provider = "mock", model = "mock"}}]
[gateways.other]
kind = "llm"
path = "/other/v1"
[gateways.other.providers.mock]
format = "openai"
base_url = "http://{address}/v1"
[[gateways.other.combos]]
id = "demo"
targets = [{{provider = "mock", model = "mock"}}]
[gateways.embedding]
kind = "embedding"
path = "/embedding/v1"
[gateways.embedding.providers.mock]
format = "openai_embedding"
base_url = "http://{address}/v1"
[[gateways.embedding.combos]]
id = "embed"
targets = [{{provider = "mock", model = "mock-embed"}}]
"#,
        sqlite, db_url.0, key_env.0, spool_path
    ))
    .unwrap();
    let create_key = |policy| {
        let storage = Storage::open(sqlite.to_str().unwrap()).unwrap();
        let request: CreateVirtualKeyRequest = serde_json::from_value(json!({
            "name": format!("fixture-{policy}"),
            "capture": policy,
        }))
        .unwrap();
        storage.create_virtual_key(request).unwrap().raw_key
    };
    let allow_key = create_key("allow");
    let never_key = create_key("never");
    let (shutdown, _) = tokio::sync::watch::channel(false);
    let live = LiveGateway::new(
        "log-store-fixture.toml".into(),
        config.clone(),
        None,
        shutdown,
    )
    .unwrap();
    let app = live.outer_router();
    let payload = json!({"model":"demo","messages":[{"role":"user","content":"safe input","api_key":"fixture-user-key"}]});
    let uri = "/chat/v1/chat/completions";

    let anon = app
        .clone()
        .oneshot(chat(uri, false, payload.clone()))
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let anon_id = anon.headers()["x-open-gateway-trace-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(anon.into_body(), 32 * 1024).await.unwrap();

    let excluded = app
        .clone()
        .oneshot(chat("/other/v1/chat/completions", true, payload.clone()))
        .await
        .unwrap();
    assert_eq!(excluded.status(), StatusCode::OK);
    let excluded_id = excluded.headers()["x-open-gateway-trace-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(excluded.into_body(), 32 * 1024).await.unwrap();

    let response = app.clone().oneshot(chat(uri, true, payload)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let id = response.headers()["x-open-gateway-trace-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(response.into_body(), 32 * 1024).await.unwrap();
    let file = wait_for(|| async { get_spooled(&spool_path) }).await;
    let ciphertext = std::fs::read(file).unwrap();
    assert!(!String::from_utf8_lossy(&ciphertext).contains("safe input"));
    let option = db::options(&db_url.0).unwrap();
    let decoded = crate::oauth::crypto::OAuthCipher::from_key_bytes(spool_key)
        .unwrap()
        .decrypt(&ciphertext, &destination_aad(&option))
        .unwrap();
    let row: StoredTrace = serde_json::from_slice(&decoded).unwrap();
    let trace_path = format!("/_gateway/api/logs/body/{id}");
    assert_eq!(row.trace_id.to_string(), id);
    assert_eq!(row.gateway, "chat");

    connected.store(true, Relaxed);
    let parts = wait_for(|| async {
        let response = app
            .clone()
            .oneshot(admin("GET", &trace_path))
            .await
            .unwrap();
        if response.status() != StatusCode::OK {
            return None;
        }
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        Some(serde_json::from_slice::<Vec<BodyPart>>(&bytes).unwrap())
    })
    .await;
    let kinds: Vec<_> = parts.iter().map(|part| part.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "client_request",
            "upstream_request",
            "upstream_response",
            "client_response"
        ]
    );
    let redacted = serde_json::to_string(&parts).unwrap();
    for secret in [
        "fixture-user-key",
        "fixture-provider-key",
        "fixture-upstream-bearer",
    ] {
        assert!(!redacted.contains(secret));
    }
    assert!(redacted.contains("safe output"));
    assert!(redacted.contains("safe input"));
    for exclude in [anon_id, excluded_id] {
        let response = app
            .clone()
            .oneshot(admin("GET", &format!("/_gateway/api/logs/body/{exclude}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(
        app.clone()
            .oneshot(Request::get(&trace_path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let verify = app
        .clone()
        .oneshot(admin("POST", "/_gateway/api/log-store/verify"))
        .await
        .unwrap();
    assert_eq!(verify.status(), StatusCode::OK);

    let app_pool = db::pool(option);
    db::migrate(&app_pool).await.unwrap();
    let policies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.jobs WHERE hypertable_name='og_trace_bodies' AND proc_name IN ('policy_compression','policy_retention')",
    ).fetch_one(&pg).await.unwrap();
    assert_eq!(policies, 2);

    // Replay the same durable row again, as after a crash between INSERT and unlink.
    for index in 0..2 {
        let spool = Arc::new(
            spool::Spool::open(
                dir.path().join(format!("replay-{index}")),
                MIB,
                spool_key,
                b"replay-fixture".to_vec(),
                Arc::new(Stats::default()),
            )
            .unwrap(),
        );
        spool.append(&row).unwrap();
        assert!(replay(&app_pool, spool, MIB, config.log_store.gateways.clone()).await);
    }
    let stored: (i64, bool) = sqlx::query_as(
        "SELECT count(*), bool_and(ts = $1::text::timestamptz AND trace_id = $2::text::uuid) FROM public.og_trace_bodies",
    ).bind(&row.ts).bind(&id).fetch_one(&pg).await.unwrap();
    assert_eq!(stored, (1, true));
    wait_for(|| async { get_spooled(&spool_path).is_none().then_some(()) }).await;
    let chat_body =
        json!({"model":"demo","messages":[{"role":"user","content":"legacy chat input"}]});
    let embedding_body = json!({"model":"embed","input":"legacy embedding input"});
    let operations = [
        ("/v1/chat/completions", "chat", chat_body),
        ("/v1/embeddings", "embedding", embedding_body),
    ];
    let mut excluded_traces = Vec::new();
    for (path, gateway, body) in &operations {
        excluded_traces.push(post_with_virtual_key(&app, path, &never_key, body.clone()).await);
        let trace_id = post_with_virtual_key(&app, path, &allow_key, body.clone()).await;
        assert_complete_trace(&pg, &trace_id, gateway, body).await;
    }

    // Route the same legacy URL to a gateway outside the Log Store allowlist.
    // Query TimescaleDB directly because the read API also filters by gateway.
    let mut other_default = config;
    other_default.gateways["chat"].default = false;
    other_default.gateways["other"].default = true;
    live.apply_config(other_default, None).unwrap();
    excluded_traces.push(
        post_with_virtual_key(&app, operations[0].0, &allow_key, operations[0].2.clone()).await,
    );
    let sentinel =
        post_with_virtual_key(&app, operations[1].0, &allow_key, operations[1].2.clone()).await;
    assert_complete_trace(&pg, &sentinel, operations[1].1, &operations[1].2).await;
    for trace_id in excluded_traces {
        let stored: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.og_trace_bodies WHERE trace_id = $1::text::uuid)",
        )
        .bind(trace_id)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert!(!stored);
    }
    pg.close().await;
    provider.abort();
    relay_task.abort();
}

async fn post_with_virtual_key(app: &Router, path: &str, key: &str, payload: Value) -> String {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "legacy route {path}");
    let id = response.headers()["x-open-gateway-trace-id"]
        .to_str()
        .unwrap()
        .to_owned();
    to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    id
}

async fn assert_complete_trace(pool: &sqlx::PgPool, id: &str, gateway: &str, request: &Value) {
    let (stored_gateway, bodies): (String, String) = wait_for(|| async {
        sqlx::query_as(
            "SELECT gateway, bodies::text FROM public.og_trace_bodies WHERE trace_id = $1::text::uuid",
        ).bind(id).fetch_optional(pool).await.unwrap()
    }).await;
    assert_eq!(stored_gateway, gateway);
    let parts: Vec<BodyPart> = serde_json::from_str(&bodies).unwrap();
    assert_eq!(
        parts
            .iter()
            .map(|part| part.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "client_request",
            "upstream_request",
            "upstream_response",
            "client_response"
        ]
    );
    assert_eq!(&parts[0].body, request);
    assert_eq!(
        parts.last().unwrap().body["object"],
        if gateway == "embedding" {
            "list"
        } else {
            "chat.completion"
        }
    );
}

#[test]
fn spool_respects_disk_quota() {
    let dir = tempfile::tempdir().unwrap();
    let spool = spool::Spool::open(
        dir.path().join("limited"),
        16,
        [10; 32],
        b"test".to_vec(),
        Arc::new(Stats::default()),
    )
    .unwrap();
    let trace = StoredTrace {
        ts: chrono::Utc::now().to_rfc3339(),
        trace_id: Uuid::new_v4(),
        gateway: "fixture".into(),
        bodies: vec![BodyPart {
            kind: "client_request".into(),
            span_id: None,
            body: json!({"test":1}),
        }],
    };
    assert!(spool.append(&trace).is_err());
    assert!(get_spooled(&dir.path().join("limited")).is_none());
}

#[tokio::test]
async fn body_tap_keeps_original_frames_when_the_capture_limit_is_hit() {
    use axum::{
        body::Bytes,
        http::{header, HeaderMap, HeaderValue},
    };
    use std::convert::Infallible;

    let (send, mut recv) = mpsc::channel(2);
    let store = Arc::new(Store {
        config: LogStoreConfig {
            max_body_kb: 1,
            ..Default::default()
        },
        spool_path: PathBuf::new(),
        pool: None,
        send,
        budget: Arc::new(Semaphore::new(1024)),
        stats: Arc::new(Stats::default()),
    });
    let capture = Capture::new(
        store.clone(),
        Uuid::new_v4(),
        chrono::Utc::now().to_rfc3339(),
        Some("chat".into()),
        Arc::new(LogBodyRedactor::new(&CaptureConfig::default())),
    );
    let capture = Arc::new(capture);
    capture.authenticate("test-caller", true);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let payload = format!(r#"{{"content":"{}"}}"#, "x".repeat(1400));
    let frames = futures::stream::iter(
        payload
            .as_bytes()
            .chunks(600)
            .map(|chunk| Ok::<_, Infallible>(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>(),
    );
    let body = capture.tap(&headers, Body::from_stream(frames), ClientBody::Request);
    let passed = to_bytes(body, 2048).await.unwrap();
    assert_eq!(passed.as_ref(), payload.as_bytes());
    capture.finish(Some(200));
    assert!(recv.try_recv().is_err());
    assert_eq!(store.stats.omitted_bodies.load(Relaxed), 1);
    assert_eq!(store.budget.available_permits(), 1024);
}

#[tokio::test]
async fn identifying_an_excluded_legacy_gateway_releases_partial_body_immediately() {
    use axum::{
        body::Bytes,
        http::{header, HeaderMap, HeaderValue},
    };
    use http_body_util::BodyExt;
    use std::convert::Infallible;

    let (send, mut recv) = mpsc::channel(2);
    let store = Arc::new(Store {
        config: LogStoreConfig {
            enabled: true,
            gateways: vec!["chat".into()],
            max_body_kb: 1,
            ..Default::default()
        },
        spool_path: PathBuf::new(),
        pool: None,
        send,
        budget: Arc::new(Semaphore::new(1024)),
        stats: Arc::new(Stats::default()),
    });
    let capture = store
        .capture(
            Uuid::new_v4(),
            chrono::Utc::now().to_rfc3339(),
            None,
            &Arc::new(LogBodyRedactor::new(&CaptureConfig::default())),
        )
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let frames = futures::stream::iter([
        Ok::<_, Infallible>(Bytes::from_static(b"{")),
        Ok(Bytes::from_static(b"}")),
    ]);
    let mut body = capture.tap(&headers, Body::from_stream(frames), ClientBody::Request);

    assert!(body.frame().await.unwrap().is_ok());
    assert_eq!(store.budget.available_permits(), 0);
    capture.identify("excluded");
    assert_eq!(store.budget.available_permits(), 1024);
    capture.identify("chat");
    capture.authenticate("test-caller", true);
    assert_eq!(to_bytes(body, 1024).await.unwrap().as_ref(), b"}");
    capture.finish(Some(200));
    assert!(recv.try_recv().is_err());
    assert_eq!(store.budget.available_permits(), 1024);
}
