//! Code mode over `/mcp`, and the MCP server grants of virtual keys.

use axum::{
    body::Body,
    http::{Method, Request},
    routing::post,
    Json, Router,
};
use http_body_util::BodyExt;
use open_gateway::{
    config::GatewayConfig,
    health::HealthChecker,
    llm::LlmRouter,
    mcp::{add_mcp_routes, McpGateway},
    metrics::GatewayMetrics,
    proxy::ProxyService,
    storage::{CreateVirtualKeyRequest, McpToolLogQuery, Storage},
    tasks::TaskGateway,
    AppState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const ON: &str = "/mcp?codemode=search_and_execute";

/// Upstream with a list tool, a slow read tool, a failing tool and a destructive tool
async fn upstream(calls: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/mcp",
        post(move |Json(body): Json<Value>| {
            let calls = calls.clone();
            async move {
                let args = &body["params"]["arguments"];
                let text = |t: String| json!({ "content": [{ "type": "text", "text": t }] });
                let result = match body["method"].as_str().unwrap_or("") {
                    "tools/list" => json!({ "tools": [
                        { "name": "search", "description": "Search issues",
                          "inputSchema": { "type": "object", "required": ["q"],
                                           "properties": { "q": { "type": "string" } } },
                          "outputSchema": { "type": "object",
                                            "properties": { "ids": { "type": "array", "items": { "type": "integer" } } } } },
                        { "name": "get_issue", "description": "Read one", "inputSchema": { "type": "object" } },
                        { "name": "broken", "inputSchema": { "type": "object" } },
                        { "name": "delete_repo", "inputSchema": { "type": "object" } }
                    ]}),
                    "tools/call" => {
                        calls.fetch_add(1, Ordering::SeqCst);
                        match body["params"]["name"].as_str().unwrap_or("") {
                            "search" => text(json!({ "ids": [3, 5, 8] }).to_string()),
                            "get_issue" => {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                json!({ "structuredContent": { "n": args["n"], "body": args["pad"] } })
                            }
                            "delete_repo" => text("deleted".into()),
                            _ => json!({ "isError": true, "content": [{ "type": "text", "text": "nope" }] }),
                        }
                    }
                    _ => json!({}),
                };
                Json(json!({ "jsonrpc": "2.0", "id": body["id"], "result": result }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/mcp")
}

struct Gateway {
    app: Router,
    storage: Arc<Storage>,
    calls: Arc<AtomicUsize>,
}

/// Gateway with servers `gh` and `pg` (the same mock) and the given `[mcp.codemode]` table
async fn gateway(codemode: &str) -> Gateway {
    let calls = Arc::new(AtomicUsize::new(0));
    let url = upstream(calls.clone()).await;
    let cfg: GatewayConfig = toml::from_str(&format!(
        r#"
[server]
port = 1
[master_access_token]
enabled = true
tokens = ["master"]
[mcp]
enabled = true
[mcp.servers.gh]
url = "{url}"
[mcp.servers.pg]
url = "{url}"
[mcp.workflows.w]
steps = [{{ tool = "gh__search" }}]
[mcp.codemode]
{codemode}
"#
    ))
    .unwrap();
    cfg.validate().unwrap();

    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let metrics = Arc::new(GatewayMetrics::new());
    let live_logs = Arc::new(open_gateway::live_logs::LiveLogHub::new());
    let state = AppState {
        proxy: Arc::new(ProxyService::new(
            vec![],
            metrics.clone(),
            Duration::from_secs(5),
        )),
        health: Arc::new(HealthChecker::new()),
        master_access_token: cfg.master_access_token.clone(),
        config: cfg.clone(),
        config_path: "test.toml".into(),
        reload_tx: tokio::sync::watch::channel(false).0,
        storage: storage.clone(),
        llm: Arc::new(LlmRouter::new(
            cfg.llm.clone(),
            HashMap::new(),
            storage.clone(),
            metrics.clone(),
        )),
        mcp: Arc::new(
            McpGateway::new(cfg.mcp.clone(), HashMap::new())
                .with_storage(storage.clone())
                .with_sandbox_program(env!("CARGO_BIN_EXE_open-gateway")),
        ),
        tasks: Arc::new(TaskGateway::new(
            cfg.tasks.clone(),
            cfg.llm.clone(),
            HashMap::new(),
            storage.clone(),
            metrics.clone(),
        )),
        gateways: Arc::new(open_gateway::gateways::GatewayRegistry::from_config(
            &cfg,
            &HashMap::new(),
            storage.clone(),
            metrics.clone(),
        )),
        capture: open_gateway::capture::CaptureService::new(
            cfg.capture.clone(),
            storage.clone(),
            metrics.clone(),
        ),
        oauth: open_gateway::oauth::OAuthManager::new(
            &cfg,
            storage.clone(),
            metrics.clone(),
            live_logs.clone(),
        ),
        alerts: open_gateway::alerts::AlertManager::new(&cfg, storage.clone()),
        doctor: Arc::new(open_gateway::doctor::DoctorService::new()),
        live: None,
        secrets: None,
        config_store: None,
        ops_b: None,
        pg_logs: None,
        live_logs,
        metrics,
    };
    let app = add_mcp_routes(Router::new(), &cfg).with_state(state);
    Gateway {
        app,
        storage,
        calls,
    }
}

impl Gateway {
    async fn rpc(&self, uri: &str, token: &str, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn tools(&self, uri: &str, token: &str) -> Vec<String> {
        let list = self.rpc(uri, token, "tools/list", json!({})).await;
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    async fn call(&self, uri: &str, token: &str, tool: &str, args: Value) -> Value {
        self.rpc(
            uri,
            token,
            "tools/call",
            json!({ "name": tool, "arguments": args }),
        )
        .await
    }

    /// Run code as master: (isError, text)
    async fn run(&self, code: &str) -> (bool, String) {
        let r = self
            .call(ON, "master", "codemode__execute", json!({ "code": code }))
            .await;
        (
            r["result"]["isError"] == true,
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    }

    fn key(&self, servers: &[&str]) -> String {
        let req: CreateVirtualKeyRequest =
            serde_json::from_value(json!({ "name": "k", "allowed_mcp_servers": servers })).unwrap();
        self.storage.create_virtual_key(req).unwrap().raw_key
    }
}

#[tokio::test]
async fn virtual_keys_reach_only_their_granted_servers() {
    let gw = gateway("").await;
    let none = gw.key(&[]);
    let gh = gw.key(&["gh"]);

    assert!(gw.tools("/mcp", &none).await.is_empty());
    for tool in ["gh__search", "wf__w"] {
        let r = gw.call("/mcp", &none, tool, json!({})).await;
        assert!(r["error"].is_object(), "{tool}: {r}");
    }
    assert_eq!(gw.calls.load(Ordering::SeqCst), 0);

    let tools = gw.tools("/mcp", &gh).await;
    assert!(tools.contains(&"gh__search".into()) && tools.contains(&"wf__w".into()));
    assert!(!tools.iter().any(|t| t.starts_with("pg__")));
    assert!(gw.call("/mcp", &gh, "gh__search", json!({})).await["result"].is_object());
    let refused = gw.call("/mcp", &gh, "pg__search", json!({})).await;
    assert!(refused["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not allowed for this API key"));
    let read = gw
        .rpc(
            "/mcp",
            &gh,
            "resources/read",
            json!({ "uri": "mcp://pg/x" }),
        )
        .await;
    assert!(read["error"].is_object());

    let master = gw.tools("/mcp", "master").await;
    assert_eq!(master.len(), 9);
}

#[tokio::test]
async fn mode_and_caller_decide_whether_code_mode_is_on() {
    const OFF: &str = "/mcp?codemode=off";
    let on = |tools: Vec<String>| tools.contains(&"codemode__execute".to_string());
    for (mode, plain, opt_in, opt_out) in [
        ("off", false, false, false),
        ("opt_in", false, true, false),
        ("default_on", true, true, false),
        ("enforced", true, true, true),
    ] {
        let gw = gateway(&format!("mode = \"{mode}\"")).await;
        assert_eq!(on(gw.tools("/mcp", "master").await), plain, "{mode}");
        assert_eq!(on(gw.tools(ON, "master").await), opt_in, "{mode}");
        assert_eq!(on(gw.tools(OFF, "master").await), opt_out, "{mode}");
        // Virtual keys keep the normal tool list until an admin allows code
        let key = gw.key(&["gh"]);
        assert!(!on(gw.tools(ON, &key).await), "{mode}");
        let r = gw
            .call(ON, &key, "codemode__execute", json!({ "code": "1" }))
            .await;
        assert!(r["error"].is_object(), "{mode}");
    }
}

#[tokio::test]
async fn search_then_execute_with_linked_logs() {
    let gw = gateway("mode = \"opt_in\"").await;
    assert_eq!(
        gw.tools(ON, "master").await,
        ["codemode__search", "codemode__execute", "wf__w"]
    );

    let found = gw
        .call(
            ON,
            "master",
            "codemode__search",
            json!({ "query": "search issues", "server": "gh" }),
        )
        .await;
    let text = found["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("codemode.gh__search(args: { q: string }): Promise<{ ids?: Array<number> }>"),
        "{text}"
    );
    assert!(!text.contains("pg__"));

    let (failed, text) = gw
        .run(
            "async () => {
               const { ids } = await codemode.gh__search({ q: 'bug' });
               const all = await Promise.all(ids.map(n => codemode.gh__get_issue({ n })));
               console.log('read', all.length);
               return all.map(i => i.n) }",
        )
        .await;
    assert!(!failed, "{text}");
    assert_eq!(text, "[3,5,8]\n\nconsole output:\nread 3");

    let logs = gw
        .storage
        .list_mcp_tool_calls(&McpToolLogQuery::default())
        .unwrap();
    let parent = logs.iter().find(|r| r.tool == "codemode__execute").unwrap();
    assert!(parent.arguments.as_ref().unwrap().contains("Promise.all"));
    let steps: Vec<_> = logs
        .iter()
        .filter(|r| r.parent_id.as_deref() == Some(&parent.call_id))
        .collect();
    assert_eq!(steps.len(), 4);
    assert!(steps.iter().all(|r| r.source == "codemode" && r.ok));
}

#[tokio::test]
async fn code_obeys_direct_tools_key_grants_and_call_limits() {
    let gw = gateway(
        "mode = \"opt_in\"\nallow_non_master = true\nmax_calls = 3\ndirect_tools = [\"*__delete_*\"]",
    )
    .await;
    // Direct tools stay in the list and out of the code
    let tools = gw.tools(ON, "master").await;
    assert!(tools.contains(&"gh__delete_repo".into()) && !tools.contains(&"gh__search".into()));
    let (failed, text) = gw.run("async () => codemode.gh__delete_repo()").await;
    assert!(failed && text.contains("separate tool"), "{text}");
    assert_eq!(gw.calls.load(Ordering::SeqCst), 0);
    let direct = gw.call(ON, "master", "gh__delete_repo", json!({})).await;
    assert_eq!(direct["result"]["content"][0]["text"], "deleted");

    // Code cannot start workflows or itself
    for tool in ["wf__w", "codemode__execute", "codemode__search"] {
        let (failed, _) = gw.run(&format!("async () => codemode.{tool}({{}})")).await;
        assert!(failed, "{tool}");
    }

    // A virtual key runs code with its own grants
    let key = gw.key(&["gh"]);
    let r = gw
        .call(
            ON,
            &key,
            "codemode__execute",
            json!({ "code": "async () => { await codemode.gh__search({ q: 'x' }); return codemode.pg__search({ q: 'x' }) }" }),
        )
        .await;
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("not allowed for this API key"), "{text}");
    assert!(text.contains("- gh__search: ok") && text.contains("- pg__search: failed"));

    // The call limit holds even when the code swallows the error
    let before = gw.calls.load(Ordering::SeqCst);
    let (failed, text) = gw
        .run(
            "async () => (await Promise.allSettled([1,2,3,4,5,6].map(n => codemode.gh__get_issue({ n }))))
               .filter(r => r.status === 'fulfilled').length",
        )
        .await;
    assert!(!failed);
    assert_eq!(text, "3");
    assert_eq!(gw.calls.load(Ordering::SeqCst) - before, 3);
}

#[tokio::test]
async fn failures_and_large_results_are_reported() {
    let gw = gateway("mode = \"opt_in\"\ntimeout_seconds = 1\nmax_output_chars = 500").await;
    let (failed, text) = gw
        .run("async () => { await codemode.gh__search({ q: 'x' }); return codemode.gh__broken() }")
        .await;
    assert!(failed);
    assert_eq!(
        text,
        "Error: nope\n\nTool calls already made (not undone):\n- gh__search: ok\n- gh__broken: failed"
    );

    let (_, text) = gw.run("async () => 'x'.repeat(5000)").await;
    assert!(text.contains("TRUNCATED: 500 of 5000"));

    let (failed, text) = gw
        .run("async () => { await codemode.gh__search({ q: 'x' }); await new Promise(() => {}) }")
        .await;
    assert!(failed && text.starts_with("Timed out"), "{text}");
    assert!(text.contains("- gh__search: ok"));

    // A call that was sent but not awaited still finishes and is logged
    let (failed, _) = gw
        .run("async () => { codemode.pg__get_issue({ n: 1 }); await codemode.gh__search({ q: 'x' }); return 1 }")
        .await;
    assert!(!failed);
    let logs = gw
        .storage
        .list_mcp_tool_calls(&McpToolLogQuery::default())
        .unwrap();
    assert!(logs.iter().any(|r| r.tool == "pg__get_issue" && r.ok));
}

/// Built-ins the engine cannot interrupt still end, and do not take the gateway with them
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninterruptible_code_is_killed() {
    let gw = gateway("mode = \"opt_in\"\ncpu_ms = 200\ntimeout_seconds = 5").await;
    let code = "async () => { await codemode.gh__search({ q: 'x' }); return [].join.call({ length: 2 ** 53 - 1 }) }";
    let started = std::time::Instant::now();
    let runs = futures::future::join_all((0..8).map(|_| gw.run(code))).await;
    for (failed, text) in runs {
        assert!(failed && text.starts_with("CPU limit"), "{text}");
        assert!(text.contains("- gh__search: ok"));
    }
    assert!(started.elapsed() < Duration::from_secs(4));
    // Every slot is free again
    assert_eq!(gw.run("async () => 1 + 1").await, (false, "2".into()));
}

/// The sandbox process ends on its own while its input is still open
#[test]
fn worker_exits_after_the_answer() {
    use std::io::{BufRead, BufReader, Write};
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_open-gateway"))
        .arg("__codemode-worker")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let job = json!({ "code": "async () => 1", "limits": {
        "timeout": { "secs": 5, "nanos": 0 }, "cpu": { "secs": 1, "nanos": 0 }, "memory_bytes": 33554432 } });
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{job}").unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), r#"{"Done":{"result":{"Ok":"1"},"logs":[]}}"#);
    for _ in 0..100 {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    panic!("the sandbox did not exit");
}

/// Arguments and results larger than a pipe buffer, in both directions at once
#[tokio::test]
async fn large_calls_do_not_block_the_sandbox() {
    let gw = gateway("mode = \"opt_in\"\ntimeout_seconds = 10").await;
    let (failed, text) = gw
        .run(
            "async () => {
               const pad = 'y'.repeat(300000);
               const r = await Promise.all(Array.from({ length: 30 }, (_, n) => codemode.gh__get_issue({ n, pad })));
               return r.every((x, n) => x.n === n && x.body.length === 300000) }",
        )
        .await;
    assert_eq!((failed, text.as_str()), (false, "true"));
}

#[test]
fn bad_code_mode_settings_are_rejected() {
    for (table, prefix, expected) in [
        ("memory_mb = 0", "gh", "memory_mb"),
        ("cpu_ms = 60000", "gh", "cpu_ms"),
        ("runner_tool = \"codemode__execute\"", "gh", "reserved"),
        ("max_calls = 5", "codemode", "reserved"),
    ] {
        let cfg: GatewayConfig = toml::from_str(&format!(
            "[server]\nport = 1\n[mcp]\nenabled = true\n[mcp.servers.gh]\nurl = \"http://x/mcp\"\ntool_prefix = \"{prefix}\"\n[mcp.codemode]\nmode = \"opt_in\"\n{table}"
        ))
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains(expected), "{table}: {err}");
    }
}
