//! Google Gemini Antigravity Agent (Interactions API `/v1beta/interactions`).
//!
//! Supports:
//! 1. Native passthrough (`POST /v1beta/interactions`, `GET /v1beta/interactions/:id`,
//!    `POST /v1beta/interactions/:id:cancel`) with key affinity in SQLite `agent_interactions`
//!    and pre-execution-only create failover.
//! 2. OpenAI `/chat/completions` wrapper for combos targeting `gemini_interactions` or
//!    `antigravity-*` models (background create, polling, client disconnect/timeout cancel,
//!    SSE step progress streaming, `requires_action` tool_calls roundtrip, usage & spend logging).

use super::{
    attach_gateway_headers, estimate_cost_usd, format_error_response, resolve_env_value, LlmRouter,
    NewUsageLog, UsageInfo,
};
use crate::api_key::SharedApiKeySelector;
use crate::capture::{redact::redact_headers, CaptureCollector};
use crate::config::{LlmProviderConfig, ProviderFormat};
use crate::live_logs::{now_iso, LiveLogEvent};
use crate::llm::key_balancer::ResolvedProviderKey;
use crate::llm::selector::{is_retryable_status, ResolvedRoute, ResolvedTarget};
use crate::llm::types::{AuthenticatedClient, IngressFormat};
use crate::storage::interactions::AgentInteractionRecord;
use crate::storage::Storage;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::warn;

pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_AGENT_ID: &str = "antigravity-preview-09-2026";
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 3000;
pub const DEFAULT_MAX_POLL_TIMEOUT_SECS: u64 = 900;

/// Normalize base URL for `/interactions` so it ends cleanly at `/v1beta` (or `/v1`).
pub fn interactions_base_url(base_url: &str) -> String {
    let trimmed = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    }
    .trim_end_matches('/');
    if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1beta")
    }
}

pub fn is_antigravity_model(model: &str) -> bool {
    let m = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    m.starts_with("antigravity-")
}

pub fn is_antigravity_target(provider: &LlmProviderConfig, model: &str) -> bool {
    provider.format == ProviderFormat::GeminiInteractions
        || (provider.format == ProviderFormat::Gemini && is_antigravity_model(model))
}

pub fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "failed" | "requires_action" | "incomplete" | "cancelled"
    )
}

/// Remove sampling & thinking parameters rejected by the Interactions API (upstream 400).
pub fn strip_unsupported_params(obj: &mut Map<String, Value>) {
    const DISALLOWED: &[&str] = &[
        "temperature",
        "top_p",
        "top_k",
        "stop",
        "stop_sequences",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "presence_penalty",
        "frequency_penalty",
        "seed",
        "logprobs",
        "top_logprobs",
        "n",
        "response_format",
    ];
    for key in DISALLOWED {
        obj.remove(*key);
    }
    let thinking_keys: Vec<String> = obj
        .keys()
        .filter(|k| k.starts_with("thinking_"))
        .cloned()
        .collect();
    for k in thinking_keys {
        obj.remove(&k);
    }
}

fn parse_data_image_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.split(';').next().unwrap_or("image/png").trim();
    if meta.contains(";base64") && !data.is_empty() {
        Some((mime.to_string(), data.to_string()))
    } else {
        None
    }
}

fn message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                p.get("text")
                    .or_else(|| p.get("input_text"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn push_user_parts(content: &Value, out: &mut Vec<Value>) {
    match content {
        Value::String(s) => {
            if !s.is_empty() {
                out.push(json!({ "type": "text", "text": s }));
            }
        }
        Value::Array(parts) => {
            for part in parts {
                let ptype = part.get("type").and_then(Value::as_str).unwrap_or("text");
                if matches!(ptype, "text" | "input_text") {
                    if let Some(txt) = part.get("text").and_then(Value::as_str) {
                        if !txt.is_empty() {
                            out.push(json!({ "type": "text", "text": txt }));
                        }
                    }
                } else if ptype == "image_url" {
                    let url = part
                        .get("image_url")
                        .and_then(|u| u.get("url").or(Some(u)))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some((mime, data)) = parse_data_image_url(url) {
                        out.push(json!({
                            "type": "image",
                            "data": data,
                            "mime_type": mime,
                        }));
                    } else if !url.is_empty() {
                        out.push(json!({ "type": "text", "text": format!("[Image: {url}]") }));
                    }
                }
            }
        }
        _ => {}
    }
}

fn tool_result_value(content: &Value) -> Value {
    match content {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!(s)),
        other => other.clone(),
    }
}

/// Translate an OpenAI `/chat/completions` payload into an Interactions `POST /interactions` body.
pub fn openai_chat_to_interaction_create(req: &Value, target_model: &str) -> anyhow::Result<Value> {
    let ext = req.get("antigravity").and_then(Value::as_object);
    let previous_interaction_id = ext
        .and_then(|o| o.get("previous_interaction_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let messages = req
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("OpenAI request missing 'messages' array"))?;

    // Track tool_call_id -> function_name across history for `role: "tool"` messages.
    let mut call_names: HashMap<String, String> = HashMap::new();
    let mut last_tool_call_msg_idx: Option<usize> = None;
    for (idx, msg) in messages.iter().enumerate() {
        if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
            last_tool_call_msg_idx = Some(idx);
            for tc in tcs {
                if let (Some(id), Some(name)) = (
                    tc.get("id").and_then(Value::as_str),
                    tc.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str),
                ) {
                    call_names.insert(id.to_string(), name.to_string());
                }
            }
        }
    }

    let start_idx = if previous_interaction_id.is_some() {
        last_tool_call_msg_idx
            .map(|i| i + 1)
            .unwrap_or_else(|| messages.len().saturating_sub(1))
    } else {
        0
    };

    let mut input_parts: Vec<Value> = Vec::new();
    for msg in messages.iter().skip(start_idx) {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = msg.get("content").unwrap_or(&Value::Null);
        match role {
            "system" | "developer" => {
                let txt = message_text(content);
                if !txt.trim().is_empty() {
                    input_parts.push(json!({
                        "type": "text",
                        "text": format!("System instructions:\n{txt}")
                    }));
                }
            }
            "user" => push_user_parts(content, &mut input_parts),
            "assistant" => {
                let txt = message_text(content);
                if !txt.trim().is_empty() {
                    input_parts.push(json!({
                        "type": "text",
                        "text": format!("Assistant:\n{txt}")
                    }));
                }
            }
            "tool" => {
                let call_id = msg
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = msg
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| call_names.get(call_id).map(String::as_str))
                    .unwrap_or("function");
                input_parts.push(json!({
                    "type": "function_result",
                    "name": name,
                    "call_id": call_id,
                    "result": tool_result_value(content),
                }));
            }
            _ => {}
        }
    }

    if input_parts.is_empty() {
        anyhow::bail!("Could not construct any Antigravity 'input' items from messages");
    }

    let agent_name = ext
        .and_then(|o| o.get("agent"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if is_antigravity_model(target_model) {
                target_model.to_string()
            } else {
                DEFAULT_AGENT_ID.to_string()
            }
        });

    let mut payload = Map::new();
    payload.insert("agent".to_string(), json!(agent_name));
    payload.insert("input".to_string(), Value::Array(input_parts));
    payload.insert("background".to_string(), json!(true));

    if let Some(prev_id) = previous_interaction_id {
        payload.insert("previous_interaction_id".to_string(), json!(prev_id));
    }

    // Environment defaults to "remote" unless overridden via `antigravity.environment`.
    let env_val = ext
        .and_then(|o| o.get("environment"))
        .cloned()
        .unwrap_or_else(|| json!("remote"));
    payload.insert("environment".to_string(), env_val);

    // Build agent_config if supplied OR if combo target specified an underlying Gemini model name.
    if let Some(mut ac) = ext.and_then(|o| o.get("agent_config")).cloned() {
        if let Some(ac_obj) = ac.as_object_mut() {
            strip_unsupported_params(ac_obj);
        }
        payload.insert("agent_config".to_string(), ac);
    } else if !is_antigravity_model(target_model) && !target_model.trim().is_empty() {
        payload.insert(
            "agent_config".to_string(),
            json!({
                "type": "antigravity",
                "model": target_model.trim(),
            }),
        );
    }

    // Merge OpenAI function tools + `antigravity.tools` (preserving unknown fields/tools).
    let mut merged_tools: Vec<Value> = Vec::new();
    let mut search_requested = req
        .get("web_search_options")
        .is_some_and(|value| !value.is_null());
    if let Some(oa_tools) = req.get("tools").and_then(Value::as_array) {
        for tool in oa_tools {
            if tool["type"] == "web_search" {
                search_requested = true;
            } else if tool.get("type").and_then(Value::as_str) == Some("function") {
                if let Some(func) = tool.get("function") {
                    let mut entry = json!({
                        "type": "function",
                        "name": func.get("name").cloned().unwrap_or(Value::Null),
                    });
                    if let Some(desc) = func.get("description") {
                        entry["description"] = desc.clone();
                    }
                    if let Some(params) = func.get("parameters") {
                        entry["parameters"] = params.clone();
                    }
                    merged_tools.push(entry);
                } else {
                    merged_tools.push(tool.clone());
                }
            } else {
                merged_tools.push(tool.clone());
            }
        }
    }
    if let Some(ag_tools) = ext.and_then(|o| o.get("tools")).and_then(Value::as_array) {
        merged_tools.extend(ag_tools.iter().cloned());
    }
    if search_requested
        && !merged_tools
            .iter()
            .any(|tool| tool["type"] == "google_search")
    {
        merged_tools.push(json!({"type": "google_search"}));
    }
    if !merged_tools.is_empty() {
        payload.insert("tools".to_string(), Value::Array(merged_tools));
    }

    // Preserve unknown extension fields inside `antigravity` for forward preview compatibility.
    if let Some(ext_obj) = ext {
        for (k, v) in ext_obj {
            if !matches!(
                k.as_str(),
                "environment" | "previous_interaction_id" | "tools" | "agent_config" | "agent"
            ) {
                payload.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    strip_unsupported_params(&mut payload);
    Ok(Value::Object(payload))
}

/// Extract usage counters from an Interactions API response (`usage.total_tokens`, etc.).
pub fn extract_interaction_usage(resp: &Value) -> UsageInfo {
    let u = &resp["usage"];
    let prompt = u
        .get("total_input_tokens")
        .or_else(|| u.get("input_tokens"))
        .or_else(|| u.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = u
        .get("total_output_tokens")
        .or_else(|| u.get("output_tokens"))
        .or_else(|| u.get("completion_tokens"))
        .and_then(Value::as_u64);
    let total = u
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(prompt + completion.unwrap_or(0));
    UsageInfo {
        prompt_tokens: prompt,
        completion_tokens: completion.unwrap_or_else(|| total.saturating_sub(prompt)),
        total_tokens: total,
        upstream_output_tokens: completion,
        ..UsageInfo::default()
    }
    .normalize()
}

/// Extract the final text output from an Interactions API response (`output_text` or `outputs`/`steps`).
pub fn extract_output_text(resp: &Value) -> Option<String> {
    if let Some(txt) = resp.get("output_text").and_then(Value::as_str) {
        if !txt.is_empty() {
            return Some(txt.to_string());
        }
    }
    if let Some(outputs) = resp.get("outputs").and_then(Value::as_array) {
        let joined: String = outputs
            .iter()
            .filter_map(|o| o.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    if let Some(steps) = resp.get("steps").and_then(Value::as_array) {
        for step in steps.iter().rev() {
            if let Some(txt) = step.get("text").and_then(Value::as_str) {
                if !txt.is_empty() {
                    return Some(txt.to_string());
                }
            }
        }
    }
    None
}

/// Extract pending `function_call` items from `steps[]` or `outputs[]` when `status == "requires_action"`.
pub fn extract_pending_tool_calls(resp: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen_calls = std::collections::HashSet::new();
    let mut resolved_ids = std::collections::HashSet::new();

    if let Some(steps) = resp.get("steps").and_then(Value::as_array) {
        for step in steps {
            let st_type = step.get("type").and_then(Value::as_str).unwrap_or("");
            if st_type == "function_result" {
                if let Some(cid) = step.get("call_id").and_then(Value::as_str) {
                    resolved_ids.insert(cid.to_string());
                }
            } else if let Some(fr) = step.get("function_result") {
                if let Some(cid) = fr.get("call_id").and_then(Value::as_str) {
                    resolved_ids.insert(cid.to_string());
                }
            }
        }
    }

    let collect_from = |items: &[Value],
                        out: &mut Vec<Value>,
                        seen: &mut std::collections::HashSet<String>| {
        for item in items {
            let candidate = if item.get("type").and_then(Value::as_str) == Some("function_call") {
                Some(item)
            } else {
                item.get("function_call")
            };
            if let Some(fc) = candidate {
                let id = fc
                    .get("id")
                    .or_else(|| fc.get("call_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if id.is_empty() || resolved_ids.contains(&id) || !seen.insert(id.clone()) {
                    continue;
                }
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("function");
                let args_val = fc.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let args_str = match args_val {
                    Value::String(s) => s,
                    other => serde_json::to_string(&other).unwrap_or_else(|_| "{}".to_string()),
                };
                out.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": args_str,
                    }
                }));
            }
        }
    };

    if let Some(steps) = resp.get("steps").and_then(Value::as_array) {
        collect_from(steps, &mut out, &mut seen_calls);
    }
    if let Some(outputs) = resp.get("outputs").and_then(Value::as_array) {
        collect_from(outputs, &mut out, &mut seen_calls);
    }
    out
}

pub fn build_antigravity_extension(resp: &Value) -> Value {
    json!({
        "interaction_id": resp.get("id").cloned().unwrap_or(Value::Null),
        "environment_id": resp.get("environment_id").cloned().unwrap_or(Value::Null),
        "status": resp.get("status").cloned().unwrap_or(Value::Null),
        "steps": resp.get("steps").cloned().unwrap_or_else(|| json!([])),
    })
}

/// Translate a terminal Interactions API response into an OpenAI `/chat/completions` JSON response.
pub fn interaction_to_openai_chat(resp: &Value, requested_model: &str) -> (Value, UsageInfo) {
    let usage = extract_interaction_usage(resp);
    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let tool_calls = if status == "requires_action" {
        extract_pending_tool_calls(resp)
    } else {
        Vec::new()
    };

    let (message, finish_reason) = if !tool_calls.is_empty() {
        (
            json!({
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": tool_calls,
            }),
            "tool_calls",
        )
    } else {
        let content = extract_output_text(resp).unwrap_or_default();
        let reason = if status == "incomplete" {
            "length"
        } else {
            "stop"
        };
        (
            json!({
                "role": "assistant",
                "content": content,
            }),
            reason,
        )
    };

    let id = resp
        .get("id")
        .and_then(Value::as_str)
        .map(|i| format!("chatcmpl_{i}"))
        .unwrap_or_else(|| format!("chatcmpl_{}", uuid::Uuid::new_v4().simple()));

    let out = json!({
        "id": id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason,
        }],
        "usage": {
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
        },
        "antigravity": build_antigravity_extension(resp),
    });
    (out, usage)
}

fn attach_antigravity_headers(hdrs: &mut HeaderMap, resp: &Value) {
    if let Some(id) = resp.get("id").and_then(Value::as_str) {
        if let Ok(v) = HeaderValue::from_str(id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-interaction-id"), v);
        }
    }
    if let Some(env_id) = resp.get("environment_id").and_then(Value::as_str) {
        if let Ok(v) = HeaderValue::from_str(env_id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-environment-id"), v);
        }
    }
    if let Some(status) = resp.get("status").and_then(Value::as_str) {
        if let Ok(v) = HeaderValue::from_str(status) {
            hdrs.insert(
                HeaderName::from_static("x-open-gateway-interaction-status"),
                v,
            );
        }
    }
}

fn format_step_progress(idx: usize, step: &Value) -> String {
    let st_type = step.get("type").and_then(Value::as_str).unwrap_or("step");
    if st_type == "function_call" || step.get("function_call").is_some() {
        let fc = step.get("function_call").unwrap_or(step);
        let name = fc.get("name").and_then(Value::as_str).unwrap_or("tool");
        return format!("[step {}: tool call `{}`]\n", idx + 1, name);
    }
    if let Some(txt) = step
        .get("thought")
        .or_else(|| step.get("text"))
        .or_else(|| step.get("summary"))
        .and_then(Value::as_str)
    {
        return format!("[step {}: {}] {}\n", idx + 1, st_type, txt);
    }
    format!("[step {}: {}]\n", idx + 1, st_type)
}

fn build_upstream_interaction_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    mut url: String,
    provider_cfg: &LlmProviderConfig,
    key: &ResolvedProviderKey,
    inbound_revision: Option<&str>,
    default_timeout_secs: u64,
) -> reqwest::RequestBuilder {
    if let (Some(qp), Some(ref sec)) = (&key.query_param_name, &key.secret) {
        let encoded =
            percent_encoding::utf8_percent_encode(sec, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&format!("{qp}={encoded}"));
    }
    let mut req = client.request(method, &url);
    if key.query_param_name.is_none() {
        if let Some(ref sec) = key.secret {
            if key.oauth_connection_id.is_some() {
                let hdr = key.header_name.as_deref().unwrap_or("Authorization");
                let prefix = key.oauth_header_prefix.as_deref().unwrap_or("Bearer ");
                req = req.header(hdr, format!("{prefix}{sec}"));
            } else {
                let hdr = key.header_name.as_deref().unwrap_or("x-goog-api-key");
                req = req.header(hdr, sec.as_str());
            }
        }
    }
    for (hk, hv) in &key.oauth_extra_headers {
        req = req.header(hk.as_str(), hv.as_str());
    }
    for (k, v) in &provider_cfg.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    // Config `api_revision` unless caller supplied explicit `Api-Revision` header.
    let has_provider_rev = provider_cfg
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("api-revision"));
    if let Some(rev) = inbound_revision
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (!has_provider_rev)
                .then_some(provider_cfg.api_revision.as_deref())
                .flatten()
        })
    {
        req = req.header("Api-Revision", rev);
    }
    let timeout_secs = provider_cfg.timeout_seconds.unwrap_or(default_timeout_secs);
    req.timeout(Duration::from_secs(timeout_secs.max(1)))
}

fn redacted_interaction_headers_json(
    provider_cfg: &LlmProviderConfig,
    key: &ResolvedProviderKey,
    inbound_revision: Option<&str>,
    redact_hdrs: &[String],
) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if key.query_param_name.is_none() {
        if let Some(ref sec) = key.secret {
            let hdr = if key.oauth_connection_id.is_some() {
                key.header_name.as_deref().unwrap_or("Authorization")
            } else {
                key.header_name.as_deref().unwrap_or("x-goog-api-key")
            };
            pairs.push((hdr.to_string(), sec.clone()));
        }
    }
    for (hk, hv) in &key.oauth_extra_headers {
        pairs.push((hk.clone(), hv.clone()));
    }
    for (k, v) in &provider_cfg.headers {
        pairs.push((k.clone(), v.clone()));
    }
    if let Some(rev) = inbound_revision.map(str::trim).filter(|s| !s.is_empty()) {
        pairs.push(("Api-Revision".to_string(), rev.to_string()));
    }
    let refs = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()));
    serde_json::to_string(&redact_headers(refs, redact_hdrs)).unwrap_or_else(|_| "{}".to_string())
}

/// Resolve the exact `ResolvedProviderKey` recorded on an interaction row for key affinity.
pub fn resolve_bound_key(
    _provider_name: &str,
    provider_cfg: &LlmProviderConfig,
    pools: &HashMap<String, SharedApiKeySelector>,
    record: &AgentInteractionRecord,
) -> Option<ResolvedProviderKey> {
    if !provider_cfg.api_keys.is_empty() {
        if let Some(idx) = record.key_index {
            if let Some(entry) = provider_cfg.api_keys.get(idx) {
                if let Some(secret) = resolve_env_value(&entry.key) {
                    return Some(ResolvedProviderKey {
                        key_index: Some(idx),
                        pool: None,
                        label: record.key_id.clone(),
                        secret: Some(secret),
                        account_id: None,
                        header_name: None,
                        query_param_name: None,
                        quota: None,
                        oauth_connection_id: None,
                        oauth_header_prefix: None,
                        oauth_extra_headers: HashMap::new(),
                    });
                }
            }
        }
    }
    if let Some(pool_name) = record
        .key_pool
        .as_ref()
        .or(provider_cfg.api_key_pool.as_ref())
    {
        if let Some(sel) = pools.get(pool_name) {
            if let Some(idx) = record.key_index {
                if let Some((_, entry)) = sel.ordered_entries().into_iter().find(|(i, _)| *i == idx)
                {
                    if let Some(secret) = resolve_env_value(&entry.key) {
                        return Some(ResolvedProviderKey {
                            key_index: Some(idx),
                            pool: Some(pool_name.clone()),
                            label: record.key_id.clone(),
                            secret: Some(secret),
                            account_id: None,
                            header_name: Some(sel.header_name.clone()),
                            query_param_name: sel.query_param_name.clone(),
                            quota: None,
                            oauth_connection_id: None,
                            oauth_header_prefix: None,
                            oauth_extra_headers: HashMap::new(),
                        });
                    }
                }
            }
        }
    }
    provider_cfg
        .api_key
        .as_deref()
        .and_then(resolve_env_value)
        .map(|sec| ResolvedProviderKey {
            key_index: None,
            pool: None,
            label: record.key_id.clone(),
            secret: Some(sec),
            account_id: None,
            header_name: None,
            query_param_name: None,
            quota: None,
            oauth_connection_id: None,
            oauth_header_prefix: None,
            oauth_extra_headers: HashMap::new(),
        })
}

/// Cancels an active background interaction on Drop unless explicitly disarmed when terminal.
struct InteractionCancelGuard {
    armed: bool,
    interaction_id: String,
    cancel_url: String,
    client: reqwest::Client,
    provider_cfg: LlmProviderConfig,
    key: ResolvedProviderKey,
    api_revision: Option<String>,
    default_timeout_secs: u64,
    storage: Arc<Storage>,
    started_at: Instant,
}

impl InteractionCancelGuard {
    #[allow(clippy::too_many_arguments)]
    fn new(
        interaction_id: String,
        base_url: &str,
        client: reqwest::Client,
        provider_cfg: LlmProviderConfig,
        key: ResolvedProviderKey,
        api_revision: Option<String>,
        default_timeout_secs: u64,
        storage: Arc<Storage>,
        started_at: Instant,
    ) -> Self {
        let cancel_url = format!("{}/interactions/{}:cancel", base_url, interaction_id);
        Self {
            armed: true,
            interaction_id,
            cancel_url,
            client,
            provider_cfg,
            key,
            api_revision,
            default_timeout_secs,
            storage,
            started_at,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn send_cancel_now(&mut self) -> Option<Value> {
        self.armed = false;
        let req = build_upstream_interaction_request(
            &self.client,
            reqwest::Method::POST,
            self.cancel_url.clone(),
            &self.provider_cfg,
            &self.key,
            self.api_revision.as_deref(),
            self.default_timeout_secs,
        );
        let parsed = match req.send().await {
            Ok(resp) => resp.json::<Value>().await.ok(),
            Err(e) => {
                warn!(
                    interaction_id = %self.interaction_id,
                    error = %e.without_url(),
                    "Failed cancelling Antigravity interaction on upstream"
                );
                None
            }
        };
        let duration_ms = self.started_at.elapsed().as_secs_f64() * 1000.0;
        let _ = self.storage.update_agent_interaction(
            &self.interaction_id,
            "cancelled",
            None,
            &now_iso(),
            duration_ms,
            0,
            0,
            0,
            0.0,
            None,
            None,
            None,
            parsed.as_ref(),
        );
        parsed
    }
}

impl Drop for InteractionCancelGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let client = self.client.clone();
        let cancel_url = self.cancel_url.clone();
        let provider_cfg = self.provider_cfg.clone();
        let key = self.key.clone();
        let api_rev = self.api_revision.clone();
        let timeout = self.default_timeout_secs;
        let id = self.interaction_id.clone();
        let storage = self.storage.clone();
        let duration_ms = self.started_at.elapsed().as_secs_f64() * 1000.0;
        tokio::spawn(async move {
            let req = build_upstream_interaction_request(
                &client,
                reqwest::Method::POST,
                cancel_url,
                &provider_cfg,
                &key,
                api_rev.as_deref(),
                timeout,
            );
            let _ = req.send().await;
            let _ = storage.update_agent_interaction(
                &id,
                "cancelled",
                None,
                &now_iso(),
                duration_ms,
                0,
                0,
                0,
                0.0,
                None,
                None,
                None,
                None,
            );
        });
    }
}

fn record_interaction_state_and_usage(
    router: &LlmRouter,
    record: &AgentInteractionRecord,
    resp: &Value,
    duration_ms: f64,
    client_opt: Option<&AuthenticatedClient>,
) {
    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("in_progress");
    let env_id = resp.get("environment_id").and_then(Value::as_str);
    let output_text = extract_output_text(resp);
    let error_msg = resp.get("error").and_then(|e| {
        e.get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| (!e.is_null()).then(|| e.to_string()))
    });
    let usage = extract_interaction_usage(resp);
    let target_pricing = router
        .config
        .models
        .iter()
        .find(|m| m.id == record.combo)
        .and_then(|m| {
            m.targets
                .iter()
                .find(|t| t.provider == record.provider && t.model == record.model)
        });
    let (in_cpm, out_cpm) = target_pricing
        .map(|t| (t.input_cost_per_million, t.output_cost_per_million))
        .or_else(|| {
            let base = router
                .config
                .providers
                .get(&record.provider)
                .map(|p| p.base_url.as_str())
                .unwrap_or("");
            crate::llm::catalog::lookup_model_pricing(&record.provider, base, &record.model)
        })
        .unwrap_or((0.0, 0.0));
    let cost_usd = estimate_cost_usd(usage, in_cpm, out_cpm);

    let _ = router.storage.update_agent_interaction(
        &record.id,
        status,
        env_id,
        &now_iso(),
        duration_ms,
        usage.prompt_tokens,
        usage.completion_tokens,
        usage.total_tokens,
        cost_usd,
        output_text.as_deref(),
        error_msg.as_deref(),
        resp.get("usage"),
        Some(resp),
    );

    if is_terminal_status(status) {
        if let Ok(true) = router
            .storage
            .mark_agent_interaction_usage_logged(&record.id)
        {
            if let Some(vk) = client_opt.and_then(|c| c.virtual_key()) {
                if cost_usd > 0.0 {
                    let _ = router.storage.record_virtual_key_spend(&vk.id, cost_usd);
                }
            }
            let _ = router.storage.insert_usage_log(&NewUsageLog {
                request_id: format!("int_{}", record.id),
                gateway: router.gateway_id.clone(),
                virtual_key_id: client_opt.and_then(|c| c.virtual_key().map(|k| k.id.clone())),
                virtual_key_name: client_opt.and_then(|c| c.virtual_key().map(|k| k.name.clone())),
                ingress_format: "gemini_interactions".to_string(),
                requested_model: record.combo.clone(),
                resolved_provider: record.provider.clone(),
                resolved_model: record.model.clone(),
                upstream_key_label: Some(record.key_id.clone()),
                fallback_count: 0,
                stream: false,
                status_code: if status == "failed" { 502 } else { 200 },
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.total_tokens,
                cost_usd,
                grounded: false,
                prompt_cache: None,
                latency_ms: duration_ms,
                ttft_ms: None,
                error_message: error_msg,
            });
        }
    }
}

fn find_native_create_route(router: &LlmRouter, req_body: &Value) -> Option<ResolvedRoute> {
    let hint = req_body
        .get("model")
        .or_else(|| req_body.get("agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(name) = hint {
        if let Ok(route) = router.resolve_targets_or_empty_gateway_msg(name) {
            if route.targets.iter().any(|t| {
                router
                    .config
                    .providers
                    .get(&t.provider)
                    .is_some_and(|p| is_antigravity_target(p, &t.model))
            }) {
                return Some(route);
            }
        }
    }

    // Fallback: synthesize an ephemeral single-provider route if caller sent native `agent = "..."`
    // without a matching combo ID, pointing at the first enabled `gemini_interactions` provider.
    let (pname, _) = router
        .config
        .providers
        .iter()
        .find(|(_, p)| p.enabled && p.format == ProviderFormat::GeminiInteractions)?;
    let model_name = hint.unwrap_or(DEFAULT_AGENT_ID).to_string();
    let (in_cpm, out_cpm) =
        crate::llm::catalog::lookup_model_pricing(pname, DEFAULT_BASE_URL, &model_name)
            .unwrap_or((0.0, 0.0));
    Some(ResolvedRoute {
        virtual_model_id: model_name.clone(),
        strategy: crate::config::LlmRoutingStrategy::Priority,
        auto: None,
        split: None,
        targets: vec![ResolvedTarget {
            provider: pname.clone(),
            model: model_name,
            priority: 1,
            weight: 1,
            input_cost_per_million: in_cpm,
            output_cost_per_million: out_cpm,
            supports_vision: true,
            supports_audio: false,
            supports_tools: true,
            native_tools: None,
        }],
        vision_fallback_model: None,
        audio_fallback_model: None,
        vision_bridge_prompt: None,
        audio_bridge_prompt: None,
        cooldown_seconds: router.config.default_cooldown_seconds,
        max_retries: router.config.default_max_retries,
    })
}

async fn create_interaction_with_failover(
    router: &LlmRouter,
    route: &ResolvedRoute,
    payload: &Value,
    inbound_revision: Option<&str>,
    caller: Option<&str>,
    caller_key_id: Option<&str>,
    mut collector: Option<&mut CaptureCollector>,
) -> Result<
    (
        ResolvedTarget,
        LlmProviderConfig,
        ResolvedProviderKey,
        Value,
        u32,
    ),
    (StatusCode, String),
> {
    let max_attempts = (1 + route.max_retries as usize)
        .min(route.targets.len())
        .max(1);
    let mut last_status = StatusCode::BAD_GATEWAY;
    let mut last_error = "No Antigravity upstream target succeeded".to_string();
    let mut attempted_targets = 0usize;
    let mut attempt_ordinal = 0u32;
    let payload_bytes = if collector.as_ref().is_some_and(|c| c.is_active()) {
        serde_json::to_vec(payload).unwrap_or_default()
    } else {
        Vec::new()
    };

    for (idx, target) in route.targets.iter().cloned().enumerate() {
        if attempted_targets >= max_attempts {
            break;
        }
        let Some(provider_cfg) = router.config.providers.get(&target.provider) else {
            continue;
        };
        if !is_antigravity_target(provider_cfg, &target.model) {
            continue;
        }
        attempted_targets += 1;
        let keys = router
            .resolve_candidate_keys(&target.provider, provider_cfg)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        let base_url = interactions_base_url(&provider_cfg.base_url);
        let create_url = format!("{base_url}/interactions");

        let mut target_had_retryable = false;
        for key in keys {
            attempt_ordinal += 1;
            if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                let hdr_json = redacted_interaction_headers_json(
                    provider_cfg,
                    &key,
                    inbound_revision,
                    c.redact_headers_config(),
                );
                c.record_attempt_request(
                    attempt_ordinal,
                    &target.provider,
                    &target.model,
                    &create_url,
                    hdr_json,
                    &payload_bytes,
                    "application/json",
                );
            }
            let req = build_upstream_interaction_request(
                &router.client,
                reqwest::Method::POST,
                create_url.clone(),
                provider_cfg,
                &key,
                inbound_revision,
                router.config.default_timeout_seconds,
            )
            .json(payload);

            match req.send().await {
                Ok(resp) => {
                    let sc = resp.status();
                    let body_bytes = resp.bytes().await.unwrap_or_default();
                    if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                        c.record_attempt_response(
                            attempt_ordinal,
                            &target.provider,
                            &target.model,
                            Some(sc.as_u16()),
                            "{}".to_string(),
                            &body_bytes,
                            "application/json",
                        );
                    }
                    let parsed: Option<Value> = serde_json::from_slice(&body_bytes).ok();

                    // NEVER retry a create that returned an interaction ID (work may have started).
                    if sc.is_success() {
                        if let Some(val) = parsed {
                            if val.get("id").and_then(Value::as_str).is_some() {
                                router
                                    .key_balancer
                                    .record_key_success(&target.provider, &key);
                                router
                                    .selector
                                    .record_success(&target.provider, &target.model);

                                if let Some(id) = val.get("id").and_then(Value::as_str) {
                                    let now = now_iso();
                                    let status = val
                                        .get("status")
                                        .and_then(Value::as_str)
                                        .unwrap_or("in_progress");
                                    let rec = AgentInteractionRecord {
                                        id: id.to_string(),
                                        gateway: router.gateway_id.clone(),
                                        combo: route.virtual_model_id.clone(),
                                        provider: target.provider.clone(),
                                        model: target.model.clone(),
                                        key_id: key.label.clone(),
                                        key_index: key.key_index,
                                        key_pool: key.pool.clone(),
                                        status: status.to_string(),
                                        environment_id: val
                                            .get("environment_id")
                                            .and_then(Value::as_str)
                                            .map(str::to_string),
                                        previous_interaction_id: payload
                                            .get("previous_interaction_id")
                                            .and_then(Value::as_str)
                                            .map(str::to_string),
                                        caller: caller.map(str::to_string),
                                        caller_key_id: caller_key_id.map(str::to_string),
                                        created_at: now.clone(),
                                        updated_at: now,
                                        duration_ms: 0.0,
                                        input_tokens: 0,
                                        output_tokens: 0,
                                        total_tokens: 0,
                                        cost_usd: 0.0,
                                        usage_logged: false,
                                        output_text: extract_output_text(&val),
                                        error_message: None,
                                        usage_json: val.get("usage").cloned(),
                                        last_response_json: Some(val.clone()),
                                    };
                                    let _ = router.storage.upsert_agent_interaction(&rec);
                                }
                                return Ok((target, provider_cfg.clone(), key, val, idx as u32));
                            }
                            last_status = StatusCode::BAD_GATEWAY;
                            last_error = "Antigravity create response missing 'id'".to_string();
                            return Err((last_status, last_error));
                        }
                        return Err((
                            StatusCode::BAD_GATEWAY,
                            "Antigravity create returned invalid JSON".to_string(),
                        ));
                    }

                    let code = sc.as_u16();
                    let err_txt = String::from_utf8_lossy(&body_bytes).to_string();
                    // Check if upstream returned an `id` inside error payload before retrying.
                    if parsed
                        .as_ref()
                        .and_then(|v| v.get("id").and_then(Value::as_str))
                        .is_some()
                    {
                        return Err((sc, err_txt));
                    }

                    // Pre-execution failure: safe to failover across keys / targets.
                    if code == 401
                        || code == 403
                        || code == 429
                        || code >= 500
                        || is_retryable_status(code)
                    {
                        target_had_retryable = true;
                        last_status = sc;
                        last_error = err_txt.clone();
                        router.key_balancer.record_key_failure(
                            &target.provider,
                            &key,
                            Some(code),
                            err_txt,
                            route.cooldown_seconds,
                        );
                        continue;
                    }
                    return Err((sc, err_txt));
                }
                Err(e) => {
                    let is_connect = e.is_connect();
                    let clean_err = e.without_url().to_string();
                    if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                        c.record_attempt_response(
                            attempt_ordinal,
                            &target.provider,
                            &target.model,
                            None,
                            "{}".to_string(),
                            clean_err.as_bytes(),
                            "text/plain",
                        );
                    }
                    // Only failover on connect errors (guaranteed pre-execution).
                    // Timeouts or mid-stream drops after TCP send may have already created upstream work!
                    if is_connect {
                        target_had_retryable = true;
                        last_status = StatusCode::BAD_GATEWAY;
                        last_error = format!("Connect error: {clean_err}");
                        router.key_balancer.record_key_failure(
                            &target.provider,
                            &key,
                            None,
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        continue;
                    }
                    return Err((
                        StatusCode::GATEWAY_TIMEOUT,
                        format!("Upstream create request failed: {clean_err}"),
                    ));
                }
            }
        }
        if target_had_retryable {
            router.selector.record_failure(
                &target.provider,
                &target.model,
                Some(last_status.as_u16()),
                last_error.clone(),
                route.cooldown_seconds,
            );
        }
    }

    Err((last_status, last_error))
}

async fn send_poll_or_cancel(
    router: &LlmRouter,
    rec: &AgentInteractionRecord,
    method: reqwest::Method,
    suffix: &str,
    inbound_revision: Option<&str>,
    client_opt: Option<&AuthenticatedClient>,
    mut collector: Option<&mut CaptureCollector>,
) -> Result<Value, (StatusCode, String)> {
    let provider_cfg = router.config.providers.get(&rec.provider).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!(
                "Provider '{}' for interaction '{}' not found",
                rec.provider, rec.id
            ),
        )
    })?;
    let key = resolve_bound_key(&rec.provider, provider_cfg, &router.api_key_selectors, rec)
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                format!(
                    "Unable to resolve bound key '{}' for interaction '{}'",
                    rec.key_id, rec.id
                ),
            )
        })?;
    let base_url = interactions_base_url(&provider_cfg.base_url);
    let url = format!("{base_url}/interactions/{}{suffix}", rec.id);
    let started = chrono::DateTime::parse_from_rfc3339(&rec.created_at)
        .map(|dt| {
            let ms = (chrono::Utc::now() - dt.with_timezone(&chrono::Utc)).num_milliseconds();
            ms.max(0) as f64
        })
        .unwrap_or(0.0);

    if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
        let hdr_json = redacted_interaction_headers_json(
            provider_cfg,
            &key,
            inbound_revision,
            c.redact_headers_config(),
        );
        c.record_attempt_request(
            1,
            &rec.provider,
            &rec.model,
            &url,
            hdr_json,
            &[],
            "application/json",
        );
    }

    let resp = build_upstream_interaction_request(
        &router.client,
        method,
        url,
        provider_cfg,
        &key,
        inbound_revision,
        router.config.default_timeout_seconds,
    )
    .send()
    .await
    .map_err(|e| {
        let msg = format!("Upstream interaction request failed: {}", e.without_url());
        if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
            c.record_attempt_response(
                1,
                &rec.provider,
                &rec.model,
                None,
                "{}".to_string(),
                msg.as_bytes(),
                "text/plain",
            );
        }
        (StatusCode::BAD_GATEWAY, msg)
    })?;

    let sc = resp.status();
    let bytes = resp.bytes().await.unwrap_or_default();
    if let Some(c) = collector.filter(|c| c.is_active()) {
        c.record_attempt_response(
            1,
            &rec.provider,
            &rec.model,
            Some(sc.as_u16()),
            "{}".to_string(),
            &bytes,
            "application/json",
        );
    }
    if !sc.is_success() {
        return Err((sc, String::from_utf8_lossy(&bytes).to_string()));
    }
    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("Upstream returned invalid JSON: {e}"),
        )
    })?;
    record_interaction_state_and_usage(router, rec, &val, started, client_opt);
    Ok(val)
}

/// Poll an interaction directly by ID (used by UI `POST /api/agents/interactions/:id/poll`).
pub(crate) async fn poll_interaction_by_id(
    router: &LlmRouter,
    interaction_id: &str,
) -> Result<(AgentInteractionRecord, Value), (StatusCode, String)> {
    let rec = router
        .storage
        .get_agent_interaction(interaction_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("Unknown interaction '{interaction_id}'"),
            )
        })?;
    let val = send_poll_or_cancel(router, &rec, reqwest::Method::GET, "", None, None, None).await?;
    let updated = router
        .storage
        .get_agent_interaction(interaction_id)
        .ok()
        .flatten()
        .unwrap_or(rec);
    Ok((updated, val))
}

/// Cancel an interaction directly by ID (used by UI `POST /api/agents/interactions/:id/cancel`).
pub(crate) async fn cancel_interaction_by_id(
    router: &LlmRouter,
    interaction_id: &str,
) -> Result<(AgentInteractionRecord, Value), (StatusCode, String)> {
    let rec = router
        .storage
        .get_agent_interaction(interaction_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("Unknown interaction '{interaction_id}'"),
            )
        })?;
    let val = send_poll_or_cancel(
        router,
        &rec,
        reqwest::Method::POST,
        ":cancel",
        None,
        None,
        None,
    )
    .await?;
    let updated = router
        .storage
        .get_agent_interaction(interaction_id)
        .ok()
        .flatten()
        .unwrap_or(rec);
    Ok((updated, val))
}

fn caller_identity(client: &AuthenticatedClient) -> (&str, Option<&str>) {
    match client {
        AuthenticatedClient::VirtualKey(vk) => (vk.name.as_str(), Some(vk.id.as_str())),
        AuthenticatedClient::Master => ("master", None),
        AuthenticatedClient::Anonymous => ("anonymous", None),
        AuthenticatedClient::Retail => ("retail", None),
    }
}

fn can_access_interaction(client: &AuthenticatedClient, rec: &AgentInteractionRecord) -> bool {
    match client {
        AuthenticatedClient::Master => true,
        AuthenticatedClient::VirtualKey(vk) => rec.caller_key_id.as_deref() == Some(vk.id.as_str()),
        AuthenticatedClient::Anonymous => rec.caller_key_id.is_none(),
        AuthenticatedClient::Retail => {
            rec.caller_key_id.is_none() && rec.caller.as_deref() == Some("retail")
        }
    }
}

/// Native passthrough `POST /v1beta/interactions`.
pub(crate) async fn handle_native_create(
    router: &LlmRouter,
    headers: &HeaderMap,
    master_access_token: &crate::config::MasterAccessTokenConfig,
    body: axum::body::Bytes,
) -> Response {
    let started_at = Instant::now();
    let request_id = format!("int_{}", uuid::Uuid::new_v4().simple());
    let client = match router.authenticate(headers, master_access_token) {
        Ok(c) => c,
        Err((status, kind, msg)) => {
            return format_error_response(IngressFormat::Gemini, status, kind, &msg);
        }
    };
    let req_body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return format_error_response(
                IngressFormat::Gemini,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {e}"),
            );
        }
    };
    let Some(route) = find_native_create_route(router, &req_body) else {
        return format_error_response(
            IngressFormat::Gemini,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No Gemini Antigravity (`gemini_interactions`) provider configured",
        );
    };
    let inbound_rev = headers
        .get("api-revision")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (caller, caller_key_id) = caller_identity(&client);

    let mut collector = router
        .capture()
        .begin_request(
            &request_id,
            &router.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            headers,
        )
        .with_traffic_type("agent");
    if collector.is_active() {
        collector.record_ingress_request(
            "POST",
            "/v1beta/interactions",
            headers,
            &body,
            "application/json",
        );
    }

    match create_interaction_with_failover(
        router,
        &route,
        &req_body,
        inbound_rev.as_deref(),
        Some(caller),
        caller_key_id,
        Some(&mut collector),
    )
    .await
    {
        Ok((target, _pcfg, key, val, fallback_count)) => {
            if let Some(id) = val.get("id").and_then(Value::as_str) {
                if let Ok(Some(rec)) = router.storage.get_agent_interaction(id) {
                    record_interaction_state_and_usage(router, &rec, &val, 0.0, Some(&client));
                }
            }
            let mut resp = (StatusCode::OK, Json(val.clone())).into_response();
            attach_gateway_headers(
                resp.headers_mut(),
                &request_id,
                &target.provider,
                &target.model,
                fallback_count,
                Some(&key.label),
            );
            attach_antigravity_headers(resp.headers_mut(), &val);
            if collector.is_active() {
                let raw = serde_json::to_vec(&val).unwrap_or_default();
                collector.record_ingress_response(200, resp.headers(), &raw, "application/json");
                collector.finish(
                    router.capture(),
                    200,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    fallback_count,
                );
            }
            resp
        }
        Err((sc, err)) => {
            if collector.is_active() {
                let raw = serde_json::to_vec(&json!({ "error": { "message": &err } }))
                    .unwrap_or_default();
                collector.record_ingress_response(
                    sc.as_u16(),
                    &HeaderMap::new(),
                    &raw,
                    "application/json",
                );
                collector.finish(
                    router.capture(),
                    sc.as_u16(),
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    0,
                );
            }
            format_error_response(IngressFormat::Gemini, sc, "upstream_error", &err)
        }
    }
}

/// Native passthrough `GET /v1beta/interactions/:id` and `POST /v1beta/interactions/:id:cancel`.
pub(crate) async fn handle_native_get_or_cancel(
    router: &LlmRouter,
    headers: &HeaderMap,
    master_access_token: &crate::config::MasterAccessTokenConfig,
    interaction_id: &str,
    is_cancel: bool,
) -> Response {
    let started_at = Instant::now();
    let request_id = format!("int_{}", uuid::Uuid::new_v4().simple());
    let client = match router.authenticate(headers, master_access_token) {
        Ok(c) => c,
        Err((status, kind, msg)) => {
            return format_error_response(IngressFormat::Gemini, status, kind, &msg);
        }
    };
    let rec = match router.storage.get_agent_interaction(interaction_id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return format_error_response(
                IngressFormat::Gemini,
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("Unknown interaction '{interaction_id}'"),
            );
        }
        Err(e) => {
            return format_error_response(
                IngressFormat::Gemini,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                &e.to_string(),
            );
        }
    };
    if !can_access_interaction(&client, &rec) {
        return format_error_response(
            IngressFormat::Gemini,
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("Unknown interaction '{interaction_id}'"),
        );
    }
    let inbound_rev = headers
        .get("api-revision")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let method = if is_cancel {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    };
    let suffix = if is_cancel { ":cancel" } else { "" };

    let mut collector = router
        .capture()
        .begin_request(
            &request_id,
            &router.gateway_id,
            &rec.combo,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            headers,
        )
        .with_traffic_type("agent");
    if collector.is_active() {
        let req_path = format!("/v1beta/interactions/{interaction_id}{suffix}");
        let req_method = if is_cancel { "POST" } else { "GET" };
        collector.record_ingress_request(req_method, &req_path, headers, &[], "application/json");
    }

    match send_poll_or_cancel(
        router,
        &rec,
        method,
        suffix,
        inbound_rev.as_deref(),
        Some(&client),
        Some(&mut collector),
    )
    .await
    {
        Ok(val) => {
            let mut resp = (StatusCode::OK, Json(val.clone())).into_response();
            attach_gateway_headers(
                resp.headers_mut(),
                &format!("int_{}", interaction_id),
                &rec.provider,
                &rec.model,
                0,
                Some(&rec.key_id),
            );
            attach_antigravity_headers(resp.headers_mut(), &val);
            if collector.is_active() {
                let raw = serde_json::to_vec(&val).unwrap_or_default();
                collector.record_ingress_response(200, resp.headers(), &raw, "application/json");
                collector.finish(
                    router.capture(),
                    200,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    0,
                );
            }
            resp
        }
        Err((sc, err)) => {
            if collector.is_active() {
                let raw = serde_json::to_vec(&json!({ "error": { "message": &err } }))
                    .unwrap_or_default();
                collector.record_ingress_response(
                    sc.as_u16(),
                    &HeaderMap::new(),
                    &raw,
                    "application/json",
                );
                collector.finish(
                    router.capture(),
                    sc.as_u16(),
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    0,
                );
            }
            format_error_response(IngressFormat::Gemini, sc, "upstream_error", &err)
        }
    }
}

/// OpenAI `/chat/completions` wrapper for `gemini_interactions` / `antigravity-*` targets.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_chat_wrapper(
    router: Arc<LlmRouter>,
    client: AuthenticatedClient,
    route: ResolvedRoute,
    target: ResolvedTarget,
    _provider_cfg: LlmProviderConfig,
    requested_model: String,
    req_body: Value,
    headers: &HeaderMap,
    request_id: String,
    started_at: Instant,
    mut collector: CaptureCollector,
) -> Response {
    let is_stream = req_body
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let inbound_rev = headers
        .get("api-revision")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (caller, caller_key_id) = caller_identity(&client);

    let create_payload = match openai_chat_to_interaction_create(&req_body, &target.model) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("Failed converting request for Antigravity: {e}");
            if collector.is_active() {
                let raw = serde_json::to_vec(&json!({ "error": { "message": &msg } }))
                    .unwrap_or_default();
                collector.record_ingress_response(400, &HeaderMap::new(), &raw, "application/json");
                collector.finish(
                    router.capture(),
                    400,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    0,
                );
            }
            return format_error_response(
                IngressFormat::OpenAi,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &msg,
            );
        }
    };

    // Route restricted to targets matching this combo (`route` already contains targets) starting at `target` tier.
    let (chosen_target, chosen_pcfg, chosen_key, initial_resp, fallback_count) =
        match create_interaction_with_failover(
            &router,
            &route,
            &create_payload,
            inbound_rev.as_deref(),
            Some(caller),
            caller_key_id,
            Some(&mut collector),
        )
        .await
        {
            Ok(res) => res,
            Err((sc, msg)) => {
                if collector.is_active() {
                    let raw = serde_json::to_vec(&json!({ "error": { "message": &msg } }))
                        .unwrap_or_default();
                    collector.record_ingress_response(
                        sc.as_u16(),
                        &HeaderMap::new(),
                        &raw,
                        "application/json",
                    );
                    collector.finish(
                        router.capture(),
                        sc.as_u16(),
                        started_at.elapsed().as_secs_f64() * 1000.0,
                        0,
                    );
                }
                return format_error_response(IngressFormat::OpenAi, sc, "upstream_error", &msg);
            }
        };

    let interaction_id = initial_resp
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rec = router
        .storage
        .get_agent_interaction(&interaction_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| AgentInteractionRecord {
            id: interaction_id.clone(),
            gateway: router.gateway_id.clone(),
            combo: route.virtual_model_id.clone(),
            provider: chosen_target.provider.clone(),
            model: chosen_target.model.clone(),
            key_id: chosen_key.label.clone(),
            key_index: chosen_key.key_index,
            key_pool: chosen_key.pool.clone(),
            status: initial_resp
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("in_progress")
                .to_string(),
            environment_id: initial_resp
                .get("environment_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            previous_interaction_id: create_payload
                .get("previous_interaction_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            caller: Some(caller.to_string()),
            caller_key_id: caller_key_id.map(str::to_string),
            created_at: now_iso(),
            updated_at: now_iso(),
            duration_ms: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            usage_logged: false,
            output_text: None,
            error_message: None,
            usage_json: None,
            last_response_json: Some(initial_resp.clone()),
        });

    let poll_interval = Duration::from_millis(
        chosen_pcfg
            .poll_interval_ms
            .unwrap_or(DEFAULT_POLL_INTERVAL_MS)
            .clamp(10, 60_000),
    );
    let max_timeout = Duration::from_secs(
        chosen_pcfg
            .max_poll_timeout_seconds
            .unwrap_or(DEFAULT_MAX_POLL_TIMEOUT_SECS)
            .max(1),
    );
    let base_url = interactions_base_url(&chosen_pcfg.base_url);
    let mut guard = InteractionCancelGuard::new(
        interaction_id.clone(),
        &base_url,
        router.client.clone(),
        chosen_pcfg.clone(),
        chosen_key.clone(),
        inbound_rev.clone(),
        router.config.default_timeout_seconds,
        router.storage.clone(),
        started_at,
    );

    if is_stream {
        let initial_clone = initial_resp.clone();
        let req_id_clone = request_id.clone();
        let req_model_clone = requested_model.clone();
        let target_provider = chosen_target.provider.clone();
        let target_model = chosen_target.model.clone();
        let key_label = chosen_key.label.clone();
        let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(32);

        tokio::spawn(async move {
            let mut latest = initial_clone;
            let mut emitted_steps = 0usize;
            let mut sent_role = false;
            let cmpl_id = format!("chatcmpl_{}", interaction_id);
            let max_chunk_bytes = collector.max_body_bytes().saturating_add(1);
            let mut raw_sse_chunks: Vec<u8> = Vec::new();
            let capture_chunks = collector.is_active() && collector.include_stream_chunks();

            let mut send_sse_json = |val: &Value| -> bool {
                let s = format!("data: {}\n\n", val);
                if capture_chunks && raw_sse_chunks.len() < max_chunk_bytes {
                    let rem = max_chunk_bytes - raw_sse_chunks.len();
                    let take = rem.min(s.len());
                    raw_sse_chunks.extend_from_slice(&s.as_bytes()[..take]);
                }
                tx.try_send(Ok(Bytes::from(s))).is_ok()
            };

            loop {
                if let Some(steps) = latest.get("steps").and_then(Value::as_array) {
                    while emitted_steps < steps.len() {
                        let txt = format_step_progress(emitted_steps, &steps[emitted_steps]);
                        let mut delta = json!({ "reasoning_content": txt });
                        if !sent_role {
                            delta["role"] = json!("assistant");
                            sent_role = true;
                        }
                        let chunk = json!({
                            "id": cmpl_id,
                            "object": "chat.completion.chunk",
                            "created": chrono::Utc::now().timestamp(),
                            "model": req_model_clone,
                            "choices": [{
                                "index": 0,
                                "delta": delta,
                                "finish_reason": Value::Null,
                            }],
                        });
                        if !send_sse_json(&chunk) {
                            // Client disconnected => guard drop triggers upstream :cancel
                            return;
                        }
                        emitted_steps += 1;
                    }
                }

                let st = latest
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("in_progress");
                if is_terminal_status(st) {
                    guard.disarm();
                    let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                    record_interaction_state_and_usage(
                        &router,
                        &rec,
                        &latest,
                        elapsed_ms,
                        Some(&client),
                    );
                    if st == "failed" {
                        let err_msg = latest
                            .get("error")
                            .and_then(|e| e.get("message").and_then(Value::as_str))
                            .unwrap_or("Antigravity interaction failed");
                        let err_payload = json!({
                            "error": {
                                "message": err_msg,
                                "type": "upstream_error",
                                "interaction_id": interaction_id,
                            }
                        });
                        let _ = send_sse_json(&err_payload);
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                        if collector.is_active() {
                            if !raw_sse_chunks.is_empty() {
                                collector.record_stream_chunks(
                                    1,
                                    &chosen_target.provider,
                                    &chosen_target.model,
                                    &raw_sse_chunks,
                                );
                            }
                            let raw = serde_json::to_vec(&err_payload).unwrap_or_default();
                            collector.record_ingress_response(
                                502,
                                &HeaderMap::new(),
                                &raw,
                                "application/json",
                            );
                            collector.finish(router.capture(), 502, elapsed_ms, fallback_count);
                        }
                        return;
                    }

                    let (openai_resp, usage) =
                        interaction_to_openai_chat(&latest, &req_model_clone);
                    let msg = &openai_resp["choices"][0]["message"];
                    let finish_reason = openai_resp["choices"][0]["finish_reason"]
                        .as_str()
                        .unwrap_or("stop");

                    let mut content_delta = Map::new();
                    if !sent_role {
                        content_delta.insert("role".to_string(), json!("assistant"));
                    }
                    if let Some(tcs) = msg.get("tool_calls") {
                        content_delta.insert("tool_calls".to_string(), tcs.clone());
                    } else if let Some(txt) = msg.get("content").and_then(Value::as_str) {
                        if !txt.is_empty() {
                            content_delta.insert("content".to_string(), json!(txt));
                        }
                    }
                    if !content_delta.is_empty() {
                        let _ = send_sse_json(&json!({
                            "id": cmpl_id,
                            "object": "chat.completion.chunk",
                            "created": chrono::Utc::now().timestamp(),
                            "model": req_model_clone,
                            "choices": [{
                                "index": 0,
                                "delta": Value::Object(content_delta),
                                "finish_reason": Value::Null,
                            }],
                        }));
                    }
                    let final_chunk = json!({
                        "id": cmpl_id,
                        "object": "chat.completion.chunk",
                        "created": chrono::Utc::now().timestamp(),
                        "model": req_model_clone,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": finish_reason,
                        }],
                        "usage": {
                            "prompt_tokens": usage.prompt_tokens,
                            "completion_tokens": usage.completion_tokens,
                            "total_tokens": usage.total_tokens,
                        },
                        "antigravity": build_antigravity_extension(&latest),
                    });
                    let _ = send_sse_json(&final_chunk);
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    let capture_id = if collector.is_active() {
                        if !raw_sse_chunks.is_empty() {
                            collector.record_stream_chunks(
                                1,
                                &chosen_target.provider,
                                &chosen_target.model,
                                &raw_sse_chunks,
                            );
                        }
                        let raw = serde_json::to_vec(&openai_resp).unwrap_or_default();
                        collector.record_ingress_response(
                            200,
                            &HeaderMap::new(),
                            &raw,
                            "application/json",
                        );
                        collector.finish(router.capture(), 200, elapsed_ms, fallback_count)
                    } else {
                        None
                    };
                    router.live_logs.emit(LiveLogEvent::RequestFinished {
                        request_id: req_id_clone,
                        timestamp: now_iso(),
                        gateway: router.gateway_id.clone(),
                        combo: route.virtual_model_id.clone(),
                        provider: chosen_target.provider.clone(),
                        model: chosen_target.model.clone(),
                        status: 200,
                        prompt_tokens: usage.prompt_tokens,
                        completion_tokens: usage.completion_tokens,
                        total_tokens: usage.total_tokens,
                        cost_usd: 0.0,
                        saved_cost_usd: None,
                        latency_ms: elapsed_ms,
                        error: None,
                        captured: capture_id.is_some(),
                        capture_id,
                    });
                    return;
                }

                if started_at.elapsed() >= max_timeout {
                    let _ = guard.send_cancel_now().await;
                    let timeout_payload = json!({
                        "error": {
                            "message": format!("Antigravity interaction '{interaction_id}' timed out after {}s and was cancelled", max_timeout.as_secs()),
                            "type": "timeout",
                            "interaction_id": interaction_id,
                        }
                    });
                    let _ = send_sse_json(&timeout_payload);
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    if collector.is_active() {
                        let raw = serde_json::to_vec(&timeout_payload).unwrap_or_default();
                        collector.record_ingress_response(
                            504,
                            &HeaderMap::new(),
                            &raw,
                            "application/json",
                        );
                        collector.finish(
                            router.capture(),
                            504,
                            started_at.elapsed().as_secs_f64() * 1000.0,
                            fallback_count,
                        );
                    }
                    return;
                }

                // Emit SSE comment heartbeat cleanly; disconnects surface immediately via `send`.
                if tx
                    .send(Ok(Bytes::from_static(b": poll\n\n")))
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(poll_interval) => {}
                }

                match send_poll_or_cancel(
                    &router,
                    &rec,
                    reqwest::Method::GET,
                    "",
                    inbound_rev.as_deref(),
                    Some(&client),
                    Some(&mut collector),
                )
                .await
                {
                    Ok(v) => latest = v,
                    Err((sc, msg)) => {
                        guard.disarm();
                        let err_payload = json!({
                            "error": { "message": msg, "type": "upstream_error" }
                        });
                        let _ = send_sse_json(&err_payload);
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                        if collector.is_active() {
                            let raw = serde_json::to_vec(&err_payload).unwrap_or_default();
                            collector.record_ingress_response(
                                sc.as_u16(),
                                &HeaderMap::new(),
                                &raw,
                                "application/json",
                            );
                            collector.finish(
                                router.capture(),
                                sc.as_u16(),
                                started_at.elapsed().as_secs_f64() * 1000.0,
                                fallback_count,
                            );
                        }
                        return;
                    }
                }
            }
        });

        let body = Body::from_stream(ReceiverStream::new(rx));
        let mut resp = Response::new(body);
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        resp.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        );
        attach_gateway_headers(
            resp.headers_mut(),
            &request_id,
            &target_provider,
            &target_model,
            fallback_count,
            Some(&key_label),
        );
        attach_antigravity_headers(resp.headers_mut(), &initial_resp);
        return resp;
    }

    // Non-streaming poll loop
    let mut latest = initial_resp;
    loop {
        let status = latest
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("in_progress");
        if is_terminal_status(status) {
            guard.disarm();
            let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
            record_interaction_state_and_usage(&router, &rec, &latest, elapsed_ms, Some(&client));

            if status == "failed" {
                let err_msg = latest
                    .get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .or_else(|| (!e.is_null()).then(|| e.to_string()))
                    })
                    .unwrap_or_else(|| "Antigravity interaction failed".to_string());
                let mut err_resp = format_error_response(
                    IngressFormat::OpenAi,
                    StatusCode::BAD_GATEWAY,
                    "upstream_error",
                    &err_msg,
                );
                attach_antigravity_headers(err_resp.headers_mut(), &latest);
                if collector.is_active() {
                    let raw = serde_json::to_vec(&json!({ "error": { "message": &err_msg } }))
                        .unwrap_or_default();
                    collector.record_ingress_response(
                        502,
                        err_resp.headers(),
                        &raw,
                        "application/json",
                    );
                    collector.finish(router.capture(), 502, elapsed_ms, fallback_count);
                }
                return err_resp;
            }

            let (openai_resp, _) = interaction_to_openai_chat(&latest, &requested_model);
            let mut resp = (StatusCode::OK, Json(openai_resp.clone())).into_response();
            attach_gateway_headers(
                resp.headers_mut(),
                &request_id,
                &chosen_target.provider,
                &chosen_target.model,
                fallback_count,
                Some(&chosen_key.label),
            );
            attach_antigravity_headers(resp.headers_mut(), &latest);
            if collector.is_active() {
                let raw = serde_json::to_vec(&openai_resp).unwrap_or_default();
                collector.record_ingress_response(200, resp.headers(), &raw, "application/json");
                collector.finish(router.capture(), 200, elapsed_ms, fallback_count);
            }
            return resp;
        }

        if started_at.elapsed() >= max_timeout {
            let cancelled = guard.send_cancel_now().await;
            let timeout_msg = format!(
                "Antigravity interaction '{interaction_id}' timed out after {}s and was cancelled",
                max_timeout.as_secs()
            );
            let mut err_resp = format_error_response(
                IngressFormat::OpenAi,
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                &timeout_msg,
            );
            if let Some(ref val) = cancelled {
                attach_antigravity_headers(err_resp.headers_mut(), val);
            }
            if collector.is_active() {
                let raw = serde_json::to_vec(&json!({ "error": { "message": &timeout_msg } }))
                    .unwrap_or_default();
                collector.record_ingress_response(
                    504,
                    err_resp.headers(),
                    &raw,
                    "application/json",
                );
                collector.finish(
                    router.capture(),
                    504,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                    fallback_count,
                );
            }
            return err_resp;
        }

        tokio::time::sleep(poll_interval).await;
        match send_poll_or_cancel(
            &router,
            &rec,
            reqwest::Method::GET,
            "",
            inbound_rev.as_deref(),
            Some(&client),
            Some(&mut collector),
        )
        .await
        {
            Ok(val) => latest = val,
            Err((sc, msg)) => {
                guard.disarm();
                if collector.is_active() {
                    let raw = serde_json::to_vec(&json!({ "error": { "message": &msg } }))
                        .unwrap_or_default();
                    collector.record_ingress_response(
                        sc.as_u16(),
                        &HeaderMap::new(),
                        &raw,
                        "application/json",
                    );
                    collector.finish(
                        router.capture(),
                        sc.as_u16(),
                        started_at.elapsed().as_secs_f64() * 1000.0,
                        fallback_count,
                    );
                }
                return format_error_response(IngressFormat::OpenAi, sc, "upstream_error", &msg);
            }
        }
    }
}

/// Used by `handle_chat_completions` to avoid passing unused `provider_cfg` warnings if refactored.
#[allow(dead_code)]
fn _keep_types(_: &LlmProviderConfig) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_unsupported_sampling_and_thinking_params() {
        let mut map = json!({
            "agent": "antigravity-preview-09-2026",
            "temperature": 0.7,
            "top_p": 0.9,
            "top_k": 40,
            "stop_sequences": ["END"],
            "max_output_tokens": 1024,
            "thinking_budget": 2048,
            "thinking_level": "HIGH",
            "background": true
        })
        .as_object()
        .unwrap()
        .clone();
        strip_unsupported_params(&mut map);
        assert!(map.contains_key("agent"));
        assert!(map.contains_key("background"));
        assert!(!map.contains_key("temperature"));
        assert!(!map.contains_key("top_p"));
        assert!(!map.contains_key("top_k"));
        assert!(!map.contains_key("stop_sequences"));
        assert!(!map.contains_key("max_output_tokens"));
        assert!(!map.contains_key("thinking_budget"));
        assert!(!map.contains_key("thinking_level"));
    }

    #[test]
    fn converts_openai_chat_messages_images_tools_and_extension() {
        let req = json!({
            "model": "agent",
            "temperature": 0.5,
            "top_p": 0.95,
            "messages": [
                {"role": "system", "content": "You are concise."},
                {"role": "user", "content": [
                    {"type": "text", "text": "Inspect repo"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBOR=="}}
                ]}
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_log",
                    "description": "Read a log file",
                    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
                }
            }],
            "antigravity": {
                "environment": {"type": "remote", "network": {"allowlist": [{"domain": "github.com"}]}},
                "tools": [{"type": "google_search"}],
                "agent_config": {"type": "antigravity", "model": "gemini-4-hydrogen", "max_total_tokens": 200000}
            }
        });
        let out = openai_chat_to_interaction_create(&req, "antigravity-preview-09-2026").unwrap();
        assert_eq!(out["agent"], "antigravity-preview-09-2026");
        assert_eq!(out["background"], true);
        assert!(out.get("temperature").is_none());
        assert!(out.get("top_p").is_none());
        let inp = out["input"].as_array().unwrap();
        assert_eq!(inp[0]["type"], "text");
        assert!(inp[0]["text"]
            .as_str()
            .unwrap()
            .contains("You are concise."));
        assert_eq!(inp[1]["text"], "Inspect repo");
        assert_eq!(inp[2]["type"], "image");
        assert_eq!(inp[2]["mime_type"], "image/png");
        assert_eq!(inp[2]["data"], "iVBOR==");
        let tools = out["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "read_log");
        assert_eq!(tools[1]["type"], "google_search");
        assert_eq!(out["environment"]["type"], "remote");
        assert_eq!(out["agent_config"]["model"], "gemini-4-hydrogen");
    }

    #[test]
    fn converts_requires_action_and_follow_up_tool_results() {
        let upstream = json!({
            "id": "int_123",
            "status": "requires_action",
            "environment_id": "env_999",
            "steps": [{
                "type": "function_call",
                "id": "call_1",
                "name": "lookup_ticket",
                "arguments": {"ticket_id": "T-42"}
            }],
            "usage": {"total_tokens": 120, "total_input_tokens": 80, "total_output_tokens": 40}
        });
        let (chat, usage) = interaction_to_openai_chat(&upstream, "agent");
        assert_eq!(chat["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            chat["choices"][0]["message"]["tool_calls"][0]["id"],
            "call_1"
        );
        assert_eq!(
            chat["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "lookup_ticket"
        );
        assert_eq!(chat["antigravity"]["interaction_id"], "int_123");
        assert_eq!(chat["antigravity"]["environment_id"], "env_999");
        assert_eq!(usage.total_tokens, 120);

        let followup = json!({
            "model": "agent",
            "messages": [
                {"role": "user", "content": "Check ticket T-42"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "lookup_ticket", "arguments": "{\"ticket_id\":\"T-42\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "{\"status\":\"open\"}"}
            ],
            "antigravity": {"previous_interaction_id": "int_123"}
        });
        let follow_payload =
            openai_chat_to_interaction_create(&followup, "antigravity-preview-09-2026").unwrap();
        assert_eq!(follow_payload["previous_interaction_id"], "int_123");
        assert_eq!(follow_payload["input"].as_array().unwrap().len(), 1);
        assert_eq!(follow_payload["input"][0]["type"], "function_result");
        assert_eq!(follow_payload["input"][0]["name"], "lookup_ticket");
        assert_eq!(follow_payload["input"][0]["call_id"], "call_1");
        assert_eq!(follow_payload["input"][0]["result"]["status"], "open");
    }

    fn make_vk(id: &str, name: &str) -> crate::storage::VirtualKeyRecord {
        crate::storage::VirtualKeyRecord {
            id: id.to_string(),
            name: name.to_string(),
            key_prefix: "sk-og-test".to_string(),
            allowed_models: vec![],
            allowed_gateways: vec![],
            allowed_mcp_servers: Vec::new(),
            capture: "default".to_string(),
            max_budget_usd: None,
            spend_usd: 0.0,
            rpm_limit: None,
            tpm_limit: None,
            enabled: true,
            expires_at: None,
            metadata: json!({}),
            created_at: "2026-12-07T00:00:00Z".to_string(),
            last_used_at: None,
        }
    }

    fn make_record(caller: Option<&str>, caller_key_id: Option<&str>) -> AgentInteractionRecord {
        AgentInteractionRecord {
            id: "int_own_1".to_string(),
            gateway: "llm".to_string(),
            combo: "agent".to_string(),
            provider: "antigravity".to_string(),
            model: "antigravity-preview-09-2026".to_string(),
            key_id: "ag-k1".to_string(),
            key_index: Some(0),
            key_pool: None,
            status: "in_progress".to_string(),
            environment_id: None,
            previous_interaction_id: None,
            caller: caller.map(str::to_string),
            caller_key_id: caller_key_id.map(str::to_string),
            created_at: "2026-12-07T00:00:00Z".to_string(),
            updated_at: "2026-12-07T00:00:00Z".to_string(),
            duration_ms: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            usage_logged: false,
            output_text: None,
            error_message: None,
            usage_json: None,
            last_response_json: None,
        }
    }

    #[test]
    fn ownership_check_uses_immutable_key_id_and_allows_master() {
        let vk_a = AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-a", "team-alpha")));
        let vk_b_same_name =
            AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-b", "team-alpha")));
        let vk_spoof_master =
            AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-c", "master")));

        let rec_a = make_record(Some("team-alpha"), Some("vk-id-a"));
        let rec_master = make_record(Some("master"), None);

        assert!(can_access_interaction(&vk_a, &rec_a));
        assert!(!can_access_interaction(&vk_b_same_name, &rec_a));
        assert!(!can_access_interaction(&vk_spoof_master, &rec_master));
        assert!(!can_access_interaction(
            &AuthenticatedClient::Anonymous,
            &rec_a
        ));
        assert!(can_access_interaction(&AuthenticatedClient::Master, &rec_a));
        assert!(can_access_interaction(
            &AuthenticatedClient::Master,
            &rec_master
        ));
    }
}
