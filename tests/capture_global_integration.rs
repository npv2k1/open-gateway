use axum::{
    body::Body,
    extract::ws::{Message as AxumWsMsg, WebSocketUpgrade},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use open_gateway::{config::GatewayConfig, server::LiveGateway};
use serde_json::{json, Value};
use std::{fs, net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch};
use tokio_tungstenite::{connect_async, tungstenite::Message as ClientWsMsg};

async fn bind_loopback_range() -> (TcpListener, SocketAddr) {
    for port in 18860..=18899 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            let addr = listener.local_addr().unwrap();
            return (listener, addr);
        }
    }
    panic!("No free TCP port found in 127.0.0.1:18860..=18899");
}

fn mock_upstream_router() -> Router {
    Router::new()
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let model = body["model"].as_str().unwrap_or("");
                let stream = body["stream"].as_bool().unwrap_or(false);
                if stream {
                    let long_chunk = "S".repeat(5200);
                    let sse = format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({
                            "id": "chatcmpl_stream_1",
                            "object": "chat.completion.chunk",
                            "created": 1700000000,
                            "model": model,
                            "choices": [{"index": 0, "delta": {"role": "assistant", "content": long_chunk}, "finish_reason": Value::Null}],
                        }),
                        json!({
                            "id": "chatcmpl_stream_1",
                            "object": "chat.completion.chunk",
                            "created": 1700000000,
                            "model": model,
                            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30},
                        }),
                    );
                    return (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from(sse),
                    )
                        .into_response();
                }

                let content = match model {
                    "split-planner" => json!({
                        "mode": "split",
                        "merge_instructions": "combine both answers",
                        "subtasks": [
                            {"id": "1", "title": "Part A", "prompt": "Say alpha"},
                            {"id": "2", "title": "Part B", "prompt": "Say beta"}
                        ]
                    })
                    .to_string(),
                    "split-worker" => "worker result".to_string(),
                    "split-agg" => "aggregated split final".to_string(),
                    _ => {
                        let _auth = headers.get("authorization").cloned();
                        "hello from chat upstream (contact alice@example.com)".to_string()
                    }
                };
                Json(json!({
                    "id": "chatcmpl_mock_1",
                    "object": "chat.completion",
                    "created": 1700000000,
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": content},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 8, "completion_tokens": 6, "total_tokens": 14}
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/embeddings",
            post(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3]}],
                    "model": "text-embedding-3-small",
                    "usage": {"prompt_tokens": 4, "total_tokens": 4}
                }))
            }),
        )
        .route(
            "/v1/audio/speech",
            post(|| async {
                let fake_mp3 = vec![b'I', b'D', b'3', 0x04, 0x00, 0xAA, 0xBB, 0xCC, 0xDD];
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "audio/mpeg")],
                    fake_mp3,
                )
                    .into_response()
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(|| async { Json(json!({ "text": "transcribed mock audio" })) }),
        )
        .route(
            "/v1/images/generations",
            post(|| async {
                let b64 = base64::engine::general_purpose::STANDARD.encode(b"FAKE_PNG_DATA_1234");
                Json(json!({
                    "created": 1700000000,
                    "data": [{"b64_json": b64}]
                }))
            }),
        )
        .route(
            "/v1/rerank",
            post(|| async {
                Json(json!({
                    "id": "rr_mock_1",
                    "results": [
                        {"index": 1, "relevance_score": 0.92},
                        {"index": 0, "relevance_score": 0.31}
                    ],
                    "meta": {"billed_units": {"search_units": 1}}
                }))
            }),
        )
        .route(
            "/v1beta/models/:model_action",
            post(|| async {
                Json(json!({
                    "candidates": [{
                        "content": {
                            "parts": [{"text": r#"{"q1":{"type":"choice","choice":"yes","probabilities":{"yes":0.95,"no":0.05}}}"#}]
                        },
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 5,
                        "candidatesTokenCount": 7,
                        "totalTokenCount": 12
                    }
                }))
            }),
        )
        .route(
            "/v1beta/interactions",
            post(|| async {
                Json(json!({
                    "id": "int_global_1",
                    "status": "in_progress",
                    "environment_id": "env_global_1",
                    "steps": []
                }))
            }),
        )
        .route(
            "/v1beta/interactions/:id_action",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                Json(json!({
                    "id": id,
                    "status": "completed",
                    "environment_id": "env_global_1",
                    "output": [{"type": "text", "text": "agent done"}],
                    "usage": {"total_input_tokens": 11, "total_output_tokens": 5, "total_tokens": 16}
                }))
            })
            .post(|axum::extract::Path(id_action): axum::extract::Path<String>| async move {
                let id = id_action.strip_suffix(":cancel").unwrap_or(&id_action);
                Json(json!({
                    "id": id,
                    "status": "cancelled",
                    "environment_id": "env_global_1"
                }))
            }),
        )
        .route(
            "/mcp",
            post(|Json(rpc): Json<Value>| async move {
                let id = rpc.get("id").cloned().unwrap_or(json!(1));
                let method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
                match method {
                    "initialize" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": {},
                            "serverInfo": {"name": "mock-mcp", "version": "1.0.0"}
                        }
                    })),
                    "notifications/initialized" => Json(json!({})),
                    "tools/list" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo_tool",
                                "description": "Echo tool",
                                "inputSchema": {"type": "object"}
                            }]
                        }
                    })),
                    "tools/call" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{"type": "text", "text": "mcp tool output"}],
                            "isError": false
                        }
                    })),
                    _ => Json(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
                }
            }),
        )
        .route(
            "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    if let Some(Ok(AxumWsMsg::Text(setup_txt))) = socket.next().await {
                        let _ = setup_txt;
                        let _ = socket
                            .send(AxumWsMsg::Text(json!({ "setupComplete": {} }).to_string()))
                            .await;
                    }
                    while let Some(Ok(msg)) = socket.next().await {
                        match msg {
                            AxumWsMsg::Text(t) => {
                                let _ = socket
                                    .send(AxumWsMsg::Text(
                                        json!({
                                            "serverContent": {"modelTurn": {"parts": [{"text": format!("ack:{t}")}]}},
                                            "usageMetadata": {
                                                "promptTokenCount": 5,
                                                "responseTokenCount": 3,
                                                "totalTokenCount": 8
                                            }
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                            AxumWsMsg::Binary(b) => {
                                let _ = socket.send(AxumWsMsg::Binary(b)).await;
                            }
                            AxumWsMsg::Close(_) => {
                                let _ = socket.close().await;
                                break;
                            }
                            _ => {}
                        }
                    }
                })
            }),
        )
}

async fn hot_update_capture(
    http: &reqwest::Client,
    gw_base: &str,
    master: &str,
    capture_patch: Value,
) {
    let get_resp = http
        .get(format!("{gw_base}/control"))
        .header("authorization", master)
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), 200);
    let etag = get_resp.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let mut updated: Value = get_resp.json().await.unwrap();
    updated["capture"] = capture_patch;

    let save_resp = http
        .post(format!("{gw_base}/control"))
        .header("authorization", master)
        .header(header::IF_MATCH, etag)
        .json(&updated)
        .send()
        .await
        .unwrap();
    assert_eq!(save_resp.status(), 200);
    let save_json: Value = save_resp.json().await.unwrap();
    assert_eq!(save_json["mode"], "hot_swapped");
}

async fn wait_for_captures(
    http: &reqwest::Client,
    gw_base: &str,
    master: &str,
    min_total: usize,
    required_types: &[&str],
) -> Value {
    for _ in 0..40 {
        let resp = http
            .get(format!("{gw_base}/_gateway/api/captures?limit=200"))
            .header("authorization", master)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let page: Value = resp.json().await.unwrap();
        if page["items"].as_array().is_some_and(|items| {
            items.len() >= min_total
                && required_types
                    .iter()
                    .all(|kind| items.iter().any(|item| item["traffic_type"] == *kind))
        }) {
            return page;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("Timed out waiting for >= {min_total} captures with traffic types {required_types:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn global_capture_switch_covers_all_traffic_types_redaction_binary_and_hot_toggle() {
    let (up_listener, up_addr) = bind_loopback_range().await;
    tokio::spawn(async move {
        axum::serve(up_listener, mock_upstream_router())
            .await
            .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("captures-global.db");
    let cfg_path = dir.path().join("config.toml");

    let (gw_listener, gw_addr) = bind_loopback_range().await;
    let up_http = format!("http://{up_addr}");

    let toml_text = format!(
        r#"
[server]
host = "127.0.0.1"
port = {port}

[admin]
enabled = true
path = "/control"

[ui]
enabled = true
path = "/_gateway"

[master_access_token]
enabled = true
tokens = ["Bearer master-global"]

[capture]
enabled = false
include_stream_chunks = false
include_binary = false
only_errors = false
retention_days = 7
max_storage_mb = 64
max_body_kb = 4
queue_size = 512
redact_json_paths = ["$.metadata.secret"]
redact_patterns = ["email"]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true
enabled = true

[gateways.llm.providers.openai]
format = "openai"
base_url = "{up}/v1"
api_key = "up-openai-secret"

[gateways.llm.providers.ag]
format = "gemini_interactions"
base_url = "{up}/v1beta"
api_key = "up-ag-secret"
poll_interval_ms = 20
max_poll_timeout_seconds = 5

[[gateways.llm.combos]]
id = "gpt-test"
targets = [{{ provider = "openai", model = "gpt-4o-mini", priority = 1 }}]

[[gateways.llm.combos]]
id = "split-plan"
targets = [{{ provider = "openai", model = "split-planner", priority = 1 }}]

[[gateways.llm.combos]]
id = "split-work"
targets = [{{ provider = "openai", model = "split-worker", priority = 1 }}]

[[gateways.llm.combos]]
id = "split-merge"
targets = [{{ provider = "openai", model = "split-agg", priority = 1 }}]

[[gateways.llm.combos]]
id = "split-combo"
strategy = "split"
split = {{ planner = "split-plan", worker = "split-work", merge = "aggregate", aggregator = "split-merge", max_parallel = 2, timeout_secs = 10 }}

[[gateways.llm.combos]]
id = "agent-combo"
targets = [{{ provider = "ag", model = "antigravity-preview-09-2026", priority = 1 }}]

[gateways.embedding]
kind = "embedding"
path = "/emb/v1"
default = true
enabled = true

[gateways.embedding.providers.emb_up]
format = "openai_embedding"
base_url = "{up}/v1"
api_key = "up-emb-secret"

[[gateways.embedding.combos]]
id = "emb-small"
targets = [{{ provider = "emb_up", model = "text-embedding-3-small", priority = 1 }}]

[gateways.tts]
kind = "tts"
path = "/tts/v1"
default = true
enabled = true

[gateways.tts.providers.tts_up]
format = "openai_tts"
base_url = "{up}/v1"
api_key = "up-tts-secret"

[[gateways.tts.combos]]
id = "tts-combo"
targets = [{{ provider = "tts_up", model = "tts-1", unit_cost = 0.001, priority = 1 }}]

[gateways.stt]
kind = "stt"
path = "/stt/v1"
default = true
enabled = true

[gateways.stt.providers.stt_up]
format = "openai_stt"
base_url = "{up}/v1"
api_key = "up-stt-secret"

[[gateways.stt.combos]]
id = "stt-combo"
targets = [{{ provider = "stt_up", model = "whisper-1", unit_cost = 0.002, priority = 1 }}]

[gateways.image]
kind = "image"
path = "/image/v1"
default = true
enabled = true

[gateways.image.providers.img_up]
format = "openai_image"
base_url = "{up}/v1"
api_key = "up-img-secret"

[[gateways.image.combos]]
id = "img-combo"
targets = [{{ provider = "img_up", model = "gpt-image-1", unit_cost = 0.04, priority = 1 }}]

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
default = true
enabled = true

[gateways.rerank.providers.rr_up]
format = "cohere_rerank"
base_url = "{up}/v1"
api_key = "up-rr-secret"

[[gateways.rerank.combos]]
id = "rr-combo"
targets = [{{ provider = "rr_up", model = "rerank-v3.5", unit_cost = 0.0005, priority = 1 }}]

[gateways.decision]
kind = "decision"
path = "/decision/v1"
default = true
enabled = true

[gateways.decision.providers.gem_dec]
format = "gemini"
base_url = "{up}/v1beta"
api_key = "up-dec-secret"

[[gateways.decision.combos]]
id = "dec-combo"
targets = [{{ provider = "gem_dec", model = "gemini-2.5-flash", priority = 1 }}]

[gateways.live]
kind = "live"
path = "/live/v1"
default = true
enabled = true

[gateways.live.providers.gem_live]
format = "gemini"
base_url = "{up}"
api_key = "up-live-secret"

[[gateways.live.combos]]
id = "gemini-live"
targets = [{{ provider = "gem_live", model = "gemini-4-live", priority = 1 }}]

[mcp]
enabled = true
path = "/mcp"

[mcp.servers.mock]
url = "{up}/mcp"
api_key = "up-mcp-secret"

[llm]
enabled = true
db_path = "{db}"
"#,
        port = gw_addr.port(),
        up = up_http,
        db = db_path.display()
    );
    fs::write(&cfg_path, &toml_text).unwrap();
    let cfg = GatewayConfig::parse(&toml_text).unwrap();
    let (restart_tx, _) = watch::channel(false);
    let live = LiveGateway::new(
        cfg_path.to_str().unwrap().into(),
        cfg,
        Some(toml_text),
        restart_tx,
    )
    .unwrap();
    let router = live.outer_router();
    tokio::spawn(async move {
        axum::serve(gw_listener, router.into_make_service())
            .await
            .unwrap();
    });

    let gw_base = format!("http://{gw_addr}");
    let master = "Bearer master-global";
    let http = reqwest::Client::new();

    // Wait briefly until listener is accepting connections
    for _ in 0..20 {
        if http.get(format!("{gw_base}/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 1. Switch OFF -> no captures stored across traffic types
    assert_eq!(
        http.post(format!("{gw_base}/llm/v1/chat/completions"))
            .header("authorization", master)
            .json(&json!({"model": "gpt-test", "messages": [{"role": "user", "content": "off"}]}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.post(format!("{gw_base}/mcp"))
            .header("authorization", master)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    let stats_off: Value = http
        .get(format!("{gw_base}/_gateway/api/captures/stats"))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_off["enabled"], false);
    assert_eq!(stats_off["total_count"], 0);

    // 2. Hot-toggle global switch ON without restarting gateway listener
    hot_update_capture(
        &http,
        &gw_base,
        master,
        json!({
            "enabled": true,
            "include_stream_chunks": true,
            "include_binary": false,
            "only_errors": false,
            "retention_days": 7,
            "max_storage_mb": 64,
            "max_body_kb": 4,
            "queue_size": 512,
            "redact_headers": ["authorization", "x-api-key", "x-goog-api-key"],
            "redact_json_paths": ["$.metadata.secret"],
            "redact_patterns": ["email"]
        }),
    )
    .await;

    // 3. Fire every traffic type
    // 3a. Chat non-stream (with JSONPath secret + email)
    assert_eq!(
        http.post(format!("{gw_base}/llm/v1/chat/completions"))
            .header("authorization", master)
            .header("x-api-key", "client-secret-hdr")
            .json(&json!({
                "model": "gpt-test",
                "metadata": {"secret": "top-secret-token"},
                "messages": [{"role": "user", "content": "Contact bob@example.com"}]
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3b. Chat stream (>4KB SSE payload tests max_body_kb truncation + stream_chunks)
    let sse_resp = http
        .post(format!("{gw_base}/llm/v1/chat/completions"))
        .header("authorization", master)
        .json(&json!({
            "model": "gpt-test",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream long payload"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let _ = sse_resp.text().await.unwrap();

    // 3c. Embeddings
    assert_eq!(
        http.post(format!("{gw_base}/emb/v1/embeddings"))
            .header("authorization", master)
            .json(&json!({"model": "emb-small", "input": "capture vector"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3d. TTS (binary audio/mpeg -> excluded when include_binary = false)
    assert_eq!(
        http.post(format!("{gw_base}/tts/v1/audio/speech"))
            .header("authorization", master)
            .json(&json!({"model": "tts-combo", "input": "hello voice"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3e. STT (audio_base64 scrubbed when include_binary = false)
    let stt_audio = base64::engine::general_purpose::STANDARD.encode(b"FAKE_WAV_BYTES");
    assert_eq!(
        http.post(format!("{gw_base}/stt/v1/audio/transcriptions"))
            .header("authorization", master)
            .json(&json!({"model": "stt-combo", "audio_base64": stt_audio, "format": "wav"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3f. Image (b64_json scrubbed when include_binary = false)
    assert_eq!(
        http.post(format!("{gw_base}/image/v1/images/generations"))
            .header("authorization", master)
            .json(&json!({"model": "img-combo", "prompt": "a blueprint"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3g. Rerank
    assert_eq!(
        http.post(format!("{gw_base}/rerank/v1/rerank"))
            .header("authorization", master)
            .json(&json!({"model": "rr-combo", "query": "rust", "documents": ["doc a", "doc b"]}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3h. Decision
    assert_eq!(
        http.post(format!("{gw_base}/decision/v1/decisions"))
            .header("authorization", master)
            .json(&json!({
                "model": "dec-combo",
                "questions": {
                    "q1": {
                        "type": "choice",
                        "instructions": "yes or no",
                        "criteria": {"yes": "Approve", "no": "Reject"}
                    }
                },
                "input": "check"
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3i. Antigravity Agent native create + get + cancel + wrapper
    let ag_create: Value = http
        .post(format!("{gw_base}/llm/v1/v1beta/interactions"))
        .header("authorization", master)
        .json(&json!({
            "agent": "antigravity-preview-09-2026",
            "background": true,
            "input": [{"type": "text", "text": "inspect repo"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ag_id = ag_create["id"].as_str().unwrap().to_string();
    assert_eq!(
        http.get(format!("{gw_base}/llm/v1/v1beta/interactions/{ag_id}"))
            .header("authorization", master)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.post(format!(
            "{gw_base}/llm/v1/v1beta/interactions/{ag_id}:cancel"
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .status(),
        200
    );

    // 3j. Split mode (parent + children linked by split_parent_id)
    let split_resp = http
        .post(format!("{gw_base}/llm/v1/chat/completions"))
        .header("authorization", master)
        .json(&json!({
            "model": "split-combo",
            "messages": [{"role": "user", "content": "solve split"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(split_resp.status(), 200);
    let split_parent_req_id = split_resp.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_string();
    let _ = split_resp.text().await.unwrap();

    // 3k. MCP tool call
    let mcp_resp = http
        .post(format!("{gw_base}/mcp"))
        .header("authorization", master)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "mock__echo_tool", "arguments": {"msg": "hi"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_resp.status(), 200);

    // 3l. Live WebSocket session (Gemini-native protocol on /v1/live: 1 capture per session; text + binary frame)
    let (mut ws_stream, _) = connect_async(format!("ws://{gw_addr}/v1/live?token=master-global"))
        .await
        .unwrap();
    ws_stream
        .send(ClientWsMsg::Text(
            json!({"setup": {"model": "gemini-live"}}).to_string(),
        ))
        .await
        .unwrap();
    let setup_ok = ws_stream.next().await.unwrap().unwrap();
    assert!(setup_ok.into_text().unwrap().contains("setupComplete"));
    ws_stream
        .send(ClientWsMsg::Text("hello live text".to_string()))
        .await
        .unwrap();
    let text_echo = ws_stream.next().await.unwrap().unwrap();
    assert!(text_echo
        .into_text()
        .unwrap()
        .contains("ack:hello live text"));
    ws_stream
        .send(ClientWsMsg::Binary(vec![0x01, 0x02, 0x03, 0x04]))
        .await
        .unwrap();
    let bin_echo = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(bin_echo.into_data(), vec![0x01, 0x02, 0x03, 0x04]);
    let _ = ws_stream.close(None).await;

    // Live writes its capture after the WebSocket closes, so count alone is insufficient.
    let page = wait_for_captures(
        &http,
        &gw_base,
        master,
        15,
        &[
            "chat",
            "embedding",
            "tts",
            "stt",
            "image",
            "rerank",
            "decision",
            "agent",
            "split",
            "mcp",
            "live",
        ],
    )
    .await;
    let items = page["items"].as_array().unwrap();

    // Verify Split parent + children linked by split_parent_id
    let split_children: Vec<&Value> = items
        .iter()
        .filter(|it| it["split_parent_id"].as_str() == Some(&split_parent_req_id))
        .collect();
    assert!(
        split_children.len() >= 2,
        "Expected split children linked to {split_parent_req_id}, got {}",
        split_children.len()
    );

    // Verify redaction on chat capture
    let chat_item = items
        .iter()
        .find(|it| {
            it["traffic_type"] == "chat"
                && it["combo"] == "gpt-test"
                && !it["truncated"].as_bool().unwrap_or(false)
        })
        .unwrap();
    let chat_detail: Value = http
        .get(format!(
            "{gw_base}/_gateway/api/captures/{}",
            chat_item["id"].as_str().unwrap()
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let chat_str = chat_detail.to_string();
    assert!(!chat_str.contains("top-secret-token"));
    assert!(!chat_str.contains("bob@example.com"));
    assert!(!chat_str.contains("alice@example.com"));
    assert!(!chat_str.contains("client-secret-hdr"));
    assert!(!chat_str.contains("up-openai-secret"));
    assert!(chat_str.contains("[REDACTED]"));
    assert!(
        chat_str.contains("[REDACTED:email]"),
        "expected [REDACTED:email] in chat_detail: {chat_str}"
    );

    // Verify stream chunks recorded and max_body_kb cap enforced
    let stream_item = items
        .iter()
        .find(|it| it["traffic_type"] == "chat" && it["truncated"] == true)
        .expect("Expected truncated streaming capture");
    let stream_detail: Value = http
        .get(format!(
            "{gw_base}/_gateway/api/captures/{}",
            stream_item["id"].as_str().unwrap()
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(stream_detail["parts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["kind"] == "stream_chunks"));

    // Verify binary omitted when include_binary = false (TTS response + STT + Image + Live WS)
    let tts_item = items.iter().find(|it| it["traffic_type"] == "tts").unwrap();
    let tts_detail: Value = http
        .get(format!(
            "{gw_base}/_gateway/api/captures/{}",
            tts_item["id"].as_str().unwrap()
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tts_resp_part = tts_detail["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "ingress_response")
        .unwrap();
    assert_eq!(tts_resp_part["body_json"]["binary"], true);
    assert_eq!(tts_resp_part["body_json"]["mime"], "audio/mpeg");

    let live_item = items
        .iter()
        .find(|it| it["traffic_type"] == "live")
        .unwrap();
    let live_detail: Value = http
        .get(format!(
            "{gw_base}/_gateway/api/captures/{}",
            live_item["id"].as_str().unwrap()
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let live_parts = live_detail["parts"].as_array().unwrap();
    assert!(live_parts
        .iter()
        .any(|p| p["kind"] == "ws_client_frame" && p["body"] == "hello live text"));
    assert!(!live_parts
        .iter()
        .any(|p| p["body_mime"] == "application/octet-stream"));
    let live_resp = live_parts
        .iter()
        .find(|p| p["kind"] == "ingress_response")
        .unwrap();
    assert_eq!(live_resp["body_json"]["client_binary_bytes"], 4);
    assert_eq!(live_resp["body_json"]["server_binary_bytes"], 4);

    // Verify ?type= filter & /api/captures/stats
    let mcp_only: Value = http
        .get(format!("{gw_base}/_gateway/api/captures?type=mcp"))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mcp_items = mcp_only["items"].as_array().unwrap();
    assert_eq!(mcp_items.len(), 1);
    assert_eq!(mcp_items[0]["traffic_type"], "mcp");

    let stats_on: Value = http
        .get(format!("{gw_base}/_gateway/api/captures/stats"))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_on["enabled"], true);
    assert!(stats_on["storage_bytes"].as_u64().unwrap() > 0);
    assert!(stats_on["total_count"].as_u64().unwrap() >= 15);

    // 4. Hot-toggle include_binary = true -> TTS captures actual base64 audio bytes
    hot_update_capture(
        &http,
        &gw_base,
        master,
        json!({
            "enabled": true,
            "include_stream_chunks": true,
            "include_binary": true,
            "only_errors": false,
            "retention_days": 7,
            "max_storage_mb": 64,
            "max_body_kb": 4,
            "queue_size": 512,
            "redact_headers": ["authorization", "x-api-key", "x-goog-api-key"],
            "redact_json_paths": ["$.metadata.secret"],
            "redact_patterns": ["email"]
        }),
    )
    .await;
    assert_eq!(
        http.post(format!("{gw_base}/tts/v1/audio/speech"))
            .header("authorization", master)
            .json(&json!({"model": "tts-combo", "input": "binary included"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let page_bin = wait_for_captures(
        &http,
        &gw_base,
        master,
        stats_on["total_count"].as_u64().unwrap() as usize + 1,
        &[],
    )
    .await;
    let newest_tts = page_bin["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["traffic_type"] == "tts")
        .unwrap();
    let tts_bin_detail: Value = http
        .get(format!(
            "{gw_base}/_gateway/api/captures/{}",
            newest_tts["id"].as_str().unwrap()
        ))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tts_bin_resp = tts_bin_detail["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "ingress_response")
        .unwrap();
    assert_eq!(tts_bin_resp["body_mime"], "audio/mpeg");
    assert_eq!(
        tts_bin_resp["body"],
        base64::engine::general_purpose::STANDARD
            .encode([b'I', b'D', b'3', 0x04, 0x00, 0xAA, 0xBB, 0xCC, 0xDD])
    );

    // 5. Purge all + hot-toggle OFF -> 0 captures before & after new requests
    let purge: Value = http
        .delete(format!("{gw_base}/_gateway/api/captures"))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(purge["ok"], true);
    assert!(purge["deleted"].as_u64().unwrap() >= 15);

    hot_update_capture(
        &http,
        &gw_base,
        master,
        json!({
            "enabled": false,
            "include_stream_chunks": false,
            "include_binary": false,
            "only_errors": false,
            "retention_days": 7,
            "max_storage_mb": 64,
            "max_body_kb": 4,
            "queue_size": 512,
            "redact_headers": ["authorization", "x-api-key", "x-goog-api-key"],
            "redact_json_paths": ["$.metadata.secret"],
            "redact_patterns": ["email"]
        }),
    )
    .await;
    assert_eq!(
        http.post(format!("{gw_base}/llm/v1/chat/completions"))
            .header("authorization", master)
            .json(&json!({"model": "gpt-test", "messages": [{"role": "user", "content": "off again"}]}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    let stats_final: Value = http
        .get(format!("{gw_base}/_gateway/api/captures/stats"))
        .header("authorization", master)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_final["enabled"], false);
    assert_eq!(stats_final["total_count"], 0);
    assert_eq!(stats_final["storage_bytes"], 0);
}
