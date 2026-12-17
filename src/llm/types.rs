//! Shared types and response helpers for the LLM Router module

use crate::config::PromptCachePricing;
use crate::storage::VirtualKeyRecord;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Incoming API wire format used by the client
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressFormat {
    OpenAi,
    Responses,
    Anthropic,
    Gemini,
    GeminiDecision,
}

impl IngressFormat {
    pub(super) fn wire(self) -> Self {
        if self == Self::Responses {
            Self::OpenAi
        } else {
            self
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            IngressFormat::OpenAi => "openai",
            IngressFormat::Responses => "responses",
            IngressFormat::Anthropic => "anthropic",
            IngressFormat::Gemini => "gemini",
            IngressFormat::GeminiDecision => "gemini_decision",
        }
    }
}

/// Mutually exclusive categories of provider-reported input tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCacheUsage {
    pub uncached_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    /// Portion of writes billed at the provider's longer TTL, when reported.
    pub cache_write_long_input_tokens: Option<u64>,
}

impl PromptCacheUsage {
    pub(super) fn from_total(
        total: u64,
        read: u64,
        write: u64,
        long_write: Option<u64>,
    ) -> Option<Self> {
        Some(Self {
            uncached_input_tokens: total.checked_sub(read)?.checked_sub(write)?,
            cache_read_input_tokens: read,
            cache_write_input_tokens: write,
            cache_write_long_input_tokens: long_write.filter(|&tokens| tokens <= write),
        })
    }
}

/// Cache telemetry stored alongside legacy usage and customer charges.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PromptCacheAccounting {
    #[serde(flatten)]
    pub usage: PromptCacheUsage,
    pub upstream_cost_estimate_usd: Option<f64>,
    pub cache_savings_estimate_usd: Option<f64>,
}

/// Token usage extracted from a completion or embedding response
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct UsageInfo {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub prompt_cache: Option<PromptCacheUsage>,
    /// Provider-reported billable output, including reasoning when itemized.
    #[serde(default)]
    pub upstream_output_tokens: Option<u64>,
}

impl UsageInfo {
    pub fn cache_accounting(
        self,
        pricing: Option<PromptCachePricing>,
    ) -> Option<PromptCacheAccounting> {
        let usage = self.prompt_cache?;
        let cost = pricing.and_then(|pricing| {
            let write_cost = match (
                usage.cache_write_input_tokens,
                usage.cache_write_long_input_tokens,
            ) {
                (0, _) => 0.0,
                (writes, Some(long)) => {
                    let short = writes - long;
                    let short_cost = if short > 0 {
                        short as f64 * pricing.cache_write_per_million?
                    } else {
                        0.0
                    };
                    let long_cost = if long > 0 {
                        long as f64 * pricing.cache_write_long_per_million?
                    } else {
                        0.0
                    };
                    short_cost + long_cost
                }
                (writes, None) if pricing.cache_write_long_per_million.is_none() => {
                    writes as f64 * pricing.cache_write_per_million?
                }
                _ => return None,
            };
            let ordinary = usage.uncached_input_tokens as f64 * pricing.input_per_million;
            let read = usage.cache_read_input_tokens as f64 * pricing.cache_read_per_million;
            let output = self.upstream_output_tokens? as f64 * pricing.output_per_million;
            let without_cache = (usage.cache_read_input_tokens as f64
                + usage.cache_write_input_tokens as f64)
                * pricing.input_per_million;
            let estimate = (ordinary + read + write_cost + output) / 1_000_000.0;
            let savings = (without_cache - read - write_cost) / 1_000_000.0;
            (estimate.is_finite() && savings.is_finite()).then_some((estimate, savings))
        });
        Some(PromptCacheAccounting {
            usage,
            upstream_cost_estimate_usd: cost.map(|(estimate, _)| estimate),
            cache_savings_estimate_usd: cost.map(|(_, savings)| savings),
        })
    }

    pub fn normalize(mut self) -> Self {
        if self.total_tokens == 0 && (self.prompt_tokens > 0 || self.completion_tokens > 0) {
            self.total_tokens = self.prompt_tokens + self.completion_tokens;
        }
        self
    }
}

/// Thread-safe sliding-window rate limiter map (virtual_key_id -> deque of (timestamp, tokens))
pub type RateLimiterMap = std::sync::Arc<
    std::sync::Mutex<
        std::collections::HashMap<String, std::collections::VecDeque<(std::time::Instant, u64)>>,
    >,
>;

/// Authenticated caller identity for an LLM API request
#[derive(Debug, Clone)]
pub enum AuthenticatedClient {
    Master,
    VirtualKey(Box<VirtualKeyRecord>),
    Anonymous,
    Retail,
}

impl AuthenticatedClient {
    pub fn virtual_key(&self) -> Option<&VirtualKeyRecord> {
        match self {
            AuthenticatedClient::VirtualKey(vk) => Some(vk.as_ref()),
            _ => None,
        }
    }
}

/// Result of testing connectivity to a configured LLM provider
#[derive(Debug, Clone, Serialize)]
pub struct ProviderTestResult {
    pub provider: String,
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderProbeKey {
    pub key_index: usize,
    pub label: String,
    pub key_hint: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProbeOutcome {
    Connected,
    Rejected,
    RateLimited,
    Unavailable,
    Timeout,
    NetworkError,
    MissingCredential,
    RequestError,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderKeyProbeResult {
    #[serde(flatten)]
    pub key: ProviderProbeKey,
    #[serde(flatten)]
    pub result: ProviderTestResult,
    pub outcome: ProviderProbeOutcome,
}

/// Estimate USD cost from token counts and per-1M pricing
pub fn estimate_cost_usd(
    usage: UsageInfo,
    input_cost_per_million: f64,
    output_cost_per_million: f64,
) -> f64 {
    let input = (usage.prompt_tokens as f64 / 1_000_000.0) * input_cost_per_million;
    let output = (usage.completion_tokens as f64 / 1_000_000.0) * output_cost_per_million;
    input + output
}

/// Build an OpenAI-formatted JSON error response
pub fn openai_error_response(status: StatusCode, error_type: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": message,
                "type": error_type,
                "param": serde_json::Value::Null,
                "code": status.as_u16().to_string()
            }
        })),
    )
        .into_response()
}

/// Build an Anthropic-formatted JSON error response
pub fn anthropic_error_response(status: StatusCode, error_type: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "type": "error",
            "error": {
                "type": error_type,
                "message": message
            }
        })),
    )
        .into_response()
}

/// Build an error response matching the caller's ingress format
pub fn format_error_response(
    ingress: IngressFormat,
    status: StatusCode,
    error_type: &str,
    message: &str,
) -> Response {
    match ingress {
        IngressFormat::OpenAi | IngressFormat::Responses => {
            openai_error_response(status, error_type, message)
        }
        IngressFormat::Anthropic => anthropic_error_response(status, error_type, message),
        IngressFormat::Gemini | IngressFormat::GeminiDecision => {
            let code = match status {
                StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => "INVALID_ARGUMENT",
                StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
                StatusCode::FORBIDDEN => "PERMISSION_DENIED",
                StatusCode::NOT_FOUND => "NOT_FOUND",
                StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
                StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => "DEADLINE_EXCEEDED",
                StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
                _ => "INTERNAL",
            };
            (
                status,
                Json(json!({
                    "error": {"code": status.as_u16(), "message": message, "status": code}
                })),
            )
                .into_response()
        }
    }
}
