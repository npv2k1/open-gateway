//! Execute explicitly enabled MCP tools through the ordinary chat routing and accounting path.

use super::{translate, AuthenticatedClient, IngressFormat, LlmRouter, UsageInfo};
use crate::capture::CaptureCollector;
use crate::config::gateways::McpToolLoopConfig;
use crate::config::LlmRoutingStrategy;
use crate::llm::selector::ResolvedRoute;
use crate::mcp::{AggregatedToolInfo, McpGateway};
use crate::storage::NewUsageLog;
use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::{timeout_at, Instant as Deadline};

pub(crate) const CHILD_PREFIX: &str = "req_mcp_child_";
const MAX_TOOL_CALLS: usize = 16;
const MAX_PARALLEL: usize = 4;
const MAX_TOOL_BYTES: usize = 32 * 1024;
const MAX_TOOLS: usize = 64;
const MAX_COMPLETION_BYTES: usize = 4 * 1024 * 1024;
const TOTAL_TIMEOUT_SECONDS: u64 = 300;

struct ChildScope {
    parent: String,
    next_id: Cell<Option<String>>,
    ingress: IngressFormat,
    guard: Option<Arc<super::json_guard::Rule>>,
}
tokio::task_local! { static CHILD: ChildScope; }

fn new_child_id(parent: &str) -> String {
    format!("{CHILD_PREFIX}{parent}_{}", uuid::Uuid::new_v4().simple())
}

pub(super) fn is_child() -> bool {
    CHILD.try_with(|_| ()).is_ok()
}

pub(super) fn child_request_id() -> Option<String> {
    CHILD
        .try_with(|scope| {
            scope
                .next_id
                .take()
                .unwrap_or_else(|| new_child_id(&scope.parent))
        })
        .ok()
}

pub(super) fn usage_ingress(ingress: IngressFormat) -> IngressFormat {
    CHILD.try_with(|scope| scope.ingress).unwrap_or(ingress)
}

pub(super) fn guard_rule() -> Option<Arc<super::json_guard::Rule>> {
    CHILD.try_with(|scope| scope.guard.clone()).ok().flatten()
}

pub(crate) fn parent_id(id: &str) -> Option<&str> {
    id.strip_prefix(CHILD_PREFIX)?
        .rsplit_once('_')
        .map(|(parent, _)| parent)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Override {
    servers: Option<Vec<String>>,
    max_steps: Option<u32>,
}

type Rejection = (StatusCode, &'static str, &'static str);

fn invalid(message: &'static str) -> Rejection {
    (StatusCode::BAD_REQUEST, "invalid_request_error", message)
}

impl LlmRouter {
    pub(super) fn mcp_loop_config(
        &self,
        route: &ResolvedRoute,
        ingress: IngressFormat,
        client: &AuthenticatedClient,
        requested: Option<Value>,
        allow: bool,
    ) -> Result<Option<McpToolLoopConfig>, Rejection> {
        if !allow || is_child() || super::split::is_child() {
            return Ok(None);
        }
        let default = self.mcp_combos.get(&route.virtual_model_id);
        if default.is_none() && requested.is_none() {
            return Ok(None);
        }
        if !matches!(ingress.as_str(), "openai" | "anthropic" | "responses") {
            return if requested.is_some() {
                Err(invalid("MCP tools require a chat format"))
            } else {
                Ok(None)
            };
        }
        let overrides: Override = match requested {
            Some(value) if !value.is_object() => return Err(invalid("mcp must be an object")),
            Some(value) => serde_json::from_value(value)
                .map_err(|_| invalid("Invalid mcp servers or max_steps"))?,
            None => Override::default(),
        };
        let mut config = default.cloned().unwrap_or_default();
        if let Some(servers) = overrides.servers {
            config.servers = servers;
        }
        if let Some(steps) = overrides.max_steps {
            config.max_steps = steps;
        }
        if !(1..=McpToolLoopConfig::MAX_STEPS).contains(&config.max_steps)
            || config.servers.len() > McpToolLoopConfig::MAX_SERVERS
            || config.servers.iter().any(|server| server.trim().is_empty())
        {
            return Err(invalid("MCP max_steps or server count is out of range"));
        }
        config.servers.sort_unstable();
        config.servers.dedup();
        if config.servers.is_empty() {
            return Ok(None);
        }
        if route.strategy == LlmRoutingStrategy::Split {
            return Err(invalid("MCP tools do not run on Split combos"));
        }
        let permitted = match client {
            AuthenticatedClient::Master => true,
            AuthenticatedClient::VirtualKey(key) => config
                .servers
                .iter()
                .all(|server| key.allowed_mcp_servers.contains(server)),
            _ => false,
        };
        if !permitted {
            return Err((
                StatusCode::FORBIDDEN,
                "permission_error",
                "The caller cannot use the requested MCP servers",
            ));
        }
        if !self.mcp.as_ref().is_some_and(|mcp| {
            config
                .servers
                .iter()
                .all(|server| mcp.tool_server_enabled(server))
        }) {
            return Err(invalid("A requested MCP server is unknown or disabled"));
        }
        Ok(Some(config))
    }
}

pub(super) struct LoopInput<'a> {
    pub ingress: IngressFormat,
    pub headers: &'a HeaderMap,
    pub path: &'a str,
    pub client: AuthenticatedClient,
    pub request: Value,
    pub id: String,
    pub model: String,
    pub combo: String,
    pub started: Instant,
    pub collector: CaptureCollector,
    pub config: McpToolLoopConfig,
    pub guard: Option<Arc<super::json_guard::Rule>>,
}

#[derive(Serialize)]
struct ToolTrace {
    tool: String,
    args_bytes: usize,
    duration_ms: u64,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

struct ToolCaptureEvent {
    step: u32,
    server: String,
    tool: String,
    ok: bool,
    payload: Vec<u8>,
}

#[derive(Serialize)]
struct StepTrace {
    step: u32,
    request_id: String,
    status: u16,
    duration_ms: u64,
    tools: Vec<ToolTrace>,
}

struct ChatResult {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl ChatResult {
    fn error(status: StatusCode, message: &str) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: json!({
                "error":{"type":if status.is_client_error() { "invalid_request_error" } else { "gateway_error" }, "message":message}
            }),
        }
    }
}

fn ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn caller_names(request: &Value) -> BTreeSet<String> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn portable_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || matches!(char, '-' | '_') {
                char
            } else {
                '_'
            }
        })
        .collect();
    if clean == name && clean.len() <= 64 {
        return clean;
    }
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(name.as_bytes()));
    format!("{}__{}", &clean[..clean.len().min(48)], &hash[..12])
}

async fn discover(
    mcp: &McpGateway,
    config: &McpToolLoopConfig,
    caller: &BTreeSet<String>,
) -> Result<BTreeMap<String, AggregatedToolInfo>, &'static str> {
    let pages = stream::iter(
        config
            .servers
            .iter()
            .cloned()
            .map(|server| async move { mcp.chat_tools(&server).await }),
    )
    .buffered(MAX_PARALLEL)
    .collect::<Vec<_>>()
    .await;
    let mut tools = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for page in pages {
        for tool in page.map_err(|_| "Could not discover tools from a configured MCP server")? {
            if tool.name.is_empty()
                || (!config.tools.is_empty() && !config.tools.contains(&tool.name))
                || tool.input_schema.to_string().len() > 16 * 1024
            {
                continue;
            }
            let name = portable_name(&tool.name);
            if caller.contains(&name) || ambiguous.contains(&name) {
                continue;
            }
            if tools.insert(name.clone(), tool).is_some() {
                tools.remove(&name);
                ambiguous.insert(name);
            }
        }
    }
    Ok(tools.into_iter().take(MAX_TOOLS).collect())
}

async fn call_tool(
    mcp: &McpGateway,
    tools: &BTreeMap<String, AggregatedToolInfo>,
    call: Value,
    deadline: Deadline,
    position: usize,
    step: u32,
) -> (Value, ToolTrace, ToolCaptureEvent) {
    let started = Instant::now();
    let name = call["function"]["name"].as_str().unwrap_or("unknown");
    let raw = &call["function"]["arguments"];
    let args_bytes = raw.as_str().map_or_else(|| raw.to_string().len(), str::len);
    let server = tools
        .get(name)
        .map(|tool| tool.server.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let original_name = tools
        .get(name)
        .map(|tool| tool.original_name.as_str())
        .unwrap_or(name)
        .to_string();
    let result = async {
        let tool = tools
            .get(name)
            .ok_or("Tool was not advertised by the gateway")?;
        if position >= MAX_TOOL_CALLS || args_bytes > MAX_TOOL_BYTES {
            return Err("Tool call limit exceeded");
        }
        let arguments = match raw {
            Value::String(raw) => serde_json::from_str::<Value>(raw).ok(),
            Value::Object(_) => Some(raw.clone()),
            _ => None,
        }
        .filter(Value::is_object)
        .ok_or("Tool arguments must be a JSON object")?;
        let result = mcp
            .call_chat_tool(tool, arguments)
            .await
            .map_err(|_| "MCP tool is unavailable")?;
        if !result.ok {
            return Err("MCP tool call failed");
        }
        let mut output = result.result.unwrap_or_default();
        if let Some(fields) = output.as_object_mut() {
            fields.remove("_meta");
        }
        let is_error = output["isError"] == true;
        let text = output.to_string();
        if text.len() > MAX_TOOL_BYTES {
            return Err("MCP tool output exceeded the byte limit");
        }
        Ok((text, is_error))
    };
    let (content, error) = match timeout_at(deadline, result).await {
        Ok(Ok((content, is_error))) => (content, is_error.then_some("MCP tool reported an error")),
        Ok(Err(error)) => (
            json!({"isError":true,"error":error}).to_string(),
            Some(error),
        ),
        Err(_) => (
            json!({"isError":true,"error":"MCP tool timed out"}).to_string(),
            Some("MCP tool timed out"),
        ),
    };
    let value = json!({"role":"tool","tool_call_id":call["id"],"content":content});
    let duration_ms = ms(started);
    let ok = error.is_none();
    let capture_payload = json!({
        "step": step,
        "server": &server,
        "tool": &original_name,
        "portable_name": name,
        "tool_call_id": &call["id"],
        "arguments": raw,
        "output": serde_json::from_str::<Value>(&content).unwrap_or_else(|_| Value::String(content.clone())),
        "ok": ok,
        "duration_ms": duration_ms,
        "error": error,
    })
    .to_string()
    .into_bytes();
    (
        value,
        ToolTrace {
            tool: name.chars().take(64).collect(),
            args_bytes,
            duration_ms,
            ok,
            error,
        },
        ToolCaptureEvent {
            step,
            server,
            tool: original_name,
            ok,
            payload: capture_payload,
        },
    )
}

impl LlmRouter {
    async fn mcp_model_step(
        &self,
        input: &LoopInput<'_>,
        request: Value,
        id: String,
        deadline: Deadline,
    ) -> ChatResult {
        let started = Instant::now();
        let scope = ChildScope {
            parent: input.id.clone(),
            next_id: Cell::new(Some(id.clone())),
            ingress: input.ingress,
            guard: input.guard.clone(),
        };
        let result = timeout_at(
            deadline,
            CHILD.scope(scope, async {
                let response = Box::pin(self.execute_chat_inner(
                    if input.ingress == IngressFormat::Responses {
                        IngressFormat::Responses
                    } else {
                        IngressFormat::OpenAi
                    },
                    input.headers,
                    input.path,
                    input.client.clone(),
                    request,
                    true,
                    None,
                ))
                .await;
                let (parts, body) = response.into_parts();
                let body = to_bytes(body, MAX_COMPLETION_BYTES)
                    .await
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                match body {
                    Some(body) => ChatResult {
                        status: parts.status,
                        headers: parts.headers,
                        body,
                    },
                    None => ChatResult::error(
                        StatusCode::BAD_GATEWAY,
                        "MCP model step returned an invalid completion",
                    ),
                }
            }),
        )
        .await
        .unwrap_or_else(|_| {
            ChatResult::error(
                StatusCode::GATEWAY_TIMEOUT,
                "MCP tool loop deadline elapsed",
            )
        });
        if !result.status.is_success() && !self.storage.has_split_usage_log(&id).unwrap_or(false) {
            self.record_completed_usage(
                &input.client,
                None,
                usage_entry(
                    &self.gateway_id,
                    input,
                    id,
                    "",
                    result.status,
                    false,
                    started,
                ),
            );
        }
        result
    }

    pub(super) fn run_mcp_loop<'a>(
        &'a self,
        mut input: LoopInput<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            let stream_response = input.request["stream"] == true;
            let include_usage = super::response_cache::include_usage(&input.request);
            let total_budget = (u64::from(input.config.max_steps)
                * input.config.step_timeout_seconds)
                .min(TOTAL_TIMEOUT_SECONDS);
            let deadline = Deadline::now() + Duration::from_secs(total_budget);
            let mut steps = Vec::new();
            let mut captured_tools = Vec::new();
            let mut result = self
                .mcp_rounds(&input, deadline, &mut steps, &mut captured_tools)
                .await;
            let (usage, cost, _) = self.storage.mcp_loop_usage(&input.id).unwrap_or_default();
            let report = json!({"model_calls":steps.len(),"cost_usd":cost,"total_tokens":usage.total_tokens,"steps":steps});
            if result.status.is_success() {
                result.body["id"] = json!(input.id);
                result.body["model"] = json!(input.model);
                result.body["usage"] = usage_json(usage);
                if input.ingress == IngressFormat::Anthropic {
                    let tool_limit = result.body["choices"][0]["finish_reason"] == "tool_limit";
                    result.body = translate::openai_resp_to_anthropic(&result.body, &input.model).0;
                    if tool_limit {
                        result.body["stop_reason"] = json!("tool_limit");
                    }
                }
            } else if input.ingress == IngressFormat::Anthropic {
                result.body = json!({"type":"error","error":result.body["error"]});
            }
            if input.config.expose_trace {
                result.body["og_trace"] = report.clone();
            }

            let status = result.status;
            let mut client_headers = HeaderMap::new();
            for (name, value) in &result.headers {
                if name.as_str().starts_with("x-open-gateway-")
                    || matches!(
                        name.as_str(),
                        "x-og-native-tools-skipped" | "x-og-json-guard"
                    )
                {
                    client_headers.insert(name.clone(), value.clone());
                }
            }
            if let Ok(id) = HeaderValue::from_str(&input.id) {
                client_headers.insert("x-open-gateway-request-id", id);
            }
            client_headers.insert("x-og-cache", HeaderValue::from_static("bypass"));

            let parent_usage = usage_entry(
                &self.gateway_id,
                &input,
                input.id.clone(),
                "mcp_tool_loop",
                status,
                stream_response,
                input.started,
            );
            let capture_id = if input.collector.is_active() {
                for ev in &captured_tools {
                    input.collector.record_custom_part(
                        "mcp_tool_call",
                        ev.step,
                        Some(&ev.server),
                        Some(&ev.tool),
                        Some(if ev.ok { 200 } else { 502 }),
                        "{}".to_string(),
                        &ev.payload,
                        "application/json",
                    );
                }
                input.collector.record_custom_part(
                    "mcp_tool_loop_trace",
                    0,
                    Some("mcp_tool_loop"),
                    Some(&input.model),
                    Some(status.as_u16()),
                    "{}".to_string(),
                    report.to_string().as_bytes(),
                    "application/json",
                );
                input.collector.record_ingress_response(
                    status.as_u16(),
                    &client_headers,
                    result.body.to_string().as_bytes(),
                    "application/json",
                );
                let latency_ms = input.started.elapsed().as_secs_f64() * 1000.0;
                input
                    .collector
                    .finish(&self.capture, status.as_u16(), latency_ms, 0)
            } else {
                None
            };
            self.record_completion(
                &input.client,
                None,
                parent_usage,
                capture_id,
                None,
                None,
                Some(&report),
            );
            let mut response = if stream_response && status.is_success() {
                let mut body = String::new();
                if input.config.expose_trace {
                    for step in report["steps"].as_array().into_iter().flatten() {
                        body.push_str(&format!(": x-og-tool-step {step}\n\n"));
                    }
                    body.push_str(&format!(": x-og-tool-trace {report}\n\n"));
                }
                if input.ingress == IngressFormat::Anthropic {
                    body.push_str(&anthropic_sse(&result.body));
                } else {
                    body.push_str(&super::response_cache::synthesize_sse(
                        &result.body,
                        include_usage,
                    ));
                }
                let mut response = (status, Body::from(body)).into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/event-stream"),
                );
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                response
            } else {
                (status, Json(result.body)).into_response()
            };
            response.headers_mut().extend(client_headers);
            response
        })
    }

    async fn mcp_rounds(
        &self,
        input: &LoopInput<'_>,
        deadline: Deadline,
        steps: &mut Vec<StepTrace>,
        captured_tools: &mut Vec<ToolCaptureEvent>,
    ) -> ChatResult {
        let Some(mcp) = &self.mcp else {
            return ChatResult::error(StatusCode::BAD_REQUEST, "MCP is unavailable");
        };
        let mut request = if input.ingress == IngressFormat::Anthropic {
            match translate::anthropic_req_to_openai(&input.request, &input.model) {
                Ok(body) => body,
                Err(_) => {
                    return ChatResult::error(
                        StatusCode::BAD_REQUEST,
                        "Invalid Anthropic tool request",
                    )
                }
            }
        } else {
            input.request.clone()
        };
        if request["messages"].as_array().is_none() || request["n"].as_u64().is_some_and(|n| n != 1)
        {
            return ChatResult::error(
                StatusCode::BAD_REQUEST,
                "MCP tools require messages and a single model choice",
            );
        }
        request["stream"] = json!(false);
        request
            .as_object_mut()
            .expect("chat request object")
            .remove("stream_options");
        let caller = caller_names(&request);
        let step_budget = Duration::from_secs(input.config.step_timeout_seconds);
        let catalog = match timeout_at(
            deadline.min(Deadline::now() + step_budget),
            discover(mcp, &input.config, &caller),
        )
        .await
        {
            Ok(Ok(catalog)) if !catalog.is_empty() => catalog,
            Ok(Ok(_)) => {
                return ChatResult::error(
                    StatusCode::BAD_REQUEST,
                    "No usable MCP tools are available",
                )
            }
            Ok(Err(error)) => return ChatResult::error(StatusCode::BAD_GATEWAY, error),
            Err(_) => {
                return ChatResult::error(
                    StatusCode::GATEWAY_TIMEOUT,
                    "MCP tool discovery timed out",
                )
            }
        };
        if request["tools"].is_null() {
            request["tools"] = json!([]);
        }
        let Some(tools) = request["tools"].as_array_mut() else {
            return ChatResult::error(StatusCode::BAD_REQUEST, "tools must be an array");
        };
        tools.extend(catalog.iter().map(|(name,tool)| json!({"type":"function","function":{
            "name":name,"description":tool.description.as_deref().unwrap_or_default().chars().take(2000).collect::<String>(),
            "parameters":tool.input_schema
        }})));
        for step in 1..=input.config.max_steps {
            let started = Instant::now();
            let id = new_child_id(&input.id);
            let step_deadline = deadline.min(Deadline::now() + step_budget);
            let mut result = self
                .mcp_model_step(input, request.clone(), id.clone(), step_deadline)
                .await;
            steps.push(StepTrace {
                step,
                request_id: id,
                status: result.status.as_u16(),
                duration_ms: ms(started),
                tools: Vec::new(),
            });
            let trace = steps.last_mut().expect("current step");
            if !result.status.is_success() {
                return result;
            }
            let Some(choice) = result.body["choices"]
                .as_array_mut()
                .and_then(|choices| choices.first_mut())
            else {
                return ChatResult::error(
                    StatusCode::BAD_GATEWAY,
                    "MCP model step returned no assistant choice",
                );
            };
            if !choice["message"].is_object() {
                return ChatResult::error(
                    StatusCode::BAD_GATEWAY,
                    "MCP model step returned no assistant message",
                );
            }
            if let Some(calls) = choice["message"]["tool_calls"].as_array_mut() {
                if calls.is_empty() {
                    return result;
                }
                if calls.iter().any(|call| {
                    call["function"]["name"]
                        .as_str()
                        .is_some_and(|name| caller.contains(name))
                }) {
                    calls.retain(|call| {
                        call["function"]["name"]
                            .as_str()
                            .is_some_and(|name| caller.contains(name))
                    });
                    choice["finish_reason"] = json!("tool_calls");
                    return result;
                }
                if step == input.config.max_steps {
                    choice["message"]
                        .as_object_mut()
                        .expect("assistant message")
                        .remove("tool_calls");
                    choice["finish_reason"] = json!("tool_limit");
                    return result;
                }
                // A response can contain multiple calls, but only the first bounded set is eligible to execute.
                // Keep the rest as explicit errors so the next turn has a result for each advertised call ID.
                if calls.len() > MAX_TOOL_CALLS * 4 {
                    return ChatResult::error(
                        StatusCode::BAD_GATEWAY,
                        "MCP model step returned too many tool calls",
                    );
                }
                for (i, call) in calls.iter_mut().enumerate() {
                    if !call.is_object() {
                        return ChatResult::error(
                            StatusCode::BAD_GATEWAY,
                            "MCP model step returned a malformed call",
                        );
                    }
                    if !call["id"].is_string() {
                        call["id"] = json!(format!("call_mcp_{step}_{i}"));
                    }
                }
                let concurrency = if input.config.parallel_tool_calls {
                    MAX_PARALLEL
                } else {
                    1
                };
                let results =
                    stream::iter(calls.iter().cloned().enumerate().map(|(position, call)| {
                        call_tool(mcp, &catalog, call, step_deadline, position, step)
                    }))
                    .buffered(concurrency)
                    .collect::<Vec<_>>()
                    .await;
                let messages = request["messages"]
                    .as_array_mut()
                    .expect("validated messages");
                messages.push(choice["message"].clone());
                for (message, tool, capture_event) in results {
                    messages.push(message);
                    trace.tools.push(tool);
                    captured_tools.push(capture_event);
                }
                trace.duration_ms = ms(started);
                if Deadline::now() >= deadline {
                    return ChatResult::error(
                        StatusCode::GATEWAY_TIMEOUT,
                        "MCP tool loop deadline elapsed",
                    );
                }
            } else {
                return result;
            }
        }
        unreachable!("validated nonzero step count");
    }
}

fn usage_json(usage: UsageInfo) -> Value {
    json!({"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total_tokens})
}

fn usage_entry(
    gateway: &str,
    input: &LoopInput<'_>,
    id: String,
    provider: &str,
    status: StatusCode,
    stream: bool,
    started: Instant,
) -> NewUsageLog {
    NewUsageLog {
        request_id: id,
        gateway: gateway.to_owned(),
        virtual_key_id: input.client.virtual_key().map(|key| key.id.clone()),
        virtual_key_name: input.client.virtual_key().map(|key| key.name.clone()),
        ingress_format: input.ingress.as_str().into(),
        requested_model: input.combo.clone(),
        resolved_provider: provider.into(),
        resolved_model: input.model.clone(),
        upstream_key_label: None,
        fallback_count: 0,
        stream,
        status_code: status.as_u16(),
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
        grounded: false,
        prompt_cache: None,
        latency_ms: started.elapsed().as_secs_f64() * 1000.0,
        ttft_ms: None,
        error_message: (!status.is_success()).then(|| "MCP tool loop model request failed".into()),
    }
}

fn anthropic_sse(message: &Value) -> String {
    let mut output = String::new();
    let mut emit = |kind: &str, mut body: Value| {
        body["type"] = json!(kind);
        output.push_str(&format!("event: {kind}\ndata: {body}\n\n"));
    };
    let mut start = message.clone();
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    start["usage"]["output_tokens"] = json!(0);
    emit("message_start", json!({"message":start}));
    for (index, part) in message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut block = part.clone();
        if part["type"] == "text" {
            block["text"] = json!("");
            emit(
                "content_block_start",
                json!({"index":index,"content_block":block}),
            );
            emit(
                "content_block_delta",
                json!({"index":index,"delta":{"type":"text_delta","text":part["text"]}}),
            );
        } else if part["type"] == "tool_use" {
            block["input"] = json!({});
            emit(
                "content_block_start",
                json!({"index":index,"content_block":block}),
            );
            emit(
                "content_block_delta",
                json!({"index":index,"delta":{"type":"input_json_delta","partial_json":part["input"].to_string()}}),
            );
        }
        emit("content_block_stop", json!({"index":index}));
    }
    emit(
        "message_delta",
        json!({"delta":{"stop_reason":message["stop_reason"],"stop_sequence":null},"usage":message["usage"]}),
    );
    emit("message_stop", json!({}));
    output
}
