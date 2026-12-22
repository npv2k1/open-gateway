use axum::{
    extract::ws::{CloseFrame as AxumCloseFrame, Message as AxumWsMsg, WebSocketUpgrade},
    routing::get,
    Router,
};
use futures::{SinkExt, StreamExt};
use open_gateway::{
    api_key::create_selector,
    cli::generate_sample_config,
    config::{GatewayKind, LiveContextCompression},
    gateways::GatewayRegistry,
    health::HealthChecker,
    live::session::{tap_server_text, SessionTapStats},
    live_logs::LiveLogHub,
    llm::{catalog::builtin_provider_catalog, LlmRouter},
    mcp::McpGateway,
    metrics::GatewayMetrics,
    proxy::ProxyService,
    server::build_inner_router,
    storage::{CreateVirtualKeyRequest, Storage, UsageLogFilter},
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex, Notify};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::{
    frame::coding::CloseCode as WsCloseCode, CloseFrame as WsCloseFrame,
};
use tokio_tungstenite::tungstenite::Message as WsMsg;

async fn spawn_tcp_router(app: Router) -> String {
    let mut listener = None;
    for port in 18800..=18899 {
        if let Ok(socket) = TcpListener::bind(("127.0.0.1", port)).await {
            listener = Some(socket);
            break;
        }
    }
    let listener = listener.expect("a loopback test port in 18800–18899");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr.to_string()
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
        config_path: "live-test.toml".into(),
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
fn phase_a_live_config_validation_init_migration_and_catalog() {
    // 1. Parse & validate live config + target fields + [live] settings
    let valid_toml = r#"
[live]
max_sessions = 32
max_sessions_per_key = 8
setup_timeout_seconds = 15
idle_timeout_seconds = 120
max_frame_bytes = 2097152
queue_capacity = 64

[gateways.live]
kind = "live"
path = "/live/v1"
default = true
enabled = true

[gateways.live.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"

[[gateways.live.combos]]
id = "gemini-live"
aliases = ["live-default"]
strategy = "priority"

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1
max_concurrent_sessions = 10
audio_input_cost_per_million = 3.0
audio_output_cost_per_million = 12.0
video_input_cost_per_million = 1.5
default_voice = "Aoede"
context_compression = "auto"
transparent_resume = true
"#;
    let cfg = GatewayConfig::parse(valid_toml).expect("valid live config should parse");
    assert_eq!(cfg.live.max_sessions, 32);
    assert_eq!(cfg.gateways["live"].kind, GatewayKind::Live);
    let target = &cfg.gateways["live"].combos[0].targets[0];
    assert_eq!(target.max_concurrent_sessions, Some(10));
    assert_eq!(target.audio_input_cost_per_million, Some(3.0));
    assert_eq!(target.default_voice.as_deref(), Some("Aoede"));
    assert_eq!(
        target.effective_context_compression(),
        LiveContextCompression::Auto
    );
    assert!(target.effective_transparent_resume());

    // 2. Reject invalid provider format in live group
    let bad_format = r#"
[gateways.live]
kind = "live"
path = "/live/v1"

[gateways.live.providers.anthropic]
format = "anthropic"
base_url = "https://api.anthropic.com/v1"
"#;
    assert!(GatewayConfig::parse(bad_format).is_err());

    // 3. Reject strategy = "auto" in live group
    let bad_auto = r#"
[gateways.decision]
kind = "decision"
path = "/decision/v1"
[gateways.decision.providers.gem]
format = "gemini_decision"
base_url = "https://generativelanguage.googleapis.com"
[[gateways.decision.combos]]
id = "clf"
targets = [{ provider = "gem", model = "gemini-decision-1" }]

[gateways.live]
kind = "live"
path = "/live/v1"
[gateways.live.providers.gem]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
[[gateways.live.combos]]
id = "bad-live"
strategy = "auto"
[gateways.live.combos.auto]
decision_combo = "clf"
"#;
    assert!(GatewayConfig::parse(bad_auto).is_err());

    // 4. Reject max_concurrent_sessions = 0 and negative modality costs
    let bad_target = r#"
[gateways.live]
kind = "live"
path = "/live/v1"
[gateways.live.providers.gem]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
[[gateways.live.combos]]
id = "g-live"
[[gateways.live.combos.targets]]
provider = "gem"
model = "gemini-4-live"
max_concurrent_sessions = 0
"#;
    assert!(GatewayConfig::parse(bad_target).is_err());

    let bad_cost = r#"
[gateways.live]
kind = "live"
path = "/live/v1"
[gateways.live.providers.gem]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
[[gateways.live.combos]]
id = "g-live"
[[gateways.live.combos.targets]]
provider = "gem"
model = "gemini-4-live"
audio_input_cost_per_million = -0.1
"#;
    assert!(GatewayConfig::parse(bad_cost).is_err());

    // 5. init sample config creates [gateways.live] + gemini-live combo
    let dir = tempfile::tempdir().unwrap();
    let init_path = dir.path().join("init.toml");
    generate_sample_config(init_path.to_str().unwrap()).unwrap();
    let init_cfg = GatewayConfig::from_file(&init_path).unwrap();
    assert_eq!(init_cfg.gateways["live"].kind, GatewayKind::Live);
    assert_eq!(init_cfg.gateways["live"].combos[0].id, "gemini-live");
    assert_eq!(
        init_cfg.gateways["live"].combos[0].targets[0].model,
        "gemini-4-live"
    );
    assert_eq!(
        init_cfg.gateways["live"].combos[0].targets[1].model,
        "gemini-3.8-live"
    );

    // 6. prod_sanitized.toml migration creates [gateways.live] reusing gemini pool
    let prod_raw = include_str!("fixtures/prod_sanitized.toml");
    let prod_cfg = GatewayConfig::parse(prod_raw).unwrap();
    let live_grp = &prod_cfg.gateways["live"];
    assert_eq!(live_grp.kind, GatewayKind::Live);
    assert_eq!(
        live_grp.providers["gemini"].api_key_pool.as_deref(),
        Some("gemini")
    );
    assert_eq!(live_grp.combos[0].id, "gemini-live");

    // 7. Catalog contains Gemini live models
    let catalog = builtin_provider_catalog();
    let gem = catalog.iter().find(|p| p.id == "gemini").unwrap();
    for expected_id in [
        "gemini-4-live",
        "gemini-4-live-translate",
        "gemini-3.8-live",
        "gemini-3.8-live-extended-thinking",
    ] {
        assert!(
            gem.models
                .iter()
                .any(|m| m.id == expected_id && m.model_type == "live"),
            "missing live model {expected_id} in catalog"
        );
    }
}

#[tokio::test]
async fn phase_b_live_ws_passthrough_failover_auth_close_and_limits() {
    let seen_setups: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let reject_primary = Arc::new(AtomicBool::new(false));
    let upstream_saw_client_close = Arc::new(Notify::new());
    let upstream_close_on_marker = Arc::new(AtomicBool::new(false));

    let seen_setups_srv = seen_setups.clone();
    let reject_primary_srv = reject_primary.clone();
    let upstream_saw_close_srv = upstream_saw_client_close.clone();
    let upstream_close_marker_srv = upstream_close_on_marker.clone();

    let mock_addr = spawn_tcp_router(Router::new().route(
        "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
        get(move |ws: WebSocketUpgrade| {
            let seen_setups = seen_setups_srv.clone();
            let reject_primary = reject_primary_srv.clone();
            let upstream_saw_close = upstream_saw_close_srv.clone();
            let upstream_close_marker = upstream_close_marker_srv.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let Some(Ok(AxumWsMsg::Text(setup_txt))) = socket.recv().await else {
                        return;
                    };
                    let setup_val: Value = serde_json::from_str(&setup_txt).unwrap();
                    let model_name = setup_val["setup"]["model"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    seen_setups.lock().await.push(setup_val);

                    if reject_primary.load(Ordering::SeqCst) && model_name == "models/gemini-4-live"
                    {
                        let _ = socket
                            .send(AxumWsMsg::Close(Some(AxumCloseFrame {
                                code: 1008,
                                reason: Cow::Borrowed("Primary overloaded"),
                            })))
                            .await;
                        return;
                    }

                    let _ = socket
                        .send(AxumWsMsg::Text(json!({ "setupComplete": {} }).to_string()))
                        .await;

                    while let Some(msg) = socket.recv().await {
                        match msg {
                            Ok(AxumWsMsg::Binary(bytes)) => {
                                // Echo binary audio back verbatim + emit usageMetadata
                                if socket.send(AxumWsMsg::Binary(bytes)).await.is_err() {
                                    break;
                                }
                                let _ = socket
                                    .send(AxumWsMsg::Text(
                                        json!({
                                            "serverContent": { "turnComplete": true },
                                            "usageMetadata": {
                                                "promptTokenCount": 120,
                                                "responseTokenCount": 45,
                                                "totalTokenCount": 165
                                            }
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                            Ok(AxumWsMsg::Text(txt)) => {
                                if txt.contains("close-from-upstream")
                                    || upstream_close_marker.load(Ordering::SeqCst)
                                {
                                    let _ = socket
                                        .send(AxumWsMsg::Close(Some(AxumCloseFrame {
                                            code: 1000,
                                            reason: Cow::Borrowed("Upstream done"),
                                        })))
                                        .await;
                                    break;
                                }
                                let _ = socket.send(AxumWsMsg::Text(txt)).await;
                            }
                            Ok(AxumWsMsg::Close(_)) | Err(_) => {
                                upstream_saw_close.notify_waiters();
                                break;
                            }
                            _ => {}
                        }
                    }
                    upstream_saw_close.notify_waiters();
                })
            }
        }),
    ))
    .await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer live-master"]

[live]
max_sessions = 1
max_sessions_per_key = 1
setup_timeout_seconds = 5
idle_timeout_seconds = 30

[gateways.live]
kind = "live"
path = "/live/v1"
default = true
enabled = true

[gateways.live.providers.gemini]
format = "gemini"
base_url = "http://{mock_addr}"
api_key = "gem-live-key"

[[gateways.live.combos]]
id = "gemini-live"
aliases = ["live-alias"]
strategy = "priority"
max_retries = 1

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-3.8-live"
priority = 2
"#
    );

    let (app, storage) = build_app_from_toml(&toml);
    let gw_addr = spawn_tcp_router(app).await;

    // 1. Unauthenticated / invalid auth rejected with HTTP 401 before upgrade
    let err = connect_async(format!("ws://{gw_addr}/live/v1/realtime"))
        .await
        .expect_err("missing auth must fail");
    assert!(format!("{err:?}").contains("401"));

    let err_bad = connect_async(format!("ws://{gw_addr}/live/v1/realtime?key=wrong"))
        .await
        .expect_err("wrong query key must fail");
    assert!(format!("{err_bad:?}").contains("401"));

    // 2. Virtual key without live gateway in allowed_gateways -> HTTP 403
    let vk_no_live = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "no-live".into(),
            allowed_models: vec![],
            allowed_gateways: vec!["llm".into()],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();
    let err_acl = connect_async(format!(
        "ws://{gw_addr}/live/v1/realtime?token={}",
        vk_no_live.raw_key
    ))
    .await
    .expect_err("disallowed gateway must fail 403");
    assert!(format!("{err_acl:?}").contains("403"));

    // 3. Test native Gemini paths and auth query aliases
    for (idx, path) in [
        "/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=live-master",
        "/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?token=live-master",
        "/v1/live?access_token=live-master",
    ]
    .iter()
    .enumerate()
    {
        let (mut ws, _) = connect_async(format!("ws://{gw_addr}{path}")).await.unwrap();
        let combo_ref = if idx == 0 {
            "models/gemini-live"
        } else if idx == 1 {
            "gemini-live"
        } else {
            "live-alias"
        };
        ws.send(WsMsg::Text(
            json!({
                "setup": {
                    "model": combo_ref,
                    "generationConfig": { "responseModalities": ["AUDIO"] }
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();

        let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let first_val: Value = serde_json::from_str(&first).unwrap();
        assert!(first_val.get("setupComplete").is_some());

        // Verify setup rewrite on upstream
        {
            let setups = seen_setups.lock().await;
            let last_setup = setups.last().unwrap();
            assert_eq!(last_setup["setup"]["model"], "models/gemini-4-live");
            assert!(last_setup["setup"].get("sessionResumption").is_some());
            assert_eq!(
                last_setup["setup"]["contextWindowCompression"],
                json!({ "slidingWindow": {} })
            );
        }

        // Passthrough binary audio + text verbatim and verify read-only tap on usageMetadata
        let pcm_audio = vec![0x11u8, 0x22, 0x33, 0x44];
        ws.send(WsMsg::Binary(pcm_audio.clone())).await.unwrap();
        let echoed_bin = ws.next().await.unwrap().unwrap();
        assert_eq!(echoed_bin, WsMsg::Binary(pcm_audio));

        let usage_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let mut stats = SessionTapStats::default();
        tap_server_text(&usage_txt, &mut stats);
        assert_eq!(stats.input_tokens, 120);
        assert_eq!(stats.output_tokens, 45);
        assert_eq!(stats.total_tokens, 165);

        // Concurrency limit (max_sessions = 1): second concurrent connection gets HTTP 429
        if idx == 0 {
            let mut req2 = format!("ws://{gw_addr}/live/v1/realtime?model=gemini-live")
                .into_client_request()
                .unwrap();
            req2.headers_mut()
                .insert("Authorization", "Bearer live-master".parse().unwrap());
            let err_429 = connect_async(req2)
                .await
                .expect_err("exceeding max_sessions=1 must fail 429");
            assert!(format!("{err_429:?}").contains("429"));
        }

        // Client close propagates to upstream, echoes Close(1000) to client, and releases session slot
        let notified = upstream_saw_client_close.notified();
        ws.send(WsMsg::Close(Some(WsCloseFrame {
            code: WsCloseCode::Normal,
            reason: Cow::Borrowed("client bye"),
        })))
        .await
        .unwrap();
        let client_close_ack = tokio::time::timeout(Duration::from_secs(2), async {
            let mut seen = Vec::new();
            while let Some(item) = ws.next().await {
                if let Ok(WsMsg::Close(frame)) = &item {
                    return Ok::<_, String>(frame.clone());
                }
                seen.push(format!("{item:?}"));
            }
            Err(format!("stream ended with seen={seen:?}"))
        })
        .await
        .expect("gateway must echo Close(1000) back to client")
        .expect("expected Close message from gateway");
        let ack_frame = client_close_ack.expect("expected CloseFrame payload");
        assert_eq!(u16::from(ack_frame.code), 1000);
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .expect("client close must propagate to upstream");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 4. Connect-time failover: target 1 rejects setup -> succeeds on target 2 (gemini-3.8-live)
    reject_primary.store(true, Ordering::SeqCst);
    seen_setups.lock().await.clear();
    let (mut ws_fo, _) = connect_async(format!("ws://{gw_addr}/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=live-master"))
        .await
        .unwrap();
    ws_fo
        .send(WsMsg::Text(
            json!({ "setup": { "model": "gemini-live" } }).to_string(),
        ))
        .await
        .unwrap();
    let fo_ready = ws_fo.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(serde_json::from_str::<Value>(&fo_ready)
        .unwrap()
        .get("setupComplete")
        .is_some());
    {
        let setups = seen_setups.lock().await;
        assert_eq!(setups.len(), 2);
        assert_eq!(setups[0]["setup"]["model"], "models/gemini-4-live");
        assert_eq!(setups[1]["setup"]["model"], "models/gemini-3.8-live");
    }

    // 5. Upstream close propagates to client
    ws_fo
        .send(WsMsg::Text(
            json!({ "clientContent": "close-from-upstream" }).to_string(),
        ))
        .await
        .unwrap();
    let close_msg = tokio::time::timeout(Duration::from_secs(2), ws_fo.next())
        .await
        .expect("upstream close must reach client")
        .unwrap()
        .unwrap();
    match close_msg {
        WsMsg::Close(Some(frame)) => {
            assert_eq!(u16::from(frame.code), 1000);
            assert_eq!(frame.reason, "Upstream done");
        }
        other => panic!("expected Close(1000), got {:?}", other),
    }
}

#[test]
fn gateways_schema_without_live_auto_creates_live_and_reuses_gemini_pool() {
    let toml = r#"
[api_key_pools.gem_pool]
[[api_key_pools.gem_pool.keys]]
label = "gem-a"
key = "AIza-pool-a"

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true
enabled = true

[gateways.llm.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key_pool = "gem_pool"
"#;
    let cfg =
        GatewayConfig::parse(toml).expect("gateways config without [gateways.live] must parse");
    let live = cfg
        .gateways
        .get("live")
        .expect("default [gateways.live] must be created for gateways-schema configs");
    assert_eq!(live.kind, GatewayKind::Live);
    assert_eq!(live.effective_path("live"), "/live/v1");
    assert!(live.enabled);
    assert_eq!(
        live.providers["gemini"].api_key_pool.as_deref(),
        Some("gem_pool")
    );
    assert_eq!(
        live.providers["gemini"].base_url,
        "https://generativelanguage.googleapis.com"
    );
    assert!(live.combos.iter().any(|c| c.id == "gemini-live"));
}

#[tokio::test]
async fn live_session_writes_usage_log_deducts_spend_and_enforces_budget() {
    let mock_upstream = Router::new().route(
        "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
        get(|ws: WebSocketUpgrade| async move {
            ws.on_upgrade(move |mut socket| async move {
                let _ = socket.recv().await;
                let _ = socket
                    .send(AxumWsMsg::Text(json!({ "setupComplete": {} }).to_string()))
                    .await;
                let _ = socket
                    .send(AxumWsMsg::Text(
                        json!({
                            "usageMetadata": {
                                "promptTokenCount": 1000,
                                "responseTokenCount": 500,
                                "totalTokenCount": 1500
                            }
                        })
                        .to_string(),
                    ))
                    .await;
                while let Some(Ok(msg)) = socket.recv().await {
                    if matches!(msg, AxumWsMsg::Close(_)) {
                        break;
                    }
                }
            })
        }),
    );
    let upstream_addr = spawn_tcp_router(mock_upstream).await;

    let toml = format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer master-secret"]

[gateways.live]
kind = "live"
path = "/live/v1"
default = true
enabled = true

[gateways.live.providers.gemini]
format = "gemini"
base_url = "ws://{upstream_addr}"
api_key = "up-secret"

[[gateways.live.combos]]
id = "gemini-live"
strategy = "priority"

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1
input_cost_per_million = 1.0
output_cost_per_million = 2.0
"#
    );

    let (app, storage) = build_app_from_toml(&toml);
    let gw_addr = spawn_tcp_router(app).await;

    // Virtual key with max_budget_usd = 0.0015; one session uses 1000*1 + 500*2 / 1e6 = $0.0020 (> budget)
    let vk = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "live-budget-key".into(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: Some(0.0015),
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();

    let (mut ws, _) = connect_async(format!(
        "ws://{gw_addr}/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={}",
        vk.raw_key
    ))
    .await
    .unwrap();
    ws.send(WsMsg::Text(
        json!({ "setup": { "model": "gemini-live" } }).to_string(),
    ))
    .await
    .unwrap();
    let _setup_ack = ws.next().await.unwrap().unwrap();
    let _usage_evt = ws.next().await.unwrap().unwrap();

    ws.send(WsMsg::Close(Some(WsCloseFrame {
        code: WsCloseCode::Normal,
        reason: Cow::Borrowed("done"),
    })))
    .await
    .unwrap();
    let _close_ack = ws.next().await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 1. Check persisted usage log
    let page = storage
        .query_usage_logs(&UsageLogFilter {
            ingress: None,
            tool_loop_parent_id: None,
            split_parent_id: None,
            gateway: Some("live".into()),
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
    assert_eq!(page.rows.len(), 1);
    let row = &page.rows[0];
    assert_eq!(row.gateway, "live");
    assert_eq!(row.ingress_format, "live");
    assert_eq!(row.requested_model, "gemini-live");
    assert_eq!(row.resolved_provider, "gemini");
    assert_eq!(row.resolved_model, "gemini-4-live");
    assert_eq!(row.prompt_tokens, 1000);
    assert_eq!(row.completion_tokens, 500);
    assert_eq!(row.total_tokens, 1500);
    assert!((row.cost_usd - 0.002).abs() < 1e-9);
    assert!(row.latency_ms >= 0.0);

    // 2. Check virtual key spend was deducted
    let updated_vk = storage.get_virtual_key(&vk.record.id).unwrap().unwrap();
    assert!((updated_vk.spend_usd - 0.002).abs() < 1e-9);

    // 3. Subsequent live WS connect with exhausted budget is rejected with 429 before upgrade
    let err = connect_async(format!(
        "ws://{gw_addr}/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={}",
        vk.raw_key
    ))
    .await
    .expect_err("over-budget virtual key must be rejected");
    assert!(format!("{err:?}").contains("429"));
}

type TestClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn client_event(ws: &mut TestClient, kind: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = ws.next().await {
            let frame = frame.unwrap();
            if let WsMsg::Text(text) = frame {
                let event: Value = serde_json::from_str(&text).unwrap();
                if event["type"] == kind {
                    assert!(event["event_id"].is_string(), "{event}");
                    return event;
                }
                assert_ne!(event["type"], "error", "{event}");
            } else if frame.is_close() {
                panic!("closed before {kind}: {frame:?}");
            }
        }
        panic!("stream ended before {kind}");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {kind}"))
}

async fn server_recv(ws: &mut axum::extract::ws::WebSocket) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let AxumWsMsg::Text(text) = frame else {
        panic!("expected JSON text, got {frame:?}")
    };
    serde_json::from_str(&text).unwrap()
}

async fn server_send(ws: &mut axum::extract::ws::WebSocket, value: Value) {
    ws.send(AxumWsMsg::Binary(value.to_string().into_bytes()))
        .await
        .unwrap();
}

async fn client_send(ws: &mut TestClient, value: Value) {
    ws.send(WsMsg::Text(value.to_string())).await.unwrap();
}

const LIVE_TEST_BIDI: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

#[tokio::test]
async fn realtime_gemini_translates_turns_audio_tools_cancel_and_resumes() {
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancelled = Arc::new(Notify::new());
    let mock = Router::new().route(LIVE_TEST_BIDI, get({
        let served = served.clone();
        let cancelled = cancelled.clone();
        move |ws: WebSocketUpgrade| {
            let served = served.clone();
            let cancelled = cancelled.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let setup = server_recv(&mut socket).await;
                    if served.fetch_add(1, Ordering::SeqCst) == 1 {
                        assert_eq!(setup["setup"]["sessionResumption"]["handle"], "mock-resume");
                        server_send(&mut socket, json!({"setupComplete":{}})).await;
                        let turn = server_recv(&mut socket).await;
                        assert_eq!(turn["clientContent"]["turns"][0]["parts"][0]["text"], "After resume");
                        server_send(&mut socket, json!({"serverContent":{"modelTurn":{"parts":[{"text":"Continued"}]},"turnComplete":true}})).await;
                        while let Some(Ok(msg)) = socket.recv().await {
                            if matches!(msg, AxumWsMsg::Close(_)) { break; }
                        }
                        return;
                    }
                    let setup = &setup["setup"];
                    assert_eq!(setup["model"], "models/gemini-2.5-mock-live");
                    assert_eq!(setup["systemInstruction"]["parts"][0]["text"], "Be brief");
                    assert_eq!(setup["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], "Kore");
                    assert_eq!(setup["inputAudioTranscription"]["languageCodes"], json!(["en"]));
                    assert_eq!(setup["tools"][0]["functionDeclarations"][0]["name"], "lookup");
                    assert_eq!(setup["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"], 350);
                    server_send(&mut socket, json!({"setupComplete":{}})).await;

                    let audio = server_recv(&mut socket).await;
                    assert_eq!(audio["realtimeInput"]["audio"], json!({"mimeType":"audio/pcm;rate=16000","data":"kAEgAw=="}));
                    let commit = server_recv(&mut socket).await;
                    assert_eq!(commit["realtimeInput"]["audioStreamEnd"], true);
                    server_send(&mut socket, json!({"serverContent":{
                        "inputTranscription":{"text":"microphone fixture","finished":true},
                        "outputTranscription":{"text":"spoken fixture"},
                        "modelTurn":{"parts":[{"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AIAAfg=="}}]},
                        "turnComplete":true
                    },"usageMetadata":{"promptTokenCount":12,"responseTokenCount":5,"totalTokenCount":17}})).await;

                    let turn = server_recv(&mut socket).await;
                    assert_eq!(turn["clientContent"]["turnComplete"], true);
                    assert_eq!(turn["clientContent"]["turns"][0]["parts"][0]["text"], "Look it up");
                    server_send(&mut socket, json!({"toolCall":{"functionCalls":[{
                        "id":"tool-1","name":"lookup","args":{"query":"fixture"}
                    }]}})).await;
                    let result = server_recv(&mut socket).await;
                    assert_eq!(result["toolResponse"]["functionResponses"][0], json!({
                        "id":"tool-1","name":"lookup","response":{"ok":true}
                    }));
                    server_send(&mut socket, json!({"serverContent":{"modelTurn":{"parts":[{"text":"Found it"}]},"turnComplete":true}})).await;

                    let turn = server_recv(&mut socket).await;
                    assert_eq!(turn["clientContent"]["turns"][0]["parts"][0]["text"], "Cancel me");
                    tokio::time::timeout(Duration::from_secs(3), cancelled.notified()).await.unwrap();
                    server_send(&mut socket, json!({"serverContent":{"modelTurn":{"parts":[{"text":"Discarded"}]},"turnComplete":true}})).await;
                    server_send(&mut socket, json!({"sessionResumptionUpdate":{"resumable":true,"newHandle":"mock-resume"},"goAway":{"timeLeft":"2s"}})).await;
                })
            }
        }
    }));
    let upstream = spawn_tcp_router(mock).await;
    let bad_upstream = spawn_tcp_router(Router::new()).await;
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer live-master"]
[gateways.live]
kind = "live"
path = "/live/v1"
default = true
[gateways.live.providers.bad]
format = "gemini"
base_url = "http://{bad_upstream}"
api_key = "mock-old-key"
[gateways.live.providers.gemini]
format = "gemini"
base_url = "http://{upstream}"
api_key = "mock-gemini-key"
[[gateways.live.combos]]
id = "speech"
aliases = ["voice"]
max_retries = 1
[[gateways.live.combos.targets]]
provider = "bad"
model = "bad-model"
priority = 1
[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-2.5-mock-live"
priority = 2
"#
    ));
    let addr = spawn_tcp_router(app).await;
    let (mut ws, _) = connect_async(format!(
        "ws://{addr}/live/v1/realtime?model=voice&key=live-master"
    ))
    .await
    .unwrap();
    assert_eq!(
        client_event(&mut ws, "session.created").await["session"]["model"],
        "voice"
    );
    client_send(&mut ws, json!({"type":"session.update","session":{
        "type":"realtime","instructions":"Be brief","output_modalities":["audio"],
        "audio":{"input":{"transcription":{"model":"whisper-1","language":"en"},
            "turn_detection":{"type":"server_vad","silence_duration_ms":350}},"output":{"voice":"Kore"}},
        "tools":[{"type":"function","name":"lookup","parameters":{"type":"object"}}]
    }})).await;
    client_event(&mut ws, "session.updated").await;

    client_send(
        &mut ws,
        json!({"event_id":"invalid-1","type":"not_implemented"}),
    )
    .await;
    let bad = client_event(&mut ws, "error").await;
    assert_eq!(bad["error"]["event_id"], "invalid-1");
    assert_eq!(bad["error"]["type"], "invalid_request_error");
    client_send(
        &mut ws,
        json!({"type":"session.update","session":{"instructions":"Late"}}),
    )
    .await;
    assert_eq!(
        client_event(&mut ws, "error").await["error"]["type"],
        "invalid_request_error"
    );

    client_send(
        &mut ws,
        json!({"type":"input_audio_buffer.append","audio":"LAFYAoQD"}),
    )
    .await;
    client_send(&mut ws, json!({"type":"input_audio_buffer.commit"})).await;
    client_event(&mut ws, "input_audio_buffer.committed").await;
    assert_eq!(
        client_event(&mut ws, "conversation.item.input_audio_transcription.delta").await["delta"],
        "microphone fixture"
    );
    assert_eq!(
        client_event(
            &mut ws,
            "conversation.item.input_audio_transcription.completed"
        )
        .await["transcript"],
        "microphone fixture"
    );
    assert_eq!(
        client_event(&mut ws, "response.output_audio.delta").await["delta"],
        "AIAAfg=="
    );
    assert_eq!(
        client_event(&mut ws, "response.output_audio_transcript.delta").await["delta"],
        "spoken fixture"
    );
    assert_eq!(
        client_event(&mut ws, "response.done").await["response"]["usage"]["total_tokens"],
        17
    );

    let text_turn = |text: &str| {
        json!({"type":"conversation.item.create","item":{
            "type":"message","role":"user","content":[{"type":"input_text","text":text}]
        }})
    };
    client_send(&mut ws, text_turn("Look it up")).await;
    client_send(&mut ws, json!({"type":"response.create"})).await;
    let function = client_event(&mut ws, "response.function_call_arguments.done").await;
    assert_eq!(function["call_id"], "tool-1");
    assert_eq!(function["arguments"], r#"{"query":"fixture"}"#);
    client_event(&mut ws, "response.done").await;
    client_send(
        &mut ws,
        json!({"type":"conversation.item.create","item":{
            "type":"function_call_output","call_id":"tool-1","output":"{\"ok\":true}"
        }}),
    )
    .await;
    assert_eq!(
        client_event(&mut ws, "response.output_text.delta").await["delta"],
        "Found it"
    );
    client_event(&mut ws, "response.done").await;

    client_send(&mut ws, text_turn("Cancel me")).await;
    client_send(&mut ws, json!({"type":"response.create"})).await;
    let active = client_event(&mut ws, "response.created").await;
    client_send(
        &mut ws,
        json!({"type":"response.cancel","response_id":active["response"]["id"]}),
    )
    .await;
    assert_eq!(
        client_event(&mut ws, "response.done").await["response"]["status"],
        "cancelled"
    );
    cancelled.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while served.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    client_send(&mut ws, text_turn("After resume")).await;
    client_send(&mut ws, json!({"type":"response.create"})).await;
    assert_eq!(
        client_event(&mut ws, "response.output_text.delta").await["delta"],
        "Continued"
    );
    client_event(&mut ws, "response.done").await;
    ws.close(None).await.unwrap();

    let row = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = storage
                .query_usage_logs(&UsageLogFilter::default())
                .unwrap();
            if let Some(row) = result.rows.into_iter().next() {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(row.requested_model, "voice");
    assert_eq!(row.resolved_provider, "gemini");
    assert_eq!(row.fallback_count, 1);
    assert_eq!(row.total_tokens, 17);
    assert_eq!(row.audio_input_seconds, Some(6.0 / 48_000.0));
    assert_eq!(row.audio_output_seconds, Some(4.0 / 48_000.0));
    let log = serde_json::to_string(&row).unwrap();
    for payload in ["microphone fixture", "spoken fixture", "AIAAfg=="] {
        assert!(!log.contains(payload));
    }
}

#[tokio::test]
async fn realtime_openai_alias_negotiates_auth_and_preserves_ga_events() {
    let upstream = spawn_tcp_router(Router::new().route(
        "/openai/v1/realtime",
        get(|headers: axum::http::HeaderMap,
            axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
            ws: WebSocketUpgrade| async move {
            assert_eq!(query.get("model").unwrap(), "upstream-deployment");
            assert_eq!(headers["api-key"], "mock-azure-key");
            assert!(!headers.contains_key("sec-websocket-protocol"));
            ws.on_upgrade(|mut socket| async move {
                server_send(&mut socket, json!({"type":"session.created","event_id":"evt-upstream","session":{"model":"upstream-deployment"}})).await;
                let session = server_recv(&mut socket).await;
                assert_eq!(session["session"]["model"], "upstream-deployment");
                assert_eq!(session["session"]["instructions"], "Round trip");
                server_send(&mut socket, json!({"type":"session.updated","event_id":"evt-update","session":session["session"]})).await;
                assert_eq!(server_recv(&mut socket).await["type"], "response.create");
                server_send(&mut socket, json!({"type":"rate_limits.updated","event_id":"evt-limits","rate_limits":[]})).await;
                server_send(&mut socket, json!({"type":"response.done","event_id":"evt-end","response":{
                    "usage":{"input_tokens":3,"output_tokens":4,"total_tokens":7}
                }})).await;
                let _ = socket.recv().await;
            })
        }))).await;
    let (app, storage) = build_app_from_toml(&format!(
        r#"
[master_access_token]
enabled = true
tokens = ["Bearer live-master"]
[gateways.live]
kind = "live"
path = "/live/v1"
default = true
[api_key_pools.azure]
header_name = "api-key"
[[api_key_pools.azure.keys]]
label = "mock"
key = "mock-azure-key"
[gateways.live.providers.upstream]
format = "openai"
base_url = "http://{upstream}/openai/v1"
api_key_pool = "azure"
[[gateways.live.combos]]
id = "standard"
[[gateways.live.combos.targets]]
provider = "upstream"
model = "upstream-deployment"
"#
    ));
    let addr = spawn_tcp_router(app).await;
    let denied = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "model denied".into(),
            allowed_models: vec!["unrelated".into()],
            allowed_gateways: vec!["live".into()],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap();
    let uri = format!("ws://{addr}/v1/realtime?model=standard");
    assert!(
        matches!(connect_async(&uri).await.unwrap_err(), tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 401)
    );
    assert!(
        matches!(connect_async(format!("{uri}&key={}", denied.raw_key)).await.unwrap_err(),
        tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 403)
    );
    let mut request = uri.into_client_request().unwrap();
    request.headers_mut().insert(
        "sec-websocket-protocol",
        "realtime, openai-insecure-api-key.live-master"
            .parse()
            .unwrap(),
    );
    let (mut ws, response) = connect_async(request).await.unwrap();
    assert_eq!(response.headers()["sec-websocket-protocol"], "realtime");
    let created = client_event(&mut ws, "session.created").await;
    assert_eq!(created["session"]["model"], "standard");
    assert_eq!(created["event_id"], "evt-upstream");
    client_send(&mut ws,json!({"type":"session.update","session":{"type":"realtime","model":"standard","instructions":"Round trip"}})).await;
    assert_eq!(
        client_event(&mut ws, "session.updated").await["session"]["model"],
        "standard"
    );
    client_send(&mut ws, json!({"type":"response.create"})).await;
    assert_eq!(
        client_event(&mut ws, "rate_limits.updated").await["event_id"],
        "evt-limits"
    );
    assert_eq!(
        client_event(&mut ws, "response.done").await["response"]["usage"]["total_tokens"],
        7
    );
    ws.close(None).await.unwrap();
}
