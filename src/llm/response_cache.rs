use super::{AuthenticatedClient, LlmRouter, UsageInfo};
use crate::capture::redact::redact_text_preview;
use crate::config::ResponseCacheConfig;
use crate::storage::response_cache::{CacheWrite, CachedCompletion};
use crate::storage::Storage;
use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_COMPLETION_BYTES: usize = 2 * 1024 * 1024;
const MAX_EMBEDDING_BYTES: usize = 1024 * 1024;

pub(super) struct CacheRequest {
    key: String,
    context_hash: Option<String>,
    embedding: Option<Vec<u8>>,
    policy: ResponseCacheConfig,
    pub gateway: String,
    pub combo: String,
    preview: String,
}

pub(super) struct CacheHit {
    pub completion: Value,
    pub saved_cost_usd: f64,
    pub similarity: Option<f64>,
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(obj) => {
            let sorted: BTreeMap<_, _> =
                obj.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            json!(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        _ => value.clone(),
    }
}

fn digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(canonical(value).to_string()))
}

fn request_fields(request: &Value) -> Option<Value> {
    let mut body = request.as_object()?.clone();
    for field in [
        "model",
        "stream",
        "stream_options",
        "user",
        "id",
        "request_id",
    ] {
        body.remove(field);
    }
    Some(Value::Object(body))
}

fn last_user_message(request: &Value) -> Option<(usize, String)> {
    let messages = request.get("messages")?.as_array()?;
    let (index, message) = messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message["role"] == "user")?;
    let text = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let parts: Option<Vec<_>> = parts
                .iter()
                .map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .filter(|_| part["type"] == "text")
                })
                .collect();
            parts?.join("\n")
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then_some((index, text))
}

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn cosine(vector: &[f32], stored: &[u8]) -> Option<f64> {
    if stored.len() != vector.len() * 4 || vector.is_empty() {
        return None;
    }
    let (mut dot, mut a_sq, mut b_sq) = (0.0, 0.0, 0.0);
    for (&a, b) in vector.iter().zip(stored.as_chunks::<4>().0) {
        let a = f64::from(a);
        let b = f64::from(f32::from_le_bytes(*b));
        dot += a * b;
        a_sq += a * a;
        b_sq += b * b;
    }
    let score = dot / (a_sq.sqrt() * b_sq.sqrt());
    score.is_finite().then(|| score.clamp(-1.0, 1.0))
}

fn make_hit(entry: CachedCompletion, similarity: Option<f64>) -> Option<CacheHit> {
    Some(CacheHit {
        completion: serde_json::from_str(&entry.response_json).ok()?,
        saved_cost_usd: entry.cost_usd,
        similarity,
    })
}

impl LlmRouter {
    pub(super) async fn lookup_response_cache(
        &self,
        combo: &str,
        ingress: super::IngressFormat,
        client: &AuthenticatedClient,
        headers: &HeaderMap,
        request: &Value,
    ) -> (Option<CacheRequest>, Option<CacheHit>) {
        let Some(policy) = self.response_caches.get(combo) else {
            return (None, None);
        };
        let directive = request_directive(headers);
        let temperature_ok = match request.get("temperature") {
            None | Some(Value::Null) => true,
            Some(value) => value
                .as_f64()
                .is_some_and(|value| value <= 0.0 || policy.allow_nonzero_temperature),
        };
        if directive.eq_ignore_ascii_case("bypass") || !temperature_ok {
            return (None, None);
        }
        let caller = match client {
            AuthenticatedClient::VirtualKey(key) => json!(["virtual_key", key.id]),
            AuthenticatedClient::Master => json!(["master"]),
            AuthenticatedClient::Anonymous => json!(["anonymous"]),
            AuthenticatedClient::Retail => return (None, None),
        };
        let Some(mut fields) = request_fields(request) else {
            return (None, None);
        };
        let scope_version = if ingress == super::IngressFormat::Responses {
            "responses-cache-v1"
        } else {
            "response-cache-v1"
        };
        let scope = json!([scope_version, self.gateway_id, combo, caller]);
        let key = digest(&json!([scope, fields]));
        let refresh = directive.eq_ignore_ascii_case("refresh");
        if !refresh {
            if let Ok(Some(entry)) =
                self.storage
                    .response_cache_hit(&key, &self.gateway_id, combo, None)
            {
                if let Some(hit) = make_hit(entry, None) {
                    return (None, Some(hit));
                }
            }
        }

        let last_user = last_user_message(&fields);
        let preview = last_user
            .as_ref()
            .map(|(_, text)| redact_text_preview(text, 200))
            .unwrap_or_default();
        let mut context_hash = None;
        let mut embedding = None;
        if policy.semantic {
            let media = super::detect_modalities(super::IngressFormat::OpenAi, request);
            if !media.has_image && !media.has_audio {
                if let (Some((index, text)), Some(embedding_gateway), Some(embedding_combo)) = (
                    last_user,
                    policy.embedding_gateway.as_deref(),
                    policy.embedding_combo.as_deref(),
                ) {
                    fields["messages"][index]["content"] = Value::Null;
                    let hash = digest(&json!([scope, fields, embedding_gateway, embedding_combo]));
                    if let Some(router) = self.lookup_gateway_llm(embedding_gateway) {
                        if let Some(vector) =
                            router.response_cache_embedding(embedding_combo, text).await
                        {
                            if !refresh {
                                let candidates = self
                                    .storage
                                    .response_cache_vectors(
                                        &self.gateway_id,
                                        combo,
                                        &hash,
                                        policy.max_entries,
                                    )
                                    .unwrap_or_default();
                                let best = candidates
                                    .iter()
                                    .filter_map(|(key, stored)| {
                                        let similarity = cosine(&vector, stored)?;
                                        (similarity >= policy.similarity_threshold)
                                            .then_some((key, similarity))
                                    })
                                    .max_by(|a, b| a.1.total_cmp(&b.1));
                                if let Some((key, similarity)) = best {
                                    if let Ok(Some(entry)) = self.storage.response_cache_hit(
                                        key,
                                        &self.gateway_id,
                                        combo,
                                        Some(&hash),
                                    ) {
                                        if let Some(hit) = make_hit(entry, Some(similarity)) {
                                            return (None, Some(hit));
                                        }
                                    }
                                }
                            }
                            context_hash = Some(hash);
                            embedding = Some(encode_vector(&vector));
                        }
                    }
                }
            }
        }
        let _ = self.storage.response_cache_miss(&self.gateway_id, combo);
        (
            Some(CacheRequest {
                key,
                context_hash,
                embedding,
                policy: policy.clone(),
                gateway: self.gateway_id.clone(),
                combo: combo.to_owned(),
                preview,
            }),
            None,
        )
    }

    async fn response_cache_embedding(&self, combo: &str, text: String) -> Option<Vec<f32>> {
        let response = self
            .execute_embeddings_as(
                Some("/internal/response-cache"),
                &HeaderMap::new(),
                AuthenticatedClient::Master,
                json!({"model": combo, "input": text, "encoding_format": "float"}),
                format!("req_{}", uuid::Uuid::new_v4().simple()),
                std::time::Instant::now(),
            )
            .await;
        if !response.status().is_success() {
            return None;
        }
        let bytes = to_bytes(response.into_body(), MAX_EMBEDDING_BYTES)
            .await
            .ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let vector: Option<Vec<f32>> = value
            .pointer("/data/0/embedding")?
            .as_array()?
            .iter()
            .map(|value| {
                let number = value.as_f64()? as f32;
                number.is_finite().then_some(number)
            })
            .collect();
        vector.filter(|v| v.iter().any(|x| *x != 0.0))
    }
}

impl CacheRequest {
    pub(super) fn store(&self, storage: &Storage, response: &Value, usage: UsageInfo, cost: f64) {
        if response.get("error").is_some_and(|value| !value.is_null())
            || !response
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|choices| {
                    !choices.is_empty()
                        && choices.iter().all(|choice| {
                            choice["message"].is_object()
                                && choice["message"]["audio"].is_null()
                                && choice["finish_reason"].is_string()
                        })
                })
        {
            return;
        }
        let response_json = response.to_string();
        if response_json.len() > MAX_COMPLETION_BYTES {
            return;
        }
        let _ = storage.store_response_cache(CacheWrite {
            key: &self.key,
            gateway: &self.gateway,
            combo: &self.combo,
            ttl_secs: self.policy.ttl_secs,
            max_entries: self.policy.max_entries,
            response_json: &response_json,
            tokens: [
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens,
            ],
            cost_usd: cost,
            embedding: self.embedding.as_deref(),
            context_hash: self.context_hash.as_deref(),
            prompt_preview: &self.preview,
        });
    }
}

pub(super) fn include_usage(request: &Value) -> bool {
    request
        .pointer("/stream_options/include_usage")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(super) fn request_directive(headers: &HeaderMap) -> &str {
    headers
        .get("x-og-cache")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
}

pub(super) fn flag_miss(response: &mut Response, cache: bool) {
    if cache {
        response
            .headers_mut()
            .insert("x-og-cache", HeaderValue::from_static("miss"));
    }
}

impl CacheHit {
    pub(super) fn response(&mut self, model: &str, stream: bool, usage: bool) -> Response {
        self.completion["id"] = json!(format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()));
        self.completion["created"] = json!(chrono::Utc::now().timestamp());
        self.completion["model"] = json!(model);
        let mut response = if stream {
            let mut response = Response::new(Body::from(synthesize_sse(&self.completion, usage)));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream; charset=utf-8"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
        } else {
            Json(self.completion.clone()).into_response()
        };
        let headers = response.headers_mut();
        if let Some(similarity) = self.similarity {
            headers.insert("x-og-cache", HeaderValue::from_static("semantic-hit"));
            if let Ok(value) = HeaderValue::from_str(&format!("{similarity:.6}")) {
                headers.insert("x-og-cache-similarity", value);
            }
        } else {
            headers.insert("x-og-cache", HeaderValue::from_static("hit"));
        }
        response
    }
}

pub(super) fn synthesize_sse(completion: &Value, include_usage: bool) -> String {
    let mut output = String::new();
    let mut emit = |choices: Value, usage: Option<&Value>| {
        let mut chunk = json!({
            "id": completion["id"], "object": "chat.completion.chunk",
            "created": completion["created"], "model": completion["model"], "choices": choices,
        });
        for field in ["system_fingerprint", "service_tier"] {
            if let Some(value) = completion.get(field) {
                chunk[field] = value.clone();
            }
        }
        if let Some(usage) = usage {
            chunk["usage"] = usage.clone();
        } else if include_usage {
            chunk["usage"] = Value::Null;
        }
        output.push_str(&format!("data: {chunk}\n\n"));
    };
    if let Some(choices) = completion["choices"].as_array() {
        for choice in choices {
            let index = &choice["index"];
            let mut message = choice["message"].as_object().cloned().unwrap_or_default();
            let role = message.remove("role").unwrap_or_else(|| json!("assistant"));
            emit(
                json!([{"index": index, "delta": {"role": role}, "finish_reason": null}]),
                None,
            );
            message.retain(|_, value| !value.is_null());
            if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for (i, call) in calls.iter_mut().enumerate() {
                    call["index"] = json!(i);
                }
            }
            if !message.is_empty() {
                emit(
                    json!([{"index": index, "delta": message, "finish_reason": null, "logprobs": choice["logprobs"]}]),
                    None,
                );
            }
            emit(
                json!([{"index": index, "delta": {}, "finish_reason": choice["finish_reason"]}]),
                None,
            );
        }
    }
    if include_usage && !completion["split"].is_object() {
        let zero_usage = json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0});
        emit(
            json!([]),
            Some(
                completion
                    .get("usage")
                    .filter(|usage| usage.is_object())
                    .unwrap_or(&zero_usage),
            ),
        );
    }
    if let Some(split) = completion.get("split").filter(|value| value.is_object()) {
        let info = json!({
            "id": completion["id"], "object": "chat.completion.chunk",
            "created": completion["created"], "model": completion["model"], "choices": [],
            "split": split, "usage": completion["usage"],
        });
        output.push_str(&format!("data: {info}\n\n"));
    }
    if let Some(guard) = completion.get("og_json_guard") {
        let info = json!({
            "id": completion["id"], "object": "chat.completion.chunk",
            "created": completion["created"], "model": completion["model"], "choices": [],
            "og_json_guard": guard,
        });
        output.push_str(&format!("data: {info}\n\n"));
    }
    output.push_str("data: [DONE]\n\n");
    output
}

#[derive(Default)]
pub(super) struct CompletionAssembler {
    choices: BTreeMap<u32, StreamChoice>,
    metadata: Map<String, Value>,
    size: usize,
    invalid: bool,
}

struct StreamChoice {
    message: Map<String, Value>,
    tools: BTreeMap<u32, Map<String, Value>>,
    finish: Option<String>,
    logprobs: Map<String, Value>,
}

impl Default for StreamChoice {
    fn default() -> Self {
        Self {
            message: Map::from_iter([
                ("role".to_owned(), json!("assistant")),
                ("content".to_owned(), Value::Null),
            ]),
            tools: BTreeMap::new(),
            finish: None,
            logprobs: Map::new(),
        }
    }
}

fn append_field(object: &mut Map<String, Value>, field: &str, text: &str) {
    let entry = object.entry(field).or_insert(Value::Null);
    if let Value::String(value) = entry {
        value.push_str(text);
    } else {
        *entry = json!(text);
    }
}

fn merge_function(object: &mut Map<String, Value>, field: &str, value: &Value) {
    if let Some(function) = object
        .entry(field)
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        for field in ["name", "arguments", "input"] {
            if let Some(text) = value[field].as_str() {
                append_field(function, field, text);
            }
        }
    }
}

impl CompletionAssembler {
    pub(super) fn push(&mut self, event: &Value, bytes: usize) {
        self.size = self.size.saturating_add(bytes);
        if self.size > MAX_COMPLETION_BYTES {
            self.invalid = true;
            self.choices.clear();
            return;
        }
        for field in ["system_fingerprint", "service_tier", "usage"] {
            if let Some(value) = event.get(field).filter(|value| !value.is_null()) {
                self.metadata.insert(field.to_owned(), value.clone());
            }
        }
        let Some(choices) = event["choices"].as_array() else {
            return;
        };
        for chunk in choices {
            let Some(index) = chunk["index"].as_u64().and_then(|i| u32::try_from(i).ok()) else {
                self.invalid = true;
                continue;
            };
            let choice = self.choices.entry(index).or_default();
            if let Some(finish) = chunk["finish_reason"].as_str() {
                choice.finish = Some(finish.to_owned());
            }
            let delta = &chunk["delta"];
            if !delta["audio"].is_null() || delta["content"].is_array() {
                self.invalid = true;
            }
            if let Some(logprobs) = chunk["logprobs"].as_object() {
                for (field, data) in logprobs {
                    let tokens = choice.logprobs.entry(field).or_insert(Value::Null);
                    if let Some(items) = data.as_array() {
                        if let Some(accumulated) = tokens.as_array_mut() {
                            accumulated.extend(items.iter().cloned());
                        } else {
                            *tokens = data.clone();
                        }
                    }
                }
            }
            for field in [
                "content",
                "refusal",
                "reasoning_content",
                "reasoning",
                "reasoning_summary",
            ] {
                if let Some(text) = delta[field].as_str() {
                    append_field(&mut choice.message, field, text);
                }
            }
            if let Some(annotations) = delta["annotations"].as_array() {
                let entry = choice
                    .message
                    .entry("annotations")
                    .or_insert_with(|| json!([]));
                if let Some(accumulated) = entry.as_array_mut() {
                    accumulated.extend(annotations.iter().cloned());
                }
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    let Some(index) = call["index"].as_u64().and_then(|i| u32::try_from(i).ok())
                    else {
                        self.invalid = true;
                        continue;
                    };
                    let tool = choice
                        .tools
                        .entry(index)
                        .or_insert_with(|| Map::from_iter([("type".into(), json!("function"))]));
                    if let Some(id) = call["id"].as_str() {
                        append_field(tool, "id", id);
                    }
                    if let Some(kind) = call["type"].as_str() {
                        tool.insert("type".into(), json!(kind));
                    }
                    if call["function"].is_object() {
                        merge_function(tool, "function", &call["function"]);
                    }
                    if call["custom"].is_object() {
                        merge_function(tool, "custom", &call["custom"]);
                    }
                }
            }
            if delta["function_call"].is_object() {
                merge_function(
                    &mut choice.message,
                    "function_call",
                    &delta["function_call"],
                );
            }
        }
    }

    pub(super) fn finish(
        self,
        model: &str,
        expected_choices: u64,
        usage: UsageInfo,
    ) -> Option<Value> {
        if self.invalid || self.choices.is_empty() || self.choices.len() as u64 != expected_choices
        {
            return None;
        }
        let choices: Option<Vec<_>> = self.choices.into_iter().map(|(index, mut choice)| {
            if !choice.tools.is_empty() {
                choice.message.insert("tool_calls".into(), json!(choice.tools.into_values().collect::<Vec<_>>()));
            }
            let mut value = json!({"index": index, "message": choice.message, "finish_reason": choice.finish?});
            if !choice.logprobs.is_empty() {
                value["logprobs"] = json!(choice.logprobs);
            }
            Some(value)
        }).collect();
        let mut completion = self.metadata;
        completion.insert("object".into(), json!("chat.completion"));
        completion.insert("model".into(), json!(model));
        completion.insert("choices".into(), json!(choices?));
        completion.entry("usage").or_insert_with(|| {
            json!({
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens,
            })
        });
        Some(Value::Object(completion))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_key_ignores_presentation_options_and_object_order() {
        let a: Value = serde_json::from_str(r#"{"model":"alias","messages":[{"content":"hi","role":"user"}],"temperature":0,"stream":true,"stream_options":{"include_usage":true},"request_id":"abc","user":"app"}"#).unwrap();
        let b =
            json!({"model":"combo","messages":[{"role":"user","content":"hi"}],"temperature":0});
        assert_eq!(
            digest(&request_fields(&a).unwrap()),
            digest(&request_fields(&b).unwrap())
        );
        let mut changed = b.clone();
        changed["response_format"] = json!({"type":"json_object"});
        assert_ne!(
            digest(&request_fields(&a).unwrap()),
            digest(&request_fields(&changed).unwrap())
        );
        changed = b.clone();
        changed["messages"][0]["content"] = json!("hello");
        assert_ne!(
            digest(&request_fields(&a).unwrap()),
            digest(&request_fields(&changed).unwrap())
        );
    }

    #[test]
    fn cosine_handles_size_zero_and_invalid_vectors() {
        assert_eq!(cosine(&[1.0, 0.0], &encode_vector(&[3.0, 0.0])), Some(1.0));
        assert_eq!(cosine(&[1.0, 0.0], &encode_vector(&[0.0, 3.0])), Some(0.0));
        assert_eq!(
            cosine(&[1.0, 0.0], &encode_vector(&[-3.0, 0.0])),
            Some(-1.0)
        );
        assert_eq!(cosine(&[0.0], &encode_vector(&[1.0])), None);
        assert_eq!(cosine(&[1.0], &encode_vector(&[f32::NAN])), None);
        assert_eq!(cosine(&[1.0, 2.0], &encode_vector(&[1.0])), None);
    }

    #[test]
    fn assembles_tool_fragments_and_synthesizes_role_finish_usage_and_done() {
        let mut assembler = CompletionAssembler::default();
        for chunk in [
            json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\""}}]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"id\":1}"}}]},"finish_reason":"tool_calls"}]}),
        ] {
            assembler.push(&chunk, 100);
        }
        let mut completion = assembler
            .finish(
                "model",
                1,
                UsageInfo {
                    prompt_tokens: 7,
                    completion_tokens: 3,
                    total_tokens: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        completion["id"] = json!("chatcmpl-cached");
        completion["created"] = json!(123);
        let stream = synthesize_sse(&completion, true);
        let chunks: Vec<Value> = stream
            .lines()
            .filter_map(|line| serde_json::from_str(line.strip_prefix("data: ")?).ok())
            .collect();
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(
            chunks[1]["choices"][0]["delta"]["tool_calls"][0]["index"],
            0
        );
        assert_eq!(
            chunks[1]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            r#"{"id":1}"#
        );
        assert_eq!(chunks[2]["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(chunks[3]["usage"]["total_tokens"], 10);
        assert_eq!(chunks[3]["choices"], json!([]));
        assert!(stream.ends_with("data: [DONE]\n\n"));
        assert!(!synthesize_sse(&completion, false).contains("\"usage\""));
    }

    #[test]
    fn refuses_partial_or_oversized_streams() {
        let mut assembler = CompletionAssembler::default();
        assembler.push(
            &json!({"choices":[{"index":0,"delta":{"content":"partial"}}]}),
            100,
        );
        assert!(assembler.finish("model", 1, UsageInfo::default()).is_none());
        let mut assembler = CompletionAssembler::default();
        assembler.push(
            &json!({"choices":[{"index":0,"delta":{"content":"complete"},"finish_reason":"stop"}]}),
            MAX_COMPLETION_BYTES + 1,
        );
        assert!(assembler.finish("model", 1, UsageInfo::default()).is_none());
    }
}
