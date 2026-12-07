//! Task-based Unified AI Gateway Engine
//!
//! Lets clients call one stable, canonical task schema (`POST /v1/tasks/:task_id`
//! plus OpenAI-compatible shorthands `/v1/audio/speech`, `/v1/audio/transcriptions`,
//! `/v1/images/generations`, `/v1/rerank`) while the gateway maps parameters,
//! rotates keys, fails over between heterogeneous providers, and normalizes responses.

pub mod decision_rerank;
pub mod edge_tts;
pub mod google_tts;
pub mod realtime;
pub mod template;

use crate::api_key::SharedApiKeySelector;
use crate::config::{
    ApiKeyStrategy, DecisionRerankConfig, GatewayConfig, GatewayGroupConfig, GatewayKind,
    GatewayProviderFormat, LlmConfig, LlmRoutingStrategy, ProviderApiKeyConfig, TaskAdapter,
    TaskGatewayConfig, TaskOutputMode, TaskPipelineConfig, TaskTargetConfig, TaskType,
};
use crate::live_logs::{mask_key_label, now_iso, LiveLogEvent, LiveLogHub};
use crate::llm::jev::normalize_jev_response;
use crate::llm::key_balancer::{QuotaKey, ResolvedProviderKey};
use crate::llm::resolve_env_value;
use crate::llm::selector::is_retryable_status;
use crate::llm::translate::{
    count_embedding_input_tokens, extract_openai_usage, gemini_embedding_to_openai,
    openai_embedding_to_gemini_payload,
};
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

/// Normalized TTS voice entry returned by `/api/gateways/:gw/voices`
#[derive(Debug, Clone, Serialize)]
pub struct TtsVoiceInfo {
    pub id: String,
    pub name: String,
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    pub provider: String,
    pub format: String,
}

/// Suggested target item inside a multi-provider preset combo
#[derive(Debug, Clone, Serialize)]
pub struct TaskPresetTarget {
    pub provider: &'static str,
    pub adapter: TaskAdapter,
    pub model: &'static str,
    pub priority: u32,
}

/// Preset canonical schema metadata returned to Dashboard & clients
#[derive(Debug, Clone, Serialize)]
pub struct TaskPreset {
    pub task_type: TaskType,
    pub suggested_id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default_adapter: TaskAdapter,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_provider: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_model: Option<&'static str>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_targets: Vec<TaskPresetTarget>,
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
            suggested_provider: None,
            suggested_model: Some("gpt-4o-mini-tts"),
            suggested_targets: vec![],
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
            suggested_provider: None,
            suggested_model: Some("whisper-1"),
            suggested_targets: vec![],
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
            task_type: TaskType::AudioToText,
            suggested_id: "groq-stt",
            label: "Groq Speech -> Text (Whisper)",
            description: "Dedicated Groq Whisper STT pipeline using provider 'groq-stt' (Free Tier: 20 RPM, 2,000 RPD, 7,200 audio sec/hr, 28,800 audio sec/day).",
            default_adapter: TaskAdapter::GroqStt,
            suggested_provider: Some("groq-stt"),
            suggested_model: Some("whisper-large-v3-turbo"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" },
                    "prompt": { "type": "string" },
                    "response_format": { "type": "string", "default": "verbose_json" }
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
                "language": "vi",
                "response_format": "verbose_json"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "asr-fallback",
            label: "ASR Fallback Combo (Groq -> Gemini)",
            description: "Priority ASR combo: Groq Whisper Free Tier first, automatic failover to Gemini audio transcription.",
            default_adapter: TaskAdapter::GroqStt,
            suggested_provider: Some("groq-stt"),
            suggested_model: Some("whisper-large-v3-turbo"),
            suggested_targets: vec![
                TaskPresetTarget {
                    provider: "groq-stt",
                    adapter: TaskAdapter::GroqStt,
                    model: "whisper-large-v3-turbo",
                    priority: 1,
                },
                TaskPresetTarget {
                    provider: "gemini",
                    adapter: TaskAdapter::GeminiStt,
                    model: "gemini-2.5-flash",
                    priority: 2,
                },
            ],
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
            task_type: TaskType::AudioToText,
            suggested_id: "gcloud-stt",
            label: "Google Cloud Speech-to-Text",
            description: "Google Cloud Speech-to-Text (v1 API key or v2 Chirp 2/3 with OAuth2 Bearer + project_id).",
            default_adapter: TaskAdapter::GcloudStt,
            suggested_provider: Some("gcloud-stt"),
            suggested_model: Some("latest_long"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string", "default": "vi-VN" },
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
                "language": "vi-VN"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "gemini-live-stt",
            label: "Gemini Live Realtime ASR (WebSocket)",
            description: "True realtime bidirectional WebSocket STT via Gemini Live API (WS /v1/tasks/gemini-live-stt/stream).",
            default_adapter: TaskAdapter::GeminiLiveStt,
            suggested_provider: Some("gemini"),
            suggested_model: Some("gemini-2.5-flash-native-audio-preview-12-2025"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                }
            }),
            sample_input: json!({
                "language": "vi"
            }),
        },
        TaskPreset {
            task_type: TaskType::TextToImage,
            suggested_id: "text-to-image",
            label: "Text -> Image",
            description: "Generate images from a canonical prompt across OpenAI Images, Gemini Imagen, or custom providers.",
            default_adapter: TaskAdapter::OpenaiImage,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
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
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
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
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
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
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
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
                    "severity": { "type": "score", "instructions": "Rate the severity of this incident.", "criteria": ["low", "medium", "high"] }
                }
            }),
        },
        TaskPreset {
            task_type: TaskType::Custom,
            suggested_id: "custom-task",
            label: "Custom Mapped HTTP Task",
            description: "Declarative {{input.*}} / {{map:*}} request template and dot-path response mapping.",
            default_adapter: TaskAdapter::Template,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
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

pub(crate) type ResolvedTargetConn = (
    String,
    HashMap<String, String>,
    Vec<ResolvedProviderKey>,
    Option<u64>,
);

pub(crate) enum AdapterResult {
    Json(Value),
    Binary {
        bytes: Vec<u8>,
        content_type: String,
        format: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdapterFailureKind {
    /// Client input validation error before any upstream call (do not retry/fallback)
    ClientInvalid,
    /// Key/provider transient or account/org/quota error — cool down key, try next key, then fallback to next target
    RetryKeyAndTarget,
    /// Target-specific upstream HTTP error (e.g. 404 model retired, 400/413/415/422 incompatible payload/model) — skip remaining keys on this target and immediately fall back to next target
    FallbackNextTarget,
}

fn classify_upstream_http_error(status: u16, err_body: &str) -> AdapterFailureKind {
    if is_retryable_status(status) {
        return AdapterFailureKind::RetryKeyAndTarget;
    }
    if status == 400 {
        let lower = err_body.to_ascii_lowercase();
        const KEY_OR_ACCOUNT_MARKERS: [&str; 16] = [
            "organization_restricted",
            "organization",
            "api_key",
            "api key",
            "invalid_api_key",
            "quota",
            "rate_limit",
            "rate limit",
            "billing",
            "credit",
            "balance",
            "permission",
            "restricted",
            "suspended",
            "deactivated",
            "expired",
        ];
        if KEY_OR_ACCOUNT_MARKERS.iter().any(|m| lower.contains(m))
            || lower.contains("unauthorized")
        {
            return AdapterFailureKind::RetryKeyAndTarget;
        }
    }
    AdapterFailureKind::FallbackNextTarget
}

pub(crate) struct TaskExecutionSuccess {
    pub adapter_res: AdapterResult,
    pub request_id: String,
    pub provider_label: String,
    pub model: String,
    pub key_label: Option<String>,
    pub fallbacks: u32,
    pub decision_calls: Option<u32>,
}

/// Core Unified Task Gateway service
pub struct TaskGateway {
    gateway_id: String,
    config: TaskGatewayConfig,
    llm_config: LlmConfig,
    llm: Option<std::sync::Arc<LlmRouter>>,
    live_logs: std::sync::Arc<LiveLogHub>,
    capture: std::sync::Arc<crate::capture::CaptureService>,
    oauth: Option<std::sync::Arc<crate::oauth::OAuthManager>>,
    unit_costs: HashMap<(String, usize), f64>,
    combo_aliases: HashMap<String, String>,
    decision_providers: HashMap<String, (Option<String>, DecisionRerankConfig, Option<u64>)>,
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
        Self::new_internal(
            "tasks".to_string(),
            config,
            llm_config,
            None,
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            api_key_selectors,
            storage,
            metrics,
        )
    }

    pub fn new_for_gateway(
        gateway_id: String,
        group: &GatewayGroupConfig,
        config: TaskGatewayConfig,
        llm: std::sync::Arc<LlmRouter>,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: std::sync::Arc<Storage>,
        metrics: std::sync::Arc<GatewayMetrics>,
    ) -> Self {
        let mut unit_costs = HashMap::new();
        let mut combo_aliases = HashMap::new();
        for combo in &group.combos {
            for alias in &combo.aliases {
                combo_aliases.insert(alias.clone(), combo.id.clone());
            }
            for (idx, t) in combo.targets.iter().enumerate() {
                if let Some(cost) = t.unit_cost {
                    unit_costs.insert((combo.id.clone(), idx), cost);
                } else if group.kind == GatewayKind::Tts {
                    let per_million = if t.input_cost_per_million > 0.0 {
                        Some(t.input_cost_per_million)
                    } else {
                        let base_url = group
                            .providers
                            .get(&t.provider)
                            .map(|p| p.base_url.as_str())
                            .unwrap_or("");
                        crate::llm::catalog::lookup_model_pricing(&t.provider, base_url, &t.model)
                            .map(|(in_c, _)| in_c)
                            .filter(|c| *c > 0.0)
                    };
                    if let Some(cpm) = per_million {
                        unit_costs.insert((combo.id.clone(), idx), cpm / 1_000_000.0);
                    }
                }
            }
        }
        let mut decision_providers = HashMap::new();
        for (pname, prov) in &group.providers {
            if prov.format == GatewayProviderFormat::Decision {
                decision_providers.insert(
                    pname.clone(),
                    (
                        prov.decision_gateway.clone(),
                        prov.decision_rerank.clone().unwrap_or_default(),
                        prov.timeout_seconds,
                    ),
                );
            }
        }
        let llm_config = llm.config().clone();
        let live_logs = llm.live_logs().clone();
        let capture = llm.capture().clone();
        let oauth = llm.oauth().cloned();
        let mut gw = Self::new_internal(
            gateway_id,
            config,
            llm_config,
            Some(llm),
            unit_costs,
            combo_aliases,
            decision_providers,
            api_key_selectors,
            storage,
            metrics,
        );
        gw.live_logs = live_logs;
        gw.capture = capture;
        gw.oauth = oauth;
        gw
    }

    pub fn with_live_logs(mut self, hub: std::sync::Arc<LiveLogHub>) -> Self {
        self.live_logs = hub;
        self
    }

    pub fn with_capture(mut self, capture: std::sync::Arc<crate::capture::CaptureService>) -> Self {
        self.capture = capture;
        self
    }

    pub fn with_oauth(mut self, oauth: std::sync::Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn new_internal(
        gateway_id: String,
        config: TaskGatewayConfig,
        llm_config: LlmConfig,
        llm: Option<std::sync::Arc<LlmRouter>>,
        unit_costs: HashMap<(String, usize), f64>,
        combo_aliases: HashMap<String, String>,
        decision_providers: HashMap<String, (Option<String>, DecisionRerankConfig, Option<u64>)>,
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
            gateway_id,
            config,
            llm_config,
            llm,
            live_logs: std::sync::Arc::new(LiveLogHub::new()),
            capture: crate::capture::CaptureService::new(
                crate::config::CaptureConfig::default(),
                storage.clone(),
                metrics.clone(),
            ),
            oauth: None,
            unit_costs,
            combo_aliases,
            decision_providers,
            api_key_selectors,
            storage,
            metrics,
            client,
            rr_counters,
            standalone_key_rr: RwLock::new(HashMap::new()),
            target_states: RwLock::new(HashMap::new()),
        }
    }

    pub fn gateway_id(&self) -> &str {
        &self.gateway_id
    }

    pub fn config(&self) -> &TaskGatewayConfig {
        &self.config
    }

    pub(crate) fn effective_llm<'a>(&'a self, fallback: &'a LlmRouter) -> &'a LlmRouter {
        self.llm.as_deref().unwrap_or(fallback)
    }

    pub(crate) fn no_pipeline_message(&self, fallback: &str) -> String {
        if !self.config.pipelines.iter().any(|p| p.enabled) {
            format!("Gateway '{}' has no combos configured", self.gateway_id)
        } else {
            fallback.to_string()
        }
    }

    pub(crate) fn find_pipeline(&self, task_id: &str) -> Option<&TaskPipelineConfig> {
        let canonical = self
            .combo_aliases
            .get(task_id)
            .map(String::as_str)
            .unwrap_or(task_id);
        self.config
            .pipelines
            .iter()
            .find(|p| p.enabled && p.id == canonical)
    }

    pub(crate) fn find_pipeline_for_shorthand(
        &self,
        task_type: TaskType,
        hint: Option<&str>,
    ) -> Option<&str> {
        if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
            let canonical = self.combo_aliases.get(h).map(String::as_str).unwrap_or(h);
            if let Some(found) = self
                .config
                .pipelines
                .iter()
                .find(|p| p.enabled && p.id == canonical)
            {
                return Some(found.id.as_str());
            }
        }
        self.config
            .pipelines
            .iter()
            .find(|p| p.enabled && p.task_type == task_type)
            .map(|p| p.id.as_str())
    }

    pub(crate) fn unit_cost(&self, pipeline_id: &str, target_idx: usize) -> Option<f64> {
        self.unit_costs
            .get(&(pipeline_id.to_string(), target_idx))
            .copied()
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

    pub(crate) fn record_target_success(&self, task_id: &str, idx: usize, status: u16) {
        if let Ok(mut guard) = self.target_states.write() {
            let entry = guard.entry((task_id.to_string(), idx)).or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_status = Some(status);
            entry.last_error = None;
            entry.total_requests += 1;
        }
    }

    pub(crate) fn record_target_failure(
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

    pub(crate) fn order_targets<'a>(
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
            LlmRoutingStrategy::Priority | LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split => {
                healthy.sort_by_key(|(_, t)| t.priority)
            }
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

    pub(crate) fn resolve_target_base_and_keys(
        &self,
        task_id: &str,
        target_idx: usize,
        target: &TaskTargetConfig,
        llm: &LlmRouter,
    ) -> anyhow::Result<ResolvedTargetConn> {
        if let Some(ref prov_name) = target.provider {
            let active_llm = self.effective_llm(llm);
            let prov = active_llm
                .config()
                .providers
                .get(prov_name)
                .or_else(|| self.llm_config.providers.get(prov_name))
                .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", prov_name))?;
            let keys = if !target.api_keys.is_empty()
                || target.api_key.is_some()
                || target.api_key_pool.is_some()
            {
                self.candidate_keys_for_standalone(
                    &format!("task:{}:{}", task_id, target_idx),
                    target.api_key.as_deref(),
                    &target.api_keys,
                    target.key_strategy.clone(),
                    target.api_key_pool.as_deref(),
                )
            } else {
                active_llm.key_balancer().candidate_keys(
                    prov_name,
                    prov,
                    active_llm.api_key_selectors(),
                )
            };
            let base = target.url.clone().unwrap_or_else(|| prov.base_url.clone());
            let mut hdrs = prov.headers.clone();
            hdrs.extend(target.headers.clone());
            return Ok((
                base,
                hdrs,
                keys,
                target.timeout_seconds.or(prov.timeout_seconds),
            ));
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

    async fn resolve_target_conn_async(
        &self,
        task_id: &str,
        target_idx: usize,
        target: &TaskTargetConfig,
        state: &AppState,
    ) -> anyhow::Result<ResolvedTargetConn> {
        let mut conn =
            self.resolve_target_base_and_keys(task_id, target_idx, target, &state.llm)?;
        let oauth_pool = if let Some(ref p) = target.oauth_pool {
            Some(p.clone())
        } else if target.api_keys.is_empty()
            && target.api_key.is_none()
            && target.api_key_pool.is_none()
        {
            if let Some(ref prov_name) = target.provider {
                let active_llm = self.effective_llm(&state.llm);
                active_llm
                    .config()
                    .providers
                    .get(prov_name)
                    .or_else(|| self.llm_config.providers.get(prov_name))
                    .and_then(|p| p.oauth_pool.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(pool_id) = oauth_pool {
            let oauth_mgr = self
                .oauth
                .as_ref()
                .or_else(|| state.llm.oauth())
                .unwrap_or(&state.oauth);
            let tokens = oauth_mgr.acquire_pool_candidates(&pool_id).await?;
            conn.2 = tokens.iter().map(ResolvedProviderKey::from_oauth).collect();
        }
        Ok(conn)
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
                        quota: QuotaKey::configured(slot, &sec, k.limits),
                        key_index: Some(i),
                        pool: None,
                        label: k
                            .label
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("key#{}", i + 1)),
                        secret: Some(sec),
                        account_id: k.account_id.as_deref().and_then(resolve_env_value),
                        header_name: None,
                        query_param_name: None,
                        oauth_connection_id: None,
                        oauth_header_prefix: None,
                        oauth_extra_headers: HashMap::new(),
                    })
                    .collect();
            }
        }

        if let Some(pool_name) = pool_ref {
            if let Some(sel) = self.api_key_selectors.get(pool_name) {
                let scope = format!("pool:{}", pool_name);
                let mut seen = Vec::new();
                for (index, entry) in sel.ordered_entries() {
                    if let Some(sec) = resolve_env_value(&entry.key) {
                        if !seen.iter().any(|s: &ResolvedProviderKey| {
                            s.secret.as_deref() == Some(sec.as_str())
                        }) {
                            seen.push(ResolvedProviderKey {
                                quota: QuotaKey::configured(&scope, &sec, entry.limits),
                                key_index: Some(index),
                                pool: Some(pool_name.to_string()),
                                label: format!("pool:{}/{}", pool_name, index + 1),
                                secret: Some(sec),
                                account_id: entry.account_id.as_deref().and_then(resolve_env_value),
                                header_name: Some(sel.header_name.clone()),
                                query_param_name: sel.query_param_name.clone(),
                                oauth_connection_id: None,
                                oauth_header_prefix: None,
                                oauth_extra_headers: HashMap::new(),
                            });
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
            quota: None,
            key_index: None,
            pool: None,
            label: if sec.is_some() {
                "default".into()
            } else {
                "keyless".into()
            },
            secret: sec,
            account_id: None,
            header_name: None,
            query_param_name: None,
            oauth_connection_id: None,
            oauth_header_prefix: None,
            oauth_extra_headers: HashMap::new(),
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
        self.execute_task_with_path(task_id, None, headers, state, input, want_raw_binary)
            .await
    }

    pub async fn execute_task_with_path(
        &self,
        task_id: &str,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        state: &AppState,
        input: Value,
        want_raw_binary: bool,
    ) -> Response {
        let client = match self
            .effective_llm(&state.llm)
            .authenticate(headers, &state.master_access_token)
        {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
                self.emit_early_rejection(&early_id, task_id, status, &msg, 0.0);
                return openai_error_response(status, err_type, &msg);
            }
        };

        let Some(pipeline) = self.find_pipeline(task_id) else {
            let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
            let msg = self
                .no_pipeline_message(&format!("Unknown or disabled task pipeline '{}'", task_id));
            self.emit_early_rejection(&early_id, task_id, StatusCode::NOT_FOUND, &msg, 0.0);
            return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &msg);
        };

        match self
            .execute_task_structured_with_context(
                task_id,
                ingress_path,
                Some(headers),
                &client,
                state,
                input,
            )
            .await
        {
            Ok(ok) => {
                let target_stub = TaskTargetConfig {
                    provider: Some(ok.provider_label.clone()),
                    url: None,
                    api_key: None,
                    api_keys: vec![],
                    key_strategy: ApiKeyStrategy::RoundRobin,
                    api_key_pool: None,
                    oauth_pool: None,
                    auth_header: None,
                    auth_prefix: None,
                    adapter: TaskAdapter::Template,
                    model: ok.model,
                    priority: 1,
                    weight: 1,
                    method: None,
                    endpoint_path: None,
                    headers: HashMap::new(),
                    static_params: HashMap::new(),
                    param_value_map: HashMap::new(),
                    request_template: None,
                    response_map: HashMap::new(),
                    output_mode: TaskOutputMode::Auto,
                    timeout_seconds: None,
                    enabled: true,
                };
                self.build_task_response(
                    pipeline,
                    &target_stub,
                    ok.adapter_res,
                    want_raw_binary,
                    &ok.request_id,
                    &ok.provider_label,
                    ok.fallbacks,
                    ok.key_label.as_deref(),
                    ok.decision_calls,
                )
            }
            Err((status, err_type, msg)) => openai_error_response(status, err_type, &msg),
        }
    }

    pub(crate) async fn execute_task_structured(
        &self,
        task_id: &str,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        self.execute_task_structured_with_headers(task_id, None, client, state, input)
            .await
    }

    pub(crate) async fn execute_task_structured_with_headers(
        &self,
        task_id: &str,
        ingress_headers: Option<&HeaderMap>,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        self.execute_task_structured_with_context(
            task_id,
            None,
            ingress_headers,
            client,
            state,
            input,
        )
        .await
    }

    pub(crate) async fn execute_task_structured_with_context(
        &self,
        task_id: &str,
        ingress_path: Option<&str>,
        ingress_headers: Option<&HeaderMap>,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());

        let Some(pipeline) = self.find_pipeline(task_id) else {
            let msg = self
                .no_pipeline_message(&format!("Unknown or disabled task pipeline '{}'", task_id));
            self.emit_early_rejection(
                &request_id,
                task_id,
                StatusCode::NOT_FOUND,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return Err((StatusCode::NOT_FOUND, "invalid_request_error", msg));
        };

        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_gateways.is_empty()
                && !vk
                    .allowed_gateways
                    .iter()
                    .any(|g| g == "*" || g == &self.gateway_id)
            {
                let msg = format!(
                    "Virtual key '{}' is not permitted to access gateway '{}'",
                    vk.name, self.gateway_id
                );
                self.emit_early_rejection(
                    &request_id,
                    &pipeline.id,
                    StatusCode::FORBIDDEN,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return Err((StatusCode::FORBIDDEN, "permission_error", msg));
            }
            if !vk.allowed_models.is_empty()
                && !vk
                    .allowed_models
                    .iter()
                    .any(|m| m == "*" || m == task_id || m == &pipeline.id)
            {
                let msg = format!(
                    "Virtual key '{}' is not permitted for task '{}'",
                    vk.name, task_id
                );
                self.emit_early_rejection(
                    &request_id,
                    &pipeline.id,
                    StatusCode::FORBIDDEN,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return Err((StatusCode::FORBIDDEN, "permission_error", msg));
            }
        }

        let empty_headers = HeaderMap::new();
        let req_headers = ingress_headers.unwrap_or(&empty_headers);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &pipeline.id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            req_headers,
        );
        collector.set_traffic_type(match pipeline.task_type {
            TaskType::TextToAudio => "tts",
            TaskType::AudioToText => "stt",
            TaskType::TextToImage => "image",
            TaskType::ImageToText => "image_to_text",
            TaskType::Embedding => "embedding",
            TaskType::Rerank => "rerank",
            TaskType::JevDecision => "decision",
            TaskType::Custom => "task",
        });
        let input_bytes = if collector.is_active() {
            serde_json::to_vec(&input).unwrap_or_default()
        } else {
            Vec::new()
        };
        if collector.is_active() {
            let fallback_path = format!("/v1/tasks/{}", task_id);
            let path = ingress_path.unwrap_or(&fallback_path);
            collector.record_ingress_request(
                "POST",
                path,
                req_headers,
                &input_bytes,
                "application/json",
            );
        }

        let ordered = self.order_targets(pipeline);
        if ordered.is_empty() {
            return Err((
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                format!(
                    "Task '{}' has no enabled targets with enabled providers",
                    task_id
                ),
            ));
        }

        let cooldown_secs = pipeline
            .cooldown_seconds
            .unwrap_or(self.config.default_cooldown_seconds);
        let max_retries = pipeline
            .max_retries
            .unwrap_or(self.config.default_max_retries) as usize;
        let max_attempts = (1 + max_retries).min(ordered.len());

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: pipeline.id.clone(),
            client: client
                .virtual_key()
                .map(|k| k.name.clone())
                .unwrap_or_else(|| "master".to_string()),
            ingress: format!("{:?}", pipeline.task_type),
        });

        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No task targets succeeded");
        let mut ordinal: u32 = 0;

        for (attempt_idx, (target_idx, target)) in
            ordered.into_iter().take(max_attempts).enumerate()
        {
            if target.adapter == TaskAdapter::DecisionRerank {
                ordinal += 1;
                let attempt_started = Instant::now();
                let provider_label = target
                    .provider
                    .clone()
                    .unwrap_or_else(|| "decision".to_string());
                let (explicit_dec_gw, dec_cfg, prov_timeout) = target
                    .provider
                    .as_deref()
                    .and_then(|p| self.decision_providers.get(p))
                    .cloned()
                    .unwrap_or_else(|| (None, DecisionRerankConfig::default(), None));
                let timeout = Duration::from_secs(
                    target
                        .timeout_seconds
                        .or(prov_timeout)
                        .unwrap_or(self.config.default_timeout_seconds)
                        .max(1),
                );
                if collector.is_active() {
                    let dec_gw = explicit_dec_gw.as_deref().unwrap_or("default");
                    collector.record_attempt_request(
                        ordinal,
                        &provider_label,
                        &target.model,
                        &format!("internal://decision/{dec_gw}"),
                        "{}".to_string(),
                        &input_bytes,
                        "application/json",
                    );
                }
                match decision_rerank::execute_decision_rerank(
                    state,
                    &request_id,
                    &pipeline.id,
                    &target.model,
                    explicit_dec_gw.as_deref(),
                    &dec_cfg,
                    &input,
                    timeout,
                )
                .await
                {
                    Ok(dec_out) => {
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: None,
                            status: Some(200),
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: "success".to_string(),
                            reason: None,
                            decision_calls: Some(dec_out.decision_calls),
                            mode: Some(dec_out.mode.as_str().to_string()),
                        });
                        self.record_target_success(&pipeline.id, target_idx, 200);
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            let raw = serde_json::to_vec(&dec_out.body).unwrap_or_default();
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                Some(200),
                                "{}".to_string(),
                                &raw,
                                "application/json",
                            );
                            collector.record_ingress_response(
                                200,
                                &HeaderMap::new(),
                                &raw,
                                "application/json",
                            );
                            collector.finish(&self.capture, 200, latency_ms, attempt_idx as u32)
                        } else {
                            None
                        };
                        self.record_usage_with_capture(
                            client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            None,
                            attempt_idx as u32,
                            200,
                            dec_out.prompt_tokens,
                            dec_out.completion_tokens,
                            dec_out.total_tokens,
                            dec_out.cost_usd,
                            latency_ms,
                            None,
                            capture_id,
                        );
                        return Ok(TaskExecutionSuccess {
                            adapter_res: AdapterResult::Json(dec_out.body),
                            request_id,
                            provider_label,
                            model: target.model.clone(),
                            key_label: None,
                            fallbacks: attempt_idx as u32,
                            decision_calls: Some(dec_out.decision_calls),
                        });
                    }
                    Err((status_opt, err_msg, failure_kind)) => {
                        last_error = err_msg.clone();
                        last_status = status_opt
                            .and_then(|c| StatusCode::from_u16(c).ok())
                            .unwrap_or(StatusCode::BAD_GATEWAY);
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt.or(Some(last_status.as_u16())),
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: None,
                            status: status_opt,
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: match failure_kind {
                                AdapterFailureKind::ClientInvalid => "client_invalid",
                                _ => "fallback_error",
                            }
                            .to_string(),
                            reason: Some(err_msg),
                            decision_calls: None,
                            mode: Some(dec_cfg.mode.as_str().to_string()),
                        });
                        if matches!(failure_kind, AdapterFailureKind::ClientInvalid) {
                            let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                            let capture_id = if collector.is_active() {
                                let err_body = serde_json::to_vec(&serde_json::json!({
                                    "error": { "message": &last_error, "type": "invalid_request_error" }
                                }))
                                .unwrap_or_default();
                                collector.record_ingress_response(
                                    last_status.as_u16(),
                                    &HeaderMap::new(),
                                    &err_body,
                                    "application/json",
                                );
                                collector.finish(
                                    &self.capture,
                                    last_status.as_u16(),
                                    latency_ms,
                                    attempt_idx as u32,
                                )
                            } else {
                                None
                            };
                            self.record_usage_with_capture(
                                client,
                                &request_id,
                                pipeline,
                                &provider_label,
                                &target.model,
                                None,
                                attempt_idx as u32,
                                last_status.as_u16(),
                                0,
                                0,
                                0,
                                0.0,
                                latency_ms,
                                Some(last_error.clone()),
                                capture_id,
                            );
                            return Err((last_status, "invalid_request_error", last_error));
                        }
                        self.record_target_failure(
                            &pipeline.id,
                            target_idx,
                            status_opt,
                            last_error.clone(),
                            cooldown_secs,
                        );
                        continue;
                    }
                }
            }

            let (base_url, static_headers, keys, timeout_override) = match self
                .resolve_target_conn_async(task_id, target_idx, target, state)
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    last_error = e.to_string();
                    continue;
                }
            };

            let provider_label = target.provider.clone().unwrap_or_else(|| base_url.clone());
            let timeout = Duration::from_secs(
                timeout_override
                    .unwrap_or(self.config.default_timeout_seconds)
                    .max(1),
            );

            let mut target_had_failure = false;

            for key in &keys {
                ordinal += 1;
                let attempt_started = Instant::now();
                let quota_ticket = if let Some(quota) = &key.quota {
                    match self.storage.admit_upstream_key(
                        &quota.id,
                        quota.limits,
                        chrono::Utc::now().timestamp(),
                    ) {
                        Ok(Some(ticket)) => Some(ticket),
                        Ok(None) => {
                            last_status = StatusCode::TOO_MANY_REQUESTS;
                            last_error = "Upstream API key quota exhausted".into();
                            continue;
                        }
                        Err(_) => {
                            last_status = StatusCode::TOO_MANY_REQUESTS;
                            last_error = "Upstream API key quota could not be checked".into();
                            continue;
                        }
                    }
                } else {
                    None
                };

                if collector.is_active() {
                    let req_url = format!(
                        "{}{}",
                        base_url.trim_end_matches('/'),
                        target.endpoint_path.as_deref().unwrap_or("")
                    );
                    let hdr_json = serde_json::to_string(&crate::capture::redact::redact_headers(
                        static_headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                        collector.redact_headers_config(),
                    ))
                    .unwrap_or_else(|_| "{}".to_string());
                    collector.record_attempt_request(
                        ordinal,
                        &provider_label,
                        &target.model,
                        &req_url,
                        hdr_json,
                        &input_bytes,
                        "application/json",
                    );
                }

                let oauth_mgr = self
                    .oauth
                    .as_ref()
                    .or_else(|| state.llm.oauth())
                    .unwrap_or(&state.oauth);
                if let Some(ref cid) = key.oauth_connection_id {
                    oauth_mgr.mark_connection_used(cid);
                }

                let mut active_key = key.clone();
                let mut invoke_res = self
                    .invoke_adapter(
                        target,
                        &base_url,
                        &static_headers,
                        &active_key,
                        &input,
                        timeout,
                    )
                    .await;
                if let Err((Some(401), _, _)) = &invoke_res {
                    if let Some(ref cid) = key.oauth_connection_id {
                        if let Ok(refreshed) = oauth_mgr
                            .force_refresh_connection(
                                cid,
                                Some("runtime_401"),
                                key.secret.as_deref(),
                            )
                            .await
                        {
                            active_key = ResolvedProviderKey::from_oauth(&refreshed);
                            invoke_res = self
                                .invoke_adapter(
                                    target,
                                    &base_url,
                                    &static_headers,
                                    &active_key,
                                    &input,
                                    timeout,
                                )
                                .await;
                        }
                    }
                }
                let key = &active_key;

                match invoke_res {
                    Ok((status_code, adapter_res)) => {
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: mask_key_label(Some(&key.label)),
                            status: Some(status_code),
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: "success".to_string(),
                            reason: None,
                            decision_calls: None,
                            mode: None,
                        });
                        self.record_target_success(&pipeline.id, target_idx, status_code);
                        let active_llm = self.effective_llm(&state.llm);
                        if let Some(ref prov) = target.provider {
                            active_llm.key_balancer().record_key_success(prov, key);
                        }

                        let (prompt_tokens, completion_tokens, total_tokens, audio_seconds) =
                            match &adapter_res {
                                AdapterResult::Json(val) => {
                                    let u = extract_openai_usage(val);
                                    let dur = val
                                        .get("duration_seconds")
                                        .and_then(Value::as_f64)
                                        .unwrap_or(0.0);
                                    (u.prompt_tokens, u.completion_tokens, u.total_tokens, dur)
                                }
                                AdapterResult::Binary { .. } => {
                                    if pipeline.task_type == TaskType::TextToAudio {
                                        let chars = input
                                            .get("text")
                                            .or_else(|| input.get("input"))
                                            .or_else(|| input.get("ssml"))
                                            .and_then(Value::as_str)
                                            .map(|s| s.chars().count() as u64)
                                            .unwrap_or(0);
                                        (chars, 0, chars, 0.0)
                                    } else {
                                        (0, 0, 0, 0.0)
                                    }
                                }
                            };
                        if let Some(ticket) = quota_ticket {
                            let _ = self.storage.settle_upstream_key_with_audio(
                                ticket,
                                total_tokens,
                                audio_seconds,
                                None,
                            );
                        }

                        let cost_usd = compute_task_unit_cost(
                            pipeline.task_type,
                            self.unit_cost(&pipeline.id, target_idx),
                            &input,
                            &adapter_res,
                            None,
                        );
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            match &adapter_res {
                                AdapterResult::Json(val) => {
                                    let raw = serde_json::to_vec(val).unwrap_or_default();
                                    collector.record_attempt_response(
                                        ordinal,
                                        &provider_label,
                                        &target.model,
                                        Some(status_code),
                                        "{}".to_string(),
                                        &raw,
                                        "application/json",
                                    );
                                    collector.record_ingress_response(
                                        status_code,
                                        &HeaderMap::new(),
                                        &raw,
                                        "application/json",
                                    );
                                }
                                AdapterResult::Binary {
                                    bytes,
                                    content_type,
                                    ..
                                } => {
                                    collector.record_attempt_response(
                                        ordinal,
                                        &provider_label,
                                        &target.model,
                                        Some(status_code),
                                        "{}".to_string(),
                                        bytes,
                                        content_type.as_str(),
                                    );
                                    collector.record_ingress_response(
                                        status_code,
                                        &HeaderMap::new(),
                                        bytes,
                                        content_type.as_str(),
                                    );
                                }
                            }
                            collector.finish(
                                &self.capture,
                                status_code,
                                latency_ms,
                                attempt_idx as u32,
                            )
                        } else {
                            None
                        };
                        self.record_usage_with_capture(
                            client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            Some(key.label.clone()),
                            attempt_idx as u32,
                            status_code,
                            prompt_tokens,
                            completion_tokens,
                            total_tokens,
                            cost_usd,
                            latency_ms,
                            None,
                            capture_id,
                        );

                        return Ok(TaskExecutionSuccess {
                            adapter_res,
                            request_id,
                            provider_label,
                            model: target.model.clone(),
                            key_label: key.key_index.map(|_| key.label.clone()),
                            fallbacks: attempt_idx as u32,
                            decision_calls: None,
                        });
                    }
                    Err((status_opt, err_msg, failure_kind)) => {
                        last_error = err_msg.clone();
                        last_status = status_opt
                            .and_then(|c| StatusCode::from_u16(c).ok())
                            .unwrap_or(StatusCode::BAD_GATEWAY);
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt.or(Some(last_status.as_u16())),
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt,
                                "{}".to_string(),
                                err_msg.as_bytes(),
                                "text/plain",
                            );
                        }
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: mask_key_label(Some(&key.label)),
                            status: status_opt,
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: match failure_kind {
                                AdapterFailureKind::RetryKeyAndTarget => "retry_error",
                                AdapterFailureKind::FallbackNextTarget => "fallback_error",
                                AdapterFailureKind::ClientInvalid => "client_invalid",
                            }
                            .to_string(),
                            reason: Some(err_msg.clone()),
                            decision_calls: None,
                            mode: None,
                        });

                        match failure_kind {
                            AdapterFailureKind::RetryKeyAndTarget => {
                                warn!(
                                    "Task '{}' target[{}] ({}:{}) key={} failed: {}",
                                    task_id,
                                    target_idx,
                                    provider_label,
                                    target.model,
                                    key.label,
                                    err_msg
                                );
                                let active_llm = self.effective_llm(&state.llm);
                                if let Some(ref prov) = target.provider {
                                    active_llm.key_balancer().record_key_failure(
                                        prov,
                                        key,
                                        status_opt,
                                        err_msg.clone(),
                                        cooldown_secs,
                                    );
                                }
                                target_had_failure = true;
                                continue;
                            }
                            AdapterFailureKind::FallbackNextTarget => {
                                warn!(
                                    "Task '{}' target[{}] ({}:{}) failed ({}), falling back to next target: {}",
                                    task_id,
                                    target_idx,
                                    provider_label,
                                    target.model,
                                    last_status.as_u16(),
                                    err_msg
                                );
                                target_had_failure = true;
                                break;
                            }
                            AdapterFailureKind::ClientInvalid => {
                                let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                                let capture_id = if collector.is_active() {
                                    let err_json = serde_json::to_vec(&json!({
                                        "error": {
                                            "type": "invalid_request_error",
                                            "message": &last_error
                                        }
                                    }))
                                    .unwrap_or_default();
                                    collector.record_ingress_response(
                                        last_status.as_u16(),
                                        &HeaderMap::new(),
                                        &err_json,
                                        "application/json",
                                    );
                                    collector.finish(
                                        &self.capture,
                                        last_status.as_u16(),
                                        latency_ms,
                                        attempt_idx as u32,
                                    )
                                } else {
                                    None
                                };
                                self.record_usage_with_capture(
                                    client,
                                    &request_id,
                                    pipeline,
                                    &provider_label,
                                    &target.model,
                                    Some(key.label.clone()),
                                    attempt_idx as u32,
                                    last_status.as_u16(),
                                    0,
                                    0,
                                    0,
                                    0.0,
                                    latency_ms,
                                    Some(last_error.clone()),
                                    capture_id,
                                );
                                return Err((last_status, "invalid_request_error", last_error));
                            }
                        }
                    }
                }
            }

            if target_had_failure {
                self.record_target_failure(
                    &pipeline.id,
                    target_idx,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    cooldown_secs,
                );
            }
        }

        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        let capture_id = if collector.is_active() {
            let err_json = serde_json::to_vec(&json!({
                "error": {
                    "type": "upstream_error",
                    "message": &last_error
                }
            }))
            .unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                &HeaderMap::new(),
                &err_json,
                "application/json",
            );
            collector.finish(
                &self.capture,
                last_status.as_u16(),
                latency_ms,
                max_attempts.saturating_sub(1) as u32,
            )
        } else {
            None
        };
        self.record_usage_with_capture(
            client,
            &request_id,
            pipeline,
            "none",
            "",
            None,
            max_attempts.saturating_sub(1) as u32,
            last_status.as_u16(),
            0,
            0,
            0,
            0.0,
            latency_ms,
            Some(last_error.clone()),
            capture_id,
        );
        Err((last_status, "upstream_error", last_error))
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
        decision_calls: Option<u32>,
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
                        r.headers_mut().insert(axum::http::header::CONTENT_TYPE, ct);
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
        if let Some(calls) = decision_calls {
            if let Ok(v) = HeaderValue::from_str(&calls.to_string()) {
                hdrs.insert(HeaderName::from_static("x-open-gateway-decision-calls"), v);
            }
        }
        resp
    }

    fn emit_early_rejection(
        &self,
        request_id: &str,
        combo: &str,
        status: StatusCode,
        reason: &str,
        latency_ms: f64,
    ) {
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: request_id.to_string(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: combo.to_string(),
            provider: String::new(),
            model: String::new(),
            status: status.as_u16(),
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            saved_cost_usd: None,
            latency_ms,
            error: Some(reason.to_string()),
            captured: false,
            capture_id: None,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_usage(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        pipeline: &TaskPipelineConfig,
        provider: &str,
        model: &str,
        upstream_key_label: Option<String>,
        fallback_count: u32,
        status_code: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        latency_ms: f64,
        error_message: Option<String>,
    ) {
        self.record_usage_with_capture(
            client,
            request_id,
            pipeline,
            provider,
            model,
            upstream_key_label,
            fallback_count,
            status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            latency_ms,
            error_message,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_usage_with_capture(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        pipeline: &TaskPipelineConfig,
        provider: &str,
        model: &str,
        upstream_key_label: Option<String>,
        fallback_count: u32,
        status_code: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        latency_ms: f64,
        error_message: Option<String>,
        capture_id: Option<String>,
    ) {
        let model_label = if self.llm.is_some() {
            pipeline.id.clone()
        } else {
            format!("task:{}", pipeline.id)
        };
        let ingress = format!(
            "task_{}",
            serde_json::to_string(&pipeline.task_type)
                .unwrap_or_else(|_| "\"custom\"".into())
                .trim_matches('"')
        );
        self.metrics.record_llm_usage(
            &model_label,
            provider,
            status_code,
            prompt_tokens,
            completion_tokens,
            fallback_count > 0,
        );
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: request_id.to_string(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: model_label.clone(),
            provider: provider.to_string(),
            model: model.to_string(),
            status: status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            saved_cost_usd: None,
            latency_ms,
            error: error_message.clone(),
            captured: capture_id.is_some(),
            capture_id,
        });
        if let Some(vk) = client.virtual_key() {
            if cost_usd > 0.0 {
                let _ = self.storage.record_virtual_key_spend(&vk.id, cost_usd);
            }
        }
        let _ = self.storage.insert_usage_log(&NewUsageLog {
            request_id: request_id.to_string(),
            gateway: self.gateway_id.clone(),
            virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
            virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
            ingress_format: ingress,
            requested_model: model_label,
            resolved_provider: provider.to_string(),
            resolved_model: model.to_string(),
            upstream_key_label,
            fallback_count,
            stream: false,
            status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            grounded: false,
            prompt_cache: None,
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
    ) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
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
            let prefix = target
                .auth_prefix
                .as_deref()
                .or(key.oauth_header_prefix.as_deref())
                .unwrap_or(def_prefix);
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
            for (k, v) in &key.oauth_extra_headers {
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
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for TTS task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice = resolve_mapped_param("voice", input, target, Some("alloy")).unwrap();
                let format = resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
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
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Bearer ",
                ))
                .json(&payload);
                read_binary_response(req, &format, &format!("audio/{}", format)).await
            }

            TaskAdapter::ElevenlabsTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for ElevenLabs TTS".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice_id =
                    resolve_mapped_param("voice", input, target, Some("21m00Tcm4TlvDq8ikWAM"))
                        .unwrap();
                let format = resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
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
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for Gemini TTS".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice = resolve_mapped_param("voice", input, target, Some("Kore")).unwrap();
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
                        .map_err(|e| {
                            (
                                Some(502),
                                format!("Invalid base64 from Gemini TTS: {}", e),
                                AdapterFailureKind::RetryKeyAndTarget,
                            )
                        })?;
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

            TaskAdapter::EdgeTts => {
                edge_tts::synthesize_edge_tts(target, base_url, static_headers, input, timeout)
                    .await
            }

            TaskAdapter::GoogleTts => {
                google_tts::synthesize_google_tts(
                    &self.client,
                    target,
                    base_url,
                    static_headers,
                    key,
                    input,
                    timeout,
                )
                .await
            }

            TaskAdapter::OpenaiStt | TaskAdapter::GroqStt => {
                let is_groq = matches!(target.adapter, TaskAdapter::GroqStt);
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for STT task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        (
                            Some(400),
                            format!("Invalid audio_base64: {}", e),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let model = if target.model.trim().is_empty() {
                    if is_groq {
                        "whisper-large-v3-turbo".to_string()
                    } else {
                        "whisper-1".to_string()
                    }
                } else {
                    target.model.clone()
                };
                let mut fields = vec![("model", model)];
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    fields.push(("language", lang));
                }
                if let Some(p) = input.get("prompt").and_then(Value::as_str) {
                    fields.push(("prompt", p.to_string()));
                }
                let default_resp_fmt = if is_groq { Some("verbose_json") } else { None };
                if let Some(rf) =
                    resolve_mapped_param("response_format", input, target, default_resp_fmt)
                {
                    fields.push(("response_format", rf));
                }
                if let Some(temp) = resolve_mapped_param("temperature", input, target, None) {
                    fields.push(("temperature", temp));
                }
                let boundary = format!("ogstt{}", uuid::Uuid::new_v4().simple());
                let body = build_multipart_audio(
                    &boundary,
                    &raw_audio,
                    &format!("audio.{}", fmt),
                    &format!("audio/{}", fmt),
                    &fields,
                );
                let effective_base = if is_groq && base.is_empty() {
                    "https://api.groq.com/openai/v1"
                } else {
                    base
                };
                let url = append_query_key(format!("{}/audio/transcriptions", effective_base));
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Bearer ",
                ))
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={}", boundary),
                )
                .body(body);
                let (sc, json_resp) = send_json_upstream(req).await?;
                let duration = json_resp
                    .get("duration")
                    .cloned()
                    .filter(|v| !v.is_null())
                    .or_else(|| {
                        json_resp
                            .get("segments")
                            .and_then(Value::as_array)
                            .and_then(|segs| {
                                segs.iter()
                                    .filter_map(|s| s.get("end").and_then(Value::as_f64))
                                    .reduce(f64::max)
                            })
                            .map(|d| json!(d))
                    })
                    .unwrap_or(Value::Null);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": json_resp.get("text").and_then(Value::as_str).unwrap_or(""),
                        "language": json_resp.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": duration,
                    })),
                ))
            }

            TaskAdapter::DeepgramStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Deepgram STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        (
                            Some(400),
                            format!("Invalid audio_base64: {}", e),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let mut url = format!("{}/listen?model={}", base, target.model);
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    url.push_str(&format!("&language={}", lang));
                }
                url = append_query_key(url);
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Token ",
                ))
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
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Gemini STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let model = if target.model.trim().is_empty() {
                    "gemini-2.5-flash"
                } else {
                    target.model.trim()
                };
                let mut instruction =
                    String::from("Transcribe this audio accurately. Output only the transcript.");
                if let Some(lang) = resolve_mapped_param("language", input, target, None)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    instruction.push_str(&format!(" Language: {}.", lang));
                }
                if let Some(ctx) = input
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    instruction.push_str(&format!(" Context: {}", ctx));
                }
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:generateContent", base, model)
                } else {
                    format!("{}/v1beta/models/{}:generateContent", base, model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "contents": [{
                        "role": "user",
                        "parts": [
                            { "text": instruction },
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

            TaskAdapter::GcloudStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Google Cloud STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav"))
                    .unwrap()
                    .to_ascii_lowercase();
                let lang = normalize_gcloud_language(
                    resolve_mapped_param("language", input, target, None).as_deref(),
                );
                let model = target.model.trim();
                let project_id = resolve_mapped_param("project_id", input, target, None)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let api_version = resolve_mapped_param("api_version", input, target, None)
                    .map(|s| s.trim().to_ascii_lowercase());
                let is_v2 = api_version.as_deref() == Some("v2")
                    || model.starts_with("chirp")
                    || base.contains("/v2/")
                    || project_id.is_some();

                let effective_base = if base.is_empty() {
                    "https://speech.googleapis.com"
                } else {
                    base
                };

                let (url, payload) = if is_v2 {
                    let location = resolve_mapped_param("location", input, target, Some("global"))
                        .unwrap()
                        .trim()
                        .to_string();
                    let recognizer = resolve_mapped_param("recognizer", input, target, Some("_"))
                        .unwrap()
                        .trim()
                        .to_string();
                    let full_url = if effective_base.ends_with(":recognize") {
                        effective_base.to_string()
                    } else {
                        let proj = project_id.ok_or_else(|| {
                            (
                                Some(400),
                                "Google Cloud STT v2 requires 'project_id' in static_params or input"
                                    .into(),
                                AdapterFailureKind::ClientInvalid,
                            )
                        })?;
                        let host_base = if location != "global"
                            && effective_base == "https://speech.googleapis.com"
                        {
                            format!("https://{}-speech.googleapis.com", location)
                        } else {
                            effective_base.to_string()
                        };
                        format!(
                            "{}/v2/projects/{}/locations/{}/recognizers/{}:recognize",
                            host_base, proj, location, recognizer
                        )
                    };
                    let v2_model = if model.is_empty() { "chirp_3" } else { model };
                    let mut cfg = json!({
                        "autoDecodingConfig": {},
                        "languageCodes": [lang],
                        "model": v2_model,
                    });
                    if target
                        .static_params
                        .get("enable_automatic_punctuation")
                        .and_then(Value::as_bool)
                        != Some(false)
                    {
                        cfg["features"] = json!({ "enableAutomaticPunctuation": true });
                    }
                    (
                        append_query_key(full_url),
                        json!({
                            "config": cfg,
                            "content": b64,
                        }),
                    )
                } else {
                    let full_url = if effective_base.ends_with(":recognize") {
                        effective_base.to_string()
                    } else if effective_base.ends_with("/v1") {
                        format!("{}/speech:recognize", effective_base)
                    } else {
                        format!("{}/v1/speech:recognize", effective_base)
                    };
                    let mut cfg = Map::new();
                    cfg.insert("languageCode".into(), json!(lang));
                    cfg.insert("enableAutomaticPunctuation".into(), json!(true));
                    if !model.is_empty() {
                        cfg.insert("model".into(), json!(model));
                    }
                    match fmt.as_str() {
                        "mp3" => {
                            cfg.insert("encoding".into(), json!("MP3"));
                        }
                        "ogg" | "opus" => {
                            cfg.insert("encoding".into(), json!("OGG_OPUS"));
                        }
                        "webm" => {
                            cfg.insert("encoding".into(), json!("WEBM_OPUS"));
                        }
                        // wav / flac carry headers that Cloud STT v1 reads automatically
                        _ => {}
                    }
                    if let Some(sr) = input
                        .get("sample_rate_hertz")
                        .or_else(|| target.static_params.get("sample_rate_hertz"))
                        .and_then(Value::as_u64)
                    {
                        cfg.insert("sampleRateHertz".into(), json!(sr));
                    }
                    if let Some(prompt) = input
                        .get("prompt")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        cfg.insert("speechContexts".into(), json!([{ "phrases": [prompt] }]));
                    }
                    (
                        append_query_key(full_url),
                        json!({
                            "config": Value::Object(cfg),
                            "audio": { "content": b64 },
                        }),
                    )
                };

                let use_bearer = key.oauth_connection_id.is_some()
                    || key.secret.as_deref().is_some_and(|s| {
                        s.starts_with("ya29.")
                            || (s.len() >= 7 && s[..7].eq_ignore_ascii_case("bearer "))
                    });
                let req = self.client.post(&url);
                let req = if use_bearer {
                    default_auth(req, "Authorization", "Bearer ")
                } else {
                    default_auth(req, "x-goog-api-key", "")
                };
                let (sc, json_resp) = send_json_upstream(apply_headers(req).json(&payload)).await?;

                let transcript = json_resp
                    .get("results")
                    .and_then(Value::as_array)
                    .map(|results| {
                        results
                            .iter()
                            .filter_map(|r| {
                                r.pointer("/alternatives/0/transcript")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let resp_lang = json_resp
                    .pointer("/results/0/languageCode")
                    .and_then(Value::as_str)
                    .map(|s| json!(s))
                    .unwrap_or_else(|| json!(lang));
                let duration =
                    parse_gcloud_duration_secs(json_resp.pointer("/metadata/totalBilledTime"))
                        .or_else(|| {
                            json_resp
                                .get("results")
                                .and_then(Value::as_array)
                                .and_then(|results| {
                                    results
                                        .iter()
                                        .filter_map(|r| {
                                            parse_gcloud_duration_secs(
                                                r.get("resultEndTime")
                                                    .or_else(|| r.get("resultEndOffset")),
                                            )
                                        })
                                        .reduce(f64::max)
                                })
                        })
                        .map(|d| json!(d))
                        .unwrap_or(Value::Null);

                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": transcript,
                        "language": resp_lang,
                        "duration_seconds": duration
                    })),
                ))
            }

            TaskAdapter::GeminiLiveTranscribeStt => Err((
                Some(400),
                "Gemini Live Transcribe requires WebSocket streaming: use GET /audio/stream on the STT gateway or GET /v1/tasks/<task_id>/stream"
                    .into(),
                AdapterFailureKind::ClientInvalid,
            )),

            TaskAdapter::GeminiLiveStt | TaskAdapter::DeepgramLiveStt => Err((
                Some(400),
                "Adapter requires WebSocket streaming endpoint: GET /v1/tasks/<task_id>/stream"
                    .into(),
                AdapterFailureKind::ClientInvalid,
            )),

            TaskAdapter::OpenaiImage => {
                let prompt = input
                    .get("prompt")
                    .or_else(|| input.get("text"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'prompt' for image task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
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
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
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
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'prompt' for Gemini image task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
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
                let estimated = count_embedding_input_tokens(input);
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(format!("{}/embeddings", base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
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
                let mut u = extract_openai_usage(&json_resp);
                if u.prompt_tokens == 0 && u.total_tokens == 0 && estimated > 0 {
                    u.prompt_tokens = estimated;
                    u.total_tokens = estimated;
                }
                let usage_val = if u.prompt_tokens > 0 || u.total_tokens > 0 {
                    json!({
                        "prompt_tokens": u.prompt_tokens,
                        "total_tokens": u.total_tokens
                    })
                } else {
                    json_resp.get("usage").cloned().unwrap_or(Value::Null)
                };
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "embeddings": vectors,
                        "dimensions": dims,
                        "usage": usage_val
                    })),
                ))
            }

            TaskAdapter::GeminiEmbedding => {
                let estimated = count_embedding_input_tokens(input);
                let (payload, is_batch) = openai_embedding_to_gemini_payload(input, &target.model)
                    .map_err(|e| (Some(400), e.to_string(), AdapterFailureKind::ClientInvalid))?;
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
                let (oa_norm, usage) =
                    gemini_embedding_to_openai(&json_resp, &target.model, None, estimated);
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
                        "dimensions": dims,
                        "usage": {
                            "prompt_tokens": usage.prompt_tokens,
                            "total_tokens": usage.total_tokens
                        }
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
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
                    .json(&payload),
                )
                .await?;
                let results = json_resp
                    .get("results")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                Ok((sc, AdapterResult::Json(json!({ "results": results }))))
            }

            TaskAdapter::DecisionRerank => Err((
                Some(500),
                "DecisionRerank adapter is dispatched inside execute_task_structured_with_context"
                    .to_string(),
                AdapterFailureKind::FallbackNextTarget,
            )),

            TaskAdapter::JevSystemone => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(crate::llm::jev::build_jev_upstream_url(base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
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

                let mut req = apply_headers(default_auth(
                    self.client.request(method, &url),
                    "Authorization",
                    "Bearer ",
                ));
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
                    .map_err(|e| (None, e.to_string(), AdapterFailureKind::RetryKeyAndTarget))?;
                let sc = resp.status().as_u16();
                if !resp.status().is_success() {
                    let err_txt = resp.text().await.unwrap_or_default();
                    return Err((
                        Some(sc),
                        format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
                        classify_upstream_http_error(sc, &err_txt),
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
                        .map_err(|e| {
                            (
                                Some(sc),
                                e.to_string(),
                                AdapterFailureKind::RetryKeyAndTarget,
                            )
                        })?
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

                let parsed: Value = resp.json().await.map_err(|e| {
                    (
                        Some(sc),
                        format!("Invalid JSON response: {}", e),
                        AdapterFailureKind::RetryKeyAndTarget,
                    )
                })?;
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
) -> Result<(u16, Value), (Option<u16>, String, AdapterFailureKind)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), AdapterFailureKind::RetryKeyAndTarget))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            classify_upstream_http_error(sc, &err_txt),
        ));
    }
    let parsed: Value = resp.json().await.map_err(|e| {
        (
            Some(sc),
            format!("Upstream returned invalid JSON: {}", e),
            AdapterFailureKind::RetryKeyAndTarget,
        )
    })?;
    Ok((sc, parsed))
}

async fn read_binary_response(
    req: reqwest::RequestBuilder,
    default_fmt: &str,
    default_ct: &str,
) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), AdapterFailureKind::RetryKeyAndTarget))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            classify_upstream_http_error(sc, &err_txt),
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
        .map_err(|e| {
            (
                Some(sc),
                format!("Failed reading binary upstream body: {}", e),
                AdapterFailureKind::RetryKeyAndTarget,
            )
        })?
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

fn normalize_gcloud_language(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return "en-US".to_string();
    }
    let lowered = trimmed.to_ascii_lowercase();
    match lowered.as_str() {
        "vi" | "vietnamese" => "vi-VN".to_string(),
        "en" | "english" => "en-US".to_string(),
        "ja" | "japanese" => "ja-JP".to_string(),
        "ko" | "korean" => "ko-KR".to_string(),
        "zh" | "chinese" => "zh-CN".to_string(),
        "fr" | "french" => "fr-FR".to_string(),
        "de" | "german" => "de-DE".to_string(),
        "es" | "spanish" => "es-ES".to_string(),
        "th" | "thai" => "th-TH".to_string(),
        "id" | "indonesian" => "id-ID".to_string(),
        _ if trimmed.contains('-') || trimmed.contains('_') => trimmed.replace('_', "-"),
        _ => trimmed.to_string(),
    }
}

fn parse_gcloud_duration_secs(val: Option<&Value>) -> Option<f64> {
    let raw = val?.as_str()?.trim();
    raw.strip_suffix('s')?.parse::<f64>().ok()
}

fn truncate_err(s: &str) -> String {
    let t = s.trim();
    if t.len() <= 400 {
        t.to_string()
    } else {
        format!("{}…", &t[..400])
    }
}

/// Mount unified Task Gateway endpoints + legacy shorthands when `config.gateways` is empty
pub fn add_task_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.tasks.enabled {
        return app;
    }
    let base = config.tasks.base_path();
    info!("  Task Gateway endpoints at {}/*", base);

    let mut router = app
        .route(&base, get(list_tasks_handler))
        .route(&format!("{}/:task_id", base), post(run_task_handler))
        .route(
            &format!("{}/:task_id/stream", base),
            get(realtime::task_stream_handler),
        );

    if config.gateways.is_empty() {
        let llm_prefix = config.llm.base_path();
        router = router
            .route(
                &format!("{}/audio/speech", llm_prefix),
                post(openai_speech_shorthand),
            )
            .route(
                &format!("{}/audio/transcriptions", llm_prefix),
                post(openai_transcription_shorthand),
            )
            .route(
                &format!("{}/audio/stream", llm_prefix),
                get(realtime::audio_stream_shorthand),
            )
            .route(
                &format!("{}/images/generations", llm_prefix),
                post(openai_images_shorthand),
            )
            .route(&format!("{}/rerank", llm_prefix), post(rerank_shorthand));
    }

    router
}

/// Whether an incoming path targets the Task Gateway endpoints
pub fn is_task_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.tasks.enabled {
        return false;
    }
    let base = config.tasks.base_path();
    if path == base || path.starts_with(&format!("{}/", base)) {
        return true;
    }
    if config.gateways.is_empty() {
        let llm_prefix = config.llm.base_path();
        return path == format!("{}/audio/speech", llm_prefix)
            || path == format!("{}/audio/transcriptions", llm_prefix)
            || path == format!("{}/audio/stream", llm_prefix)
            || path == format!("{}/images/generations", llm_prefix)
            || path == format!("{}/rerank", llm_prefix);
    }
    false
}

#[derive(Deserialize)]
struct TaskQuery {
    raw: Option<bool>,
}

async fn list_tasks_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err((status, err_type, msg)) =
        state.llm.authenticate(&headers, &state.master_access_token)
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
    uri: axum::http::Uri,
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
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    state
        .tasks
        .execute_task_with_path(&task_id, Some(path), &headers, &state, parsed, want_raw)
        .await
}

pub(crate) fn compute_task_unit_cost(
    task_type: TaskType,
    unit_cost: Option<f64>,
    input: &Value,
    adapter_res: &AdapterResult,
    override_audio_secs: Option<f64>,
) -> f64 {
    let Some(uc) = unit_cost.filter(|c| *c > 0.0) else {
        return 0.0;
    };
    let units = match task_type {
        TaskType::AudioToText => {
            if let Some(secs) = override_audio_secs {
                secs
            } else if let AdapterResult::Json(val) = adapter_res {
                val.get("duration_seconds")
                    .and_then(Value::as_f64)
                    .or_else(|| val.get("duration").and_then(Value::as_f64))
                    .unwrap_or(0.0)
            } else {
                0.0
            }
        }
        TaskType::TextToAudio => input
            .get("text")
            .or_else(|| input.get("input"))
            .or_else(|| input.get("ssml"))
            .and_then(Value::as_str)
            .map(|s| s.chars().count() as f64)
            .unwrap_or(0.0),
        TaskType::TextToImage => {
            if let AdapterResult::Json(val) = adapter_res {
                val.get("data")
                    .or_else(|| val.get("images"))
                    .and_then(Value::as_array)
                    .map(|arr| arr.len() as f64)
                    .unwrap_or_else(|| input.get("n").and_then(Value::as_u64).unwrap_or(1) as f64)
            } else {
                input.get("n").and_then(Value::as_u64).unwrap_or(1) as f64
            }
        }
        TaskType::Rerank => input
            .get("documents")
            .and_then(Value::as_array)
            .map(|arr| arr.len() as f64)
            .unwrap_or(1.0),
        TaskType::Embedding | TaskType::JevDecision | TaskType::ImageToText | TaskType::Custom => {
            1.0
        }
    };
    units.max(0.0) * uc
}

pub(crate) async fn execute_speech_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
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
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::TextToAudio, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled text_to_audio task pipeline configured"),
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
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, canonical, true)
        .await
}

async fn openai_speech_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_speech_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}

pub(crate) async fn execute_transcription_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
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
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::AudioToText, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled audio_to_text task pipeline configured"),
        );
    };

    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, canonical, false)
        .await
}

async fn openai_transcription_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_transcription_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body)
        .await
}

pub(crate) async fn execute_images_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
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
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::TextToImage, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled text_to_image task pipeline configured"),
        );
    };
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, parsed, false)
        .await
}

async fn openai_images_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_images_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}

pub(crate) async fn execute_rerank_shorthand_with_path(
    tasks: &TaskGateway,
    state: &AppState,
    ingress_path: Option<&str>,
    headers: &HeaderMap,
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
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::Rerank, model_hint)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &tasks.no_pipeline_message("No enabled rerank task pipeline configured"),
        );
    };
    tasks
        .execute_task_with_path(&task_id, ingress_path, headers, state, parsed, false)
        .await
}

async fn rerank_shorthand(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    execute_rerank_shorthand_with_path(&state.tasks, &state, Some(path), &headers, body).await
}
