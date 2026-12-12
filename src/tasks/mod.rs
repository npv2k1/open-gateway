//! Task-based Unified AI Gateway Engine
//!
//! Lets clients call one stable, canonical task schema (`POST /v1/tasks/:task_id`
//! plus OpenAI-compatible shorthands `/v1/audio/speech`, `/v1/audio/transcriptions`,
//! `/v1/images/generations`, `/v1/rerank`) while the gateway maps parameters,
//! rotates keys, fails over between heterogeneous providers, and normalizes responses.

pub mod decision_rerank;
pub mod edge_tts;
mod gateway;
pub mod google_tts;
mod handlers;
mod helpers;
mod presets;
pub mod realtime;
pub mod template;
pub use handlers::*;
use helpers::*;
pub use presets::*;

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
