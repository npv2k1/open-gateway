use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::{routing::post, Json, Router};
use open_gateway::server::LiveGateway;
use open_gateway::storage::{CreateVirtualKeyRequest, Storage, UsageLogFilter};
use open_gateway::GatewayConfig;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex, Notify};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

async fn spawn_mock(app: Router) -> String {
    for port in 18800..=18899 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            return format!("http://127.0.0.1:{port}");
        }
    }
    panic!("No mock port available in 18800–18899");
}

fn chat(message: Value) -> Json<Value> {
    Json(
        json!({"id":"chat-mock","choices":[{"index":0,"message":message,"finish_reason":"stop"}],
        "usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}),
    )
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    key: &str,
    payload: Option<Value>,
) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(payload.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn value(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("Expected JSON: {}", String::from_utf8_lossy(&body)));
    assert_eq!(status, expected, "{parsed}");
    parsed
}

fn key(storage: &Storage, name: &str, allowed_models: Vec<String>) -> String {
    storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: name.into(),
            allowed_models,
            allowed_gateways: vec!["chat".into()],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: None,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: None,
        })
        .unwrap()
        .raw_key
}

fn fixture(dir: &tempfile::TempDir, host: &str) -> (Router, Storage) {
    let db_path = dir.path().join("responses.db");
    let config = GatewayConfig::parse(&format!(
        r#"
[llm]
db_path = "{}"

[master_access_token]
enabled = true
tokens = ["Bearer mock-master"]

[responses]
retention_days = 7

[capture]
enabled = true

[gateways.chat]
kind = "llm"
path = "/chat/v1"
default = true

[gateways.chat.providers.oa]
format = "openai"
base_url = "{host}/openai"
api_key = "mock-oa"

[gateways.chat.providers.an]
format = "anthropic"
base_url = "{host}/anthropic"
api_key = "mock-an"

[gateways.chat.providers.ge]
format = "gemini"
base_url = "{host}/gemini"
api_key = "mock-ge"

[[gateways.chat.combos]]
id = "oa"
[[gateways.chat.combos.targets]]
provider = "oa"
model = "oa-model"
supports_tools = true
supports_vision = true

[[gateways.chat.combos]]
id = "an"
[[gateways.chat.combos.targets]]
provider = "an"
model = "an-model"
supports_tools = true

[[gateways.chat.combos]]
id = "ge"
[[gateways.chat.combos.targets]]
provider = "ge"
model = "gemini-3-mock"
supports_tools = true

[[gateways.chat.combos]]
id = "cached"
cache = {{ enabled = true, ttl_secs = 60 }}
[[gateways.chat.combos.targets]]
provider = "oa"
model = "oa-model"

[[gateways.chat.combos]]
id = "split"
strategy = "split"
split = {{ planner = "oa", worker = "an", merge = "aggregate", aggregator = "ge" }}
[[gateways.chat.combos.targets]]
provider = "oa"
model = "oa-model"
"#,
        db_path.display()
    ))
    .unwrap();
    let (tx, _) = watch::channel(false);
    let live = LiveGateway::new("responses-fixture.toml".into(), config, None, tx).unwrap();
    (
        live.outer_router(),
        Storage::open(db_path.to_str().unwrap()).unwrap(),
    )
}

#[tokio::test]
async fn responses_rebuilds_three_turns_across_openai_anthropic_and_gemini_and_enforces_owner() {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let host = spawn_mock(Router::new()
        .route("/openai/chat/completions",post({
            let seen = seen.clone();
            move |Json(req): Json<Value>| async move {
                seen.lock().await.push(("openai".into(),req));
                chat(json!({"role":"assistant","content":"first answer"}))
            }
        }))
        .route("/anthropic/v1/messages",post({
            let seen = seen.clone();
            move |Json(req): Json<Value>| async move {
                seen.lock().await.push(("anthropic".into(),req));
                Json(json!({"id":"message-2","content":[{"type":"tool_use","id":"lookup-call","name":"lookup","input":{"term":"sample"}}],
                    "stop_reason":"tool_use","usage":{"input_tokens":16,"output_tokens":5}}))
            }
        }))
        .route("/gemini/v1beta/models/:action",post({
            let seen = seen.clone();
            move |Json(req): Json<Value>| async move {
                seen.lock().await.push(("gemini".into(),req));
                Json(json!({"candidates":[{"content":{"parts":[{"text":"provider summary","thought":true},
                    {"text":"{\"value\":9}"}]},"finishReason":"STOP",
                    "groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.test/source","title":"Source"}}]}}],
                    "usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":8,"totalTokenCount":28}}))
            }
        }))).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, storage) = fixture(&dir, &host);
    let owner = key(&storage, "owner", vec![]);
    let stranger = key(&storage, "stranger", vec![]);
    let restricted = key(&storage, "restricted", vec!["oa".into()]);
    let base = "/chat/v1/responses";
    let first = value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({
                "model":"oa","input":"first question","instructions":"turn one only",
                "metadata":{"tag":"fixture"},"max_output_tokens":64,"temperature":0.2
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let first_id = first["id"].as_str().unwrap();
    assert!(first_id.starts_with("resp_"));
    assert_eq!(first["output"][0]["content"][0]["text"], "first answer");
    assert_eq!(first["usage"]["total_tokens"], 15);
    assert_eq!(first["metadata"]["tag"], "fixture");

    let owner_path = format!("{base}/{first_id}");
    for (method, path) in [
        ("GET", owner_path.clone()),
        ("DELETE", owner_path.clone()),
        ("GET", format!("{owner_path}/input_items")),
        ("POST", format!("{owner_path}/cancel")),
    ] {
        value(
            request(&app, method, &path, &stranger, None).await,
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    value(
        request(
            &app,
            "POST",
            base,
            &stranger,
            Some(json!({
                "model":"an","previous_response_id":first_id,"input":"foreign"
            })),
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    value(
        request(
            &app,
            "POST",
            base,
            &restricted,
            Some(json!({"model":"an","input":"blocked model"})),
        )
        .await,
        StatusCode::FORBIDDEN,
    )
    .await;
    value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({"model":"split","input":"unsupported"})),
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;

    let second = value(request(&app,"POST","/v1/responses",&owner,Some(json!({
        "model":"an","previous_response_id":first_id,"input":"second question",
        "tools":[{"type":"function","name":"lookup","parameters":{"type":"object","properties":{"term":{"type":"string"}}}}],
        "tool_choice":{"type":"function","name":"lookup"}
    }))).await,StatusCode::OK).await;
    let second_id = second["id"].as_str().unwrap();
    assert_eq!(second["previous_response_id"], first_id);
    assert_eq!(second["output"][0]["type"], "function_call");
    assert_eq!(second["output"][0]["call_id"], "lookup-call");
    assert_eq!(second["output"][0]["arguments"], r#"{"term":"sample"}"#);

    let third = value(request(&app,"POST",base,&owner,Some(json!({
        "model":"ge","previous_response_id":second_id,"instructions":"Return JSON",
        "input":[{"type":"function_call_output","call_id":"lookup-call","output":"{\"value\":9}"}],
        "text":{"format":{"type":"json_schema","name":"result","schema":{"type":"object","properties":{"value":{"type":"integer"}}}}},
        "tools":[{"type":"web_search"}],"reasoning":{"effort":"low"}
    }))).await,StatusCode::OK).await;
    let third_id = third["id"].as_str().unwrap();
    assert_eq!(third["previous_response_id"], second_id);
    assert_eq!(third["output"][0]["summary"][0]["text"], "provider summary");
    assert_eq!(third["output"][1]["content"][0]["text"], r#"{"value":9}"#);
    assert_eq!(
        third["output"][1]["content"][0]["annotations"][0]["url"],
        "https://example.test/source"
    );
    assert_eq!(third["usage"]["total_tokens"], 28);
    let row = value(
        request(
            &app,
            "GET",
            &format!("{base}/{third_id}"),
            "mock-master",
            None,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(row, third);
    let inputs = value(
        request(
            &app,
            "GET",
            &format!("{base}/{third_id}/input_items?order=asc&limit=1"),
            &owner,
            None,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(inputs["data"][0]["call_id"], "lookup-call");
    assert_eq!(inputs["has_more"], false);

    let reqs = seen.lock().await;
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].1["max_completion_tokens"], 64);
    assert_eq!(reqs[0].1["messages"][0]["content"], "turn one only");
    let anth = &reqs[1].1;
    assert!(
        anth.get("system").is_none(),
        "instructions should not carry forward"
    );
    assert_eq!(anth["messages"][0]["content"][0]["text"], "first question");
    assert_eq!(anth["messages"][1]["content"][0]["text"], "first answer");
    assert_eq!(anth["messages"][2]["content"][0]["text"], "second question");
    assert_eq!(anth["tool_choice"], json!({"type":"tool","name":"lookup"}));
    let gem = &reqs[2].1;
    assert_eq!(gem["systemInstruction"]["parts"][0]["text"], "Return JSON");
    assert_eq!(
        gem["contents"][3]["parts"][0]["functionCall"]["name"],
        "lookup"
    );
    assert_eq!(
        gem["contents"][4]["parts"][0]["functionResponse"]["response"]["value"],
        9
    );
    assert_eq!(
        gem["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(
        gem["generationConfig"]["responseJsonSchema"]["properties"]["value"]["type"],
        "integer"
    );
    assert_eq!(
        gem["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "LOW"
    );
    assert!(gem["tools"][0]["googleSearch"].is_object());
    drop(reqs);

    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            ingress: Some("responses".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(logs.total, 4);
    let parent = logs
        .rows
        .iter()
        .find(|row| row.request_id == third_id)
        .unwrap();
    assert_eq!(parent.cost_usd, 0.0);
    let generation = logs
        .rows
        .iter()
        .find(|row| row.repair_of.as_deref() == Some(third_id))
        .unwrap();
    assert!(generation.grounded);
    let capture = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let captures = storage.list_captures(&Default::default()).unwrap();
            if let Some(capture) = captures
                .items
                .into_iter()
                .find(|capture| capture.request_id == first_id)
            {
                break storage.get_capture(&capture.id).unwrap().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let original = capture
        .parts
        .iter()
        .find(|part| part.kind == "ingress_request")
        .unwrap();
    assert_eq!(original.model.as_deref(), Some(base));
    assert_eq!(
        serde_json::from_str::<Value>(&original.body).unwrap()["input"],
        "first question"
    );

    value(
        request(&app, "DELETE", &owner_path, &owner, None).await,
        StatusCode::OK,
    )
    .await;
    value(
        request(&app, "GET", &owner_path, &owner, None).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({
                "model":"an","previous_response_id":third_id,"input":"broken lineage"
            })),
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn responses_stream_cache_stateless_and_background_cancel() {
    let waiting = Arc::new(Notify::new());
    let host = spawn_mock(Router::new().route("/openai/chat/completions",post({
        let waiting = waiting.clone();
        move |Json(req): Json<Value>| async move {
            use axum::response::IntoResponse;
            if req["messages"].to_string().contains("hold the background") {
                waiting.notify_one();
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
            if req["stream"] == true {
                let data = [
                    json!({"choices":[{"index":0,"delta":{"content":"hello "},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{"content":"world"},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"fn-test","function":{"name":"lookup","arguments":"{\"x\":"}}]},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]},"finish_reason":"tool_calls"}]}),
                    json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}),
                ].map(|event| format!("data: {event}\n\n")).join("");
                return ([(header::CONTENT_TYPE,"text/event-stream")],format!("{data}data: [DONE]\n\n")).into_response();
            }
            chat(json!({"role":"assistant","content":"answer"})).into_response()
        }
    }))).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, storage) = fixture(&dir, &host);
    let owner = key(&storage, "owner", vec![]);
    let base = "/v1/responses";
    let streamed = request(
        &app,
        "POST",
        base,
        &owner,
        Some(json!({"model":"oa","input":"stream","stream":true})),
    )
    .await;
    assert_eq!(streamed.status(), StatusCode::OK);
    let body = to_bytes(streamed.into_body(), 1024 * 1024).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    let events: Vec<Value> = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let types: Vec<_> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    assert!(events
        .iter()
        .enumerate()
        .all(|(index, event)| event["sequence_number"] == index));
    let completed = &events.last().unwrap()["response"];
    assert_eq!(completed["output"][0]["content"][0]["text"], "hello world");
    assert_eq!(completed["output"][1]["arguments"], r#"{"x":1}"#);
    assert_eq!(completed["usage"]["total_tokens"], 5);
    let path = format!("{base}/{}", completed["id"].as_str().unwrap());
    assert_eq!(
        value(
            request(&app, "GET", &path, &owner, None).await,
            StatusCode::OK
        )
        .await,
        *completed
    );

    let cache_payload = json!({"model":"cached","input":"same prompt"});
    let miss = request(&app, "POST", base, &owner, Some(cache_payload.clone())).await;
    assert_eq!(miss.headers().get("x-og-cache").unwrap(), "miss");
    let id1 = value(miss, StatusCode::OK).await["id"].clone();
    let hit = request(&app, "POST", base, &owner, Some(cache_payload.clone())).await;
    assert_eq!(hit.headers().get("x-og-cache").unwrap(), "hit");
    let id2 = value(hit, StatusCode::OK).await["id"].clone();
    assert_ne!(id1, id2);

    let chat_cache = request(
        &app,
        "POST",
        "/chat/v1/chat/completions",
        &owner,
        Some(json!({"model":"cached","messages":[{"role":"user","content":"same prompt"}],"stream":false})),
    )
    .await;
    assert_eq!(chat_cache.status(), StatusCode::OK);
    assert_eq!(chat_cache.headers().get("x-og-cache").unwrap(), "miss");

    let stateless = request(
        &app,
        "POST",
        base,
        &owner,
        Some(json!({"model":"cached","input":"same prompt","store":false})),
    )
    .await;
    assert!(stateless.headers().get("x-og-cache").is_none());
    let stateless = value(stateless, StatusCode::OK).await;
    let id = stateless["id"].as_str().unwrap();
    value(
        request(&app, "GET", &format!("{base}/{id}"), &owner, None).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({
                "model":"oa","input":"stateless predecessor","previous_response_id":id
            })),
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    let logs = storage
        .query_usage_logs(&UsageLogFilter {
            ingress: Some("responses".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(logs
        .rows
        .iter()
        .any(|row| row.request_id == id && row.capture_id.is_none()));

    let queued = value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({
                "model":"oa","input":"hold the background","background":true
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(queued["status"], "queued");
    let id = queued["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(2), waiting.notified())
        .await
        .unwrap();
    let cancel = format!("{base}/{id}/cancel");
    assert_eq!(
        value(
            request(&app, "POST", &cancel, &owner, None).await,
            StatusCode::OK
        )
        .await["status"],
        "cancelled"
    );
    assert_eq!(
        value(
            request(&app, "POST", &cancel, &owner, None).await,
            StatusCode::OK
        )
        .await["status"],
        "cancelled"
    );

    let queued = value(
        request(
            &app,
            "POST",
            base,
            &owner,
            Some(json!({
                "model":"oa","input":"complete in background","background":true
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let path = format!("{base}/{}", queued["id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let state = value(
                request(&app, "GET", &path, &owner, None).await,
                StatusCode::OK,
            )
            .await;
            if state["status"] == "completed" {
                break;
            }
            assert!(matches!(
                state["status"].as_str(),
                Some("queued" | "in_progress")
            ));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
