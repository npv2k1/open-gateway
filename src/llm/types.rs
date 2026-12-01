//! Shared types and response helpers for the LLM Router module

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
    Anthropic,
    Gemini,
}

impl IngressFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            IngressFormat::OpenAi => "openai",
            IngressFormat::Anthropic => "anthropic",
            IngressFormat::Gemini => "gemini",
        }
    }
}

/// Token usage extracted from a completion or embedding response
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct UsageInfo {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

impl UsageInfo {
    pub fn normalize(mut self) -> Self {
        if self.total_tokens == 0 && (self.prompt_tokens > 0 || self.completion_tokens > 0) {
            self.total_tokens = self.prompt_tokens + self.completion_tokens;
        }
        self
    }
}

/// Thread-safe sliding-window rate limiter map (virtual_key_id -> deque of (timestamp, tokens))
pub type RateLimiterMap = std::sync::Arc<
    std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<(std::time::Instant, u64)>>>,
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
        IngressFormat::OpenAi => openai_error_response(status, error_type, message),
        IngressFormat::Anthropic => anthropic_error_response(status, error_type, message),
        IngressFormat::Gemini => {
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
