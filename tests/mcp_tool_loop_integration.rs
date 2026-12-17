use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{routing::post, Json, Router};
use open_gateway::server::LiveGateway;
use open_gateway::storage::{
    CreateVirtualKeyRequest, Storage, UpdateVirtualKeyRequest, UsageLogFilter,
};
use open_gateway::GatewayConfig;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Barrier, Mutex};
use tower::ServiceExt;

#[derive(Default)]
struct Mock {
    listings: AtomicUsize,
    forbidden_contact: AtomicUsize,
    calls: Mutex<Vec<String>>,
    requests: Mutex<Vec<Value>>,
    barrier: Mutex<Option<Arc<Barrier>>>,
}

async fn spawn_mock(mock: Arc<Mock>) -> String {
    let app = Router::new()
        .route("/tools",post({
            let mock = mock.clone();
            move |headers: HeaderMap, Json(rpc): Json<Value>| async move {
                assert_eq!(headers["x-mcp-test"],"configured");
                assert!(!headers.contains_key(header::AUTHORIZATION));
                let result = match rpc["method"].as_str().unwrap() {
                    "tools/list" => {
                        mock.listings.fetch_add(1,SeqCst);
                        json!({"tools":[
                            {"name":"lookup","description":"Look something up","inputSchema":{"type":"object","properties":{"q":{"type":"string"}}}},
                            {"name":"error","inputSchema":{"type":"object"}},
                            {"name":"blocked","inputSchema":{"type":"object"}}
                        ]})
                    }
                    "tools/call" => {
                        let name = rpc["params"]["name"].as_str().unwrap();
                        let query = rpc["params"]["arguments"]["q"].as_str().unwrap();
                        assert_ne!(name,"blocked");
                        mock.calls.lock().await.push(format!("{name}:{query}"));
                        if query == "parallel" {
                            let barrier = mock.barrier.lock().await.clone().unwrap();
                            tokio::time::timeout(Duration::from_secs(2),barrier.wait()).await.unwrap();
                        }
                        if name == "error" {
                            json!({"isError":true,"content":[{"type":"text","text":"tool error fixture"}]})
                        } else if query == "oversize" {
                            json!({"content":[{"type":"text","text":"x".repeat(40_000)}]})
                        } else {
                            json!({"structuredContent":{"answer":42},"content":[{"type":"text","text":"answer from tool"}],"_meta":{"private":"strip this"}})
                        }
                    }
                    method => panic!("Unexpected MCP method {method}"),
                };
                let event = json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                // Discovery is JSON; execution uses the MCP Streamable HTTP SSE envelope.
                if rpc["method"] == "tools/call" {
                    ([(header::CONTENT_TYPE,"text/event-stream")],format!("event: message\ndata: {event}\n\n")).into_response()
                } else {
                    Json(event).into_response()
                }
            }
        }))
        .route("/private",post({
            let mock = mock.clone();
            move || async move { mock.forbidden_contact.fetch_add(1,SeqCst); StatusCode::FORBIDDEN }
        }))
        .route("/chat/completions",post({
            move |Json(req): Json<Value>| async move {
                mock.requests.lock().await.push(req.clone());
                assert!(req.get("mcp").is_none());
                let messages = req["messages"].as_array().unwrap();
                let prompt = messages.iter().rev().find(|message| message["role"] == "user")
                    .and_then(|message| message["content"].as_str()).unwrap_or("");
                let output = messages.iter().filter(|message| message["role"] == "tool").collect::<Vec<_>>();
                let tool_call = |id: &str, name: &str, q: &str| json!({
                    "id":id,"type":"function","function":{"name":name,"arguments":json!({"q":q}).to_string()}
                });
                let (message,reason) = if !output.is_empty() {
                    assert_eq!(req["stream"],false);
                    let document = output[0]["content"].as_str().unwrap();
                    let tool_output: Value = serde_json::from_str(document).unwrap();
                    assert!(tool_output.get("_meta").is_none());
                    match prompt {
                        "parallel" => {
                            assert_eq!(output.len(),2);
                            assert_eq!(output[0]["tool_call_id"],"lookup-id");
                            assert_eq!(output[1]["tool_call_id"],"error-id");
                            assert!(output[1]["content"].as_str().unwrap().contains("tool error fixture"));
                        }
                        "oversize" => assert_eq!(tool_output["error"],"MCP tool output exceeded the byte limit"),
                        _ => assert_eq!(tool_output["structuredContent"]["answer"],42),
                    }
                    (json!({"role":"assistant","content":format!("final {prompt}")}),"stop")
                } else if req["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool|tool["function"]["name"]=="catalog__lookup")) {
                    assert!(req["tools"].as_array().unwrap().iter().all(|tool|tool["function"]["name"]!="catalog__blocked"));
                    assert_eq!(req["stream"],false);
                    let mut calls = vec![tool_call("lookup-id","catalog__lookup",prompt)];
                    if prompt=="parallel" { calls.push(tool_call("error-id","catalog__error",prompt)); }
                    if prompt=="mixed" { calls.push(tool_call("client-id","client_lookup",prompt)); }
                    (json!({"role":"assistant","content":"intermediate draft","tool_calls":calls}),"tool_calls")
                } else {
                    (json!({"role":"assistant","content":"regular chat"}),"stop")
                };
                Json(json!({"id":"chatcmpl-mock","object":"chat.completion","model":"mock-chat",
                    "choices":[{"index":0,"message":message,"finish_reason":reason}],
                    "usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}))
            }
        }));
    for port in 18800..=18899 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            return format!("http://127.0.0.1:{port}");
        }
    }
    panic!("No loopback port available");
}

fn fixture(dir: &tempfile::TempDir, host: &str) -> (Router, Storage) {
    let db = dir.path().join("mcp.db");
    let config = GatewayConfig::parse(&format!(r#"
[llm]
db_path = "{}"
[master_access_token]
enabled = true
tokens = ["Bearer mock-master"]
[capture]
enabled = true
[mcp]
enabled = true
[mcp.servers.catalog]
url = "{host}/tools"
denied_tools = ["blocked"]
headers = {{ x-mcp-test = "configured" }}
[mcp.servers.private]
url = "{host}/private"
[gateways.chat]
kind = "llm"
path = "/chat/v1"
ingress = ["openai", "anthropic"]
default = true
[gateways.chat.providers.mock]
format = "openai"
base_url = "{host}"
api_key = "mock-llm-key"
[[gateways.chat.combos]]
id = "assistant"
aliases = ["voice"]
mcp_tools = {{ servers = ["catalog"], tools = ["catalog__lookup", "catalog__error"], max_steps = 3, step_timeout_seconds = 8, parallel_tool_calls = true, expose_trace = true }}
cache = {{ enabled = true }}
targets = [{{ provider = "mock", model = "mock-chat", supports_tools = true, input_cost_per_million = 1.0, output_cost_per_million = 2.0 }}]
[[gateways.chat.combos]]
id = "plain"
targets = [{{ provider = "mock", model = "mock-chat", supports_tools = true }}]
"#,db.display())).unwrap();
    let (tx, _) = watch::channel(false);
    let live = LiveGateway::new("mcp-loop-test.toml".into(), config, None, tx).unwrap();
    (
        live.outer_router(),
        Storage::open(db.to_str().unwrap()).unwrap(),
    )
}

fn virtual_key(
    storage: &Storage,
    name: &str,
    servers: Vec<String>,
) -> open_gateway::storage::CreatedVirtualKey {
    storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: name.into(),
            allowed_models: vec![],
            allowed_gateways: vec!["chat".into()],
            allowed_mcp_servers: servers,
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap()
}

async fn send(app: &Router, path: &str, secret: &str, body: Value) -> Response {
    app.clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json_response(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(actual, status, "{parsed}");
    parsed
}

fn chat(model: &str, prompt: &str) -> Value {
    json!({"model":model,"messages":[{"role":"user","content":prompt}]})
}

#[tokio::test]
async fn mcp_loop_executes_only_authorized_tools_and_records_parent_and_children() {
    let mock = Arc::new(Mock::default());
    let host = spawn_mock(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, storage) = fixture(&dir, &host);
    let owner = virtual_key(&storage, "catalog caller", vec!["catalog".into()]);
    let other = virtual_key(&storage, "without catalog", vec![]);
    let path = "/chat/v1/chat/completions";

    let rejected = send(&app, path, &other.raw_key, chat("assistant", "forbidden")).await;
    json_response(rejected, StatusCode::FORBIDDEN).await;
    let mut foreign = chat("assistant", "forbidden override");
    foreign["mcp"] = json!({"servers":["private"]});
    let rejected = send(&app, path, &owner.raw_key, foreign).await;
    json_response(rejected, StatusCode::FORBIDDEN).await;
    assert_eq!(mock.forbidden_contact.load(SeqCst), 0);
    assert_eq!(mock.listings.load(SeqCst), 0);

    let response = send(&app, path, &owner.raw_key, chat("voice", "single")).await;
    assert_eq!(response.headers()["x-og-cache"], "bypass");
    let parent = response.headers()["x-open-gateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let result = json_response(response, StatusCode::OK).await;
    assert_eq!(result["choices"][0]["message"]["content"], "final single");
    assert_eq!(result["usage"]["total_tokens"], 14);
    assert_eq!(
        result["og_trace"]["steps"][0]["tools"][0]["tool"],
        "catalog__lookup"
    );
    assert_eq!(result["og_trace"]["steps"][0]["tools"][0]["ok"], true);
    let children = storage
        .query_usage_logs(&UsageLogFilter {
            tool_loop_parent_id: Some(parent.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(children.total, 2);
    assert!(children
        .rows
        .iter()
        .all(|row| row.tool_loop_parent_id.as_deref() == Some(parent.as_str())));
    let all = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    let row = all
        .rows
        .iter()
        .find(|row| row.request_id == parent)
        .unwrap();
    assert_eq!(row.resolved_provider, "mcp_tool_loop");
    assert_eq!(row.tool_loop.as_ref().unwrap()["model_calls"], 2);
    assert!(
        (row.tool_loop.as_ref().unwrap()["cost_usd"]
            .as_f64()
            .unwrap()
            - 0.000018)
            .abs()
            < 1e-9
    );
    assert_eq!(row.cost_usd, 0.0);
    assert!(
        (storage
            .get_virtual_key(&owner.record.id)
            .unwrap()
            .unwrap()
            .spend_usd
            - 0.000018)
            .abs()
            < 1e-9
    );

    let mut mixed = chat("assistant", "mixed");
    mixed["tools"] = json!([{"type":"function","function":{"name":"client_lookup","parameters":{"type":"object"}}}]);
    let mixed = json_response(
        send(&app, path, &owner.raw_key, mixed).await,
        StatusCode::OK,
    )
    .await;
    let calls = mixed["choices"][0]["message"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["function"]["name"], "client_lookup");
    assert_eq!(&*mock.calls.lock().await, &["lookup:single"]);

    let mut limited = chat("assistant", "max");
    limited["mcp"] = json!({"max_steps":1});
    let limited = json_response(
        send(&app, path, &owner.raw_key, limited).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(limited["choices"][0]["finish_reason"], "tool_limit");
    assert_eq!(
        limited["choices"][0]["message"]["content"],
        "intermediate draft"
    );
    assert!(limited["choices"][0]["message"].get("tool_calls").is_none());
    assert_eq!(mock.calls.lock().await.len(), 1);

    let mut bypass = chat("assistant", "disabled for request");
    bypass["mcp"] = json!({"servers":[]});
    let bypass = json_response(
        send(&app, path, &other.raw_key, bypass).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(bypass["choices"][0]["message"]["content"], "regular chat");

    let mut opt_in = chat("plain", "override");
    opt_in["mcp"] = json!({"servers":["catalog"]});
    let opt_in = json_response(
        send(&app, path, &owner.raw_key, opt_in).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(opt_in["choices"][0]["message"]["content"], "final override");
    assert!(opt_in.get("og_trace").is_none());
    assert_eq!(mock.listings.load(SeqCst), 1);
    storage
        .update_virtual_key(
            &owner.record.id,
            UpdateVirtualKeyRequest {
                allowed_mcp_servers: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    json_response(
        send(&app, path, &owner.raw_key, chat("assistant", "revoked")).await,
        StatusCode::FORBIDDEN,
    )
    .await;

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let rows = storage
                .query_usage_logs(&UsageLogFilter {
                    tool_loop_parent_id: Some(parent.clone()),
                    ..Default::default()
                })
                .unwrap();
            if rows.rows.iter().all(|row| row.capture_id.is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mcp_loop_runs_parallel_calls_and_streams_only_the_final_answer_for_both_formats() {
    let mock = Arc::new(Mock::default());
    *mock.barrier.lock().await = Some(Arc::new(Barrier::new(2)));
    let host = spawn_mock(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = fixture(&dir, &host);
    let mut request = chat("assistant", "parallel");
    request["stream"] = json!(true);
    request["stream_options"] = json!({"include_usage":true});
    let response = send(&app, "/chat/v1/chat/completions", "mock-master", request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    assert!(body.contains("final parallel"));
    assert!(!body.contains("intermediate draft") && !body.contains("\"tool_calls\""));
    assert!(body.contains(": x-og-tool-step") && body.contains("\"ok\":false"));
    assert!(body.contains("\"total_tokens\":14") && body.contains("data: [DONE]"));

    let response = send(
        &app,
        "/chat/v1/messages",
        "mock-master",
        json!({
            "model":"assistant","stream":true,"max_tokens":64,
            "messages":[{"role":"user","content":"oversize"}]
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    assert!(
        body.contains("event: message_start")
            && body.contains("event: message_stop")
            && body.contains("final oversize")
    );
    assert!(body.contains("MCP tool output exceeded the byte limit"));
    assert!(!body.contains("intermediate draft"));
    assert_eq!(mock.listings.load(SeqCst), 1);
    assert_eq!(mock.calls.lock().await.len(), 3);
}
