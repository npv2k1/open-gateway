use super::response_cache::{include_usage, synthesize_sse, CompletionAssembler};
use super::selector::{ResolvedRoute, ResolvedTarget};
use super::shop;
use super::{
    openai_error_response, AuthenticatedClient, IngressFormat, LlmRouter, NewUsageLog, UsageInfo,
};
use crate::capture::CaptureCollector;
use crate::config::gateways::{JsonGuardConfig, JsonGuardRepairStrategy};
use crate::config::LlmRoutingStrategy;
use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

pub(crate) const CHILD_PREFIX: &str = "req_json_guard_child_";
const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REPAIRS: u8 = 8;
const REQUEST_ID: &str = "x-open-gateway-request-id";
const AUTO_OUTCOME: &str = "x-open-gateway-auto-routing";
const PROVIDER: &str = "x-open-gateway-provider";
const MODEL: &str = "x-open-gateway-model";
const STATUS: &str = "x-og-json-guard";

struct Child {
    id: String,
    next_id: Cell<Option<String>>,
    route: RefCell<Option<ResolvedRoute>>,
    resolved: RefCell<Option<ResolvedRoute>>,
    repair: bool,
}

tokio::task_local! { static CHILD: Child; }

pub(super) fn child_request_id() -> Option<String> {
    CHILD.try_with(|child| child.next_id.take()).ok().flatten()
}

pub(super) fn is_child() -> bool {
    CHILD.try_with(|_| ()).is_ok()
}

pub(super) fn is_repair(id: &str) -> bool {
    CHILD
        .try_with(|child| child.id == id && child.repair)
        .unwrap_or(false)
}

pub(super) fn take_route(id: &str) -> Option<ResolvedRoute> {
    CHILD
        .try_with(|child| {
            (child.id == id)
                .then(|| child.route.borrow_mut().take())
                .flatten()
        })
        .ok()
        .flatten()
}

pub(super) fn observe_route(id: &str, route: &ResolvedRoute) {
    let _ = CHILD.try_with(|child| {
        if child.id == id {
            child.resolved.replace(Some(route.clone()));
        }
    });
}

pub(crate) fn parent_id(id: &str) -> Option<&str> {
    let id = id.strip_suffix("_decision").unwrap_or(id);
    id.strip_prefix(CHILD_PREFIX)?
        .rsplit_once('_')
        .map(|(parent, _)| parent)
}

pub(super) struct Rule {
    validator: Option<jsonschema::Validator>,
    instruction: String,
}

impl Rule {
    pub(super) fn from_request(body: &Value) -> Result<Option<Self>, String> {
        let format = &body["response_format"];
        let mut instruction =
            "Return only one complete JSON value, with no Markdown or surrounding prose."
                .to_owned();
        let validator = match format["type"].as_str() {
            Some("json_object") => None,
            Some("json_schema") => {
                let schema = format["json_schema"]
                    .get("schema")
                    .ok_or("response_format.json_schema.schema is required")?;
                let serialized = schema.to_string();
                if serialized.len() > MAX_SCHEMA_BYTES {
                    return Err("response_format JSON Schema exceeds 64 KiB".to_owned());
                }
                let validator = jsonschema::draft202012::options()
                    .offline()
                    .with_pattern_options(
                        jsonschema::PatternOptions::fancy_regex().backtrack_limit(100_000),
                    )
                    .build(schema)
                    .map_err(|error| {
                        format!(
                            "Invalid response_format JSON Schema: {}",
                            clip(&error.to_string())
                        )
                    })?;
                instruction.push_str(" The JSON must validate against this schema: ");
                instruction.push_str(&serialized);
                Some(validator)
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            validator,
            instruction,
        }))
    }

    fn validate(&self, completion: &mut Value) -> Result<(), Invalid> {
        let mut invalid = Invalid::default();
        let Some(choices) = completion["choices"]
            .as_array_mut()
            .filter(|choices| !choices.is_empty())
        else {
            invalid
                .errors
                .push("Completion contains no choices".to_owned());
            return Err(invalid);
        };
        let mut normalized = Vec::with_capacity(choices.len());
        for (index, choice) in choices.iter().enumerate() {
            let content = choice["message"]["content"].as_str().unwrap_or_default();
            let mut errors = Vec::new();
            match extract_json(content) {
                Ok((text, value)) => {
                    if let Some(validator) = &self.validator {
                        errors.extend(validator.iter_errors(&value).take(8).map(|error| {
                            format!("{}: {}", error.instance_path(), clip(&error.to_string()))
                        }));
                    }
                    normalized.push(text.to_owned());
                }
                Err(error) => errors.push(error),
            }
            if !errors.is_empty() {
                if invalid.errors.is_empty() {
                    invalid.output = content.to_owned();
                }
                invalid.errors.extend(
                    errors
                        .into_iter()
                        .map(|error| format!("Choice {index}: {error}"))
                        .take(8 - invalid.errors.len()),
                );
                if invalid.errors.len() == 8 {
                    break;
                }
            }
        }
        if !invalid.errors.is_empty() {
            return Err(invalid);
        }
        for (choice, text) in choices.iter_mut().zip(normalized) {
            choice["message"]["content"] = json!(text);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Invalid {
    output: String,
    errors: Vec<String>,
}

fn clip(text: &str) -> String {
    text.chars().take(320).collect()
}

fn extract_json(content: &str) -> Result<(&str, Value), String> {
    let trimmed = content.trim();
    if let Ok(value) = serde_json::from_str(trimmed) {
        return Ok((trimmed, value));
    }
    let mut remaining = trimmed;
    while let Some((line, rest)) = remaining.split_once('\n') {
        remaining = rest;
        if matches!(line.trim().to_ascii_lowercase().as_str(), "```json" | "```") {
            if let Some(body) = rest.trim_end().strip_suffix("\n```") {
                if let Ok(value) = serde_json::from_str(body.trim()) {
                    return Ok((body.trim(), value));
                }
            }
            break;
        }
    }
    // Take the first plausible container and require complete JSON through the end.
    let candidate = trimmed
        .find(['{', '['])
        .map(|index| &trimmed[index..])
        .or_else(|| trimmed.split_once(['\n', ':']).map(|(_, rest)| rest.trim()));
    if let Some(candidate) = candidate {
        if let Ok(value) = serde_json::from_str(candidate) {
            return Ok((candidate, value));
        }
    }
    Err("Expected a complete JSON value in message.content".to_owned())
}

pub(super) struct Request<'a> {
    pub ingress: IngressFormat,
    pub rule: Arc<Rule>,
    pub policy: JsonGuardConfig,
    pub route: ResolvedRoute,
    pub request_id: String,
    pub requested_model: String,
    pub started_at: Instant,
    pub ingress_headers: &'a HeaderMap,
    pub ingress_path: &'a str,
    pub client: AuthenticatedClient,
    pub body: Value,
    pub collector: CaptureCollector,
    pub shop_hold: Option<shop::Hold>,
}

struct Candidate {
    headers: HeaderMap,
    completion: Value,
}

impl Candidate {
    fn target_index(&self, route: &ResolvedRoute) -> Option<usize> {
        let provider = self.headers.get(PROVIDER)?.to_str().ok()?;
        let model = self.headers.get(MODEL)?.to_str().ok()?;
        route
            .targets
            .iter()
            .position(|t| t.provider == provider && t.model == model)
    }
}

fn is_tool_turn(completion: &Value) -> bool {
    completion["choices"].as_array().is_some_and(|choices| {
        !choices.is_empty()
            && choices.iter().all(|choice| {
                choice["message"]["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty())
                    || choice["message"]["function_call"].is_object()
            })
    })
}

async fn read_completion(
    response: Response,
    model: &str,
    choices: u64,
) -> Result<Candidate, Response> {
    if !response.status().is_success() {
        return Err(response);
    }
    let (parts, body) = response.into_parts();
    let malformed = || {
        openai_error_response(
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            "Could not assemble the structured upstream completion",
        )
    };
    let bytes = to_bytes(body, MAX_RESPONSE_BYTES)
        .await
        .map_err(|_| malformed())?;
    let is_sse = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|mime| mime.to_str().ok())
        .is_some_and(|mime| mime.starts_with("text/event-stream"));
    let completion = if is_sse {
        let text = std::str::from_utf8(&bytes).map_err(|_| malformed())?;
        let mut assembler = CompletionAssembler::default();
        let mut metadata = json!({});
        for line in text.lines() {
            let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                break;
            }
            if data.is_empty() {
                continue;
            }
            let chunk: Value = serde_json::from_str(data).map_err(|_| malformed())?;
            if chunk.get("error").is_some() {
                return Err(malformed());
            }
            for field in ["id", "created", "model", "split"] {
                if let Some(value) = chunk.get(field).filter(|value| !value.is_null()) {
                    metadata[field] = value.clone();
                }
            }
            assembler.push(&chunk, data.len());
        }
        let mut value = assembler
            .finish(model, choices, UsageInfo::default())
            .ok_or_else(malformed)?;
        for (field, data) in metadata.as_object().into_iter().flatten() {
            value[field] = data.clone();
        }
        value
    } else {
        serde_json::from_slice(&bytes).map_err(|_| malformed())?
    };
    if !completion.is_object() {
        return Err(malformed());
    }
    Ok(Candidate {
        headers: parts.headers,
        completion,
    })
}

fn single_target(route: &ResolvedRoute, target: &ResolvedTarget) -> ResolvedRoute {
    let mut route = route.clone();
    route.targets = vec![target.clone()];
    route.strategy = LlmRoutingStrategy::Priority;
    route.auto = None;
    route.split = None;
    route
}

impl LlmRouter {
    async fn json_guard_attempt(
        &self,
        request: &mut Request<'_>,
        body: Value,
        route: ResolvedRoute,
        repair: bool,
    ) -> (Response, Option<ResolvedRoute>) {
        let retail = request.shop_hold.is_some();
        let id = if retail {
            request.request_id.clone()
        } else {
            child_id(&request.request_id)
        };
        let child = Child {
            next_id: Cell::new((!retail).then(|| id.clone())),
            id,
            route: RefCell::new(Some(route)),
            resolved: RefCell::new(None),
            repair,
        };
        CHILD
            .scope(child, async {
                let response = self
                    .execute_chat_inner(
                        request.ingress,
                        request.ingress_headers,
                        request.ingress_path,
                        request.client.clone(),
                        body,
                        true,
                        request.shop_hold.take(),
                    )
                    .await;
                let resolved = CHILD.with(|scope| scope.resolved.take());
                (response, resolved)
            })
            .await
    }

    pub(super) fn run_json_guard<'a>(
        &'a self,
        mut request: Request<'a>,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        Box::pin(async move {
            let stream = request.body["stream"].as_bool().unwrap_or(false);
            let include_usage = include_usage(&request.body);
            let choices = request.body["n"].as_u64().unwrap_or(1);
            let retail = request.shop_hold.is_some();
            let max_repairs = if retail {
                0
            } else {
                request.policy.max_repairs.min(MAX_REPAIRS)
            };
            let mut original = request.body.clone();
            if !retail {
                if let Some(messages) = original["messages"].as_array_mut() {
                    let leading_instructions = messages
                        .iter()
                        .take_while(|message| {
                            matches!(message["role"].as_str(), Some("system" | "developer"))
                        })
                        .count();
                    let instruction = if super::mcp_tool_loop::is_child() {
                        format!(
                            "Use the available tools when needed. For your final answer: {}",
                            request.rule.instruction
                        )
                    } else {
                        request.rule.instruction.clone()
                    };
                    messages.insert(
                        leading_instructions,
                        json!({"role": "system", "content": instruction}),
                    );
                }
            }
            let mut first_body = original.clone();
            if stream {
                first_body["stream_options"] = json!({"include_usage": true});
            }
            let route = request.route.clone();
            let (response, resolved) = self
                .json_guard_attempt(&mut request, first_body, route, false)
                .await;
            let auto_outcome = response.headers().get(AUTO_OUTCOME).cloned();
            let route = resolved.unwrap_or_else(|| request.route.clone());
            let mut attempts = 0;
            let mut native_rejected = false;

            let mut first = read_completion(response, &request.requested_model, choices).await;
            if let Err(response) = first {
                let (response, rejected_target) = rejected_format(response, &route).await;
                if let Some(index) = rejected_target.filter(|_| max_repairs > 0) {
                    attempts += 1;
                    native_rejected = true;
                    let retry = repair_body(&original, None, true);
                    let (response, _) = self
                        .json_guard_attempt(
                            &mut request,
                            retry,
                            single_target(&route, &route.targets[index]),
                            true,
                        )
                        .await;
                    first = read_completion(response, &request.requested_model, choices).await;
                } else {
                    first = Err(response);
                }
            }
            let mut candidate = match first {
                Ok(candidate) => candidate,
                Err(response) => {
                    return self
                        .finish_json_guard(request, response, stream, retail, attempts)
                        .await
                }
            };
            // Let the outer MCP loop or the client consume tool calls before checking final text.
            let tool_turn = is_tool_turn(&candidate.completion);
            let mut validation = if tool_turn {
                Ok(())
            } else {
                request.rule.validate(&mut candidate.completion)
            };

            let initial_index = candidate.target_index(&route);
            let start = initial_index.unwrap_or(0)
                + usize::from(native_rejected && initial_index.is_some());
            let targets = match request.policy.repair_strategy {
                JsonGuardRepairStrategy::SameThenNext => start..route.targets.len(),
            };
            for index in targets.take(usize::from(max_repairs - attempts)) {
                let Err(invalid) = &validation else { break };
                let repair = repair_body(&original, Some(invalid), false);
                attempts += 1;
                let (response, _) = self
                    .json_guard_attempt(
                        &mut request,
                        repair,
                        single_target(&route, &route.targets[index]),
                        true,
                    )
                    .await;
                match read_completion(response, &request.requested_model, choices).await {
                    Ok(next) if is_tool_turn(&next.completion) => {
                        if let Err(invalid) = &mut validation {
                            invalid.errors.push(format!(
                                "Repair attempt {attempts} returned a tool call instead of JSON"
                            ));
                        }
                    }
                    Ok(next) => {
                        candidate = next;
                        validation = request.rule.validate(&mut candidate.completion);
                    }
                    Err(response) => {
                        if let Err(invalid) = &mut validation {
                            invalid.errors.push(format!(
                                "Repair attempt {attempts} did not return a completion (HTTP {})",
                                response.status().as_u16()
                            ));
                        }
                    }
                }
            }

            let status = match (&validation, attempts) {
                (Ok(()), 0) => "valid",
                (Ok(()), _) => "repaired",
                (Err(_), _) => "failed",
            };
            if !tool_turn {
                let usage = if retail {
                    super::translate::extract_openai_usage(&candidate.completion)
                } else {
                    let (usage, cost, _) = self
                        .storage
                        .json_guard_usage(&request.request_id)
                        .unwrap_or_default();
                    candidate.completion["og_json_guard"] = json!({
                        "status": status, "repairs": attempts, "cost_usd": cost,
                    });
                    if attempts > 0 {
                        candidate.completion["usage"] = json!({
                            "prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens,
                            "total_tokens": usage.total_tokens,
                        });
                    }
                    usage
                };
                let report = &mut candidate.completion["og_json_guard"];
                report["status"] = json!(status);
                report["repairs"] = json!(attempts);
                report["usage"] = json!({
                    "prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens,
                    "total_tokens": usage.total_tokens,
                });
                if let Err(invalid) = validation {
                    report["errors"] = json!(invalid.errors);
                }
            }

            if stream {
                for (field, fallback) in [
                    ("id", json!(request.request_id)),
                    ("created", json!(chrono::Utc::now().timestamp())),
                    ("model", json!(request.requested_model)),
                ] {
                    if candidate.completion[field].is_null() {
                        candidate.completion[field] = fallback;
                    }
                }
            }
            let mut response = if stream {
                Response::new(Body::from(synthesize_sse(
                    &candidate.completion,
                    include_usage,
                )))
            } else {
                Response::new(Body::from(candidate.completion.to_string()))
            };
            *response.headers_mut() = candidate.headers;
            response.headers_mut().remove(header::CONTENT_LENGTH);
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                }),
            );
            if stream {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                response
                    .headers_mut()
                    .insert("x-accel-buffering", HeaderValue::from_static("no"));
            }
            if let Some(outcome) = auto_outcome {
                response.headers_mut().insert(AUTO_OUTCOME, outcome);
            }
            if !tool_turn {
                response
                    .headers_mut()
                    .insert(STATUS, HeaderValue::from_static(status));
            }
            self.finish_json_guard(request, response, stream, retail, attempts)
                .await
        })
    }

    async fn finish_json_guard(
        &self,
        mut request: Request<'_>,
        mut response: Response,
        stream: bool,
        retail: bool,
        attempts: u8,
    ) -> Response {
        if let Ok(id) = HeaderValue::from_str(&request.request_id) {
            response.headers_mut().insert(REQUEST_ID, id);
        }
        if retail {
            return response;
        }
        let latency_ms = request.started_at.elapsed().as_secs_f64() * 1000.0;
        let status = response.status().as_u16();
        let capture_id = if request.collector.is_active() {
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(body, usize::MAX).await.unwrap_or_default();
            let mime = parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("application/json");
            request
                .collector
                .record_ingress_response(status, &parts.headers, &bytes, mime);
            response = Response::from_parts(parts, Body::from(bytes));
            request
                .collector
                .finish(&self.capture, status, latency_ms, u32::from(attempts))
        } else {
            None
        };
        self.record_completed_usage_with_capture(
            &request.client,
            None,
            NewUsageLog {
                request_id: request.request_id,
                gateway: self.gateway_id.clone(),
                virtual_key_id: request.client.virtual_key().map(|key| key.id.clone()),
                virtual_key_name: request.client.virtual_key().map(|key| key.name.clone()),
                ingress_format: request.ingress.as_str().to_owned(),
                requested_model: request.route.virtual_model_id,
                resolved_provider: "json_guard".to_owned(),
                resolved_model: request.requested_model,
                upstream_key_label: None,
                fallback_count: 0,
                stream,
                status_code: status,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms,
                ttft_ms: (stream && response.status().is_success()).then_some(latency_ms),
                error_message: (response
                    .headers()
                    .get(STATUS)
                    .is_some_and(|value| value == "failed"))
                .then(|| "Structured output failed validation".to_owned()),
            },
            capture_id,
        );
        response
    }
}

fn child_id(parent: &str) -> String {
    format!("{CHILD_PREFIX}{parent}_{}", uuid::Uuid::new_v4().simple())
}

fn repair_body(original: &Value, invalid: Option<&Invalid>, prompt_only: bool) -> Value {
    let mut body = original.clone();
    body["stream"] = json!(false);
    body["temperature"] = json!(0);
    if let Some(object) = body.as_object_mut() {
        object.remove("stream_options");
        if prompt_only {
            object.remove("response_format");
        }
        if invalid.is_some() {
            for field in [
                "tools",
                "tool_choice",
                "parallel_tool_calls",
                "functions",
                "function_call",
            ] {
                object.remove(field);
            }
        }
    }
    if let (Some(messages), Some(invalid)) = (body["messages"].as_array_mut(), invalid) {
        messages.push(json!({"role": "assistant", "content": invalid.output}));
        messages.push(json!({"role": "user", "content": format!(
            "The previous output failed JSON validation. Correct these errors and return only the corrected JSON:\n{}",
            invalid.errors.join("\n"),
        )}));
    }
    body
}

async fn rejected_format(response: Response, route: &ResolvedRoute) -> (Response, Option<usize>) {
    if !matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
    ) {
        return (response, None);
    }
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, MAX_RESPONSE_BYTES).await.unwrap_or_default();
    let message = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    let rejected = [
        "response_format",
        "json_schema",
        "responseschema",
        "responsejsonschema",
        "responsemimetype",
    ]
    .iter()
    .any(|field| message.contains(field));
    let index = if rejected {
        route.targets.iter().position(|target| {
            parts
                .headers
                .get(PROVIDER)
                .is_some_and(|provider| provider == target.provider.as_str())
                && parts
                    .headers
                    .get(MODEL)
                    .is_some_and(|model| model == target.model.as_str())
        })
    } else {
        None
    };
    (Response::from_parts(parts, Body::from(bytes)), index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_draft_2020_12_refs_and_tuple_validation() {
        let rule = Rule::from_request(&json!({"response_format":{"type":"json_schema",
            "json_schema":{"schema":{"$defs":{"word":{"type":"string"}},"type":"array",
                "prefixItems":[{"$ref":"#/$defs/word"},{"type":"integer"}],"items":false}}
        }}))
        .unwrap()
        .unwrap();
        let completion = |content: &str| json!({"choices":[{"message":{"content":content}}]});
        assert!(rule.validate(&mut completion(r#"["one",1]"#)).is_ok());
        assert!(rule.validate(&mut completion(r#"["one",1,2]"#)).is_err());
    }

    #[test]
    fn extracts_only_an_entire_value() {
        for content in [
            "Expected: 42",
            "```JSON\r\ntrue\r\n```",
            "Here is the result:\n{\"answer\":42}",
        ] {
            assert!(extract_json(content).is_ok(), "{content}");
        }
        for content in [
            "{\"invalid\":{}",
            "{} {}",
            "{\"answer\":42} trailing",
            "```json",
        ] {
            assert!(extract_json(content).is_err(), "{content}");
        }
    }
}
