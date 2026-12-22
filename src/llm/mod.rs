//! LLM Model Router module
//!
//! Provides unified OpenAI-compatible (`/v1/chat/completions`, `/v1/embeddings`, `/v1/models`)
//! and Anthropic-compatible (`/v1/messages`) endpoints with:
//! - Multi-provider adapters & cross-format translation (OpenAI, Anthropic, Gemini)
//! - Multi-tier fallback chains & load-balancing strategies
//! - Per-target circuit-breaker cooldowns
//! - Virtual API Keys with budgets, model ACLs, RPM/TPM rate limits
//! - Persistent SQLite usage logging & cost calculation

mod auto_routing;
pub mod catalog;
pub mod clef;
pub mod code_assist;
mod handlers;
mod helpers;
pub mod interactions;
pub mod jev;
pub(crate) mod json_guard;
pub mod key_balancer;
pub(crate) mod mcp_tool_loop;
pub mod multimodal;
pub(crate) mod native_tools;
mod response_cache;
pub(crate) mod responses;
pub mod route_preview;
mod router;
pub mod selector;
pub(crate) mod split;
pub mod streaming;
pub mod translate;
pub mod types;
pub use handlers::*;
pub use helpers::*;

use crate::api_key::SharedApiKeySelector;
use crate::capture::{redact::header_map_to_redacted_json, CaptureCollector, CaptureService};
use crate::config::{
    ApiKeyPool, CaptureConfig, GatewayConfig, LlmConfig, LlmProviderConfig,
    MasterAccessTokenConfig, PromptCachePricing, ProviderFormat,
};
mod shop;
use crate::live_logs::{mask_key_label, now_iso, LiveLogEvent, LiveLogHub};
use crate::metrics::GatewayMetrics;
use crate::storage::{
    NewProviderAttempt, NewUsageLog, ProviderModelMeta, Storage, UpstreamCounter,
    VirtualKeyRecord,
};
use crate::AppState;
use axum::body::Body;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use jev::{
    build_canonical_decision_response, build_jev_upstream_url, decision_request_to_llm_chat,
    llm_chat_text_to_decision_answers, normalize_jev_response, validate_decision_request,
};
use key_balancer::{ProviderKeyBalancer, ProviderKeyHealthSnapshot, ResolvedProviderKey};
use multimodal::{
    build_audio_bridge_request, build_vision_bridge_request, detect_modalities,
    extract_assistant_text_from_openai_resp, rewrite_request_with_bridge_context,
};
use selector::{is_retryable_status, LlmSelector, ResolvedTarget, TargetHealthSnapshot};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use streaming::{spawn_sse_stream, StreamLogContext};
use tracing::{info, warn};
use translate::{
    gemini_embedding_to_openai, maybe_encode_openai_embeddings_base64,
    openai_embedding_to_gemini_payload, translate_chat_request,
    translate_chat_request_with_storage, translate_chat_response,
    translate_chat_response_with_storage,
};
use types::{
    estimate_cost_usd, format_error_response, openai_error_response, AuthenticatedClient,
    IngressFormat, ProviderKeyProbeResult, ProviderProbeKey, ProviderProbeOutcome,
    ProviderTestResult, RateLimiterMap, UsageInfo,
};

/// Records one provider/key attempt, including cancellation while awaiting the upstream.
pub(crate) struct ProviderAttempt {
    storage: Arc<Storage>,
    record: NewProviderAttempt,
    started_at: Instant,
    live: Option<(Arc<LiveLogHub>, String, String)>,
    reason: Option<String>,
    trace: Option<crate::request_trace::Span>,
}

impl ProviderAttempt {
    fn new(
        storage: Arc<Storage>,
        request_id: &str,
        ordinal: u32,
        target: &ResolvedTarget,
        key_label: Option<&str>,
    ) -> Self {
        Self {
            storage,
            started_at: Instant::now(),
            live: None,
            reason: None,
            trace: None,
            record: NewProviderAttempt {
                request_id: request_id.to_owned(),
                ordinal,
                provider: target.provider.clone(),
                model: target.model.clone(),
                key_label: key_label.map(str::to_owned),
                outcome: "cancelled".to_owned(),
                status_code: None,
                latency_ms: 0.0,
            },
        }
    }

    fn with_live(mut self, hub: &Arc<LiveLogHub>, gateway: &str, combo: &str) -> Self {
        self.live = Some((hub.clone(), gateway.to_owned(), combo.to_owned()));
        self
    }

    fn start_trace(&mut self, key_label: &str, host: Option<&str>) {
        let Some((_, gateway, combo)) = &self.live else {
            return;
        };
        let target = crate::request_trace::Target {
            request_id: Some(&self.record.request_id),
            gateway: Some(gateway),
            combo: Some(combo),
            provider: Some(&self.record.provider),
            model: Some(&self.record.model),
            key_label: Some(key_label),
            host,
        };
        crate::request_trace::event("key_selected", target);
        self.trace = crate::request_trace::Span::start(target);
    }

    fn trace_error_body(&mut self, body: &str, secret: Option<&str>) {
        if let Some(span) = &mut self.trace {
            span.error_body(body.as_bytes(), secret);
        }
    }

    fn log_response_body(&self, raw: &[u8], secret: Option<&str>) {
        if let Some(span) = &self.trace {
            span.log_body("upstream_response", raw, secret);
        }
    }

    fn finish_trace(&mut self, error: Option<&'static str>) {
        if let Some(mut span) = self.trace.take() {
            span.finish(error);
        }
    }

    fn finish(mut self, outcome: &'static str) {
        self.finish_trace((outcome != "success").then_some(outcome));
        self.record.outcome = outcome.to_owned();
    }
}

impl Drop for ProviderAttempt {
    fn drop(&mut self) {
        self.record.latency_ms = self.started_at.elapsed().as_secs_f64() * 1000.0;
        if let Some((ref hub, ref gateway, ref combo)) = self.live {
            hub.emit(LiveLogEvent::Attempt {
                request_id: self.record.request_id.clone(),
                timestamp: now_iso(),
                gateway: gateway.clone(),
                combo: combo.clone(),
                ordinal: self.record.ordinal,
                provider: self.record.provider.clone(),
                model: self.record.model.clone(),
                key_label: mask_key_label(self.record.key_label.as_deref()),
                status: self.record.status_code,
                latency_ms: self.record.latency_ms,
                outcome: self.record.outcome.clone(),
                reason: self.reason.clone(),
                decision_calls: None,
                mode: None,
            });
        }
        if self.storage.insert_provider_attempt(&self.record).is_err() {
            warn!(request_id = %self.record.request_id, ordinal = self.record.ordinal,
                "Failed to store provider attempt");
        }
    }
}

/// The hold follows ownership of the request, including the detached SSE task.
struct BudgetReservation {
    storage: Arc<Storage>,
    request_id: String,
    actual_cost: f64,
}

impl Drop for BudgetReservation {
    fn drop(&mut self) {
        if let Some(pg) = crate::pg::ops_a::pg() {
            // Postgres mode: settle asynchronously, Drop cannot await.
            let request_id = std::mem::take(&mut self.request_id);
            let cost = self.actual_cost;
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Err(error) = pg.settle_budget(&request_id, cost).await {
                        warn!(%request_id, %error, "Failed to settle budget reservation");
                    }
                });
            }
            return;
        }
        if let Err(error) = self
            .storage
            .settle_budget(&self.request_id, self.actual_cost)
        {
            warn!(request_id = %self.request_id, %error, "Failed to settle budget reservation");
        }
    }
}

fn record_spend(
    storage: &Storage,
    key_id: &str,
    cost: f64,
    reservation: Option<BudgetReservation>,
) {
    if let Some(mut hold) = reservation {
        hold.actual_cost = cost;
    } else if cost > 0.0 {
        crate::pg::ops_a::ops_a(storage).record_virtual_key_spend_detached(key_id, cost);
    }
}

pub(crate) struct UpstreamQuotaCharge {
    ticket: crate::pg::ops_a::QuotaTicket,
    pricing: Option<PromptCachePricing>,
    input_price: f64,
    output_price: f64,
}

impl UpstreamQuotaCharge {
    pub(crate) fn finish(self, storage: &Storage, usage: UsageInfo) {
        let input = usage
            .prompt_cache
            .map(|cache| {
                cache
                    .uncached_input_tokens
                    .saturating_add(cache.cache_read_input_tokens)
                    .saturating_add(cache.cache_write_input_tokens)
            })
            .unwrap_or(usage.prompt_tokens);
        let output = usage
            .upstream_output_tokens
            .unwrap_or(usage.completion_tokens);
        let tokens = usage.total_tokens.max(input.saturating_add(output));
        let cached_cost = usage
            .cache_accounting(self.pricing)
            .and_then(|cache| cache.upstream_cost_estimate_usd);
        let cost = cached_cost.or_else(|| {
            if tokens == 0 {
                return None;
            }
            let (input_price, output_price) = self
                .pricing
                .map(|price| (price.input_per_million, price.output_per_million))
                .unwrap_or((self.input_price, self.output_price));
            Some((input as f64 * input_price + output as f64 * output_price) / 1_000_000.0)
        });
        if crate::pg::ops_a::ops_a(storage)
            .settle_upstream_key(self.ticket, tokens, cost)
            .is_err()
        {
            warn!("Failed to settle upstream key quota");
        }
    }
}

/// Core LLM Router service
#[derive(Clone)]
pub struct LlmRouter {
    gateway_id: String,
    shop: Option<shop::Shop>,
    config: LlmConfig,
    response_caches: HashMap<String, crate::config::ResponseCacheConfig>,
    mcp: Option<Arc<crate::mcp::McpGateway>>,
    mcp_combos: HashMap<String, crate::config::gateways::McpToolLoopConfig>,
    json_guards: HashMap<String, crate::config::gateways::JsonGuardConfig>,
    api_key_selectors: HashMap<String, SharedApiKeySelector>,
    selector: Arc<LlmSelector>,
    key_balancer: Arc<ProviderKeyBalancer>,
    storage: Arc<Storage>,
    metrics: Arc<GatewayMetrics>,
    live_logs: Arc<LiveLogHub>,
    capture: Arc<CaptureService>,
    oauth: Option<Arc<crate::oauth::OAuthManager>>,
    gateway_lookup: Arc<
        std::sync::OnceLock<
            std::sync::Weak<indexmap::IndexMap<String, Arc<crate::gateways::GatewayRuntime>>>,
        >,
    >,
    client: reqwest::Client,
    probe_client: Option<reqwest::Client>,
    rate_limiter: RateLimiterMap,
}

enum UpstreamSendErr {
    Build(anyhow::Error),
    Transport(reqwest::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_env_value() {
        std::env::set_var("OG_TEST_API_KEY_123", "sk-resolved-secret");
        assert_eq!(
            resolve_env_value("$OG_TEST_API_KEY_123"),
            Some("sk-resolved-secret".to_string())
        );
        assert_eq!(
            resolve_env_value("${OG_TEST_API_KEY_123}"),
            Some("sk-resolved-secret".to_string())
        );
        assert_eq!(resolve_env_value("$OG_MISSING_ENV_VAR_XYZ"), None);
        assert_eq!(
            resolve_env_value("sk-literal-value"),
            Some("sk-literal-value".to_string())
        );
        assert_eq!(resolve_env_value("   "), None);
        std::env::remove_var("OG_TEST_API_KEY_123");
    }

    #[test]
    fn test_redact_gemini_secrets_and_sanitize_error_body() {
        let raw = r#"{
            "error": {
                "code": 400,
                "message": "Invalid API key AIzaSyD1234567890abcdefghijklmnopqrstuvwx at https://generativelanguage.googleapis.com/v1beta/models/gemini-3-flash:generateContent?key=AIzaSySecondKey999999999999999999999999&alt=sse token ya29.a0AfH6SMC_fake_oauth_token.xyz",
                "status": "INVALID_ARGUMENT"
            }
        }"#;
        let sanitized = sanitize_gemini_error_body(400, raw);
        assert!(sanitized.contains("INVALID_ARGUMENT"));
        assert!(sanitized.contains("Invalid API key"));
        assert!(!sanitized.contains("AIzaSyD123456"));
        assert!(!sanitized.contains("AIzaSySecondKey"));
        assert!(!sanitized.contains("ya29.a0AfH6SMC"));
        assert!(sanitized.contains("[REDACTED_API_KEY]"));
        assert!(sanitized.contains("[REDACTED_OAUTH_TOKEN]"));

        // Array-wrapped stream error + literal query param key=secret
        let raw_arr = r#"[{"error":{"code":400,"status":"FAILED_PRECONDITION","message":"Call https://example.test/v1?key=plain_query_secret&x=1 failed"}}]"#;
        let sanitized_arr = sanitize_gemini_error_body(400, raw_arr);
        assert!(sanitized_arr.contains("FAILED_PRECONDITION"));
        assert!(!sanitized_arr.contains("plain_query_secret"));
        assert!(sanitized_arr.contains("key=[REDACTED]"));

        // Empty body fallback + safe UTF-8 truncation
        assert_eq!(
            sanitize_gemini_error_body(502, "   "),
            "Gemini upstream returned HTTP 502"
        );
        let long_vi = "Lỗi tiếng Việt có dấu ".repeat(40);
        let truncated = truncate_error(&long_vi);
        assert!(truncated.ends_with('…'));
    }
}
