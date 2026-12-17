use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{
    routing::{get, post},
    Json, Router,
};
use futures::{SinkExt, StreamExt};
use open_gateway::llm::catalog::builtin_provider_catalog;
use open_gateway::server::LiveGateway;
use open_gateway::storage::captures::{CaptureDetail, CaptureFilter};
use open_gateway::storage::{Storage, UsageLogFilter};
use open_gateway::GatewayConfig;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tower::ServiceExt;

struct TestServer {
    addr: String,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_server(app: Router) -> TestServer {
    let mut listener = None;
    for port in (18850..=18899).chain(18800..=18849) {
        if let Ok(bound) = TcpListener::bind(("127.0.0.1", port)).await {
            listener = Some(bound);
            break;
        }
    }
    let listener = listener.expect("a loopback port in 18800-18899");
    let addr = listener.local_addr().unwrap().to_string();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    TestServer {
        addr,
        shutdown: Some(tx),
    }
}

async fn wait_for_capture_count(storage: &Storage, min_count: usize) {
    for _ in 0..150 {
        if storage
            .list_captures(&CaptureFilter::default())
            .unwrap()
            .items
            .len()
            >= min_count
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn capture_contains_text(detail: &CaptureDetail, needle: &str) -> bool {
    detail
        .parts
        .iter()
        .any(|part| part.body.contains(needle) || part.headers.to_string().contains(needle))
}

async fn post_json(app: &Router, path: &str, token: &str, body: Value) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn responses_mcp_tool_loop_and_capture() {
    let mock_app = Router::new()
        .route(
            "/mcp/tools",
            post(|Json(rpc): Json<Value>| async move {
                let result = match rpc["method"].as_str().unwrap() {
                    "tools/list" => json!({
                        "tools": [{
                            "name": "echo_tool",
                            "description": "Echo back bundle input",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "text": { "type": "string" } }
                            }
                        }]
                    }),
                    "tools/call" => {
                        let text = rpc["params"]["arguments"]["text"]
                            .as_str()
                            .unwrap_or("empty");
                        json!({
                            "content": [{ "type": "text", "text": format!("mcp-echo:{text}") }]
                        })
                    }
                    other => panic!("unexpected MCP method {other}"),
                };
                let envelope = json!({"jsonrpc": "2.0", "id": rpc["id"], "result": result});
                if rpc["method"] == "tools/call" {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        format!("event: message\ndata: {envelope}\n\n"),
                    )
                        .into_response()
                } else {
                    Json(envelope).into_response()
                }
            }),
        )
        .route(
            "/openai/chat/completions",
            post(|Json(req): Json<Value>| async move {
                assert!(req.get("mcp").is_none());
                let messages = req["messages"].as_array().unwrap();
                let tool_msg = messages.iter().find(|m| m["role"] == "tool");
                let (message, finish_reason) = if let Some(tool) = tool_msg {
                    let tool_raw = tool["content"].as_str().unwrap_or("");
                    (
                        json!({
                            "role": "assistant",
                            "content": format!("final-from-responses:{tool_raw}")
                        }),
                        "stop",
                    )
                } else {
                    let has_mcp_tool = req["tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|t| t["function"]["name"] == "mock__echo_tool");
                    assert!(has_mcp_tool, "expected mock__echo_tool in {}", req["tools"]);
                    (
                        json!({
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_resp_mcp_1",
                                "type": "function",
                                "function": {
                                    "name": "mock__echo_tool",
                                    "arguments": "{\"text\":\"hello-bundle\"}"
                                }
                            }]
                        }),
                        "tool_calls",
                    )
                };
                Json(json!({
                    "id": "chatcmpl-resp-mcp",
                    "object": "chat.completion",
                    "model": "gpt-mock",
                    "choices": [{ "index": 0, "message": message, "finish_reason": finish_reason }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
            }),
        );

    let mock = spawn_server(mock_app).await;
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bundle-resp-mcp.db");
    let config = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = "{}"

[master_access_token]
enabled = true
tokens = ["Bearer bundle-master"]

[responses]
retention_days = 7

[capture]
enabled = true

[mcp]
enabled = true

[mcp.servers.mock]
url = "http://{}/mcp/tools"

[gateways.chat]
kind = "llm"
path = "/chat/v1"
default = true

[gateways.chat.providers.oa]
format = "openai"
base_url = "http://{}/openai"
api_key = "sk-oa-secret"

[[gateways.chat.combos]]
id = "combo-resp-mcp"
[[gateways.chat.combos.targets]]
provider = "oa"
model = "gpt-mock"
supports_tools = true
"#,
        db_path.display(),
        mock.addr,
        mock.addr
    ))
    .unwrap();

    let (tx, _) = watch::channel(false);
    let live = LiveGateway::new("bundle-resp-mcp.toml".into(), config, None, tx).unwrap();
    let app = live.outer_router();
    let storage = Storage::open(db_path.to_str().unwrap()).unwrap();

    // 1. Non-stream Responses request with inline `mcp` override and `store: true`
    let resp = post_json(
        &app,
        "/chat/v1/responses",
        "bundle-master",
        json!({
            "model": "combo-resp-mcp",
            "input": "Please call echo_tool",
            "store": true,
            "mcp": { "servers": ["mock"], "max_steps": 4 }
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["status"], "completed", "{parsed}");
    let out_text = parsed["output"][0]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(out_text.contains("final-from-responses:"), "{parsed}");
    assert!(out_text.contains("mcp-echo:hello-bundle"), "{parsed}");

    // 1 parent + 2 child MCP step captures should persist asynchronously
    wait_for_capture_count(&storage, 3).await;
    let list = storage.list_captures(&CaptureFilter::default()).unwrap();
    let parent = list
        .items
        .iter()
        .find(|item| item.request_id == parsed["id"].as_str().unwrap())
        .expect("responses parent capture");
    assert_eq!(parent.traffic_type, "responses");
    let parent_detail = storage.get_capture(&parent.id).unwrap().unwrap();
    assert!(
        parent_detail
            .parts
            .iter()
            .any(|part| part.kind == "mcp_tool_call"),
        "expected mcp_tool_call part in parent capture"
    );
    assert!(
        parent_detail
            .parts
            .iter()
            .any(|part| part.kind == "mcp_tool_loop_trace"),
        "expected mcp_tool_loop_trace part in parent capture"
    );
    let children: Vec<_> = list
        .items
        .iter()
        .filter(|item| item.split_parent_id.as_deref() == Some(&parent.request_id))
        .collect();
    assert_eq!(
        children.len(),
        2,
        "expected 2 child captures linked via split_parent_id"
    );

    // Verify usage logs also record parent/child relationship
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            tool_loop_parent_id: Some(parent.request_id.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(logs.total, 2);

    // 2. Streaming Responses request with inline `mcp` override
    let stream_resp = post_json(
        &app,
        "/chat/v1/responses",
        "bundle-master",
        json!({
            "model": "combo-resp-mcp",
            "input": "Stream via echo_tool",
            "stream": true,
            "store": true,
            "mcp": { "servers": ["mock"], "max_steps": 4 }
        }),
    )
    .await;
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let ct = stream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/event-stream"), "content-type was {ct}");
    let sse_bytes = to_bytes(stream_resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("response.completed"), "{sse_text}");
    assert!(sse_text.contains("mcp-echo:hello-bundle"), "{sse_text}");

    wait_for_capture_count(&storage, 6).await;
    let before_ephemeral = storage
        .list_captures(&CaptureFilter::default())
        .unwrap()
        .items
        .len();

    // 3. `store: false` suppresses capture persistence for BOTH Responses parent and MCP child steps
    let no_store_resp = post_json(
        &app,
        "/chat/v1/responses",
        "bundle-master",
        json!({
            "model": "combo-resp-mcp",
            "input": "Ephemeral turn",
            "store": false,
            "mcp": { "servers": ["mock"] }
        }),
    )
    .await;
    assert_eq!(no_store_resp.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after_ephemeral = storage
        .list_captures(&CaptureFilter::default())
        .unwrap()
        .items
        .len();
    assert_eq!(
        after_ephemeral, before_ephemeral,
        "store=false must suppress parent and child MCP captures"
    );
}

#[tokio::test]
async fn live_realtime_capture_redaction_and_audio_policy() {
    let upstream_app = Router::new().route(
        "/v1/realtime",
        get(|ws: WebSocketUpgrade| async move {
            ws.protocols(["realtime"])
                .on_upgrade(|mut socket| async move {
                    let created = json!({
                        "type": "session.created",
                        "event_id": "evt_up_created",
                        "session": { "id": "sess_up_1", "model": "gpt-realtime" }
                    });
                    if socket
                        .send(AxumWsMsg::Text(created.to_string()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    while let Some(Ok(msg)) = socket.next().await {
                        let AxumWsMsg::Text(text) = msg else {
                            if matches!(msg, AxumWsMsg::Close(_)) {
                                break;
                            }
                            continue;
                        };
                        let val: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                        if val["type"] == "response.create" {
                            for evt in [
                                json!({
                                    "type": "response.output_text.delta",
                                    "delta": "hello from realtime upstream"
                                }),
                                json!({
                                    "type": "response.output_audio.delta",
                                    "delta": "QVVESU9fT1VUX1BDTTE2IQ=="
                                }),
                                json!({
                                    "type": "response.done",
                                    "response": {
                                        "id": "resp_rt_1",
                                        "status": "completed",
                                        "usage": {
                                            "input_tokens": 11,
                                            "output_tokens": 7,
                                            "total_tokens": 18,
                                            "input_token_details": { "audio_tokens": 5 },
                                            "output_token_details": { "audio_tokens": 3 }
                                        }
                                    }
                                }),
                            ] {
                                if socket.send(AxumWsMsg::Text(evt.to_string())).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                })
        }),
    );

    let upstream = spawn_server(upstream_app).await;
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bundle-live-rt.db");
    let config = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = "{}"

[master_access_token]
enabled = true
tokens = ["Bearer bundle-master"]

[capture]
enabled = true
include_binary = false

[gateways.live]
kind = "live"
default = true

[gateways.live.providers.rt]
format = "openai"
base_url = "http://{}/v1?api_key=super-secret-realtime-key"
api_key = "sk-live-secret-header"

[[gateways.live.combos]]
id = "rt-combo"
[[gateways.live.combos.targets]]
provider = "rt"
model = "gpt-realtime"
"#,
        db_path.display(),
        upstream.addr
    ))
    .unwrap();

    let (tx, _) = watch::channel(false);
    let live = LiveGateway::new("bundle-live-rt.toml".into(), config, None, tx).unwrap();
    let gw = spawn_server(live.outer_router()).await;
    let storage = Storage::open(db_path.to_str().unwrap()).unwrap();

    let mut ws_req = format!("ws://{}/v1/realtime?model=rt-combo", gw.addr)
        .into_client_request()
        .unwrap();
    ws_req.headers_mut().insert(
        header::AUTHORIZATION,
        "Bearer bundle-master".parse().unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("sec-websocket-protocol", "realtime".parse().unwrap());

    let (mut ws, _) = connect_async(ws_req).await.unwrap();
    let first = ws.next().await.unwrap().unwrap();
    let first_json: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(first_json["type"], "session.created");

    for client_evt in [
        json!({ "type": "session.update", "session": { "instructions": "hi" } }),
        json!({ "type": "input_audio_buffer.append", "audio": "QVVESU9fSU5fUENNMTYh" }),
        json!({
            "type": "conversation.item.create",
            "item": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "ping" }] }
        }),
        json!({ "type": "response.create" }),
    ] {
        ws.send(WsMsg::Text(client_evt.to_string())).await.unwrap();
    }

    let mut saw_done = false;
    while let Some(msg) = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("realtime response timeout")
    {
        let Ok(WsMsg::Text(text)) = msg else { continue };
        let val: Value = serde_json::from_str(&text).unwrap();
        if val["type"] == "response.done" {
            saw_done = true;
            break;
        }
    }
    assert!(saw_done, "expected response.done from realtime relay");
    let _ = ws.close(None).await;

    wait_for_capture_count(&storage, 1).await;
    let captures = storage.list_captures(&CaptureFilter::default()).unwrap();
    assert_eq!(captures.items.len(), 1);
    let summary = &captures.items[0];
    assert_eq!(summary.traffic_type, "live");
    assert_eq!(summary.status, 200);

    let detail = storage.get_capture(&summary.id).unwrap().unwrap();
    let kinds: Vec<&str> = detail.parts.iter().map(|p| p.kind.as_str()).collect();
    for expected in [
        "ingress_request",
        "attempt_request",
        "attempt_response",
        "ws_client_frame",
        "ws_server_frame",
        "ingress_response",
    ] {
        assert!(
            kinds.contains(&expected),
            "missing part kind {expected} in {kinds:?}"
        );
    }

    assert!(
        !capture_contains_text(&detail, "super-secret-realtime-key"),
        "upstream query secret leaked into capture"
    );
    assert!(
        !capture_contains_text(&detail, "sk-live-secret-header"),
        "upstream api_key secret leaked into capture"
    );
    assert!(
        !capture_contains_text(&detail, "QVVESU9fSU5fUENNMTYh"),
        "client base64 audio leaked when include_binary = false"
    );
    assert!(
        !capture_contains_text(&detail, "QVVESU9fT1VUX1BDTTE2IQ=="),
        "server base64 audio leaked when include_binary = false"
    );

    let close_summary = detail
        .parts
        .iter()
        .find(|p| p.kind == "ingress_response")
        .and_then(|p| p.body_json.as_ref())
        .expect("ingress_response JSON summary");
    assert!(close_summary["client_text_frames"].as_u64().unwrap() >= 3);
    assert!(close_summary["server_text_frames"].as_u64().unwrap() >= 3);
    assert!(close_summary["client_binary_frames"].as_u64().unwrap() >= 1);
    assert!(close_summary["client_binary_bytes"].as_u64().unwrap() > 0);
    assert!(close_summary["server_binary_frames"].as_u64().unwrap() >= 1);
    assert!(close_summary["server_binary_bytes"].as_u64().unwrap() > 0);
}

#[test]
fn provider_presets_include_realtime_live_models() {
    let catalog = builtin_provider_catalog();
    for provider_id in ["openai", "azure-openai"] {
        let provider = catalog
            .iter()
            .find(|p| p.id == provider_id)
            .unwrap_or_else(|| panic!("missing preset {provider_id}"));
        let live_models: Vec<&str> = provider
            .models
            .iter()
            .filter(|m| m.model_type == "live")
            .map(|m| m.id)
            .collect();
        assert!(
            live_models.contains(&"gpt-realtime"),
            "{provider_id} should include gpt-realtime preset, found {live_models:?}"
        );
        assert!(
            live_models.contains(&"gpt-realtime-mini"),
            "{provider_id} should include gpt-realtime-mini preset, found {live_models:?}"
        );
    }
}

#[tokio::test]
async fn responses_json_guard_preserves_usage_errors_and_mcp_repair_capture() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let tool_calls = Arc::new(AtomicUsize::new(0));
    let mock_tool_calls = tool_calls.clone();
    let provider = spawn_server(
        Router::new()
            .route("/mcp/tools", post(move |Json(rpc): Json<Value>| {
                let tool_calls = mock_tool_calls.clone();
                async move {
                    let result = match rpc["method"].as_str() {
                        Some("tools/list") => json!({"tools":[{
                            "name":"lookup","inputSchema":{"type":"object","properties":{}}
                        }]}),
                        Some("tools/call") => {
                            tool_calls.fetch_add(1, Ordering::SeqCst);
                            assert_eq!(rpc["params"]["name"], "lookup");
                            json!({"content":[{"type":"text","text":"record-value=42"}]})
                        }
                        _ => panic!("unexpected MCP method"),
                    };
                    Json(json!({"jsonrpc":"2.0","id":rpc["id"],"result":result}))
                }
            }))
            .route("/mock/chat/completions", post(|Json(req): Json<Value>| async move {
                assert!(req.get("og_json_guard").is_none());
                assert!(req.get("mcp").is_none());
                let messages = req["messages"].as_array().unwrap();
                let prompt = messages.iter().find(|message| message["role"] == "user")
                    .unwrap()["content"].to_string();
                let tool_result = messages.iter().find(|message| message["role"] == "tool");
                let repair = messages.last().unwrap()["content"].as_str().unwrap_or_default()
                    .starts_with("The previous output failed");
                let (content, finish_reason) = if prompt.contains("json_object") {
                    assert_eq!(req["response_format"]["type"], "json_object");
                    ("```json\n{\"value\":42}\n```", "stop")
                } else {
                    assert_eq!(req["response_format"]["type"], "json_schema");
                    assert_eq!(req["response_format"]["json_schema"]["schema"]["properties"]["value"]["type"], "integer");
                    if repair {
                        assert_eq!(req["temperature"], 0);
                        assert_eq!(req["stream"], false);
                        assert!(req.get("tools").is_none());
                    }
                    if prompt.contains("always invalid") {
                        ("{\"value\":\"wrong\"}", "length")
                    } else if let Some(tool_result) = tool_result {
                        assert!(tool_result["content"].to_string().contains("record-value=42"));
                        if repair { ("{\"value\":42}", "stop") } else { ("{\"value\":\"42\"}", "stop") }
                    } else {
                        assert!(!repair);
                        assert_eq!(req["tools"][0]["function"]["name"], "mock__lookup");
                        return Json(json!({
                            "choices":[{"index":0,"finish_reason":"tool_calls","message":{
                                "role":"assistant","content":null,"tool_calls":[{
                                    "id":"lookup-1","type":"function","function":{"name":"mock__lookup","arguments":"{}"}
                                }]
                            }}],
                            "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
                        })).into_response();
                    }
                };
                let usage = json!({"prompt_tokens":10,"completion_tokens":5,"total_tokens":15});
                if req["stream"] == true {
                    return ([(header::CONTENT_TYPE,"text/event-stream")], format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":content},
                            "finish_reason":finish_reason}],"usage":usage})
                    )).into_response();
                }
                Json(json!({
                    "choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":finish_reason}],
                    "usage":usage
                })).into_response()
            })),
    ).await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bundle-json.db");
    let config = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = "{}"
[master_access_token]
enabled = true
tokens = ["Bearer bundle-master"]
[capture]
enabled = true
[mcp]
enabled = true
[mcp.servers.mock]
url = "http://{}/mcp/tools"
[gateways.chat]
kind = "llm"
path = "/chat/v1"
default = true
[gateways.chat.providers.mock]
format = "openai"
base_url = "http://{}/mock"
api_key = "mock"
[[gateways.chat.combos]]
id = "structured"
cache = {{ enabled = true }}
json_guard = {{ max_repairs = 1 }}
[[gateways.chat.combos.targets]]
provider = "mock"
model = "gpt-mock"
supports_tools = true
input_cost_per_million = 1.0
output_cost_per_million = 2.0
"#,
        db.display(),
        provider.addr,
        provider.addr
    ))
    .unwrap();
    let (tx, _) = watch::channel(false);
    let live = LiveGateway::new("bundle-json.toml".into(), config, None, tx).unwrap();
    let app = live.outer_router();
    let storage = Storage::open(db.to_str().unwrap()).unwrap();
    let send = |path, body| post_json(&app, path, "bundle-master", body);
    let schema = json!({"format":{"type":"json_schema","name":"value","strict":true,
        "schema":{"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}
    }});
    let output_text = |body: &Value| body["output"][0]["content"][0]["text"].clone();
    let collect_sse = async |response: Response| {
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data:")?).ok())
            .collect::<Vec<_>>()
    };

    let valid = send(
        "/v1/responses",
        json!({"model":"structured","input":"json_object",
        "text":{"format":{"type":"json_object"}}}),
    )
    .await;
    assert_eq!(valid.headers()["x-og-json-guard"], "valid");
    let valid: Value =
        serde_json::from_slice(&to_bytes(valid.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(output_text(&valid), r#"{"value":42}"#);
    assert_eq!(valid["og_json_guard"]["status"], "valid");

    let failed = send(
        "/v1/responses",
        json!({"model":"structured","input":"always invalid",
        "stream":true,"text":schema}),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::OK);
    assert_eq!(failed.headers()["x-og-json-guard"], "failed");
    let events = collect_sse(failed).await;
    let failed = &events.last().unwrap()["response"];
    assert_eq!(events.last().unwrap()["type"], "response.incomplete");
    assert_eq!(failed["incomplete_details"]["reason"], "max_output_tokens");
    assert_eq!(failed["og_json_guard"]["status"], "failed");
    assert!(!failed["og_json_guard"]["errors"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(failed["usage"]["total_tokens"], 30);
    assert_eq!(output_text(failed), r#"{"value":"wrong"}"#);

    let mcp_request = |store| {
        json!({"model":"structured","input":"Use the lookup tool",
            "text":schema,"mcp":{"servers":["mock"]},"stream":true,"store":store
        })
    };
    let repaired = send("/chat/v1/responses", mcp_request(true)).await;
    assert_eq!(repaired.status(), StatusCode::OK);
    assert_eq!(repaired.headers()["x-og-cache"], "bypass");
    assert_eq!(repaired.headers()["x-og-json-guard"], "repaired");
    let events = collect_sse(repaired).await;
    let repaired = &events.last().unwrap()["response"];
    assert_eq!(events.last().unwrap()["type"], "response.completed");
    assert_eq!(repaired["og_json_guard"]["status"], "repaired");
    assert_eq!(repaired["og_json_guard"]["repairs"], 1);
    assert_eq!(repaired["og_json_guard"]["usage"]["total_tokens"], 30);
    assert_eq!(repaired["usage"]["input_tokens"], 30);
    assert_eq!(repaired["usage"]["output_tokens"], 15);
    assert_eq!(repaired["usage"]["total_tokens"], 45);
    assert_eq!(output_text(repaired), r#"{"value":42}"#);
    assert!(events
        .iter()
        .filter_map(|event| event["delta"].as_str())
        .all(|delta| !delta.contains(r#""42""#)));
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);

    let id = repaired["id"].as_str().unwrap();
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            search: Some(id.into()),
            ..Default::default()
        })
        .unwrap();
    let provider_rows: Vec<_> = logs
        .rows
        .iter()
        .filter(|row| row.repair_of.is_some())
        .collect();
    assert_eq!(provider_rows.len(), 3);
    assert!(logs
        .rows
        .iter()
        .all(|row| row.ingress_format == "responses"));
    let cost: f64 = logs.rows.iter().map(|row| row.cost_usd).sum();
    assert!((cost - 0.00006).abs() < 1e-9);
    assert_eq!(
        logs.rows.iter().map(|row| row.total_tokens).sum::<u64>(),
        45
    );
    let repair_capture = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let captures = storage.list_captures(&CaptureFilter::default()).unwrap();
            if let Some(found) = captures.items.iter().find_map(|item| {
                let detail = storage.get_capture(&item.id).unwrap().unwrap();
                (provider_rows
                    .iter()
                    .any(|row| row.request_id == item.request_id)
                    && detail.parts.iter().any(|part| {
                        part.kind == "attempt_request"
                            && part.body.contains("The previous output failed")
                    }))
                .then(|| item.clone())
            }) {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("repair upstream attempt capture");
    assert_eq!(repair_capture.traffic_type, "responses");
    let attempt = provider_rows
        .iter()
        .find(|row| row.request_id == repair_capture.request_id)
        .unwrap();
    assert_eq!(
        repair_capture.split_parent_id.as_deref(),
        attempt.repair_of.as_deref()
    );

    let ephemeral = send("/v1/responses", mcp_request(false)).await;
    assert_eq!(ephemeral.headers()["x-og-json-guard"], "repaired");
    let events = collect_sse(ephemeral).await;
    let id = events.last().unwrap()["response"]["id"].as_str().unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let captures = storage.list_captures(&CaptureFilter::default()).unwrap();
    assert!(captures
        .items
        .iter()
        .all(|item| !item.request_id.contains(id)));
    assert_eq!(tool_calls.load(Ordering::SeqCst), 2);

    let opted_out = send(
        "/v1/responses",
        json!({"model":"structured","input":"json_object",
        "text":{"format":{"type":"json_object"}},"og_json_guard":false}),
    )
    .await;
    assert!(!opted_out.headers().contains_key("x-og-json-guard"));
    let opted_out: Value =
        serde_json::from_slice(&to_bytes(opted_out.into_body(), 65536).await.unwrap()).unwrap();
    assert!(output_text(&opted_out)
        .as_str()
        .unwrap()
        .starts_with("```json"));
}
