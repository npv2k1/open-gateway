use axum::{
    body::Body,
    extract::{
        ws::{Message as AxumWsMsg, WebSocketUpgrade},
        Query, Request as AxumReq, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use futures::StreamExt;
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
    storage::{Storage, UsageLogFilter},
    tasks::TaskGateway,
    AppState, GatewayConfig,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex};
use tower::ServiceExt;

async fn spawn_tcp_router(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
        config_path: "tts-test.toml".into(),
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

#[derive(Clone, Default)]
struct EdgeMockState {
    ws_hits: Arc<AtomicUsize>,
    voices_hits: Arc<AtomicUsize>,
    reject_first_403: Arc<AtomicUsize>,
    captured_queries: Arc<Mutex<Vec<HashMap<String, String>>>>,
    captured_headers: Arc<Mutex<Vec<(String, String)>>>,
    captured_ssml: Arc<Mutex<Vec<String>>>,
}

fn edge_audio_frame(payload: &[u8]) -> Vec<u8> {
    let hdr = b"X-RequestId:abc\r\nContent-Type:audio/mpeg\r\nPath:audio\r\n";
    let mut frame = Vec::with_capacity(2 + hdr.len() + payload.len());
    frame.extend_from_slice(&(hdr.len() as u16).to_be_bytes());
    frame.extend_from_slice(hdr);
    frame.extend_from_slice(payload);
    frame
}

fn spawn_edge_mock(state: EdgeMockState) -> Router {
    Router::new()
        .route(
            "/consumer/speech/synthesize/readaloud/edge/v1",
            get(
                |State(st): State<EdgeMockState>,
                 Query(q): Query<HashMap<String, String>>,
                 headers: HeaderMap,
                 ws: WebSocketUpgrade| async move {
                    let hit = st.ws_hits.fetch_add(1, Ordering::SeqCst);
                    st.captured_queries.lock().await.push(q);
                    let origin = headers
                        .get("origin")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let ua = headers
                        .get("user-agent")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    st.captured_headers.lock().await.push((origin, ua));

                    if hit == 0 && st.reject_first_403.load(Ordering::SeqCst) == 1 {
                        let shifted =
                            (chrono::Utc::now() + chrono::Duration::seconds(900)).to_rfc2822();
                        return (
                            StatusCode::FORBIDDEN,
                            [(header::DATE, shifted)],
                            "Clock skew 403",
                        )
                            .into_response();
                    }

                    ws.on_upgrade(move |mut socket| async move {
                        let mut saw_config = false;
                        while let Some(Ok(msg)) = socket.next().await {
                            if let AxumWsMsg::Text(txt) = msg {
                                if txt.contains("Path:speech.config") {
                                    saw_config = true;
                                } else if txt.contains("Path:ssml") {
                                    st.captured_ssml.lock().await.push(txt.clone());
                                    if saw_config {
                                        let _ = socket
                                            .send(AxumWsMsg::Binary(edge_audio_frame(b"ID3")))
                                            .await;
                                        let _ = socket
                                            .send(AxumWsMsg::Binary(edge_audio_frame(b"MP3CHUNK")))
                                            .await;
                                    }
                                    let _ = socket
                                        .send(AxumWsMsg::Text("Path:turn.end\r\n".to_string()))
                                        .await;
                                    break;
                                }
                            }
                        }
                    })
                    .into_response()
                },
            ),
        )
        .route(
            "/consumer/speech/synthesize/readaloud/voices/list",
            get(|State(st): State<EdgeMockState>| async move {
                st.voices_hits.fetch_add(1, Ordering::SeqCst);
                Json(json!([
                    {
                        "Name": "Microsoft Server Speech (vi-VN, HoaiMyNeural)",
                        "ShortName": "vi-VN-HoaiMyNeural",
                        "Gender": "Female",
                        "Locale": "vi-VN",
                        "FriendlyName": "Microsoft HoaiMy Online (Natural) - Vietnamese"
                    },
                    {
                        "Name": "Microsoft Server Speech (en-US, AriaNeural)",
                        "ShortName": "en-US-AriaNeural",
                        "Gender": "Female",
                        "Locale": "en-US",
                        "FriendlyName": "Microsoft Aria Online (Natural) - English"
                    }
                ]))
            }),
        )
        .with_state(state)
}

type CapturedSynthRequests = Arc<Mutex<Vec<(Option<String>, Value)>>>;

#[derive(Clone, Default)]
struct GoogleMockState {
    synth_requests: CapturedSynthRequests,
    voices_hits: Arc<AtomicUsize>,
}

fn make_test_wav(pcm: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&24000u32.to_le_bytes());
    v.extend_from_slice(&48000u32.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    v.extend_from_slice(pcm);
    v
}

fn spawn_google_mock(state: GoogleMockState) -> Router {
    Router::new()
        .route(
            "/v1/text:synthesize",
            post(
                |State(st): State<GoogleMockState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    let api_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let enc = body["audioConfig"]["audioEncoding"]
                        .as_str()
                        .unwrap_or("MP3");
                    let raw = match enc {
                        "LINEAR16" => make_test_wav(b"ABCD"),
                        "OGG_OPUS" => b"OggS-CHUNK".to_vec(),
                        _ => b"G-MP3".to_vec(),
                    };
                    st.synth_requests.lock().await.push((api_key, body));
                    Json(json!({
                        "audioContent": base64::engine::general_purpose::STANDARD.encode(raw)
                    }))
                },
            ),
        )
        .route(
            "/v1/voices",
            get(|State(st): State<GoogleMockState>| async move {
                st.voices_hits.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "voices": [
                        {
                            "name": "vi-VN-Wavenet-A",
                            "languageCodes": ["vi-VN"],
                            "ssmlGender": "FEMALE"
                        },
                        {
                            "name": "en-US-Neural2-C",
                            "languageCodes": ["en-US"],
                            "ssmlGender": "FEMALE"
                        }
                    ]
                }))
            }),
        )
        .with_state(state)
}

#[tokio::test]
async fn edge_tts_ws_synthesis_403_retry_chunking_shorthand_and_voices_cache() {
    let edge_state = EdgeMockState::default();
    edge_state.reject_first_403.store(1, Ordering::SeqCst);
    let edge_addr = spawn_tcp_router(spawn_edge_mock(edge_state.clone())).await;

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 18820

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = false

[gateways.tts]
kind = "tts"
path = "/tts/v1"
default = true

[gateways.tts.providers.edge]
format = "edge_tts"
base_url = "http://{edge_addr}"
chromium_version = "131.0.2903.51"

[[gateways.tts.combos]]
id = "edge-default"
strategy = "priority"

[[gateways.tts.combos.targets]]
provider = "edge"
model = "vi-VN-HoaiMyNeural"
priority = 1
"#,
    );
    let (app, storage) = build_app_from_toml(&toml);

    // 1. Speech synthesis with XML chars & speed + 403 clock-skew retry
    let req = AxumReq::builder()
        .method("POST")
        .uri("/tts/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "edge-default",
                "input": "Hello & <world>",
                "voice": "vi-VN-HoaiMyNeural",
                "speed": 1.25,
                "response_format": "mp3"
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );
    let audio = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(audio.as_ref(), b"ID3MP3CHUNK");

    // 403 triggered retry => 2 WS handshakes
    assert_eq!(edge_state.ws_hits.load(Ordering::SeqCst), 2);
    let queries = edge_state.captured_queries.lock().await;
    assert_eq!(
        queries[1].get("Sec-MS-GEC-Version").map(String::as_str),
        Some("1-131.0.2903.51")
    );
    assert_eq!(queries[1].get("Sec-MS-GEC").map(String::len), Some(64));
    let hdrs = edge_state.captured_headers.lock().await;
    assert_eq!(
        hdrs[1].0,
        "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold"
    );
    assert!(hdrs[1].1.contains("Chrome/131.0.0.0"));
    assert!(hdrs[1].1.contains("Edg/131.0.0.0"));

    let ssml_sent = edge_state.captured_ssml.lock().await;
    assert!(ssml_sent[0].contains("Hello &amp; &lt;world&gt;"));
    assert!(ssml_sent[0].contains("rate='+25%'"));
    assert!(ssml_sent[0].contains("voice name='vi-VN-HoaiMyNeural'"));
    drop(queries);
    drop(hdrs);
    drop(ssml_sent);

    // 2. Non-MP3 format returns HTTP 400
    let bad_req = AxumReq::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "edge-default",
                "input": "Test format error",
                "response_format": "wav"
            })
            .to_string(),
        ))
        .unwrap();
    let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // 3. Long input splits into multiple SSML chunks and concatenates MP3
    let long_input = "This is a long sentence for chunked Edge TTS synthesis. ".repeat(75);
    let char_count = long_input.chars().count() as u64;
    let long_req = AxumReq::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "edge-default",
                "input": long_input,
                "voice": "alloy"
            })
            .to_string(),
        ))
        .unwrap();
    let long_resp = app.clone().oneshot(long_req).await.unwrap();
    assert_eq!(long_resp.status(), StatusCode::OK);
    let long_audio = axum::body::to_bytes(long_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert!(long_audio.len() >= b"ID3MP3CHUNK".len() * 2);
    let ssml_all = edge_state.captured_ssml.lock().await;
    assert!(ssml_all.last().unwrap().contains("en-US-AriaNeural"));

    // Usage logs record characters in prompt_tokens / total_tokens
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("tts".into()),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert!(logs.rows.iter().any(|r| r.prompt_tokens == char_count));

    // 4. Voices endpoint caches per base URL
    let v_req1 = AxumReq::builder()
        .method("GET")
        .uri("/_gateway/api/gateways/tts/voices?provider=edge")
        .body(Body::empty())
        .unwrap();
    let v_resp1 = app.clone().oneshot(v_req1).await.unwrap();
    assert_eq!(v_resp1.status(), StatusCode::OK);
    let v_body1: Value = serde_json::from_slice(
        &axum::body::to_bytes(v_resp1.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(v_body1["voices"].as_array().unwrap().len(), 2);
    assert_eq!(edge_state.voices_hits.load(Ordering::SeqCst), 1);

    let v_req2 = AxumReq::builder()
        .method("GET")
        .uri("/_gateway/api/gateways/tts/voices?provider=edge")
        .body(Body::empty())
        .unwrap();
    let v_resp2 = app.clone().oneshot(v_req2).await.unwrap();
    assert_eq!(v_resp2.status(), StatusCode::OK);
    assert_eq!(edge_state.voices_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn google_tts_formats_chunking_failover_cost_and_voices() {
    let g_state = GoogleMockState::default();
    let g_addr = spawn_tcp_router(spawn_google_mock(g_state.clone())).await;

    // Bind then drop listener on an unused port so Edge target fails immediately for failover test
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);

    let toml = format!(
        r#"
[server]
host = "127.0.0.1"
port = 18821

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = false

[gateways.tts]
kind = "tts"
path = "/tts/v1"
default = true

[gateways.tts.providers.edge_down]
format = "edge_tts"
base_url = "http://{dead_addr}"

[gateways.tts.providers.google]
format = "google_tts"
base_url = "http://{g_addr}"
api_key = "test-google-tts-key"

[[gateways.tts.combos]]
id = "google-speech"
strategy = "priority"

[[gateways.tts.combos.targets]]
provider = "google"
model = "vi-VN-Wavenet-A"
priority = 1

[[gateways.tts.combos]]
id = "resilient-speech"
strategy = "priority"

[[gateways.tts.combos.targets]]
provider = "edge_down"
model = "en-US-AriaNeural"
priority = 1

[[gateways.tts.combos.targets]]
provider = "google"
model = "en-US-Neural2-C"
priority = 2
"#
    );
    let (app, storage) = build_app_from_toml(&toml);

    // 1. WAV format + >5000 byte chunking stitches RIFF header properly
    let long_vi =
        "Xin chào thế giới văn bản tiếng Việt dài hơn năm nghìn bytes để kiểm tra cắt đoạn. "
            .repeat(70);
    assert!(long_vi.len() > 5000);
    let expected_chars = long_vi.chars().count();
    let wav_req = AxumReq::builder()
        .method("POST")
        .uri("/tts/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "google-speech",
                "input": long_vi,
                "voice": "vi-VN-Wavenet-A",
                "response_format": "wav",
                "speed": 1.1
            })
            .to_string(),
        ))
        .unwrap();
    let wav_resp = app.clone().oneshot(wav_req).await.unwrap();
    assert_eq!(wav_resp.status(), StatusCode::OK);
    assert_eq!(
        wav_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("audio/wav")
    );
    let wav_bytes = axum::body::to_bytes(wav_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    // Multiple chunks stitched -> PCM length > 4 bytes
    assert_eq!(&wav_bytes[44..52], b"ABCDABCD");

    // 2. Opus format directly on Google + languageCode derived + x-goog-api-key verified
    let opus_req = AxumReq::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "google-speech",
                "input": "Hello Opus from Google Cloud TTS!",
                "voice": "echo",
                "response_format": "opus"
            })
            .to_string(),
        ))
        .unwrap();
    let opus_resp = app.clone().oneshot(opus_req).await.unwrap();
    assert_eq!(opus_resp.status(), StatusCode::OK);
    assert_eq!(
        opus_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("audio/ogg")
    );

    // 3. Failover from dead edge_down -> google on MP3 request
    let failover_req = AxumReq::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "resilient-speech",
                "input": "Fallback to Google Cloud TTS!",
                "voice": "echo",
                "response_format": "mp3"
            })
            .to_string(),
        ))
        .unwrap();
    let failover_resp = app.clone().oneshot(failover_req).await.unwrap();
    assert_eq!(failover_resp.status(), StatusCode::OK);
    assert_eq!(
        failover_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );

    let captured = g_state.synth_requests.lock().await;
    assert_eq!(captured[0].0.as_deref(), Some("test-google-tts-key"));
    assert_eq!(captured[0].1["voice"]["languageCode"], "vi-VN");
    assert_eq!(captured[0].1["audioConfig"]["audioEncoding"], "LINEAR16");
    let opus_captured = &captured[captured.len() - 2].1;
    assert_eq!(opus_captured["voice"]["name"], "en-US-Neural2-D");
    assert_eq!(opus_captured["voice"]["languageCode"], "en-US");
    assert_eq!(opus_captured["audioConfig"]["audioEncoding"], "OGG_OPUS");
    let failover_captured = &captured.last().unwrap().1;
    assert_eq!(failover_captured["audioConfig"]["audioEncoding"], "MP3");

    // Verify catalog character pricing (16.0 / 1M * chars) + character count in usage logs
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            gateway: Some("tts".into()),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    let wav_log = logs
        .rows
        .iter()
        .find(|r| r.prompt_tokens == expected_chars as u64)
        .expect("usage log should record TTS character count");
    let expected_cost = (expected_chars as f64) * 16.0 / 1_000_000.0;
    assert!((wav_log.cost_usd - expected_cost).abs() < 1e-9);

    // 3. Voices list API for Google TTS
    let v_req = AxumReq::builder()
        .method("GET")
        .uri("/_gateway/api/gateways/tts/voices?provider=google")
        .body(Body::empty())
        .unwrap();
    let v_resp = app.clone().oneshot(v_req).await.unwrap();
    assert_eq!(v_resp.status(), StatusCode::OK);
    let v_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(v_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(v_json["voices"][0]["id"], "vi-VN-Wavenet-A");
    assert_eq!(v_json["voices"][0]["format"], "google_tts");
}
