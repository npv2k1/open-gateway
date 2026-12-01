//! Task-based Unified AI Gateway Engine
//!
//! Lets clients call one stable, canonical task schema (`POST /v1/tasks/:task_id`
//! plus OpenAI-compatible shorthands `/v1/audio/speech`, `/v1/audio/transcriptions`,
//! `/v1/images/generations`, `/v1/rerank`) while the gateway maps parameters,
//! rotates keys, fails over between heterogeneous providers, and normalizes responses.

pub mod template;

use crate::api_key::SharedApiKeySelector;
use crate::config::{
    ApiKeyStrategy, GatewayConfig, LlmConfig, LlmRoutingStrategy, ProviderApiKeyConfig,
    TaskAdapter, TaskGatewayConfig, TaskOutputMode, TaskPipelineConfig, TaskTargetConfig, TaskType,
};
use crate::llm::jev::normalize_jev_response;
use crate::llm::key_balancer::ResolvedProviderKey;
use crate::llm::resolve_env_value;
use crate::llm::selector::is_retryable_status;
use crate::llm::translate::{gemini_embedding_to_openai, openai_embedding_to_gemini_payload};
use crate::llm::types::{openai_error_response, AuthenticatedClient};
use crate::llm::LlmRouter;
use crate::metrics::GatewayMetrics;
use crate::storage::{NewUsageLog, Storage};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};
use template::{
    build_multipart_audio, extract_dot_path, parse_multipart_form, render_json_template,
    render_string_template, resolve_mapped_param,
};
use tracing::{info, warn};

/// Preset canonical schema metadata returned to Dashboard & clients
#[derive(Debug, Clone, Serialize)]
pub struct TaskPreset {
    pub task_type: TaskType,
    pub suggested_id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default_adapter: TaskAdapter,
    pub input_schema: Value,
    pub output_schema: Value,
    pub sample_input: Value,
}

/// Built-in canonical task schemas so clients only learn one contract per task
pub fn builtin_task_presets() -> Vec<TaskPreset> {
    vec![
        TaskPreset {
            task_type: TaskType::TextToAudio,
            suggested_id: "tts",
            label: "Text -> Audio (TTS)",
            description: "Convert text to speech audio using OpenAI TTS, ElevenLabs, Gemini Audio, or custom templates.",
            default_adapter: TaskAdapter::OpenaiTts,
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "voice": { "type": "string", "default": "alloy" },
                    "format": { "type": "string", "enum": ["mp3", "wav", "opus", "aac", "flac"], "default": "mp3" },
                    "speed": { "type": "number", "default": 1.0 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "audio_base64": { "type": "string" },
                    "content_type": { "type": "string" },
                    "format": { "type": "string" },
                    "byte_length": { "type": "integer" }
                }
            }),
            sample_input: json!({
                "text": "Xin chào! Đây là phản hồi âm thanh từ Open Gateway.",
                "voice": "narrator",
                "format": "mp3",
                "speed": 1.0
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "stt",
            label: "Audio -> Text (STT)",
            description: "Transcribe audio bytes (base64 or multipart) across Whisper, Deepgram, Gemini, or custom templates.",
            default_adapter: TaskAdapter::OpenaiStt,
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" },
                    "prompt": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "language": { "type": "string" },
                    "duration_seconds": { "type": "number" }
                }
            }),
            sample_input: json!({
                "audio_base64": "",
                "format": "wav",
                "language": "vi"
            }),
        },
        TaskPreset {
            task_type: TaskType::TextToImage,
            suggested_id: "text-to-image",
            label: "Text -> Image",
            description: "Generate images from a canonical prompt across OpenAI Images, Gemini Imagen, or custom providers.",
            default_adapter: TaskAdapter::OpenaiImage,
            input_schema: json!({
                "type": "object",
                "required": ["prompt"],
                "properties": {
                    "prompt": { "type": "string" },
                    "size": { "type": "string", "default": "1024x1024" },
                    "n": { "type": "integer", "default": 1 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "images": { "type": "array" }
                }
            }),
            sample_input: json!({
                "prompt": "Minimalist architectural gateway blueprint in isometric studio lighting",
                "size": "1024x1024",
                "n": 1
            }),
        },
        TaskPreset {
            task_type: TaskType::Embedding,
            suggested_id: "embed",
            label: "Text -> Embedding",
            description: "Normalize single or batch embeddings across OpenAI, Gemini, Jina, Voyage, or Ollama.",
            default_adapter: TaskAdapter::OpenaiEmbedding,
            input_schema: json!({
                "type": "object",
                "required": ["input"],
                "properties": {
                    "input": { "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }] },
                    "dimensions": { "type": "integer" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "embeddings": { "type": "array" },
                    "dimensions": { "type": "integer" }
                }
            }),
            sample_input: json!({
                "input": ["Open Gateway routes multimodal requests.", "Vector search made simple."]
            }),
        },
        TaskPreset {
            task_type: TaskType::Rerank,
            suggested_id: "rerank",
            label: "Document Rerank",
            description: "Score and rank candidate documents against a query across Cohere and Jina Rerank.",
            default_adapter: TaskAdapter::JinaRerank,
            input_schema: json!({
                "type": "object",
                "required": ["query", "documents"],
                "properties": {
                    "query": { "type": "string" },
                    "documents": { "type": "array", "items": { "type": "string" } },
                    "top_n": { "type": "integer", "default": 5 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "results": { "type": "array" }
                }
            }),
            sample_input: json!({
                "query": "zero downtime config reload",
                "documents": [
                    "LiveGateway swaps Axum Router atomically without dropping TCP sockets.",
                    "PostgreSQL vacuum runs asynchronously."
                ],
                "top_n": 2
            }),
        },
        TaskPreset {
            task_type: TaskType::JevDecision,
            suggested_id: "decide",
            label: "Structured Decision (Jev)",
            description: "Calibrated System One classification & scoring via TypeSafe AI Jev.",
            default_adapter: TaskAdapter::JevSystemone,
            input_schema: json!({
                "type": "object",
                "required": ["state", "questions"],
                "properties": {
                    "state": {},
                    "questions": { "type": "object" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "answers": { "type": "object" }
                }
            }),
            sample_input: json!({
                "state": { "message": "API returned 502 during checkout!" },
                "questions": {
                    "is_incident": { "type": "noul", "instructions": "Is this a production outage?" },
                    "severity": { "type": "score", "criteria": ["low", "medium", "high"] }
                }
            }),
        },
        TaskPreset {
            task_type: TaskType::Custom,
            suggested_id: "custom-task",
            label: "Custom Mapped HTTP Task",
            description: "Declarative {{input.*}} / {{map:*}} request template and dot-path response mapping.",
            default_adapter: TaskAdapter::Template,
            input_schema: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } }
            }),
            output_schema: json!({
                "type": "object",
                "properties": { "result": {} }
            }),
            sample_input: json!({
                "text": "Hello world",
                "style": "formal"
            }),
        },
    ]
}

#[derive(Debug, Clone, Default)]
struct TaskTargetRuntimeState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_status: Option<u16>,
    last_error: Option<String>,
    total_requests: u64,
    total_failures: u64,
}

/// Serializable health snapshot for Dashboard monitoring
#[derive(Debug, Clone, Serialize)]
pub struct TaskTargetHealthSnapshot {
    pub task_id: String,
    pub task_type: TaskType,
    pub target_index: usize,
    pub adapter: TaskAdapter,
    pub provider_label: String,
    pub model: String,
    pub priority: u32,
    pub healthy: bool,
    pub cooldown_remaining_secs: u64,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
}

type ResolvedTargetConn = (
    String,
    HashMap<String, String>,
    Vec<ResolvedProviderKey>,
    Option<u64>,
);

enum AdapterResult {
    Json(Value),
    Binary {
        bytes: Vec<u8>,
        content_type: String,
        format: String,
    },
}

/// Core Unified Task Gateway service
pub struct TaskGateway {
    config: TaskGatewayConfig,
    llm_config: LlmConfig,
    api_key_selectors: HashMap<String, SharedApiKeySelector>,
    storage: std::sync::Arc<Storage>,
    metrics: std::sync::Arc<GatewayMetrics>,
    client: reqwest::Client,
    rr_counters: HashMap<String, AtomicUsize>,
    standalone_key_rr: RwLock<HashMap<String, usize>>,
    target_states: RwLock<HashMap<(String, usize), TaskTargetRuntimeState>>,
}

impl TaskGateway {
    pub fn new(
        config: TaskGatewayConfig,
        llm_config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: std::sync::Arc<Storage>,
        metrics: std::sync::Arc<GatewayMetrics>,
    ) -> Self {
        let mut rr_counters = HashMap::new();
        for p in &config.pipelines {
            rr_counters.insert(p.id.clone(), AtomicUsize::new(0));
        }
        let client = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            config,
            llm_config,
            api_key_selectors,
            storage,
            metrics,
            client,
            rr_counters,
            standalone_key_rr: RwLock::new(HashMap::new()),
            target_states: RwLock::new(HashMap::new()),
        }
    }

    pub fn health_snapshot(&self) -> Vec<TaskTargetHealthSnapshot> {
        let now = Instant::now();
        let states = self.target_states.read().ok();
        let mut out = Vec::new();
        for p in &self.config.pipelines {
            for (idx, t) in p.targets.iter().enumerate() {
                let st = states.as_ref().and_then(|s| s.get(&(p.id.clone(), idx)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);
                out.push(TaskTargetHealthSnapshot {
                    task_id: p.id.clone(),
                    task_type: p.task_type,
                    target_index: idx,
                    adapter: t.adapter,
                    provider_label: t
                        .provider
                        .clone()
                        .or_else(|| t.url.clone())
                        .unwrap_or_default(),
                    model: t.model.clone(),
                    priority: t.priority,
                    healthy: remaining == 0,
                    cooldown_remaining_secs: remaining,
                    consecutive_failures: st.map(|s| s.consecutive_failures).unwrap_or(0),
                    total_requests: st.map(|s| s.total_requests).unwrap_or(0),
                    total_failures: st.map(|s| s.total_failures).unwrap_or(0),
                    last_status: st.and_then(|s| s.last_status),
                    last_error: st.and_then(|s| s.last_error.clone()),
                });
            }
        }
        out
    }

    pub fn reset_cooldown(&self, task_id: Option<&str>) {
        if let Ok(mut guard) = self.target_states.write() {
            for ((tid, _), st) in guard.iter_mut() {
                if task_id.map(|x| x == tid).unwrap_or(true) {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    fn record_target_success(&self, task_id: &str, idx: usize, status: u16) {
        if let Ok(mut guard) = self.target_states.write() {
            let entry = guard.entry((task_id.to_string(), idx)).or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_status = Some(status);
            entry.last_error = None;
            entry.total_requests += 1;
        }
    }

    fn record_target_failure(
        &self,
        task_id: &str,
        idx: usize,
        status: Option<u16>,
        err: String,
        cooldown_secs: u64,
    ) {
        if let Ok(mut guard) = self.target_states.write() {
            let entry = guard.entry((task_id.to_string(), idx)).or_default();
            entry.consecutive_failures += 1;
            entry.total_requests += 1;
            entry.total_failures += 1;
            entry.last_status = status;
            entry.last_error = Some(err);
            if cooldown_secs > 0 {
                entry.cooldown_until = Some(Instant::now() + Duration::from_secs(cooldown_secs));
            }
        }
    }

    fn order_targets<'a>(
        &self,
        pipeline: &'a TaskPipelineConfig,
    ) -> Vec<(usize, &'a TaskTargetConfig)> {
        let now = Instant::now();
        let states = self.target_states.read().ok();

        let mut healthy: Vec<(usize, &'a TaskTargetConfig)> = Vec::new();
        let mut cooled: Vec<(usize, &'a TaskTargetConfig, Instant)> = Vec::new();

        for (idx, t) in pipeline.targets.iter().enumerate() {
            if !t.enabled {
                continue;
            }
            if let Some(ref prov) = t.provider {
                if !self
                    .llm_config
                    .providers
                    .get(prov)
                    .map(|p| p.enabled)
                    .unwrap_or(false)
                {
                    continue;
                }
            }
            let until = states
                .as_ref()
                .and_then(|s| s.get(&(pipeline.id.clone(), idx)))
                .and_then(|st| st.cooldown_until)
                .filter(|u| *u > now);
            if let Some(u) = until {
                cooled.push((idx, t, u));
            } else {
                healthy.push((idx, t));
            }
        }

        match pipeline.strategy {
            LlmRoutingStrategy::Priority => healthy.sort_by_key(|(_, t)| t.priority),
            LlmRoutingStrategy::RoundRobin => {
                if !healthy.is_empty() {
                    let offset = self
                        .rr_counters
                        .get(&pipeline.id)
                        .map(|c| c.fetch_add(1, Ordering::Relaxed) % healthy.len())
                        .unwrap_or(0);
                    healthy.rotate_left(offset);
                }
            }
            LlmRoutingStrategy::Weighted => {
                healthy = weighted_order_targets(healthy);
            }
            LlmRoutingStrategy::Random => {
                let mut rng = rand::thread_rng();
                for i in (1..healthy.len()).rev() {
                    let j = rng.gen_range(0..=i);
                    healthy.swap(i, j);
                }
            }
        }

        cooled.sort_by_key(|(_, _, u)| *u);
        healthy.extend(cooled.into_iter().map(|(i, t, _)| (i, t)));
        healthy
    }

    fn resolve_target_base_and_keys(
        &self,
        task_id: &str,
        target_idx: usize,
        target: &TaskTargetConfig,
        llm: &LlmRouter,
    ) -> anyhow::Result<ResolvedTargetConn> {
        if let Some(ref prov_name) = target.provider {
            let prov = self
                .llm_config
                .providers
                .get(prov_name)
                .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", prov_name))?;
            let keys = if !target.api_keys.is_empty() || target.api_key.is_some() || target.api_key_pool.is_some() {
                self.candidate_keys_for_standalone(
                    &format!("task:{}:{}", task_id, target_idx),
                    target.api_key.as_deref(),
                    &target.api_keys,
                    target.key_strategy.clone(),
                    target.api_key_pool.as_deref(),
                )
            } else {
                llm.key_balancer().candidate_keys(
                    prov_name,
                    prov,
                    llm.api_key_selectors(),
                )
            };
            let base = target
                .url
                .clone()
                .unwrap_or_else(|| prov.base_url.clone());
            let mut hdrs = prov.headers.clone();
            hdrs.extend(target.headers.clone());
            return Ok((base, hdrs, keys, target.timeout_seconds.or(prov.timeout_seconds)));
        }

        let base = target
            .url
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Task target missing url"))?;
        let keys = self.candidate_keys_for_standalone(
            &format!("task:{}:{}", task_id, target_idx),
            target.api_key.as_deref(),
            &target.api_keys,
            target.key_strategy.clone(),
            target.api_key_pool.as_deref(),
        );
        Ok((base, target.headers.clone(), keys, target.timeout_seconds))
    }

    fn candidate_keys_for_standalone(
        &self,
        slot: &str,
        single_key: Option<&str>,
        inline_keys: &[ProviderApiKeyConfig],
        strategy: ApiKeyStrategy,
        pool_ref: Option<&str>,
    ) -> Vec<ResolvedProviderKey> {
        if !inline_keys.is_empty() {
            let mut items: Vec<(usize, &ProviderApiKeyConfig, String)> = inline_keys
                .iter()
                .enumerate()
                .filter_map(|(i, k)| {
                    if !k.enabled {
                        return None;
                    }
                    resolve_env_value(&k.key).map(|sec| (i, k, sec))
                })
                .collect();
            if !items.is_empty() {
                match strategy {
                    ApiKeyStrategy::RoundRobin => {
                        if let Ok(mut rr) = self.standalone_key_rr.write() {
                            let c = rr.entry(slot.to_string()).or_insert(0);
                            let off = *c % items.len();
                            *c = c.wrapping_add(1);
                            items.rotate_left(off);
                        }
                    }
                    ApiKeyStrategy::Random => {
                        let mut rng = rand::thread_rng();
                        for i in (1..items.len()).rev() {
                            let j = rng.gen_range(0..=i);
                            items.swap(i, j);
                        }
                    }
                    ApiKeyStrategy::Weight => {
                        let mut rng = rand::thread_rng();
                        let mut weighted = Vec::with_capacity(items.len());
                        while !items.is_empty() {
                            let total_w: u32 = items.iter().map(|(_, k, _)| k.weight.max(1)).sum();
                            let pick = rng.gen_range(0..total_w);
                            let mut acc = 0u32;
                            let mut chosen = 0;
                            for (idx, (_, k, _)) in items.iter().enumerate() {
                                acc += k.weight.max(1);
                                if pick < acc {
                                    chosen = idx;
                                    break;
                                }
                            }
                            weighted.push(items.remove(chosen));
                        }
                        items = weighted;
                    }
                }
                return items
                    .into_iter()
                    .map(|(i, k, sec)| ResolvedProviderKey {
                        key_index: Some(i),
                        label: k
                            .label
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("key#{}", i + 1)),
                        secret: Some(sec),
                        header_name: None,
                        query_param_name: None,
                    })
                    .collect();
            }
        }

        if let Some(pool_name) = pool_ref {
            if let Some(sel) = self.api_key_selectors.get(pool_name) {
                let attempts = sel.len().max(1);
                let mut seen = Vec::with_capacity(attempts);
                for _ in 0..attempts {
                    if let Some(raw) = sel.get_key() {
                        if let Some(sec) = resolve_env_value(raw) {
                            if !seen
                                .iter()
                                .any(|s: &ResolvedProviderKey| s.secret.as_deref() == Some(sec.as_str()))
                            {
                                seen.push(ResolvedProviderKey {
                                    key_index: None,
                                    label: format!("pool:{}", pool_name),
                                    secret: Some(sec),
                                    header_name: Some(sel.header_name.clone()),
                                    query_param_name: sel.query_param_name.clone(),
                                });
                            }
                        }
                    }
                }
                if !seen.is_empty() {
                    return seen;
                }
            }
        }

        let sec = single_key.and_then(resolve_env_value);
        vec![ResolvedProviderKey {
            key_index: None,
            label: if sec.is_some() {
                "default".into()
            } else {
                "keyless".into()
            },
            secret: sec,
            header_name: None,
            query_param_name: None,
        }]
    }

    /// Execute a configured task pipeline by `task_id` with full fallback + parameter mapping
    pub async fn execute_task(
        &self,
        task_id: &str,
        headers: &HeaderMap,
        state: &AppState,
        input: Value,
        want_raw_binary: bool,
    ) -> Response {
        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());

        let client = match state
            .llm
            .authenticate(headers, &state.master_access_token)
        {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                return openai_error_response(status, err_type, &msg);
            }
        };

        let Some(pipeline) = self
            .config
            .pipelines
            .iter()
            .find(|p| p.enabled && p.id == task_id)
        else {
            return openai_error_response(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!("Unknown or disabled task pipeline '{}'", task_id),
            );
        };

        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_models.is_empty()
                && !vk
                    .allowed_models
                    .iter()
                    .any(|m| m == "*" || m == task_id)
            {
                return openai_error_response(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    &format!("Virtual key '{}' is not permitted for task '{}'", vk.name, task_id),
                );
            }
        }

        let ordered = self.order_targets(pipeline);
        if ordered.is_empty() {
            return openai_error_response(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!("Task '{}' has no enabled targets with enabled providers", task_id),
            );
        }

        let cooldown_secs = pipeline
            .cooldown_seconds
            .unwrap_or(self.config.default_cooldown_seconds);
        let max_retries = pipeline
            .max_retries
            .unwrap_or(self.config.default_max_retries) as usize;
        let max_attempts = (1 + max_retries).min(ordered.len());

        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No task targets succeeded");

        for (attempt_idx, (target_idx, target)) in
            ordered.into_iter().take(max_attempts).enumerate()
        {
            let Ok((base_url, static_headers, keys, timeout_override)) =
                self.resolve_target_base_and_keys(task_id, target_idx, target, &state.llm)
            else {
                continue;
            };

            let provider_label = target
                .provider
                .clone()
                .unwrap_or_else(|| base_url.clone());
            let timeout = Duration::from_secs(
                timeout_override
                    .unwrap_or(self.config.default_timeout_seconds)
                    .max(1),
            );

            let mut target_had_retryable = false;

            for key in &keys {
                match self
                    .invoke_adapter(
                        target,
                        &base_url,
                        &static_headers,
                        key,
                        &input,
                        timeout,
                    )
                    .await
                {
                    Ok((status_code, adapter_res)) => {
                        self.record_target_success(task_id, target_idx, status_code);
                        if let Some(ref prov) = target.provider {
                            state
                                .llm
                                .key_balancer()
                                .record_success(prov, key.key_index);
                        }

                        self.record_usage(
                            &client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            attempt_idx as u32,
                            status_code,
                            started_at.elapsed().as_secs_f64() * 1000.0,
                            None,
                        );

                        return self.build_task_response(
                            pipeline,
                            target,
                            adapter_res,
                            want_raw_binary,
                            &request_id,
                            &provider_label,
                            attempt_idx as u32,
                            key.key_index.map(|_| key.label.as_str()),
                        );
                    }
                    Err((status_opt, err_msg, retryable)) => {
                        last_error = err_msg.clone();
                        last_status = status_opt
                            .and_then(|c| StatusCode::from_u16(c).ok())
                            .unwrap_or(StatusCode::BAD_GATEWAY);

                        if retryable {
                            warn!(
                                "Task '{}' target[{}] ({}:{}) key={} failed: {}",
                                task_id,
                                target_idx,
                                provider_label,
                                target.model,
                                key.label,
                                err_msg
                            );
                            if let Some(ref prov) = target.provider {
                                state.llm.key_balancer().record_failure(
                                    prov,
                                    key.key_index,
                                    status_opt,
                                    err_msg.clone(),
                                    cooldown_secs,
                                );
                            }
                            target_had_retryable = true;
                            continue;
                        }

                        self.record_usage(
                            &client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            attempt_idx as u32,
                            last_status.as_u16(),
                            started_at.elapsed().as_secs_f64() * 1000.0,
                            Some(last_error.clone()),
                        );
                        return openai_error_response(last_status, "upstream_error", &last_error);
                    }
                }
            }

            if target_had_retryable {
                self.record_target_failure(
                    task_id,
                    target_idx,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    cooldown_secs,
                );
            }
        }

        self.record_usage(
            &client,
            &request_id,
            pipeline,
            "none",
            "",
            max_attempts.saturating_sub(1) as u32,
            last_status.as_u16(),
            started_at.elapsed().as_secs_f64() * 1000.0,
            Some(last_error.clone()),
        );
        openai_error_response(last_status, "upstream_error", &last_error)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_task_response(
        &self,
        pipeline: &TaskPipelineConfig,
        target: &TaskTargetConfig,
        adapter_res: AdapterResult,
        want_raw_binary: bool,
        request_id: &str,
        provider_label: &str,
        fallbacks: u32,
        key_label: Option<&str>,
    ) -> Response {
        let raw_pref = want_raw_binary || target.output_mode == TaskOutputMode::BinaryRaw;
        let mut resp = match adapter_res {
            AdapterResult::Binary {
                bytes,
                content_type,
                format,
            } => {
                if raw_pref {
                    let mut r = (StatusCode::OK, bytes).into_response();
                    if let Ok(ct) = HeaderValue::from_str(&content_type) {
                        r.headers_mut()
                            .insert(axum::http::header::CONTENT_TYPE, ct);
                    }
                    r
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let mut body = json!({
                        "task_id": pipeline.id,
                        "task_type": pipeline.task_type,
                        "provider": provider_label,
                        "model": target.model,
                        "audio_base64": b64,
                        "content_type": content_type,
                        "format": format,
                        "byte_length": bytes.len(),
                    });
                    if content_type.starts_with("image/") {
                        body["images"] = json!([{
                            "b64_json": b64,
                            "mime_type": content_type
                        }]);
                    }
                    (StatusCode::OK, Json(body)).into_response()
                }
            }
            AdapterResult::Json(mut json_val) => {
                if let Some(obj) = json_val.as_object_mut() {
                    obj.entry("task_id".to_string())
                        .or_insert_with(|| json!(pipeline.id));
                    obj.entry("provider".to_string())
                        .or_insert_with(|| json!(provider_label));
                    obj.entry("model".to_string())
                        .or_insert_with(|| json!(target.model));
                }
                (StatusCode::OK, Json(json_val)).into_response()
            }
        };

        let hdrs = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(request_id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&pipeline.id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-task-id"), v);
        }
        if let Ok(v) = HeaderValue::from_str(provider_label) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-provider"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&target.model) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-model"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&fallbacks.to_string()) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-fallbacks"), v);
        }
        if let Some(kl) = key_label {
            if let Ok(v) = HeaderValue::from_str(kl) {
                hdrs.insert(HeaderName::from_static("x-open-gateway-key-label"), v);
            }
        }
        resp
    }

    #[allow(clippy::too_many_arguments)]
    fn record_usage(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        pipeline: &TaskPipelineConfig,
        provider: &str,
        model: &str,
        fallback_count: u32,
        status_code: u16,
        latency_ms: f64,
        error_message: Option<String>,
    ) {
        let model_label = format!("task:{}", pipeline.id);
        let ingress = format!(
            "task_{}",
            serde_json::to_string(&pipeline.task_type)
                .unwrap_or_else(|_| "\"custom\"".into())
                .trim_matches('"')
        );
        self.metrics
            .record_llm_usage(&model_label, provider, status_code, 0, 0, fallback_count > 0);
        let _ = self.storage.insert_usage_log(&NewUsageLog {
            request_id: request_id.to_string(),
            virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
            virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
            ingress_format: ingress,
            requested_model: model_label,
            resolved_provider: provider.to_string(),
            resolved_model: model.to_string(),
            fallback_count,
            stream: false,
            status_code,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            latency_ms,
            ttft_ms: None,
            error_message,
        });
    }

    async fn invoke_adapter(
        &self,
        target: &TaskTargetConfig,
        base_url: &str,
        static_headers: &HashMap<String, String>,
        key: &ResolvedProviderKey,
        input: &Value,
        timeout: Duration,
    ) -> Result<(u16, AdapterResult), (Option<u16>, String, bool)> {
        let base = base_url.trim_end_matches('/');

        let default_auth = |req: reqwest::RequestBuilder,
                            def_hdr: &str,
                            def_prefix: &str|
         -> reqwest::RequestBuilder {
            if key.query_param_name.is_some() {
                return req;
            }
            let Some(ref sec) = key.secret else {
                return req;
            };
            let hdr_name = target
                .auth_header
                .as_deref()
                .or(key.header_name.as_deref())
                .unwrap_or(def_hdr);
            let prefix = target.auth_prefix.as_deref().unwrap_or(def_prefix);
            let val = if prefix.is_empty()
                || sec
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            {
                sec.clone()
            } else {
                format!("{}{}", prefix, sec)
            };
            req.header(hdr_name, val)
        };

        let append_query_key = |mut url: String| -> String {
            if let (Some(qp), Some(ref sec)) = (&key.query_param_name, &key.secret) {
                let encoded =
                    percent_encoding::utf8_percent_encode(sec, percent_encoding::NON_ALPHANUMERIC)
                        .to_string();
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&format!("{}={}", qp, encoded));
            }
            url
        };

        let apply_headers = |mut req: reqwest::RequestBuilder| -> reqwest::RequestBuilder {
            for (k, v) in static_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.timeout(timeout)
        };

        match target.adapter {
            TaskAdapter::OpenaiTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'text' for TTS task".into(), false))?;
                let voice =
                    resolve_mapped_param("voice", input, target, Some("alloy")).unwrap();
                let format =
                    resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
                let url = append_query_key(format!("{}/audio/speech", base));
                let mut payload = json!({
                    "model": target.model,
                    "input": text,
                    "voice": voice,
                    "response_format": format,
                });
                if let Some(sp) = input
                    .get("speed")
                    .or_else(|| target.static_params.get("speed"))
                    .and_then(Value::as_f64)
                {
                    payload["speed"] = json!(sp);
                }
                let req = apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                    .json(&payload);
                read_binary_response(req, &format, &format!("audio/{}", format)).await
            }

            TaskAdapter::ElevenlabsTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'text' for ElevenLabs TTS".into(), false))?;
                let voice_id =
                    resolve_mapped_param("voice", input, target, Some("21m00Tcm4TlvDq8ikWAM"))
                        .unwrap();
                let format =
                    resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
                let path = if base.contains("/v1") {
                    format!("{}/text-to-speech/{}", base, voice_id)
                } else {
                    format!("{}/v1/text-to-speech/{}", base, voice_id)
                };
                let url = append_query_key(path);
                let mut payload = json!({
                    "text": text,
                    "model_id": if target.model.is_empty() { "eleven_multilingual_v2" } else { &target.model },
                });
                if let Some(vs) = target.static_params.get("voice_settings") {
                    payload["voice_settings"] = vs.clone();
                }
                let req = apply_headers(default_auth(self.client.post(&url), "xi-api-key", ""))
                    .json(&payload);
                read_binary_response(req, &format, &format!("audio/{}", format)).await
            }

            TaskAdapter::GeminiTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'text' for Gemini TTS".into(), false))?;
                let voice =
                    resolve_mapped_param("voice", input, target, Some("Kore")).unwrap();
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:generateContent", base, target.model)
                } else {
                    format!("{}/v1beta/models/{}:generateContent", base, target.model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "contents": [{ "parts": [{ "text": text }] }],
                    "generationConfig": {
                        "responseModalities": ["AUDIO"],
                        "speechConfig": {
                            "voiceConfig": {
                                "prebuiltVoiceConfig": { "voiceName": voice }
                            }
                        }
                    }
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;

                let inline = json_resp
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(|p| p.get(0))
                    .and_then(|p| p.get("inlineData"));
                if let Some(in_d) = inline {
                    let b64 = in_d.get("data").and_then(Value::as_str).unwrap_or("");
                    let mime = in_d
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("audio/wav");
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| (Some(502), format!("Invalid base64 from Gemini TTS: {}", e), true))?;
                    let fmt = mime.split('/').nth(1).unwrap_or("wav").to_string();
                    Ok((
                        sc,
                        AdapterResult::Binary {
                            bytes: raw,
                            content_type: mime.to_string(),
                            format: fmt,
                        },
                    ))
                } else {
                    Ok((sc, AdapterResult::Json(json_resp)))
                }
            }

            TaskAdapter::OpenaiStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'audio_base64' for STT task".into(), false))?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| (Some(400), format!("Invalid audio_base64: {}", e), false))?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let mut fields = vec![("model", target.model.clone())];
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    fields.push(("language", lang));
                }
                if let Some(p) = input.get("prompt").and_then(Value::as_str) {
                    fields.push(("prompt", p.to_string()));
                }
                let boundary = format!("ogstt{}", uuid::Uuid::new_v4().simple());
                let body = build_multipart_audio(
                    &boundary,
                    &raw_audio,
                    &format!("audio.{}", fmt),
                    &format!("audio/{}", fmt),
                    &fields,
                );
                let url = append_query_key(format!("{}/audio/transcriptions", base));
                let req = apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={}", boundary),
                    )
                    .body(body);
                let (sc, json_resp) = send_json_upstream(req).await?;
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": json_resp.get("text").and_then(Value::as_str).unwrap_or(""),
                        "language": json_resp.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": json_resp.get("duration").cloned().unwrap_or(Value::Null),
                    })),
                ))
            }

            TaskAdapter::DeepgramStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'audio_base64' for Deepgram STT".into(), false))?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| (Some(400), format!("Invalid audio_base64: {}", e), false))?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let mut url = format!("{}/listen?model={}", base, target.model);
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    url.push_str(&format!("&language={}", lang));
                }
                url = append_query_key(url);
                let req = apply_headers(default_auth(self.client.post(&url), "Authorization", "Token "))
                    .header("Content-Type", format!("audio/{}", fmt))
                    .body(raw_audio);
                let (sc, json_resp) = send_json_upstream(req).await?;
                let transcript = json_resp
                    .pointer("/results/channels/0/alternatives/0/transcript")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let dur = json_resp
                    .pointer("/metadata/duration")
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": transcript,
                        "language": input.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": dur
                    })),
                ))
            }

            TaskAdapter::GeminiStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'audio_base64' for Gemini STT".into(), false))?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:generateContent", base, target.model)
                } else {
                    format!("{}/v1beta/models/{}:generateContent", base, target.model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "contents": [{
                        "role": "user",
                        "parts": [
                            { "text": "Transcribe this audio accurately. Output only the transcript." },
                            { "inlineData": { "mimeType": format!("audio/{}", fmt), "data": b64 } }
                        ]
                    }]
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let text = json_resp
                    .pointer("/candidates/0/content/parts/0/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": text,
                        "language": input.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": Value::Null
                    })),
                ))
            }

            TaskAdapter::OpenaiImage => {
                let prompt = input
                    .get("prompt")
                    .or_else(|| input.get("text"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'prompt' for image task".into(), false))?;
                let size = resolve_mapped_param("size", input, target, Some("1024x1024")).unwrap();
                let n = input.get("n").and_then(Value::as_u64).unwrap_or(1);
                let url = append_query_key(format!("{}/images/generations", base));
                let payload = json!({
                    "model": target.model,
                    "prompt": prompt,
                    "size": size,
                    "n": n,
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                        .json(&payload),
                )
                .await?;
                let images: Vec<Value> = json_resp
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|item| {
                        json!({
                            "b64_json": item.get("b64_json").cloned().unwrap_or(Value::Null),
                            "url": item.get("url").cloned().unwrap_or(Value::Null),
                            "mime_type": "image/png"
                        })
                    })
                    .collect();
                Ok((sc, AdapterResult::Json(json!({ "images": images }))))
            }

            TaskAdapter::GeminiImage => {
                let prompt = input
                    .get("prompt")
                    .or_else(|| input.get("text"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| (Some(400), "Missing 'prompt' for Gemini image task".into(), false))?;
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:predict", base, target.model)
                } else {
                    format!("{}/v1beta/models/{}:predict", base, target.model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "instances": [{ "prompt": prompt }],
                    "parameters": { "sampleCount": input.get("n").and_then(Value::as_u64).unwrap_or(1) }
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let images: Vec<Value> = json_resp
                    .get("predictions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| {
                        json!({
                            "b64_json": p.get("bytesBase64Encoded").cloned().unwrap_or(Value::Null),
                            "url": Value::Null,
                            "mime_type": p.get("mimeType").and_then(Value::as_str).unwrap_or("image/png")
                        })
                    })
                    .collect();
                Ok((sc, AdapterResult::Json(json!({ "images": images }))))
            }

            TaskAdapter::OpenaiEmbedding => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(format!("{}/embeddings", base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                        .json(&payload),
                )
                .await?;
                let vectors: Vec<Value> = json_resp
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|d| d.get("embedding").cloned())
                    .collect();
                let dims = vectors
                    .first()
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "embeddings": vectors,
                        "dimensions": dims,
                        "usage": json_resp.get("usage").cloned().unwrap_or(Value::Null)
                    })),
                ))
            }

            TaskAdapter::GeminiEmbedding => {
                let (payload, is_batch) = openai_embedding_to_gemini_payload(input, &target.model)
                    .map_err(|e| (Some(400), e.to_string(), false))?;
                let action = if is_batch {
                    "batchEmbedContents"
                } else {
                    "embedContent"
                };
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:{}", base, target.model, action)
                } else {
                    format!("{}/v1beta/models/{}:{}", base, target.model, action)
                };
                let url = append_query_key(path);
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let (oa_norm, _) = gemini_embedding_to_openai(&json_resp, &target.model, None);
                let vectors: Vec<Value> = oa_norm
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|d| d.get("embedding").cloned())
                    .collect();
                let dims = vectors
                    .first()
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "embeddings": vectors,
                        "dimensions": dims
                    })),
                ))
            }

            TaskAdapter::CohereRerank | TaskAdapter::JinaRerank => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(format!("{}/rerank", base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                        .json(&payload),
                )
                .await?;
                let results = json_resp
                    .get("results")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                Ok((sc, AdapterResult::Json(json!({ "results": results }))))
            }

            TaskAdapter::JevSystemone => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(crate::llm::jev::build_jev_upstream_url(base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "Authorization", "Bearer "))
                        .json(&payload),
                )
                .await?;
                let (norm, _) = normalize_jev_response(&json_resp, &target.model);
                Ok((sc, AdapterResult::Json(norm)))
            }

            TaskAdapter::Template => {
                let full_url = if let Some(ref ep) = target.endpoint_path {
                    let rendered_ep = render_string_template(ep, input, target);
                    if rendered_ep.starts_with("http://") || rendered_ep.starts_with("https://") {
                        rendered_ep
                    } else {
                        format!(
                            "{}/{}",
                            base.trim_end_matches('/'),
                            rendered_ep.trim_start_matches('/')
                        )
                    }
                } else {
                    base.to_string()
                };
                let url = append_query_key(full_url);
                let method_str = target
                    .method
                    .as_deref()
                    .unwrap_or("POST")
                    .to_ascii_uppercase();
                let method = reqwest::Method::from_bytes(method_str.as_bytes())
                    .unwrap_or(reqwest::Method::POST);

                let mut req =
                    apply_headers(default_auth(self.client.request(method, &url), "Authorization", "Bearer "));
                if let Some(ref tpl) = target.request_template {
                    let rendered = render_json_template(tpl, input, target);
                    req = req.json(&rendered);
                } else {
                    let mut body = input.clone();
                    if let Some(obj) = body.as_object_mut() {
                        if !target.model.is_empty() {
                            obj.entry("model".to_string())
                                .or_insert_with(|| json!(target.model));
                        }
                        for (k, v) in &target.static_params {
                            obj.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                    req = req.json(&body);
                }

                let resp = req
                    .send()
                    .await
                    .map_err(|e| (None, e.to_string(), true))?;
                let sc = resp.status().as_u16();
                if !resp.status().is_success() {
                    let err_txt = resp.text().await.unwrap_or_default();
                    return Err((
                        Some(sc),
                        format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
                        is_retryable_status(sc),
                    ));
                }

                let ct = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let is_binary_ct = ct.starts_with("audio/")
                    || ct.starts_with("image/")
                    || ct.contains("octet-stream");

                if matches!(
                    target.output_mode,
                    TaskOutputMode::BinaryBase64 | TaskOutputMode::BinaryRaw
                ) || (target.output_mode == TaskOutputMode::Auto && is_binary_ct)
                {
                    let bytes = resp
                        .bytes()
                        .await
                        .map_err(|e| (Some(sc), e.to_string(), true))?
                        .to_vec();
                    let fmt = ct
                        .split('/')
                        .nth(1)
                        .and_then(|s| s.split(';').next())
                        .unwrap_or("bin")
                        .to_string();
                    return Ok((
                        sc,
                        AdapterResult::Binary {
                            bytes,
                            content_type: ct,
                            format: fmt,
                        },
                    ));
                }

                let parsed: Value = resp
                    .json()
                    .await
                    .map_err(|e| (Some(sc), format!("Invalid JSON response: {}", e), true))?;
                if target.response_map.is_empty() {
                    return Ok((sc, AdapterResult::Json(parsed)));
                }
                let mut mapped = Map::new();
                for (out_key, src_path) in &target.response_map {
                    if let Some(v) = extract_dot_path(&parsed, src_path) {
                        mapped.insert(out_key.clone(), v.clone());
                    }
                }
                Ok((sc, AdapterResult::Json(Value::Object(mapped))))
            }
        }
    }
}

async fn send_json_upstream(
    req: reqwest::RequestBuilder,
) -> Result<(u16, Value), (Option<u16>, String, bool)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), true))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            is_retryable_status(sc),
        ));
    }
    let parsed: Value = resp
        .json()
        .await
        .map_err(|e| (Some(sc), format!("Upstream returned invalid JSON: {}", e), true))?;
    Ok((sc, parsed))
}

async fn read_binary_response(
    req: reqwest::RequestBuilder,
    default_fmt: &str,
    default_ct: &str,
) -> Result<(u16, AdapterResult), (Option<u16>, String, bool)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), true))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            is_retryable_status(sc),
        ));
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_ct)
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| (Some(sc), format!("Failed reading binary upstream body: {}", e), true))?
        .to_vec();
    Ok((
        sc,
        AdapterResult::Binary {
            bytes,
            content_type: ct,
            format: default_fmt.to_string(),
        },
    ))
}

fn weighted_order_targets(
    mut candidates: Vec<(usize, &TaskTargetConfig)>,
) -> Vec<(usize, &TaskTargetConfig)> {
    let mut rng = rand::thread_rng();
    let mut ordered = Vec::with_capacity(candidates.len());
    while !candidates.is_empty() {
        let total_w: u32 = candidates.iter().map(|(_, t)| t.weight.max(1)).sum();
        let pick = rng.gen_range(0..total_w);
        let mut acc = 0u32;
        let mut chosen = 0;
        for (i, (_, t)) in candidates.iter().enumerate() {
            acc += t.weight.max(1);
            if pick < acc {
                chosen = i;
                break;
            }
        }
        ordered.push(candidates.remove(chosen));
    }
    ordered
}

fn truncate_err(s: &str) -> String {
    let t = s.trim();
    if t.len() <= 400 {
        t.to_string()
    } else {
        format!("{}…", &t[..400])
    }
}

/// Mount unified Task Gateway endpoints + OpenAI-compatible shorthands when `config.tasks.enabled`
pub fn add_task_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.tasks.enabled {
        return app;
    }
    let base = config.tasks.base_path();
    let llm_prefix = config.llm.base_path();
    info!("  Task Gateway endpoints at {}/*", base);

    app.route(&base, get(list_tasks_handler))
        .route(&format!("{}/:task_id", base), post(run_task_handler))
        .route(
            &format!("{}/audio/speech", llm_prefix),
            post(openai_speech_shorthand),
        )
        .route(
            &format!("{}/audio/transcriptions", llm_prefix),
            post(openai_transcription_shorthand),
        )
        .route(
            &format!("{}/images/generations", llm_prefix),
            post(openai_images_shorthand),
        )
        .route(&format!("{}/rerank", llm_prefix), post(rerank_shorthand))
}

/// Whether an incoming path targets the Task Gateway endpoints
pub fn is_task_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.tasks.enabled {
        return false;
    }
    let base = config.tasks.base_path();
    let llm_prefix = config.llm.base_path();
    path == base
        || path.starts_with(&format!("{}/", base))
        || path == format!("{}/audio/speech", llm_prefix)
        || path == format!("{}/audio/transcriptions", llm_prefix)
        || path == format!("{}/images/generations", llm_prefix)
        || path == format!("{}/rerank", llm_prefix)
}

#[derive(Deserialize)]
struct TaskQuery {
    raw: Option<bool>,
}

async fn list_tasks_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err((status, err_type, msg)) = state
        .llm
        .authenticate(&headers, &state.master_access_token)
    {
        return openai_error_response(status, err_type, &msg);
    }

    let items: Vec<Value> = state
        .config
        .tasks
        .pipelines
        .iter()
        .filter(|p| p.enabled)
        .map(|p| {
            json!({
                "id": p.id,
                "task_type": p.task_type,
                "description": p.description,
                "strategy": p.strategy,
                "input_schema": p.input_schema,
                "output_schema": p.output_schema,
                "targets_count": p.targets.iter().filter(|t| t.enabled).count(),
            })
        })
        .collect();
    Json(json!({ "tasks": items })).into_response()
}

async fn run_task_handler(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(q): Query<TaskQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON task body: {}", e),
            );
        }
    };
    let accept_raw = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|a| a.contains("audio/") || a.contains("image/") || a.contains("octet-stream"))
        .unwrap_or(false);
    let want_raw = q.raw.unwrap_or(false) || accept_raw;
    state
        .tasks
        .execute_task(&task_id, &headers, &state, parsed, want_raw)
        .await
}

fn find_task_id_by_type_or_model<'a>(
    pipelines: &'a [TaskPipelineConfig],
    task_type: TaskType,
    hint: Option<&str>,
) -> Option<&'a str> {
    if let Some(h) = hint.filter(|s| !s.is_empty()) {
        if let Some(found) = pipelines.iter().find(|p| p.enabled && p.id == h) {
            return Some(found.id.as_str());
        }
    }
    pipelines
        .iter()
        .find(|p| p.enabled && p.task_type == task_type)
        .map(|p| p.id.as_str())
}

async fn openai_speech_shorthand(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) =
        find_task_id_by_type_or_model(&state.config.tasks.pipelines, TaskType::TextToAudio, model_hint)
            .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No enabled text_to_audio task pipeline configured",
        );
    };

    let mut canonical = parsed.clone();
    if canonical.get("text").is_none() {
        if let Some(inp) = parsed.get("input").cloned() {
            canonical["text"] = inp;
        }
    }
    if canonical.get("format").is_none() {
        if let Some(rf) = parsed.get("response_format").cloned() {
            canonical["format"] = rf;
        }
    }
    state
        .tasks
        .execute_task(&task_id, &headers, &state, canonical, true)
        .await
}

async fn openai_transcription_shorthand(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let canonical = if ct.contains("multipart/form-data") {
        let Ok((fields, file_opt)) = parse_multipart_form(ct, &body) else {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Failed parsing multipart/form-data body",
            );
        };
        let Some((fname, file_bytes)) = file_opt else {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Missing 'file' part in multipart audio transcription request",
            );
        };
        let ext = fname
            .rsplit('.')
            .next()
            .unwrap_or("wav")
            .to_ascii_lowercase();
        let mut obj = json!({
            "audio_base64": base64::engine::general_purpose::STANDARD.encode(file_bytes),
            "format": ext,
        });
        if let Some(lang) = fields.get("language") {
            obj["language"] = json!(lang);
        }
        if let Some(prompt) = fields.get("prompt") {
            obj["prompt"] = json!(prompt);
        }
        if let Some(model) = fields.get("model") {
            obj["model"] = json!(model);
        }
        obj
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    &format!("Invalid transcription body: {}", e),
                );
            }
        }
    };

    let model_hint = canonical.get("model").and_then(Value::as_str);
    let Some(task_id) = find_task_id_by_type_or_model(
        &state.config.tasks.pipelines,
        TaskType::AudioToText,
        model_hint,
    )
    .map(str::to_string) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No enabled audio_to_text task pipeline configured",
        );
    };

    state
        .tasks
        .execute_task(&task_id, &headers, &state, canonical, false)
        .await
}

async fn openai_images_shorthand(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) = find_task_id_by_type_or_model(
        &state.config.tasks.pipelines,
        TaskType::TextToImage,
        model_hint,
    )
    .map(str::to_string) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No enabled text_to_image task pipeline configured",
        );
    };
    state
        .tasks
        .execute_task(&task_id, &headers, &state, parsed, false)
        .await
}

async fn rerank_shorthand(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON: {}", e),
            );
        }
    };
    let model_hint = parsed.get("model").and_then(Value::as_str);
    let Some(task_id) =
        find_task_id_by_type_or_model(&state.config.tasks.pipelines, TaskType::Rerank, model_hint)
            .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No enabled rerank task pipeline configured",
        );
    };
    state
        .tasks
        .execute_task(&task_id, &headers, &state, parsed, false)
        .await
}
