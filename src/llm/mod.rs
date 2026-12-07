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
pub mod selector;
pub(crate) mod split;
pub mod streaming;
pub mod translate;
pub mod types;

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
    UpstreamQuotaTicket, VirtualKeyRecord,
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

    fn finish(mut self, outcome: &str) {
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
        let _ = storage.record_virtual_key_spend(key_id, cost);
    }
}

pub(crate) struct UpstreamQuotaCharge {
    ticket: UpstreamQuotaTicket,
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
        if storage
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

impl LlmRouter {
    /// Construct a new LLM router instance
    pub fn new(
        config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Self {
        Self::new_for_gateway(
            "llm".to_string(),
            config,
            api_key_selectors,
            storage,
            metrics,
        )
    }

    /// Construct an LLM router scoped to a specific Gateway Group ID
    pub fn new_for_gateway(
        gateway_id: String,
        config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Self {
        let key_balancer = Arc::new(ProviderKeyBalancer::new(&config));
        let selector = Arc::new(LlmSelector::new(config.clone()));
        let client = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let probe_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        Self {
            gateway_id,
            shop: shop::Shop::configured(storage.clone()),
            config,
            api_key_selectors,
            selector,
            key_balancer,
            storage: storage.clone(),
            metrics: metrics.clone(),
            live_logs: Arc::new(LiveLogHub::new()),
            capture: CaptureService::new(CaptureConfig::default(), storage, metrics),
            oauth: None,
            gateway_lookup: Arc::new(std::sync::OnceLock::new()),
            response_caches: HashMap::new(),
            mcp: None,
            mcp_combos: HashMap::new(),
            json_guards: HashMap::new(),
            client,
            probe_client,
            rate_limiter: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_live_logs(mut self, hub: Arc<LiveLogHub>) -> Self {
        self.live_logs = hub;
        self
    }

    pub fn with_capture(mut self, capture: Arc<CaptureService>) -> Self {
        self.capture = capture;
        self
    }

    pub fn with_oauth(mut self, oauth: Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    pub fn oauth(&self) -> Option<&Arc<crate::oauth::OAuthManager>> {
        self.oauth.as_ref()
    }

    pub(crate) async fn resolve_candidate_keys(
        &self,
        provider_name: &str,
        provider: &LlmProviderConfig,
    ) -> Result<Vec<ResolvedProviderKey>, String> {
        if let Some(ref pool_id) = provider.oauth_pool {
            let Some(ref oauth) = self.oauth else {
                return Err(format!(
                    "OAuth manager is unavailable for pool '{}'",
                    pool_id
                ));
            };
            let tokens = oauth
                .acquire_pool_candidates(pool_id)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(tokens.iter().map(ResolvedProviderKey::from_oauth).collect());
        }
        Ok(self
            .key_balancer
            .candidate_keys(provider_name, provider, &self.api_key_selectors))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_upstream_with_oauth_retry(
        &self,
        collector: &mut CaptureCollector,
        ordinal: u32,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
        key: &ResolvedProviderKey,
        endpoint: UpstreamEndpoint,
        upstream_model: &str,
        stream: bool,
        timeout_override: Option<Duration>,
        payload: &Value,
        payload_bytes: &[u8],
    ) -> Result<(reqwest::Response, ResolvedProviderKey), UpstreamSendErr> {
        if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
            oauth.mark_connection_used(cid);
        }
        let code_assist_chat =
            provider_cfg.code_assist && matches!(endpoint, UpstreamEndpoint::Chat);
        let wrapped;
        let payload = if code_assist_chat {
            let token = key.secret.as_deref().ok_or_else(|| {
                UpstreamSendErr::Build(anyhow::anyhow!(
                    "Gemini CLI provider requires an OAuth pool (oauth_pool)"
                ))
            })?;
            let cache_key = key
                .oauth_connection_id
                .clone()
                .unwrap_or_else(|| format!("{provider_name}:{:?}", key.key_index));
            let project = code_assist::resolve_project(
                &self.client,
                &provider_cfg.base_url,
                &cache_key,
                token,
                provider_cfg.account_id.as_deref(),
            )
            .await
            .map_err(UpstreamSendErr::Build)?;
            wrapped = code_assist::wrap_payload(upstream_model, &project, payload);
            &wrapped
        } else {
            payload
        };
        let mut req_builder = self
            .build_upstream_request(provider_cfg, key, endpoint, upstream_model, stream)
            .map_err(UpstreamSendErr::Build)?
            .json(payload);
        if let Some(t) = timeout_override {
            req_builder = req_builder.timeout(t);
        }
        let resp = self
            .execute_captured_upstream(
                collector,
                ordinal,
                provider_name,
                upstream_model,
                req_builder,
                payload_bytes,
            )
            .await
            .map_err(UpstreamSendErr::Transport)?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
                if let Ok(refreshed) = oauth
                    .force_refresh_connection(cid, Some("runtime_401"), key.secret.as_deref())
                    .await
                {
                    let next_key = ResolvedProviderKey::from_oauth(&refreshed);
                    if let Ok(retry_builder) = self.build_upstream_request(
                        provider_cfg,
                        &next_key,
                        endpoint,
                        upstream_model,
                        stream,
                    ) {
                        let mut retry_req = retry_builder.json(payload);
                        if let Some(t) = timeout_override {
                            retry_req = retry_req.timeout(t);
                        }
                        let retry_resp = self
                            .execute_captured_upstream(
                                collector,
                                ordinal,
                                provider_name,
                                upstream_model,
                                retry_req,
                                payload_bytes,
                            )
                            .await
                            .map_err(UpstreamSendErr::Transport)?;
                        let retry_resp = if code_assist_chat {
                            code_assist::unwrap_upstream_response(retry_resp, stream).await
                        } else {
                            retry_resp
                        };
                        return Ok((retry_resp, next_key));
                    }
                }
            }
        }
        let resp = if code_assist_chat {
            code_assist::unwrap_upstream_response(resp, stream).await
        } else {
            resp
        };
        Ok((resp, key.clone()))
    }

    pub fn capture(&self) -> &Arc<CaptureService> {
        &self.capture
    }

    async fn execute_captured_upstream(
        &self,
        collector: &mut CaptureCollector,
        attempt_no: u32,
        provider: &str,
        model: &str,
        req_builder: reqwest::RequestBuilder,
        payload_bytes: &[u8],
    ) -> Result<reqwest::Response, reqwest::Error> {
        if collector.is_active() {
            let built = req_builder.build()?;
            let hdrs_json =
                header_map_to_redacted_json(built.headers(), collector.redact_headers_config());
            let masked_url = clef::mask_cloudflare_url_account_id(built.url().as_str());
            collector.record_attempt_request(
                attempt_no,
                provider,
                model,
                &masked_url,
                hdrs_json,
                payload_bytes,
                "application/json",
            );
            return self.client.execute(built).await;
        }
        req_builder.send().await
    }

    /// Replay a previously captured upstream attempt payload directly against `(provider, model)`.
    pub(crate) async fn replay_provider_attempt(
        &self,
        provider_name: &str,
        model: &str,
        endpoint_hint: &str,
        body_bytes: &[u8],
    ) -> Result<(u16, String, f64), (StatusCode, String)> {
        let provider_cfg = self.config.providers.get(provider_name).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("Unknown provider '{}'", provider_name),
            )
        })?;
        let keys = self
            .resolve_candidate_keys(provider_name, provider_cfg)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        let key = keys.first().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("No enabled key available for provider '{}'", provider_name),
            )
        })?;
        let endpoint = if endpoint_hint.contains("/decisions") {
            UpstreamEndpoint::Decisions
        } else if endpoint_hint.contains("/systemone") {
            UpstreamEndpoint::Jev
        } else if endpoint_hint.contains("/embeddings") {
            UpstreamEndpoint::Embeddings
        } else {
            UpstreamEndpoint::Chat
        };
        let req_builder = self
            .build_upstream_request(provider_cfg, key, endpoint, model, false)
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        let payload: Value = serde_json::from_slice(body_bytes).unwrap_or_else(|_| json!({}));
        let started = Instant::now();
        let resp = req_builder
            .json(&payload)
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, text, started.elapsed().as_secs_f64() * 1000.0))
    }

    pub(crate) fn with_mcp(
        mut self,
        mcp: Arc<crate::mcp::McpGateway>,
        group: Option<&crate::config::GatewayGroupConfig>,
    ) -> Self {
        self.mcp = Some(mcp);
        if let Some(group) = group.filter(|group| group.kind == crate::config::GatewayKind::Llm) {
            self.mcp_combos = group
                .combos
                .iter()
                .filter_map(|combo| Some((combo.id.clone(), combo.mcp_tools.clone()?)))
                .collect();
        }
        self
    }

    pub(crate) fn with_combo_policies(mut self, group: &crate::config::GatewayGroupConfig) -> Self {
        if group.kind == crate::config::GatewayKind::Llm {
            self.json_guards = group
                .combos
                .iter()
                .filter(|combo| combo.enabled)
                .filter_map(|combo| Some((combo.id.trim().to_owned(), combo.json_guard?)))
                .collect();
            self.response_caches = group
                .combos
                .iter()
                .filter_map(|combo| {
                    let cache = combo.cache.as_ref().filter(|cache| cache.enabled)?;
                    combo
                        .enabled
                        .then(|| (combo.id.trim().to_owned(), cache.clone()))
                })
                .collect();
        }
        self
    }

    pub(crate) fn set_gateway_registry(
        &self,
        registry: std::sync::Weak<indexmap::IndexMap<String, Arc<crate::gateways::GatewayRuntime>>>,
    ) {
        let _ = self.gateway_lookup.set(registry);
    }

    pub(crate) fn lookup_gateway_llm(&self, gateway_id: &str) -> Option<Arc<LlmRouter>> {
        self.gateway_lookup
            .get()
            .and_then(|weak| weak.upgrade())
            .and_then(|groups| groups.get(gateway_id).map(|rt| rt.llm.clone()))
    }

    pub fn live_logs(&self) -> &Arc<LiveLogHub> {
        &self.live_logs
    }

    pub fn gateway_id(&self) -> &str {
        &self.gateway_id
    }

    pub fn selector(&self) -> &Arc<LlmSelector> {
        &self.selector
    }

    pub(crate) fn resolve_targets_or_empty_gateway_msg(
        &self,
        requested_model: &str,
    ) -> Result<crate::llm::selector::ResolvedRoute, String> {
        self.selector.resolve_targets(requested_model).map_err(|e| {
            if !self.config.models.iter().any(|m| m.enabled) {
                format!("Gateway '{}' has no combos configured", self.gateway_id)
            } else {
                e.to_string()
            }
        })
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    pub fn key_balancer(&self) -> &Arc<ProviderKeyBalancer> {
        &self.key_balancer
    }

    pub fn api_key_selectors(&self) -> &HashMap<String, SharedApiKeySelector> {
        &self.api_key_selectors
    }

    pub fn active_cooldown_count(&self) -> usize {
        self.selector.active_cooldown_count()
    }

    pub fn health_snapshot(&self) -> Vec<TargetHealthSnapshot> {
        self.selector.health_snapshot()
    }

    pub fn provider_key_health_snapshot(&self) -> Vec<ProviderKeyHealthSnapshot> {
        self.key_balancer
            .health_snapshot(&self.config, &self.api_key_selectors, &self.storage)
    }

    pub fn reset_provider_key_quota(
        &self,
        quota_id: &str,
        counter: UpstreamCounter,
    ) -> anyhow::Result<bool> {
        let exists = self.provider_key_health_snapshot().iter().any(|key| {
            key.quota_id.as_deref() == Some(quota_id)
                && key
                    .quota_counters
                    .iter()
                    .any(|entry| entry.counter == counter)
        });
        if exists {
            self.storage.reset_upstream_quota(quota_id, counter)?;
        }
        Ok(exists)
    }

    pub(crate) fn admit_upstream(
        &self,
        key: &ResolvedProviderKey,
        target: &ResolvedTarget,
    ) -> Result<Option<UpstreamQuotaCharge>, &'static str> {
        let Some(quota) = &key.quota else {
            return Ok(None);
        };
        let pricing = self
            .config
            .prompt_cache_pricing
            .get(&format!("{}/{}", target.provider, target.model))
            .copied();
        let (mut input_price, mut output_price) = (
            target.input_cost_per_million,
            target.output_cost_per_million,
        );
        if quota.limits.max_budget_usd.is_some()
            && pricing.is_none()
            && input_price == 0.0
            && output_price == 0.0
        {
            let Some(configured) = self
                .config
                .models
                .iter()
                .flat_map(|model| &model.targets)
                .find(|candidate| {
                    candidate.enabled
                        && candidate.provider == target.provider
                        && candidate.model == target.model
                        && (candidate.input_cost_per_million > 0.0
                            || candidate.output_cost_per_million > 0.0)
                })
            else {
                return Err("Upstream API key has a budget limit but the model has no pricing");
            };
            input_price = configured.input_cost_per_million;
            output_price = configured.output_cost_per_million;
        }
        let ticket = self
            .storage
            .admit_upstream_key(&quota.id, quota.limits, chrono::Utc::now().timestamp())
            .map_err(|_| "Upstream API key quota could not be checked")?
            .ok_or("Upstream API key quota exhausted")?;
        Ok(Some(UpstreamQuotaCharge {
            ticket,
            pricing,
            input_price,
            output_price,
        }))
    }

    pub fn reset_cooldown(&self, provider: Option<&str>, model: Option<&str>) {
        self.selector.reset_cooldown(provider, model);
        self.key_balancer.reset_cooldown(provider);
    }

    /// Build upstream endpoint URL and apply provider-specific auth + headers for a specific key
    fn build_upstream_request(
        &self,
        provider: &LlmProviderConfig,
        key: &ResolvedProviderKey,
        endpoint: UpstreamEndpoint,
        upstream_model: &str,
        stream: bool,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let raw_trimmed = provider.base_url.trim();
        let (raw_base, base_query) = match raw_trimmed.split_once('?') {
            Some((b, q)) => (b, Some(q.trim())),
            None => (raw_trimmed, None),
        };
        let base = raw_base.trim_end_matches('/');
        let api_key = &key.secret;
        let pool_header_name = &key.header_name;
        let pool_query_param = &key.query_param_name;

        let code_assist_chat = provider.code_assist && matches!(endpoint, UpstreamEndpoint::Chat);
        if provider.code_assist && !code_assist_chat {
            anyhow::bail!("Gemini CLI provider only supports chat generation");
        }
        let mut url = match (provider.format, endpoint) {
            _ if code_assist_chat => code_assist::build_url(base, stream),
            (ProviderFormat::Openai, UpstreamEndpoint::Chat) => {
                format!("{}/chat/completions", base)
            }
            (ProviderFormat::Openai, UpstreamEndpoint::Embeddings) => {
                format!("{}/embeddings", base)
            }
            (ProviderFormat::Openai, UpstreamEndpoint::Models) => format!("{}/models", base),
            (ProviderFormat::Anthropic, UpstreamEndpoint::Chat) => {
                if base.ends_with("/v1") {
                    format!("{}/messages", base)
                } else {
                    format!("{}/v1/messages", base)
                }
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::Models) => {
                if base.ends_with("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1/models", base)
                }
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::Embeddings) => {
                anyhow::bail!("Anthropic provider does not support embeddings endpoint");
            }
            (
                ProviderFormat::Gemini | ProviderFormat::GeminiDecision,
                UpstreamEndpoint::Decisions,
            ) => {
                if base.ends_with("/v1beta") {
                    format!("{base}/decisions")
                } else {
                    let base = base.strip_suffix("/v1").unwrap_or(base);
                    format!("{base}/v1beta/decisions")
                }
            }
            (_, UpstreamEndpoint::Decisions) => {
                anyhow::bail!("Gemini Decisions requires a Gemini provider")
            }
            (
                ProviderFormat::GeminiDecision,
                UpstreamEndpoint::Chat
                | UpstreamEndpoint::Embeddings
                | UpstreamEndpoint::EmbeddingsBatch,
            ) => {
                anyhow::bail!("Gemini Decision provider only supports /decisions")
            }
            (ProviderFormat::Gemini, UpstreamEndpoint::Chat) => {
                let action = if stream {
                    "streamGenerateContent?alt=sse"
                } else {
                    "generateContent"
                };
                let model = upstream_model
                    .strip_prefix("models/")
                    .unwrap_or(upstream_model);
                anyhow::ensure!(
                    !model.is_empty()
                        && model
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
                    "Invalid Gemini upstream model ID"
                );
                if base.ends_with("/v1beta") || base.ends_with("/v1") {
                    format!("{}/models/{}:{}", base, model, action)
                } else {
                    format!("{}/v1beta/models/{}:{}", base, model, action)
                }
            }
            (
                ProviderFormat::Gemini,
                UpstreamEndpoint::Embeddings | UpstreamEndpoint::EmbeddingsBatch,
            ) => {
                let model = upstream_model
                    .strip_prefix("models/")
                    .unwrap_or(upstream_model);
                let action = match endpoint {
                    UpstreamEndpoint::EmbeddingsBatch => "batchEmbedContents",
                    _ => "embedContent",
                };
                if base.contains("/v1") {
                    format!("{base}/models/{model}:{action}")
                } else {
                    format!("{base}/v1beta/models/{model}:{action}")
                }
            }
            (ProviderFormat::Openai, UpstreamEndpoint::EmbeddingsBatch) => {
                format!("{}/embeddings", base)
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::EmbeddingsBatch) => {
                anyhow::bail!("Anthropic provider does not support embeddings endpoint");
            }
            (
                ProviderFormat::Gemini
                | ProviderFormat::GeminiDecision
                | ProviderFormat::GeminiInteractions,
                UpstreamEndpoint::Models,
            ) => {
                if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1beta/models", base)
                }
            }
            (ProviderFormat::GeminiInteractions, _) => {
                format!("{}/interactions", interactions::interactions_base_url(base))
            }
            (ProviderFormat::Jev, UpstreamEndpoint::Jev) => build_jev_upstream_url(base),
            (ProviderFormat::Jev, UpstreamEndpoint::Models) => {
                if base.ends_with("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1/models", base)
                }
            }
            (ProviderFormat::Jev, _) => {
                anyhow::bail!("Jev provider only supports /decisions")
            }
            (ProviderFormat::CloudflareClef, UpstreamEndpoint::CloudflareClef) => {
                clef::build_clef_upstream_url(base, key.account_id.as_deref(), upstream_model)?
            }
            (ProviderFormat::CloudflareClef, _) => {
                anyhow::bail!("Cloudflare Clef provider only supports /decisions")
            }
            (_, UpstreamEndpoint::Jev | UpstreamEndpoint::CloudflareClef) => {
                anyhow::bail!("Internal decision endpoint requires chat fallback translation")
            }
        };

        if let Some(q) = base_query.filter(|q| !q.is_empty()) {
            if url.contains('?') {
                url.push_str(&format!("&{q}"));
            } else {
                url.push_str(&format!("?{q}"));
            }
        }

        if let (Some(qp), Some(ref key)) = (&pool_query_param, &api_key) {
            let encoded =
                percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC)
                    .to_string();
            if url.contains('?') {
                url.push_str(&format!("&{}={}", qp, encoded));
            } else {
                url.push_str(&format!("?{}={}", qp, encoded));
            }
        }

        let method = match endpoint {
            UpstreamEndpoint::Models => reqwest::Method::GET,
            _ => reqwest::Method::POST,
        };
        let mut req = self.client.request(method, &url);

        if pool_query_param.is_none() {
            if let Some(ref key_val) = api_key {
                if key.oauth_connection_id.is_some() {
                    let header_name = pool_header_name.as_deref().unwrap_or("Authorization");
                    let prefix = key.oauth_header_prefix.as_deref().unwrap_or("Bearer ");
                    let val = format!("{}{}", prefix, key_val);
                    req = req.header(header_name, val);
                } else {
                    match provider.format {
                        ProviderFormat::Openai
                        | ProviderFormat::Jev
                        | ProviderFormat::CloudflareClef => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("Authorization");
                            let val = if let Some(ref prefix) = provider.auth_prefix {
                                format!("{prefix}{key_val}")
                            } else if header_name.eq_ignore_ascii_case("authorization")
                                && !key_val.to_ascii_lowercase().starts_with("bearer ")
                            {
                                format!("Bearer {}", key_val)
                            } else {
                                key_val.clone()
                            };
                            req = req.header(header_name, val);
                        }
                        ProviderFormat::Anthropic => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("x-api-key");
                            let val = match provider.auth_prefix {
                                Some(ref prefix) => format!("{prefix}{key_val}"),
                                None => key_val.clone(),
                            };
                            req = req.header(header_name, val);
                        }
                        ProviderFormat::Gemini
                        | ProviderFormat::GeminiDecision
                        | ProviderFormat::GeminiInteractions => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("x-goog-api-key");
                            let val = match provider.auth_prefix {
                                Some(ref prefix) => format!("{prefix}{key_val}"),
                                None => key_val.clone(),
                            };
                            req = req.header(header_name, val);
                        }
                    }
                }
            }
        }
        for (hk, hv) in &key.oauth_extra_headers {
            req = req.header(hk.as_str(), hv.as_str());
        }

        if provider.format == ProviderFormat::Anthropic
            && !provider
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("anthropic-version"))
        {
            req = req.header("anthropic-version", "2023-06-01");
        }

        if code_assist_chat {
            req = code_assist::apply_headers(req, upstream_model, stream);
        }

        for (k, v) in &provider.headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let timeout_secs = provider
            .timeout_seconds
            .unwrap_or(self.config.default_timeout_seconds);
        req = req.timeout(Duration::from_secs(timeout_secs.max(1)));

        Ok(req)
    }

    /// Authenticate an incoming LLM request and enforce Virtual Key budget + RPM/TPM limits
    pub fn authenticate(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Result<AuthenticatedClient, (StatusCode, &'static str, String)> {
        let client = self.authenticate_identity(headers, master)?;
        self.enforce_client_limits(&client)?;
        Ok(client)
    }

    fn authenticate_identity(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Result<AuthenticatedClient, (StatusCode, &'static str, String)> {
        let auth_header = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");
        let x_api_key = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");

        let raw_token = if let Some(stripped) = auth_header
            .strip_prefix("Bearer ")
            .or_else(|| auth_header.strip_prefix("bearer "))
        {
            stripped.trim()
        } else if !auth_header.is_empty() {
            auth_header
        } else {
            x_api_key
        };

        // 1. Check Virtual API Key in SQLite
        if !raw_token.is_empty() {
            if let Ok(Some(vk)) = self.storage.get_virtual_key_by_raw(raw_token) {
                if !vk.enabled {
                    return Err((
                        StatusCode::UNAUTHORIZED,
                        "authentication_error",
                        "Virtual API key is disabled".to_string(),
                    ));
                }
                if let Some(ref exp) = vk.expires_at {
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(exp) {
                        if dt < chrono::Utc::now() {
                            return Err((
                                StatusCode::UNAUTHORIZED,
                                "authentication_error",
                                "Virtual API key has expired".to_string(),
                            ));
                        }
                    }
                }
                return Ok(AuthenticatedClient::VirtualKey(Box::new(vk)));
            }
        }

        // 2. Reject unrecognised `sk-og-...` tokens immediately
        if raw_token.starts_with("sk-og-") {
            return Err((
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid virtual API key".to_string(),
            ));
        }

        // 3. Check Master Access Token if enabled
        if master.enabled || self.shop.is_some() {
            let header_val = headers
                .get(&master.header_name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let valid = master.validate_token(header_val)
                || (!raw_token.is_empty()
                    && (master.validate_token(raw_token)
                        || master.validate_token(&format!("Bearer {}", raw_token))));
            if master.enabled && valid {
                return Ok(AuthenticatedClient::Master);
            }
            return Err((
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid or missing API key / access token".to_string(),
            ));
        }

        Ok(AuthenticatedClient::Anonymous)
    }

    fn enforce_client_limits(
        &self,
        client: &AuthenticatedClient,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if let Some(budget) = vk.max_budget_usd {
                if vk.spend_usd >= budget {
                    return Err((
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        format!(
                            "Virtual API key budget exceeded (${:.4} / ${:.4})",
                            vk.spend_usd, budget
                        ),
                    ));
                }
            }
            self.check_and_record_rpm_tpm(vk)?;
        }
        Ok(())
    }

    fn check_and_record_rpm_tpm(
        &self,
        vk: &VirtualKeyRecord,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if vk.rpm_limit.is_none() && vk.tpm_limit.is_none() {
            return Ok(());
        }
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(60);
        let mut guard = self.rate_limiter.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Rate limiter lock poisoned".to_string(),
            )
        })?;
        let entries = guard.entry(vk.id.clone()).or_default();
        while entries.front().map(|(t, _)| *t < cutoff).unwrap_or(false) {
            entries.pop_front();
        }
        if let Some(rpm) = vk.rpm_limit {
            if entries.len() >= rpm as usize {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    format!("RPM limit ({}) exceeded for key '{}'", rpm, vk.name),
                ));
            }
        }
        if let Some(tpm) = vk.tpm_limit {
            let current_tokens: u64 = entries.iter().map(|(_, toks)| *toks).sum();
            if current_tokens >= tpm {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    format!("TPM limit ({}) exceeded for key '{}'", tpm, vk.name),
                ));
            }
        }
        entries.push_back((now, 0));
        Ok(())
    }

    pub(crate) fn check_model_acl(
        &self,
        client: &AuthenticatedClient,
        requested_model: &str,
        resolved_model_id: &str,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_models.is_empty()
                && !vk
                    .allowed_models
                    .iter()
                    .any(|m| m == "*" || m == requested_model || m == resolved_model_id)
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    format!(
                        "Virtual key '{}' is not permitted to access model '{}'",
                        vk.name, requested_model
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn check_gateway_acl(
        &self,
        client: &AuthenticatedClient,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_gateways.is_empty()
                && !vk
                    .allowed_gateways
                    .iter()
                    .any(|g| g == "*" || g == &self.gateway_id)
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    format!(
                        "Virtual key '{}' is not permitted to access gateway '{}'",
                        vk.name, self.gateway_id
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Execute chat completion / messages request with fallback across tiers and modality bridging
    pub async fn execute_chat(
        &self,
        ingress: IngressFormat,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_chat_with_path(ingress, None, headers, master, req_body)
            .await
    }

    pub async fn execute_chat_with_path(
        &self,
        ingress: IngressFormat,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let req_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
                return format_error_response(ingress, status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
            return format_error_response(ingress, status, err_type, &msg);
        }
        let default_path = match ingress {
            IngressFormat::Anthropic => "/v1/messages",
            IngressFormat::Gemini => "/v1beta/generateContent",
            IngressFormat::GeminiDecision => "/v1/decisions",
            IngressFormat::OpenAi => "/v1/chat/completions",
            IngressFormat::Responses => "/v1/responses",
        };
        let path = ingress_path.unwrap_or(default_path);
        self.execute_chat_inner(ingress, headers, path, client, req_body, true, None)
            .await
    }

    pub(crate) async fn execute_arena_chat(
        &self,
        ingress: IngressFormat,
        request: Value,
    ) -> Response {
        self.execute_chat_inner(
            ingress,
            &crate::arena::internal_headers(),
            "/internal/arena",
            AuthenticatedClient::Master,
            request,
            true,
            None,
        )
        .await
    }

    /// Execute an internal non-streaming OpenAI helper chat call (no recursion into modality bridge)
    pub async fn call_helper_chat(
        &self,
        helper_model: &str,
        mut req_body: Value,
    ) -> anyhow::Result<Value> {
        if let Some(obj) = req_body.as_object_mut() {
            obj.insert("model".to_string(), json!(helper_model));
            obj.insert("stream".to_string(), json!(false));
        }
        let empty_hdrs = HeaderMap::new();
        let future = Box::pin(self.execute_chat_inner(
            IngressFormat::OpenAi,
            &empty_hdrs,
            "/internal/helper",
            AuthenticatedClient::Master,
            req_body,
            false,
            None,
        ));
        let resp = future.await;
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
            .await
            .map_err(|e| anyhow::anyhow!("Failed reading helper response body: {}", e))?;
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("Helper model returned invalid JSON: {}", e))?;
        if !status.is_success() {
            let msg = parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Helper model call failed");
            anyhow::bail!("HTTP {}: {}", status.as_u16(), msg);
        }
        Ok(parsed)
    }

    fn reserve_chat_budget(
        &self,
        ingress: IngressFormat,
        client: &AuthenticatedClient,
        request_id: &str,
        request: &Value,
        payload: &Value,
        target: &ResolvedTarget,
    ) -> Result<Option<BudgetReservation>, (StatusCode, &'static str, &'static str)> {
        let Some(key) = client
            .virtual_key()
            .filter(|key| key.max_budget_usd.is_some())
        else {
            return Ok(None);
        };
        let (output_cap, choices) = if ingress == IngressFormat::GeminiDecision {
            (Some(0), None)
        } else if ingress == IngressFormat::Gemini {
            let config = payload
                .get("generationConfig")
                .or_else(|| payload.get("generation_config"))
                .unwrap_or(&Value::Null);
            (
                config["maxOutputTokens"]
                    .as_u64()
                    .or_else(|| config["max_output_tokens"].as_u64()),
                config["candidateCount"]
                    .as_u64()
                    .or_else(|| config["candidate_count"].as_u64()),
            )
        } else {
            (
                ["max_tokens", "max_completion_tokens"]
                    .iter()
                    .filter_map(|field| request[*field].as_u64())
                    .max(),
                request["n"].as_u64(),
            )
        };
        let Some(output_cap) = output_cap else {
            return Ok(None);
        };
        if target.input_cost_per_million == 0.0 && target.output_cost_per_million == 0.0 {
            return Ok(None);
        }
        // Serialized bytes approximate prompt tokens conservatively for text-only payloads.
        let prompt = payload.to_string().len() as u64;
        let choices = choices.unwrap_or(1).max(1);
        let estimate = estimate_cost_usd(
            UsageInfo {
                prompt_tokens: prompt,
                completion_tokens: output_cap.saturating_mul(choices),
                total_tokens: 0,
                ..UsageInfo::default()
            },
            target.input_cost_per_million,
            target.output_cost_per_million,
        );
        match self.storage.reserve_budget(request_id, &key.id, estimate) {
            Ok(true) => Ok(Some(BudgetReservation {
                storage: self.storage.clone(),
                request_id: request_id.to_owned(),
                actual_cost: 0.0,
            })),
            Ok(false) => Err((
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "Insufficient virtual API key budget for the requested token limit",
            )),
            Err(error) => {
                warn!(%request_id, %error, "Budget reservation failed");
                Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "gateway_error",
                    "Budget reservation failed",
                ))
            }
        }
    }

    async fn execute_chat_inner(
        &self,
        ingress: IngressFormat,
        ingress_headers: &HeaderMap,
        ingress_path: &str,
        client: AuthenticatedClient,
        mut req_body: Value,
        allow_modality_bridge: bool,
        mut shop_hold: Option<shop::Hold>,
    ) -> Response {
        let started_at = Instant::now();
        let request_id = shop_hold
            .as_ref()
            .map(|h| h.id.clone())
            .or_else(split::child_request_id)
            .or_else(json_guard::child_request_id)
            .or_else(mcp_tool_loop::child_request_id)
            .or_else(|| responses::request_id(ingress))
            .unwrap_or_else(crate::arena::request_id);
        let guard_disabled = req_body
            .as_object_mut()
            .and_then(|body| body.remove("og_json_guard"))
            .and_then(|value| value.as_bool())
            == Some(false);
        let mcp_override = req_body.as_object_mut().and_then(|body| body.remove("mcp"));

        let requested_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if requested_model.is_empty() {
            let msg = "Missing required field 'model'";
            self.emit_early_rejection(
                &request_id,
                "",
                StatusCode::BAD_REQUEST,
                msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return format_error_response(
                ingress,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                msg,
            );
        }

        let mut route = match json_guard::take_route(&request_id).map_or_else(
            || self.resolve_targets_or_empty_gateway_msg(&requested_model),
            Ok,
        ) {
            Ok(r) => r,
            Err(msg) => {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return format_error_response(
                    ingress,
                    StatusCode::NOT_FOUND,
                    "invalid_request_error",
                    &msg,
                );
            }
        };

        let model_access = if split::is_child() {
            Ok(())
        } else {
            self.check_model_acl(&client, &requested_model, &route.virtual_model_id)
        };
        if let Err((status, err_type, msg)) = model_access {
            self.emit_early_rejection(
                &request_id,
                &route.virtual_model_id,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return format_error_response(ingress, status, err_type, &msg);
        }

        if ingress == IngressFormat::Responses
            && route.strategy == crate::config::LlmRoutingStrategy::Split
        {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Responses API does not support Split combos",
            );
        }

        let mcp_loop = match self.mcp_loop_config(
            &route,
            ingress,
            &client,
            mcp_override.clone(),
            allow_modality_bridge
                && !json_guard::is_child()
                && !crate::arena::is_arena_request(&request_id)
                && !ingress_headers
                    .get("x-og-replay")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true")),
        ) {
            Ok(config) => config,
            Err((status, kind, message)) => {
                self.emit_early_rejection(&request_id, &requested_model, status, message, 0.0);
                return format_error_response(ingress, status, kind, message);
            }
        };
        let usage_ingress = mcp_tool_loop::usage_ingress(ingress);
        let policy = self
            .json_guards
            .get(&route.virtual_model_id)
            .copied()
            .unwrap_or_default();
        let guard = if usage_ingress.wire() == IngressFormat::OpenAi
            && allow_modality_bridge
            && !guard_disabled
            && policy.enabled
            && !crate::arena::is_arena_request(&request_id)
            && !json_guard::is_child()
            && !split::is_child()
        {
            let rule = if mcp_tool_loop::is_child() {
                Ok(mcp_tool_loop::guard_rule())
            } else {
                json_guard::Rule::from_request(&req_body).map(|rule| rule.map(Arc::new))
            };
            match rule {
                Ok(rule) => rule,
                Err(message) => {
                    if let Some(hold) = shop_hold.take() {
                        hold.finish(UsageInfo::default(), true).await;
                    }
                    self.emit_early_rejection(
                        &request_id,
                        &requested_model,
                        StatusCode::BAD_REQUEST,
                        &message,
                        started_at.elapsed().as_secs_f64() * 1000.0,
                    );
                    return format_error_response(
                        ingress,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        &message,
                    );
                }
            }
        } else {
            None
        };

        if guard.is_none() || shop_hold.is_none() {
            self.live_logs.emit(LiveLogEvent::RequestStarted {
                request_id: request_id.clone(),
                timestamp: now_iso(),
                gateway: self.gateway_id.clone(),
                combo: route.virtual_model_id.clone(),
                client: client_display_name(&client),
                ingress: usage_ingress.as_str().to_string(),
            });
        }

        let persist = responses::allow_persistence(ingress);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            if persist {
                client.virtual_key().map(|key| key.capture.as_str())
            } else {
                Some("never")
            },
            ingress_headers,
        );
        collector.set_traffic_type(if usage_ingress == IngressFormat::Responses {
            "responses"
        } else if !split::is_child() && route.strategy == crate::config::LlmRoutingStrategy::Split {
            "split"
        } else {
            "chat"
        });
        if collector.is_active() {
            let body_bytes =
                responses::capture_request(ingress, &request_id).unwrap_or_else(|| {
                    if let Some(ref override_value) = mcp_override {
                        let mut original = req_body.clone();
                        original["mcp"] = override_value.clone();
                        serde_json::to_vec(&original).unwrap_or_default().into()
                    } else {
                        serde_json::to_vec(&req_body).unwrap_or_default().into()
                    }
                });
            collector.record_ingress_request(
                "POST",
                ingress_path,
                ingress_headers,
                &body_bytes,
                "application/json",
            );
        }

        if let Some(config) = mcp_loop {
            return self
                .run_mcp_loop(mcp_tool_loop::LoopInput {
                    ingress,
                    headers: ingress_headers,
                    path: ingress_path,
                    client,
                    request: req_body,
                    id: request_id,
                    model: requested_model,
                    combo: route.virtual_model_id,
                    started: started_at,
                    collector,
                    config,
                    guard,
                })
                .await;
        }

        if let Some(rule) = guard {
            return self
                .run_json_guard(json_guard::Request {
                    ingress,
                    rule,
                    policy,
                    route,
                    request_id,
                    requested_model,
                    started_at,
                    ingress_headers,
                    ingress_path,
                    client,
                    body: req_body,
                    collector,
                    shop_hold,
                })
                .await;
        }

        let stream = req_body
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target_bypasses_response_cache =
            |provider: &str, model: &str, overrides: Option<&[String]>| {
                self.config.providers.get(provider).is_some_and(|provider| {
                    interactions::is_antigravity_target(provider, model)
                        || native_tools::always_searches(provider.format, model)
                        || !native_tools::defaults(&provider.native_tools, overrides).is_empty()
                })
            };
        let auto_route_bypasses_response_cache = (route.strategy
            == crate::config::LlmRoutingStrategy::Auto
            || (route.virtual_model_id == "auto" && self.config.auto_routing.is_some()))
            && self.config.models.iter().any(|combo| {
                combo.targets.iter().any(|target| {
                    target_bypasses_response_cache(
                        &target.provider,
                        &target.model,
                        target.native_tools.as_deref(),
                    )
                })
            });
        let split_route_bypasses_response_cache = route
            .split
            .as_ref()
            .filter(|_| route.strategy == crate::config::LlmRoutingStrategy::Split)
            .is_some_and(|split| {
                let merge_combo = match split.merge {
                    crate::config::gateways::SplitMerge::Join => Some(split.worker.as_str()),
                    crate::config::gateways::SplitMerge::Aggregate => split.aggregator.as_deref(),
                };
                self.config
                    .models
                    .iter()
                    .filter(|combo| {
                        combo.enabled
                            && (merge_combo == Some(combo.id.as_str())
                                || (split.max_subtasks > 1
                                    && (combo.id == split.planner || combo.id == split.worker)))
                    })
                    .any(|combo| {
                        combo
                            .targets
                            .iter()
                            .filter(|target| target.enabled)
                            .any(|target| {
                                target_bypasses_response_cache(
                                    &target.provider,
                                    &target.model,
                                    target.native_tools.as_deref(),
                                )
                            })
                    })
            });
        let bypass_response_cache = native_tools::has_request_tools(&req_body)
            || auto_route_bypasses_response_cache
            || split_route_bypasses_response_cache
            || route.targets.iter().any(|target| {
                target_bypasses_response_cache(
                    &target.provider,
                    &target.model,
                    target.native_tools.as_deref(),
                )
            });
        let (mut cache_write, cache_hit) = if persist
            && ingress.wire() == IngressFormat::OpenAi
            && !bypass_response_cache
            && !split::is_child()
            && !mcp_tool_loop::is_child()
            && !json_guard::is_child()
            && allow_modality_bridge
            && shop_hold.is_none()
            && !self.response_caches.is_empty()
        {
            self.lookup_response_cache(
                &route.virtual_model_id,
                ingress,
                &client,
                ingress_headers,
                &req_body,
            )
            .await
        } else {
            (None, None)
        };
        if let Some(mut hit) = cache_hit {
            let mut response = hit.response(
                &requested_model,
                stream,
                response_cache::include_usage(&req_body),
            );
            attach_gateway_headers(
                response.headers_mut(),
                &request_id,
                "cache",
                &route.virtual_model_id,
                0,
                None,
            );
            split::attach_headers(response.headers_mut(), &hit.completion["split"]);
            let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
            let capture_id = if collector.is_active() {
                collector.record_ingress_response(
                    200,
                    response.headers(),
                    hit.completion.to_string().as_bytes(),
                    "application/json",
                );
                collector.finish(&self.capture, 200, latency_ms, 0)
            } else {
                None
            };
            self.record_completion(
                &client,
                None,
                NewUsageLog {
                    request_id,
                    gateway: self.gateway_id.clone(),
                    virtual_key_id: client.virtual_key().map(|key| key.id.clone()),
                    virtual_key_name: client.virtual_key().map(|key| key.name.clone()),
                    ingress_format: usage_ingress.as_str().to_owned(),
                    requested_model: route.virtual_model_id,
                    resolved_provider: "cache".to_owned(),
                    resolved_model: requested_model,
                    upstream_key_label: None,
                    fallback_count: 0,
                    stream,
                    status_code: 200,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    cost_usd: 0.0,
                    grounded: false,
                    prompt_cache: None,
                    latency_ms,
                    ttft_ms: stream.then_some(latency_ms),
                    error_message: None,
                },
                capture_id,
                Some(hit.saved_cost_usd),
                None,
                None,
            );
            return response;
        }
        let cache_missed = cache_write.is_some();
        let with_miss = |mut response: Response| {
            response_cache::flag_miss(&mut response, cache_missed);
            response
        };

        if route.strategy == crate::config::LlmRoutingStrategy::Split {
            if ingress.wire() != IngressFormat::OpenAi
                || !allow_modality_bridge
                || split::is_child()
                || shop_hold.is_some()
            {
                if let Some(hold) = shop_hold.take() {
                    hold.finish(UsageInfo::default(), true).await;
                }
                let message = "Split is available on OpenAI chat completions for gateway callers";
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::BAD_REQUEST,
                    message,
                    0.0,
                );
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    message,
                );
            }
            let Some(config) = route.split else {
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Split combo is missing its configuration",
                );
            };
            if !req_body["messages"].is_array() {
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Split requires a messages array",
                );
            }
            let mut response = self
                .execute_split(
                    split::SplitRequest {
                        config,
                        request: req_body,
                        client,
                        request_id: request_id.clone(),
                        combo: route.virtual_model_id.clone(),
                        model: requested_model,
                        started: started_at,
                        collector,
                        cache: cache_write,
                    },
                    stream,
                )
                .await;
            attach_gateway_headers(
                response.headers_mut(),
                &request_id,
                "split",
                &route.virtual_model_id,
                0,
                None,
            );
            return with_miss(response);
        }

        let is_combo_auto =
            route.strategy == crate::config::LlmRoutingStrategy::Auto && route.auto.is_some();
        let is_legacy_auto = !json_guard::is_repair(&request_id)
            && !is_combo_auto
            && self.config.auto_routing.is_some()
            && route.virtual_model_id == "auto";
        let auto_outcome = if is_combo_auto || is_legacy_auto {
            if ingress.wire() != IngressFormat::OpenAi || !allow_modality_bridge {
                return with_miss(format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Auto routing is supported only on /chat/completions",
                ));
            }
            if !matches!(
                client,
                AuthenticatedClient::Master | AuthenticatedClient::VirtualKey(_)
            ) {
                return with_miss(format_error_response(
                    ingress,
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "Auto routing requires a gateway master token or virtual key",
                ));
            }
            let selection = if let Some(auto_cfg) = route.auto.clone() {
                self.select_combo_auto(&mut route, &auto_cfg, &req_body, &request_id)
                    .await
            } else if let Some(config) = self.config.auto_routing.as_ref() {
                match config.strategy {
                    crate::config::AutoRoutingStrategy::Difficulty => self
                        .select_auto_tier(&mut route, config, &req_body, &request_id)
                        .await
                        .map(str::to_owned),
                    crate::config::AutoRoutingStrategy::CustomRules => {
                        self.select_custom_route(&mut route, config, &req_body, &request_id)
                            .await
                    }
                }
            } else {
                Err("The auto model has no auto configuration")
            };
            match selection {
                Ok(outcome) => Some(outcome),
                Err(error) => {
                    return with_miss(format_error_response(
                        ingress,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "upstream_error",
                        error,
                    ))
                }
            }
        } else {
            None
        };

        let is_decision = ingress == IngressFormat::GeminiDecision;
        let has_tools = if ingress.wire() == IngressFormat::OpenAi {
            native_tools::uses_client_tools(&req_body)
        } else {
            route_preview::request_uses_tools(&req_body)
        };
        let mut exclusions = Vec::new();
        route.targets.retain(|target| {
            match route_preview::request_exclusion(
                &self.config,
                &target.provider,
                &target.model,
                target.supports_tools,
                ingress,
                has_tools,
            ) {
                Some(reason) => {
                    exclusions.push(reason);
                    false
                }
                None => true,
            }
        });
        if route.targets.is_empty() {
            let message = route_preview::no_target_message(ingress, &exclusions);
            return with_miss(format_error_response(
                ingress,
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                message,
            ));
        }

        json_guard::observe_route(&request_id, &route);
        let endpoint = if is_decision {
            UpstreamEndpoint::Decisions
        } else {
            UpstreamEndpoint::Chat
        };
        let modalities = detect_modalities(ingress.wire(), &req_body);

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0;
        let mut attempted_targets = 0;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No upstream targets succeeded");
        let mut last_provider = String::new();
        let mut last_model = String::new();
        let mut last_key_label: Option<String> = None;
        let mut last_native_tools_skipped = Vec::new();

        // Cache bridged modality descriptions within this request so failovers don't re-call helpers
        let mut cached_vision_text: Option<String> = None;
        let mut cached_audio_text: Option<String> = None;

        for (attempt_idx, target) in route.targets.iter().enumerate() {
            if attempted_targets >= max_attempts {
                break;
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };
            if matches!(
                provider_cfg.format,
                ProviderFormat::Jev | ProviderFormat::CloudflareClef
            ) {
                continue;
            }
            if ingress.wire() == IngressFormat::OpenAi
                && interactions::is_antigravity_target(provider_cfg, &target.model)
            {
                if split::is_child() || mcp_tool_loop::is_child() {
                    last_status = StatusCode::BAD_REQUEST;
                    last_error =
                        "Split and MCP tool stages cannot execute Antigravity targets".into();
                    continue;
                }
                let target_owned = target.clone();
                let provider_owned = provider_cfg.clone();
                collector.set_traffic_type("agent");
                return interactions::execute_chat_wrapper(
                    Arc::new(self.clone()),
                    client,
                    route.clone(),
                    target_owned,
                    provider_owned,
                    requested_model,
                    req_body,
                    ingress_headers,
                    request_id,
                    started_at,
                    collector,
                )
                .await;
            }

            let need_vision_bridge = modalities.has_image && !target.supports_vision;
            let need_audio_bridge = modalities.has_audio && !target.supports_audio;
            let mut bridge_tags: Vec<String> = Vec::new();
            let mut effective_req_body = req_body.clone();

            if (need_vision_bridge || need_audio_bridge) && allow_modality_bridge {
                let vision_helper = route
                    .vision_fallback_model
                    .as_deref()
                    .or(self.config.default_vision_fallback_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let audio_helper = route
                    .audio_fallback_model
                    .as_deref()
                    .or(self.config.default_audio_fallback_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let missing_vision_helper = need_vision_bridge && vision_helper.is_none();
                let missing_audio_helper = need_audio_bridge && audio_helper.is_none();

                if missing_vision_helper || missing_audio_helper {
                    // Check if any remaining target natively supports the missing modality
                    let later_capable = route.targets.iter().skip(attempt_idx + 1).any(|later| {
                        (!modalities.has_image || later.supports_vision || vision_helper.is_some())
                            && (!modalities.has_audio
                                || later.supports_audio
                                || audio_helper.is_some())
                    });
                    if later_capable {
                        continue;
                    }
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Model '{}' target '{}:{}' lacks native {} support and no fallback helper model is configured",
                        requested_model,
                        target.provider,
                        target.model,
                        if missing_vision_helper && missing_audio_helper {
                            "vision/audio"
                        } else if missing_vision_helper {
                            "vision"
                        } else {
                            "audio"
                        }
                    );
                    continue;
                }

                if need_vision_bridge {
                    if let Some(ref helper) = vision_helper {
                        if cached_vision_text.is_none() {
                            let helper_req = build_vision_bridge_request(
                                helper,
                                &modalities.images,
                                &modalities.text_summary,
                                route.vision_bridge_prompt.as_deref(),
                            );
                            match self.call_helper_chat(helper, helper_req).await {
                                Ok(resp_json) => {
                                    cached_vision_text =
                                        Some(extract_assistant_text_from_openai_resp(&resp_json));
                                }
                                Err(e) => {
                                    last_status = StatusCode::BAD_GATEWAY;
                                    last_error = format!(
                                        "Vision fallback helper '{}' failed: {}",
                                        helper, e
                                    );
                                    continue;
                                }
                            }
                        }
                        bridge_tags.push(format!("vision={}", helper));
                    }
                }

                if need_audio_bridge {
                    if let Some(ref helper) = audio_helper {
                        if cached_audio_text.is_none() {
                            let helper_req = build_audio_bridge_request(
                                helper,
                                &modalities.audios,
                                &modalities.text_summary,
                                route.audio_bridge_prompt.as_deref(),
                            );
                            match self.call_helper_chat(helper, helper_req).await {
                                Ok(resp_json) => {
                                    cached_audio_text =
                                        Some(extract_assistant_text_from_openai_resp(&resp_json));
                                }
                                Err(e) => {
                                    last_status = StatusCode::BAD_GATEWAY;
                                    last_error =
                                        format!("Audio fallback helper '{}' failed: {}", helper, e);
                                    continue;
                                }
                            }
                        }
                        bridge_tags.push(format!("audio={}", helper));
                    }
                }

                effective_req_body = rewrite_request_with_bridge_context(
                    ingress.wire(),
                    &req_body,
                    need_vision_bridge,
                    if need_vision_bridge {
                        cached_vision_text.as_deref()
                    } else {
                        None
                    },
                    need_audio_bridge,
                    if need_audio_bridge {
                        cached_audio_text.as_deref()
                    } else {
                        None
                    },
                );
            }

            let bridge_header = (!bridge_tags.is_empty()).then(|| bridge_tags.join(","));

            let translated = if ingress.wire() == IngressFormat::OpenAi {
                translate::translate_openai_with_native_tools(
                    &effective_req_body,
                    provider_cfg.format,
                    &target.model,
                    native_tools::defaults(
                        &provider_cfg.native_tools,
                        target.native_tools.as_deref(),
                    ),
                    target.supports_tools,
                    Some(&self.storage),
                )
            } else {
                translate_chat_request_with_storage(
                    ingress,
                    provider_cfg.format,
                    &effective_req_body,
                    &target.model,
                    Some(&self.storage),
                )
                .map(|payload| (payload, Vec::new()))
            };
            let (upstream_payload, native_tools_skipped) = match translated {
                Ok(translated) => translated,
                Err(e) => {
                    return with_miss(format_error_response(
                        ingress,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        &format!("Failed to translate request: {}", e),
                    ));
                }
            };

            let reservation = match self.reserve_chat_budget(
                ingress,
                &client,
                &request_id,
                &req_body,
                &upstream_payload,
                target,
            ) {
                Ok(hold) => hold,
                Err((status, kind, message)) => {
                    return with_miss(format_error_response(ingress, status, kind, message));
                }
            };

            let candidate_keys = match self
                .resolve_candidate_keys(&target.provider, provider_cfg)
                .await
            {
                Ok(k) => k,
                Err(msg) => {
                    last_status = StatusCode::BAD_GATEWAY;
                    last_error = msg;
                    continue;
                }
            };
            let mut provider_had_retryable_failure = false;
            let mut target_attempted = false;

            for key in &candidate_keys {
                if provider_cfg.format == ProviderFormat::CloudflareClef
                    && key.account_id.is_none()
                    && !provider_cfg.base_url.contains("/accounts/")
                {
                    warn!(
                        provider = %target.provider,
                        key_label = %key.label,
                        "Skipping Cloudflare Clef key without account_id"
                    );
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Cloudflare Clef key '{}' is missing 'account_id'",
                        key.label
                    );
                    continue;
                }
                let quota = match self.admit_upstream(key, target) {
                    Ok(quota) => quota,
                    Err(message) => {
                        last_status = StatusCode::TOO_MANY_REQUESTS;
                        last_error = message.into();
                        continue;
                    }
                };
                if !target_attempted {
                    target_attempted = true;
                    attempted_targets += 1;
                }
                last_provider = target.provider.clone();
                last_model = target.model.clone();
                last_key_label = Some(key.label.clone());
                last_native_tools_skipped.clone_from(&native_tools_skipped);
                ordinal += 1;
                let mut attempt = ProviderAttempt::new(
                    self.storage.clone(),
                    &request_id,
                    ordinal,
                    target,
                    Some(key.label.as_str()),
                )
                .with_live(
                    &self.live_logs,
                    &self.gateway_id,
                    &route.virtual_model_id,
                );

                let upstream_bytes = if collector.is_active() {
                    serde_json::to_vec(&upstream_payload).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (upstream_resp, key) = match self
                    .send_upstream_with_oauth_retry(
                        &mut collector,
                        ordinal,
                        &target.provider,
                        provider_cfg,
                        key,
                        endpoint,
                        &target.model,
                        stream,
                        None,
                        &upstream_payload,
                        &upstream_bytes,
                    )
                    .await
                {
                    Ok(res) => res,
                    Err(UpstreamSendErr::Build(e)) => {
                        last_status = StatusCode::BAD_GATEWAY;
                        attempt.finish("build_error");
                        last_error = e.to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            None,
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                    Err(UpstreamSendErr::Transport(e)) => {
                        let is_timeout = e.is_timeout();
                        attempt.finish(if is_timeout {
                            "timeout"
                        } else {
                            "transport_error"
                        });
                        last_status = if is_timeout {
                            StatusCode::GATEWAY_TIMEOUT
                        } else {
                            StatusCode::BAD_GATEWAY
                        };
                        last_error = e.without_url().to_string();
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                None,
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        warn!(
                            "LLM target {}:{} (key={}) failed (attempt {}): {}",
                            target.provider,
                            target.model,
                            key.label,
                            attempt_idx + 1,
                            last_error
                        );
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            Some(last_status.as_u16()),
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                };
                let key = &key;
                last_key_label = Some(key.label.clone());

                let status = upstream_resp.status();
                let status_code = status.as_u16();
                attempt.record.status_code = Some(status_code);

                if status.is_success() {
                    let pricing = self
                        .config
                        .prompt_cache_pricing
                        .get(&format!("{}/{}", target.provider, target.model))
                        .copied();
                    self.selector
                        .record_success(&target.provider, &target.model);
                    self.key_balancer.record_key_success(&target.provider, key);
                    if let Some(ref secret) = key.secret {
                        self.metrics.record_api_key_usage(secret, &target.provider);
                    }
                    let fallback_count = attempt_idx as u32;
                    let key_label_opt = key.key_index.map(|_| key.label.as_str());

                    if stream {
                        let body = spawn_sse_stream(
                            upstream_resp,
                            provider_cfg.format,
                            attempt,
                            reservation,
                            shop_hold.take(),
                            StreamLogContext {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                combo: route.virtual_model_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: usage_ingress,
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count,
                                status_code,
                                input_cost_per_million: target.input_cost_per_million,
                                output_cost_per_million: target.output_cost_per_million,
                                prompt_cache_pricing: pricing,
                                upstream_quota: quota,
                                started_at,
                                storage: self.storage.clone(),
                                metrics: self.metrics.clone(),
                                live_logs: self.live_logs.clone(),
                                rate_limiter: self.rate_limiter.clone(),
                                response_cache: cache_write.take(),
                                persist_provider_state: persist,
                                expected_choices: req_body
                                    .get("n")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1),
                                capture: if collector.is_active() {
                                    Some((self.capture.clone(), collector.clone(), ordinal))
                                } else {
                                    None
                                },
                            },
                        );
                        let mut resp = Response::new(body);
                        *resp.status_mut() = StatusCode::OK;
                        let hdrs = resp.headers_mut();
                        hdrs.insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/event-stream; charset=utf-8"),
                        );
                        hdrs.insert(
                            axum::http::header::CACHE_CONTROL,
                            HeaderValue::from_static("no-cache"),
                        );
                        attach_gateway_headers(
                            hdrs,
                            &request_id,
                            &target.provider,
                            &target.model,
                            fallback_count,
                            key_label_opt,
                        );
                        auto_routing::attach_header(hdrs, auto_outcome.as_deref());
                        native_tools::attach_skipped(hdrs, &native_tools_skipped);
                        if let Some(ref b) = bridge_header {
                            if let Ok(v) = HeaderValue::from_str(b) {
                                hdrs.insert(
                                    HeaderName::from_static("x-open-gateway-modality-bridge"),
                                    v,
                                );
                            }
                        }
                        return with_miss(resp);
                    }

                    // Non-streaming JSON response
                    let upstream_resp_hdrs = if collector.is_active() {
                        header_map_to_redacted_json(
                            upstream_resp.headers(),
                            collector.redact_headers_config(),
                        )
                    } else {
                        "{}".to_string()
                    };
                    let upstream_resp_mime = upstream_resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json")
                        .to_string();
                    let raw_text = match upstream_resp.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            last_status = StatusCode::BAD_GATEWAY;
                            attempt.finish("body_error");
                            last_error =
                                format!("Failed reading upstream body: {}", e.without_url());
                            if collector.is_active() {
                                collector.record_attempt_response(
                                    ordinal,
                                    &target.provider,
                                    &target.model,
                                    Some(status_code),
                                    upstream_resp_hdrs,
                                    last_error.as_bytes(),
                                    "text/plain",
                                );
                            }
                            provider_had_retryable_failure = true;
                            continue;
                        }
                    };
                    if collector.is_active() {
                        collector.record_attempt_response(
                            ordinal,
                            &target.provider,
                            &target.model,
                            Some(status_code),
                            upstream_resp_hdrs,
                            raw_text.as_bytes(),
                            &upstream_resp_mime,
                        );
                    }
                    let parsed: Value = match serde_json::from_str(&raw_text) {
                        Ok(v) => v,
                        Err(e) => {
                            last_status = StatusCode::BAD_GATEWAY;
                            attempt.finish("invalid_json");
                            last_error = format!("Upstream returned invalid JSON: {}", e);
                            provider_had_retryable_failure = true;
                            continue;
                        }
                    };

                    let (translated, usage) = translate_chat_response_with_storage(
                        ingress,
                        provider_cfg.format,
                        &parsed,
                        &requested_model,
                        persist.then_some(self.storage.as_ref()),
                    );
                    attempt.finish("success");
                    let usage = usage.normalize();
                    if let Some(quota) = quota {
                        quota.finish(&self.storage, usage);
                    }
                    let cost_usd = estimate_cost_usd(
                        usage,
                        target.input_cost_per_million,
                        target.output_cost_per_million,
                    );

                    if let Some(h) = &shop_hold {
                        h.finish(usage, false).await;
                    }
                    let grounded = native_tools::response_grounded(&parsed);
                    if let Some(cache) = cache_write.as_ref().filter(|_| !grounded) {
                        let saved_cost = usage
                            .cache_accounting(pricing)
                            .and_then(|usage| usage.upstream_cost_estimate_usd)
                            .unwrap_or(cost_usd);
                        if parsed.get("error").is_none_or(Value::is_null) {
                            cache.store(&self.storage, &translated, usage, saved_cost);
                        }
                    }
                    let capture_body_bytes = if collector.is_active() {
                        serde_json::to_vec(&translated).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let mut resp = (StatusCode::OK, Json(translated)).into_response();
                    attach_gateway_headers(
                        resp.headers_mut(),
                        &request_id,
                        &target.provider,
                        &target.model,
                        fallback_count,
                        key_label_opt,
                    );
                    auto_routing::attach_header(resp.headers_mut(), auto_outcome.as_deref());
                    native_tools::attach_skipped(resp.headers_mut(), &native_tools_skipped);
                    if let Some(ref b) = bridge_header {
                        if let Ok(v) = HeaderValue::from_str(b) {
                            resp.headers_mut().insert(
                                HeaderName::from_static("x-open-gateway-modality-bridge"),
                                v,
                            );
                        }
                    }
                    let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                    let capture_id = if collector.is_active() {
                        collector.record_ingress_response(
                            StatusCode::OK.as_u16(),
                            resp.headers(),
                            &capture_body_bytes,
                            "application/json",
                        );
                        collector.finish(
                            &self.capture,
                            StatusCode::OK.as_u16(),
                            latency_ms,
                            fallback_count,
                        )
                    } else {
                        None
                    };
                    self.record_completed_usage_with_capture(
                        &client,
                        reservation,
                        NewUsageLog {
                            request_id: request_id.clone(),
                            gateway: self.gateway_id.clone(),
                            virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                            virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                            ingress_format: usage_ingress.as_str().to_string(),
                            requested_model: requested_model.clone(),
                            resolved_provider: target.provider.clone(),
                            resolved_model: target.model.clone(),
                            upstream_key_label: Some(key.label.clone()),
                            fallback_count,
                            stream: false,
                            status_code,
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                            total_tokens: usage.total_tokens,
                            cost_usd,
                            grounded,
                            prompt_cache: usage.cache_accounting(pricing),
                            latency_ms,
                            ttft_ms: None,
                            error_message: None,
                        },
                        capture_id,
                    );
                    return with_miss(resp);
                }

                last_status = status;
                let err_resp_hdrs = if collector.is_active() {
                    header_map_to_redacted_json(
                        upstream_resp.headers(),
                        collector.redact_headers_config(),
                    )
                } else {
                    "{}".to_string()
                };
                let mut err_body_raw = upstream_resp.text().await.unwrap_or_default();
                if provider_cfg.format == ProviderFormat::Gemini {
                    err_body_raw = redact_known_secret(err_body_raw, key.secret.as_deref());
                }
                last_error = if provider_cfg.format == ProviderFormat::Gemini {
                    sanitize_gemini_error_body(status_code, &err_body_raw)
                } else {
                    truncate_error(&err_body_raw)
                };
                if collector.is_active() {
                    let stored_err = if provider_cfg.format == ProviderFormat::Gemini {
                        let redacted = redact_gemini_secrets(&err_body_raw);
                        if redacted.trim().is_empty() {
                            last_error.clone()
                        } else {
                            redacted
                        }
                    } else {
                        err_body_raw.clone()
                    };
                    let mime = if serde_json::from_str::<Value>(&stored_err).is_ok() {
                        "application/json"
                    } else {
                        "text/plain"
                    };
                    collector.record_attempt_response(
                        ordinal,
                        &target.provider,
                        &target.model,
                        Some(status_code),
                        err_resp_hdrs,
                        stored_err.as_bytes(),
                        mime,
                    );
                }

                let retryable = is_retryable_status(status_code);
                attempt.finish(if retryable {
                    "retryable_http_error"
                } else {
                    "http_error"
                });
                if retryable {
                    warn!(
                        "LLM target {}:{} (key={}) returned retryable HTTP {} (attempt {}): {}",
                        target.provider,
                        target.model,
                        key.label,
                        status_code,
                        attempt_idx + 1,
                        last_error
                    );
                    self.key_balancer.record_key_failure(
                        &target.provider,
                        key,
                        Some(status_code),
                        last_error.clone(),
                        route.cooldown_seconds,
                    );
                    provider_had_retryable_failure = true;
                    continue;
                }

                // Non-retryable 4xx error — log & propagate immediately
                if let Some(h) = &shop_hold {
                    h.finish(UsageInfo::default(), true).await;
                }
                let mut response =
                    format_error_response(ingress, last_status, "upstream_error", &last_error);
                attach_gateway_headers(
                    response.headers_mut(),
                    &request_id,
                    &target.provider,
                    &target.model,
                    attempt_idx as u32,
                    None,
                );
                native_tools::attach_skipped(response.headers_mut(), &native_tools_skipped);
                let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                let capture_id = if collector.is_active() {
                    let err_json = serde_json::to_vec(&json!({"error":{"message": last_error}}))
                        .unwrap_or_default();
                    collector.record_ingress_response(
                        last_status.as_u16(),
                        response.headers(),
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
                self.record_completed_usage_with_capture(
                    &client,
                    reservation,
                    NewUsageLog {
                        request_id: request_id.clone(),
                        gateway: self.gateway_id.clone(),
                        virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                        virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                        ingress_format: usage_ingress.as_str().to_string(),
                        requested_model: requested_model.clone(),
                        resolved_provider: target.provider.clone(),
                        resolved_model: target.model.clone(),
                        upstream_key_label: Some(key.label.clone()),
                        fallback_count: attempt_idx as u32,
                        stream,
                        status_code,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        total_tokens: 0,
                        cost_usd: 0.0,
                        grounded: false,
                        prompt_cache: None,
                        latency_ms,
                        ttft_ms: None,
                        error_message: Some(if shop_hold.is_some() {
                            format!("Provider HTTP {}", last_status.as_u16())
                        } else {
                            last_error.clone()
                        }),
                    },
                    capture_id,
                );
                return response;
            }

            if provider_had_retryable_failure {
                self.selector.record_failure(
                    &target.provider,
                    &target.model,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    route.cooldown_seconds,
                );
            }
        }

        // All attempts exhausted
        let fallback_count = max_attempts.saturating_sub(1) as u32;
        if let Some(h) = &shop_hold {
            h.finish(UsageInfo::default(), true).await;
        }
        let mut resp = format_error_response(ingress, last_status, "upstream_error", &last_error);
        if let Ok(v) = HeaderValue::from_str(&request_id) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        auto_routing::attach_header(resp.headers_mut(), auto_outcome.as_deref());
        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        let capture_id = if collector.is_active() {
            let err_json =
                serde_json::to_vec(&json!({"error":{"message": last_error}})).unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                resp.headers(),
                &err_json,
                "application/json",
            );
            collector.finish(
                &self.capture,
                last_status.as_u16(),
                latency_ms,
                fallback_count,
            )
        } else {
            None
        };
        self.record_completed_usage_with_capture(
            &client,
            None,
            NewUsageLog {
                request_id: request_id.clone(),
                gateway: self.gateway_id.clone(),
                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                ingress_format: usage_ingress.as_str().to_string(),
                requested_model: requested_model.clone(),
                resolved_provider: last_provider,
                resolved_model: last_model,
                upstream_key_label: last_key_label,
                fallback_count,
                stream,
                status_code: last_status.as_u16(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms,
                ttft_ms: None,
                error_message: Some(if shop_hold.is_some() {
                    format!("Provider HTTP {}", last_status.as_u16())
                } else {
                    last_error.clone()
                }),
            },
            capture_id,
        );
        native_tools::attach_skipped(resp.headers_mut(), &last_native_tools_skipped);
        with_miss(resp)
    }

    /// Execute `/v1/embeddings` request with fallback
    pub async fn execute_embeddings(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_embeddings_with_path(None, headers, master, req_body)
            .await
    }

    pub async fn execute_embeddings_with_path(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                self.emit_early_rejection(
                    &request_id,
                    req_body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim(),
                    status,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return openai_error_response(status, err_type, &msg);
            }
        };
        self.execute_embeddings_as(
            ingress_path,
            headers,
            client,
            req_body,
            request_id,
            started_at,
        )
        .await
    }

    async fn execute_embeddings_as(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        client: AuthenticatedClient,
        req_body: Value,
        request_id: String,
        started_at: Instant,
    ) -> Response {
        let requested_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(
                &request_id,
                &requested_model,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return openai_error_response(status, err_type, &msg);
        }

        if requested_model.is_empty() {
            let msg = "Missing required field 'model'";
            self.emit_early_rejection(
                &request_id,
                "",
                StatusCode::BAD_REQUEST,
                msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return openai_error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg);
        }

        let route = match self.resolve_targets_or_empty_gateway_msg(&requested_model) {
            Ok(r) => r,
            Err(msg) => {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &msg);
            }
        };

        if let Err((status, err_type, msg)) =
            self.check_model_acl(&client, &requested_model, &route.virtual_model_id)
        {
            self.emit_early_rejection(
                &request_id,
                &route.virtual_model_id,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return openai_error_response(status, err_type, &msg);
        }

        if route.strategy == crate::config::LlmRoutingStrategy::Auto
            || (self.config.auto_routing.is_some() && route.virtual_model_id == "auto")
        {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Auto routing is supported only on /chat/completions",
            );
        }

        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            headers,
        );
        collector.set_traffic_type("embedding");
        if collector.is_active() {
            let body_bytes = serde_json::to_vec(&req_body).unwrap_or_default();
            collector.record_ingress_request(
                "POST",
                ingress_path.unwrap_or("/v1/embeddings"),
                headers,
                &body_bytes,
                "application/json",
            );
        }

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: route.virtual_model_id.clone(),
            client: client_display_name(&client),
            ingress: "openai_embeddings".to_string(),
        });

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0u32;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No embedding targets succeeded");
        let mut last_provider = String::new();
        let mut last_model = String::new();
        let mut last_key_label: Option<String> = None;

        let estimated_prompt_tokens = translate::count_embedding_input_tokens(&req_body);
        let encoding_format = req_body
            .get("encoding_format")
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut attempted_targets = 0;
        for (attempt_idx, target) in route.targets.iter().enumerate() {
            if attempted_targets >= max_attempts {
                break;
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };
            if matches!(
                provider_cfg.format,
                ProviderFormat::Anthropic
                    | ProviderFormat::Jev
                    | ProviderFormat::GeminiDecision
                    | ProviderFormat::CloudflareClef
                    | ProviderFormat::GeminiInteractions
            ) {
                continue;
            }

            let mut upstream_endpoint = UpstreamEndpoint::Embeddings;
            let payload = match provider_cfg.format {
                ProviderFormat::Openai => {
                    let mut p = req_body.clone();
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert("model".to_string(), json!(target.model));
                    }
                    p
                }
                ProviderFormat::Gemini => {
                    let model = target
                        .model
                        .strip_prefix("models/")
                        .unwrap_or(&target.model);
                    if model == catalog::RETIRED_GEMINI_EMBEDDING_MODEL
                        && reqwest::Url::parse(&provider_cfg.base_url)
                            .ok()
                            .is_some_and(|url| {
                                url.host_str() == Some("generativelanguage.googleapis.com")
                            })
                    {
                        last_status = StatusCode::NOT_FOUND;
                        last_error = format!(
                            "Google retired {}. Use {} for new embeddings and re-embed any existing index before comparing vectors.",
                            catalog::RETIRED_GEMINI_EMBEDDING_MODEL,
                            catalog::GEMINI_EMBEDDING_MODEL,
                        );
                        continue;
                    }
                    match openai_embedding_to_gemini_payload(&req_body, &target.model) {
                        Ok((p, is_batch)) => {
                            if is_batch {
                                upstream_endpoint = UpstreamEndpoint::EmbeddingsBatch;
                            }
                            p
                        }
                        Err(e) => {
                            return openai_error_response(
                                StatusCode::BAD_REQUEST,
                                "invalid_request_error",
                                &e.to_string(),
                            );
                        }
                    }
                }
                ProviderFormat::Anthropic
                | ProviderFormat::Jev
                | ProviderFormat::GeminiDecision
                | ProviderFormat::CloudflareClef
                | ProviderFormat::GeminiInteractions => continue,
            };

            let candidate_keys = match self
                .resolve_candidate_keys(&target.provider, provider_cfg)
                .await
            {
                Ok(k) => k,
                Err(msg) => {
                    last_status = StatusCode::BAD_GATEWAY;
                    last_error = msg;
                    continue;
                }
            };
            let mut provider_had_retryable_failure = false;
            let mut target_attempted = false;

            for key in &candidate_keys {
                if provider_cfg.format == ProviderFormat::CloudflareClef
                    && key.account_id.is_none()
                    && !provider_cfg.base_url.contains("/accounts/")
                {
                    warn!(
                        provider = %target.provider,
                        key_label = %key.label,
                        "Skipping Cloudflare Clef key without account_id"
                    );
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Cloudflare Clef key '{}' is missing 'account_id'",
                        key.label
                    );
                    continue;
                }
                let quota = match self.admit_upstream(key, target) {
                    Ok(quota) => quota,
                    Err(message) => {
                        last_status = StatusCode::TOO_MANY_REQUESTS;
                        last_error = message.into();
                        continue;
                    }
                };
                if !target_attempted {
                    target_attempted = true;
                    attempted_targets += 1;
                }
                last_provider = target.provider.clone();
                last_model = target.model.clone();
                last_key_label = Some(key.label.clone());
                ordinal += 1;
                let mut attempt = ProviderAttempt::new(
                    self.storage.clone(),
                    &request_id,
                    ordinal,
                    target,
                    Some(key.label.as_str()),
                )
                .with_live(
                    &self.live_logs,
                    &self.gateway_id,
                    &route.virtual_model_id,
                );

                let payload_bytes = if collector.is_active() {
                    serde_json::to_vec(&payload).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (emb_resp, eff_key) = match self
                    .send_upstream_with_oauth_retry(
                        &mut collector,
                        ordinal,
                        &target.provider,
                        provider_cfg,
                        key,
                        upstream_endpoint,
                        &target.model,
                        false,
                        None,
                        &payload,
                        &payload_bytes,
                    )
                    .await
                {
                    Ok((resp, k)) => (Ok(resp), k),
                    Err(UpstreamSendErr::Build(e)) => {
                        attempt.finish("build_error");
                        last_error = e.to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            None,
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                    Err(UpstreamSendErr::Transport(e)) => (Err(e), key.clone()),
                };
                let key = &eff_key;
                last_key_label = Some(key.label.clone());
                match emb_resp {
                    Ok(resp) if resp.status().is_success() => {
                        let status_code = resp.status().as_u16();
                        attempt.record.status_code = Some(status_code);
                        attempt.finish("success");
                        self.selector
                            .record_success(&target.provider, &target.model);
                        self.key_balancer.record_key_success(&target.provider, key);
                        if let Some(ref secret) = key.secret {
                            self.metrics.record_api_key_usage(secret, &target.provider);
                        }
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let raw_resp_txt = resp.text().await.unwrap_or_default();
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(status_code),
                                resp_hdrs,
                                raw_resp_txt.as_bytes(),
                                "application/json",
                            );
                        }
                        let parsed: Value =
                            serde_json::from_str(&raw_resp_txt).unwrap_or_else(|_| json!({}));
                        let (out, usage): (Value, UsageInfo) = match provider_cfg.format {
                            ProviderFormat::Gemini => gemini_embedding_to_openai(
                                &parsed,
                                &requested_model,
                                encoding_format.as_deref(),
                                estimated_prompt_tokens,
                            ),
                            _ => {
                                let mut p = parsed;
                                if let Some(obj) = p.as_object_mut() {
                                    obj.insert("model".to_string(), json!(requested_model));
                                }
                                maybe_encode_openai_embeddings_base64(
                                    &mut p,
                                    encoding_format.as_deref(),
                                );
                                let mut u = translate::extract_openai_usage(&p);
                                if u.prompt_tokens == 0
                                    && u.total_tokens == 0
                                    && estimated_prompt_tokens > 0
                                {
                                    u.prompt_tokens = estimated_prompt_tokens;
                                    u.total_tokens = estimated_prompt_tokens;
                                    p["usage"] = json!({
                                        "prompt_tokens": estimated_prompt_tokens,
                                        "total_tokens": estimated_prompt_tokens
                                    });
                                } else if u.prompt_tokens == 0 && u.total_tokens > 0 {
                                    u.prompt_tokens = u.total_tokens;
                                }
                                (p, u)
                            }
                        };
                        if let Some(quota) = quota {
                            quota.finish(&self.storage, usage);
                        }
                        let cost_usd = estimate_cost_usd(
                            usage,
                            target.input_cost_per_million,
                            target.output_cost_per_million,
                        );
                        let mut http_resp = (StatusCode::OK, Json(out.clone())).into_response();
                        attach_gateway_headers(
                            http_resp.headers_mut(),
                            &request_id,
                            &target.provider,
                            &target.model,
                            attempt_idx as u32,
                            key.key_index.map(|_| key.label.as_str()),
                        );
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            let body_bytes = serde_json::to_vec(&out).unwrap_or_default();
                            collector.record_ingress_response(
                                StatusCode::OK.as_u16(),
                                http_resp.headers(),
                                &body_bytes,
                                "application/json",
                            );
                            collector.finish(
                                &self.capture,
                                StatusCode::OK.as_u16(),
                                latency_ms,
                                attempt_idx as u32,
                            )
                        } else {
                            None
                        };
                        self.record_completed_usage_with_capture(
                            &client,
                            None,
                            NewUsageLog {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: "openai_embeddings".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code,
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: 0,
                                total_tokens: usage.total_tokens,
                                cost_usd,
                                grounded: false,
                                prompt_cache: None,
                                latency_ms,
                                ttft_ms: None,
                                error_message: None,
                            },
                            capture_id,
                        );
                        return http_resp;
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        attempt.record.status_code = Some(sc);
                        last_status = StatusCode::from_u16(sc).unwrap_or(StatusCode::BAD_GATEWAY);
                        let mut err_raw = resp.text().await.unwrap_or_default();
                        last_error = if provider_cfg.format == ProviderFormat::Gemini {
                            err_raw = redact_known_secret(err_raw, key.secret.as_deref());
                            sanitize_gemini_error_body(sc, &err_raw)
                        } else {
                            truncate_error(&err_raw)
                        };
                        let retryable = is_retryable_status(sc);
                        attempt.finish(if retryable {
                            "retryable_http_error"
                        } else {
                            "http_error"
                        });
                        if retryable {
                            self.key_balancer.record_key_failure(
                                &target.provider,
                                key,
                                Some(sc),
                                last_error.clone(),
                                route.cooldown_seconds,
                            );
                            provider_had_retryable_failure = true;
                            continue;
                        }
                        self.record_completed_usage(
                            &client,
                            None,
                            NewUsageLog {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: "openai_embeddings".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code: sc,
                                prompt_tokens: 0,
                                completion_tokens: 0,
                                total_tokens: 0,
                                cost_usd: 0.0,
                                grounded: false,
                                prompt_cache: None,
                                latency_ms: started_at.elapsed().as_secs_f64() * 1000.0,
                                ttft_ms: None,
                                error_message: Some(last_error.clone()),
                            },
                        );
                        if collector.is_active() {
                            let err_body = serde_json::to_vec(&serde_json::json!({
                                "error": { "message": &last_error, "type": "upstream_error" }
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
                                started_at.elapsed().as_secs_f64() * 1000.0,
                                attempt_idx as u32,
                            );
                        }
                        let mut err_resp =
                            openai_error_response(last_status, "upstream_error", &last_error);
                        attach_gateway_headers(
                            err_resp.headers_mut(),
                            &request_id,
                            &target.provider,
                            &target.model,
                            attempt_idx as u32,
                            None,
                        );
                        return err_resp;
                    }
                    Err(e) => {
                        let is_timeout = e.is_timeout();
                        attempt.finish(if is_timeout {
                            "timeout"
                        } else {
                            "transport_error"
                        });
                        last_status = if is_timeout {
                            StatusCode::GATEWAY_TIMEOUT
                        } else {
                            StatusCode::BAD_GATEWAY
                        };
                        last_error = e.without_url().to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            Some(last_status.as_u16()),
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                    }
                }
            }

            if provider_had_retryable_failure {
                self.selector.record_failure(
                    &target.provider,
                    &target.model,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    route.cooldown_seconds,
                );
            }
        }

        let fallback_count = max_attempts.saturating_sub(1) as u32;
        self.record_completed_usage(
            &client,
            None,
            NewUsageLog {
                request_id: request_id.clone(),
                gateway: self.gateway_id.clone(),
                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                ingress_format: "openai_embeddings".to_string(),
                requested_model: requested_model.clone(),
                resolved_provider: last_provider,
                resolved_model: last_model,
                upstream_key_label: last_key_label,
                fallback_count,
                stream: false,
                status_code: last_status.as_u16(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: started_at.elapsed().as_secs_f64() * 1000.0,
                ttft_ms: None,
                error_message: Some(last_error.clone()),
            },
        );
        if collector.is_active() {
            let err_body = serde_json::to_vec(&serde_json::json!({
                "error": { "message": &last_error, "type": "upstream_error" }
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
                started_at.elapsed().as_secs_f64() * 1000.0,
                fallback_count,
            );
        }
        let mut resp = openai_error_response(last_status, "upstream_error", &last_error);
        if let Ok(v) = HeaderValue::from_str(&request_id) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        resp
    }

    /// Execute a Jev ("System One") structured decision request (`/v1/jev/decide` or `/v1/systemone`).
    /// Routes directly to `ProviderFormat::Jev` upstreams or emulates cleanly on LLM fallback targets.
    /// Execute a unified Decision request (`POST /decisions` and legacy aliases).
    /// Supports `gemini_decision`, `jev`, `openai`, `anthropic`, and `gemini` providers in any combo.
    pub(crate) async fn execute_decision_internal(
        &self,
        client: AuthenticatedClient,
        req_body: Value,
        timeout_override: Option<Duration>,
        request_id_override: Option<String>,
        ingress_headers: Option<&HeaderMap>,
    ) -> Result<Value, (StatusCode, &'static str, String, Option<HeaderMap>)> {
        self.execute_decision_internal_with_path(
            client,
            req_body,
            timeout_override,
            request_id_override,
            ingress_headers,
            None,
        )
        .await
    }

    pub(crate) async fn execute_decision_internal_with_path(
        &self,
        client: AuthenticatedClient,
        req_body: Value,
        timeout_override: Option<Duration>,
        request_id_override: Option<String>,
        ingress_headers: Option<&HeaderMap>,
        ingress_path: Option<&str>,
    ) -> Result<Value, (StatusCode, &'static str, String, Option<HeaderMap>)> {
        let started_at = Instant::now();
        let request_id = request_id_override.unwrap_or_else(crate::arena::request_id);

        let canonical = validate_decision_request(&req_body).map_err(|e| {
            let msg = e.to_string();
            let raw_model = req_body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            self.emit_early_rejection(
                &request_id,
                raw_model,
                StatusCode::BAD_REQUEST,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            (StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
        })?;

        let requested_model = canonical
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let route = self
            .resolve_targets_or_empty_gateway_msg(&requested_model)
            .map_err(|msg| {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                (StatusCode::NOT_FOUND, "invalid_request_error", msg, None)
            })?;

        if let Err((status, err_type, msg)) =
            self.check_model_acl(&client, &requested_model, &route.virtual_model_id)
        {
            self.emit_early_rejection(
                &request_id,
                &route.virtual_model_id,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return Err((status, err_type, msg, None));
        }

        if route.strategy == crate::config::LlmRoutingStrategy::Auto
            || (self.config.auto_routing.is_some() && route.virtual_model_id == "auto")
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Auto routing is supported only on /chat/completions".to_string(),
                None,
            ));
        }

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: route.virtual_model_id.clone(),
            client: client_display_name(&client),
            ingress: "decision".to_string(),
        });

        let empty_hdrs = HeaderMap::new();
        let hdr_ref = ingress_headers.unwrap_or(&empty_hdrs);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            hdr_ref,
        );
        collector.set_traffic_type("decision");
        if collector.is_active() {
            let body_bytes = serde_json::to_vec(&canonical).unwrap_or_default();
            collector.record_ingress_request(
                "POST",
                ingress_path.unwrap_or("/v1/decisions"),
                hdr_ref,
                &body_bytes,
                "application/json",
            );
        }

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0u32;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No decision targets succeeded");
        let mut attempted_targets = 0;

        for (attempt_idx, target) in route.targets.iter().enumerate() {
            if attempted_targets >= max_attempts {
                break;
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };

            let is_gem_decision = provider_cfg.format == ProviderFormat::GeminiDecision
                || (provider_cfg.format == ProviderFormat::Gemini
                    && catalog::is_gemini_decision_model(&target.model));

            if provider_cfg.format != ProviderFormat::CloudflareClef
                && canonical
                    .get("images")
                    .and_then(Value::as_array)
                    .is_some_and(|imgs| !imgs.is_empty())
            {
                warn!(
                    provider = %target.provider,
                    format = ?provider_cfg.format,
                    "Decision request includes 'images', which is ignored for non-Clef provider"
                );
            }

            let (endpoint, payload, adapter_kind) = if is_gem_decision {
                let mut p = serde_json::Map::new();
                p.insert(
                    "model".to_string(),
                    json!(target
                        .model
                        .strip_prefix("models/")
                        .unwrap_or(&target.model)),
                );
                p.insert(
                    "input".to_string(),
                    jev::prepare_gemini_decision_input(
                        canonical.get("input").unwrap_or(&Value::Null),
                    ),
                );
                p.insert(
                    "questions".to_string(),
                    jev::prepare_gemini_decision_questions(
                        canonical.get("questions").unwrap_or(&json!({})),
                    ),
                );
                (UpstreamEndpoint::Decisions, Value::Object(p), 0u8)
            } else if provider_cfg.format == ProviderFormat::Jev {
                let mut p = serde_json::Map::new();
                p.insert("model".to_string(), json!(target.model));
                p.insert(
                    "state".to_string(),
                    canonical.get("input").cloned().unwrap_or(Value::Null),
                );
                p.insert(
                    "questions".to_string(),
                    canonical.get("questions").cloned().unwrap_or(json!({})),
                );
                if let Some(meta) = canonical.get("metadata") {
                    p.insert("metadata".to_string(), meta.clone());
                }
                (UpstreamEndpoint::Jev, Value::Object(p), 1u8)
            } else if provider_cfg.format == ProviderFormat::CloudflareClef {
                match clef::prepare_clef_payload(&canonical, &target.model) {
                    Ok(p) => (UpstreamEndpoint::CloudflareClef, p, 3u8),
                    Err(e) => {
                        last_status = StatusCode::BAD_REQUEST;
                        last_error = e.to_string();
                        continue;
                    }
                }
            } else {
                let chat_ir = decision_request_to_llm_chat(&canonical, &target.model);
                match translate_chat_request(
                    IngressFormat::OpenAi,
                    provider_cfg.format,
                    &chat_ir,
                    &target.model,
                ) {
                    Ok(p) => (UpstreamEndpoint::Chat, p, 2u8),
                    Err(e) => {
                        last_error = e.to_string();
                        continue;
                    }
                }
            };

            let candidate_keys = match self
                .resolve_candidate_keys(&target.provider, provider_cfg)
                .await
            {
                Ok(k) => k,
                Err(msg) => {
                    last_status = StatusCode::BAD_GATEWAY;
                    last_error = msg;
                    continue;
                }
            };
            let mut provider_had_retryable_failure = false;
            let mut target_attempted = false;

            for key in &candidate_keys {
                if provider_cfg.format == ProviderFormat::CloudflareClef
                    && key.account_id.is_none()
                    && !provider_cfg.base_url.contains("/accounts/")
                {
                    warn!(
                        provider = %target.provider,
                        key_label = %key.label,
                        "Skipping Cloudflare Clef key without account_id"
                    );
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Cloudflare Clef key '{}' is missing 'account_id'",
                        key.label
                    );
                    continue;
                }
                let quota = match self.admit_upstream(key, target) {
                    Ok(quota) => quota,
                    Err(message) => {
                        last_status = StatusCode::TOO_MANY_REQUESTS;
                        last_error = message.into();
                        continue;
                    }
                };
                if !target_attempted {
                    target_attempted = true;
                    attempted_targets += 1;
                }
                ordinal += 1;
                let mut attempt = ProviderAttempt::new(
                    self.storage.clone(),
                    &request_id,
                    ordinal,
                    target,
                    Some(key.label.as_str()),
                )
                .with_live(
                    &self.live_logs,
                    &self.gateway_id,
                    &route.virtual_model_id,
                );

                let payload_bytes = if collector.is_active() {
                    serde_json::to_vec(&payload).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (dec_resp, eff_key) = match self
                    .send_upstream_with_oauth_retry(
                        &mut collector,
                        ordinal,
                        &target.provider,
                        provider_cfg,
                        key,
                        endpoint,
                        &target.model,
                        false,
                        timeout_override,
                        &payload,
                        &payload_bytes,
                    )
                    .await
                {
                    Ok((resp, k)) => (Ok(resp), k),
                    Err(UpstreamSendErr::Build(e)) => {
                        attempt.finish("build_error");
                        last_error = e.to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            None,
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                    Err(UpstreamSendErr::Transport(e)) => (Err(e), key.clone()),
                };
                let key = &eff_key;
                match dec_resp {
                    Ok(resp) if resp.status().is_success() => {
                        let status_code = resp.status().as_u16();
                        attempt.record.status_code = Some(status_code);
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let raw_text = match resp.text().await {
                            Ok(t) => t,
                            Err(e) => {
                                attempt.finish("invalid_json");
                                last_error = format!("Invalid decision response body: {}", e);
                                provider_had_retryable_failure = true;
                                continue;
                            }
                        };
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(status_code),
                                resp_hdrs,
                                raw_text.as_bytes(),
                                "application/json",
                            );
                        }
                        let parsed: Value = match serde_json::from_str(&raw_text) {
                            Ok(v) => v,
                            Err(e) => {
                                attempt.finish("invalid_json");
                                last_error = format!("Invalid decision JSON response: {}", e);
                                provider_had_retryable_failure = true;
                                continue;
                            }
                        };

                        let (answers, usage, emulated) = match adapter_kind {
                            0 => (
                                parsed.get("answers").cloned().unwrap_or_else(|| json!({})),
                                translate::gemini_decision_usage(&parsed),
                                false,
                            ),
                            1 => {
                                let (norm, u) = normalize_jev_response(&parsed, &requested_model);
                                (
                                    norm.get("answers").cloned().unwrap_or_else(|| json!({})),
                                    u,
                                    false,
                                )
                            }
                            3 => match clef::parse_clef_response(&parsed, &requested_model) {
                                Ok((ans, u)) => (ans, u, false),
                                Err(err) if err.retryable => {
                                    attempt.finish("retryable_upstream_error");
                                    last_error = err.message.clone();
                                    let sc = if err.code == Some(429) { 429 } else { 503 };
                                    self.key_balancer.record_key_failure(
                                        &target.provider,
                                        key,
                                        Some(sc),
                                        err.message,
                                        route.cooldown_seconds,
                                    );
                                    provider_had_retryable_failure = true;
                                    continue;
                                }
                                Err(err) => {
                                    attempt.finish("upstream_error");
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        "upstream_error",
                                        err.to_string(),
                                        None,
                                    ));
                                }
                            },
                            _ => {
                                let (oa_resp, u) = translate_chat_response(
                                    IngressFormat::OpenAi,
                                    provider_cfg.format,
                                    &parsed,
                                    &target.model,
                                );
                                let txt = extract_assistant_text_from_openai_resp(&oa_resp);
                                match llm_chat_text_to_decision_answers(&txt, &canonical) {
                                    Ok(ans) => (ans, u, true),
                                    Err(e) => {
                                        attempt.finish("invalid_json");
                                        last_error = e.to_string();
                                        provider_had_retryable_failure = true;
                                        continue;
                                    }
                                }
                            }
                        };

                        attempt.finish("success");
                        self.selector
                            .record_success(&target.provider, &target.model);
                        self.key_balancer.record_key_success(&target.provider, key);
                        if let Some(ref secret) = key.secret {
                            self.metrics.record_api_key_usage(secret, &target.provider);
                        }

                        let usage = usage.normalize();
                        if let Some(quota) = quota {
                            quota.finish(&self.storage, usage);
                        }
                        let cost_usd = estimate_cost_usd(
                            usage,
                            target.input_cost_per_million,
                            target.output_cost_per_million,
                        );
                        let dec_id = format!(
                            "dec_{}",
                            request_id.strip_prefix("req_").unwrap_or(&request_id)
                        );
                        let out = build_canonical_decision_response(
                            &dec_id,
                            &requested_model,
                            &target.provider,
                            &target.model,
                            answers,
                            usage,
                            emulated,
                        );
                        let mut hdrs = HeaderMap::new();
                        attach_gateway_headers(
                            &mut hdrs,
                            &request_id,
                            &target.provider,
                            &target.model,
                            attempt_idx as u32,
                            key.key_index.map(|_| key.label.as_str()),
                        );
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            let body_bytes = serde_json::to_vec(&out).unwrap_or_default();
                            collector.record_ingress_response(
                                status_code,
                                &hdrs,
                                &body_bytes,
                                "application/json",
                            );
                            collector.finish(
                                &self.capture,
                                status_code,
                                latency_ms,
                                attempt_idx as u32,
                            )
                        } else {
                            None
                        };
                        self.record_completed_usage_with_capture(
                            &client,
                            None,
                            NewUsageLog {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: "decision".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code,
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: usage.completion_tokens,
                                total_tokens: usage.total_tokens,
                                cost_usd,
                                grounded: false,
                                prompt_cache: None,
                                latency_ms,
                                ttft_ms: None,
                                error_message: None,
                            },
                            capture_id,
                        );
                        return Ok(
                            json!({ "body": out, "cost_usd": cost_usd, "headers_provider": target.provider, "headers_model": target.model, "request_id": request_id, "fallbacks": attempt_idx, "key_label": key.key_index.map(|_| key.label.clone()) }),
                        );
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        attempt.record.status_code = Some(sc);
                        last_status = StatusCode::from_u16(sc).unwrap_or(StatusCode::BAD_GATEWAY);
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let err_txt = resp.text().await.unwrap_or_default();
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(sc),
                                resp_hdrs,
                                err_txt.as_bytes(),
                                "text/plain",
                            );
                        }
                        last_error = truncate_error(&err_txt);
                        let retryable = is_retryable_status(sc);
                        attempt.finish(if retryable {
                            "retryable_http_error"
                        } else {
                            "http_error"
                        });
                        if retryable {
                            self.key_balancer.record_key_failure(
                                &target.provider,
                                key,
                                Some(sc),
                                last_error.clone(),
                                route.cooldown_seconds,
                            );
                            provider_had_retryable_failure = true;
                            continue;
                        }
                        return Err((last_status, "upstream_error", last_error, None));
                    }
                    Err(e) => {
                        let is_timeout = e.is_timeout();
                        attempt.finish(if is_timeout {
                            "timeout"
                        } else {
                            "transport_error"
                        });
                        last_status = if is_timeout {
                            StatusCode::GATEWAY_TIMEOUT
                        } else {
                            StatusCode::BAD_GATEWAY
                        };
                        last_error = e.without_url().to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            Some(last_status.as_u16()),
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                    }
                }
            }

            if provider_had_retryable_failure {
                self.selector.record_failure(
                    &target.provider,
                    &target.model,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    route.cooldown_seconds,
                );
            }
        }

        if collector.is_active() {
            let err_json =
                serde_json::to_vec(&json!({"error":{"message": last_error}})).unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                &HeaderMap::new(),
                &err_json,
                "application/json",
            );
            let _ = collector.finish(
                &self.capture,
                last_status.as_u16(),
                started_at.elapsed().as_secs_f64() * 1000.0,
                max_attempts.saturating_sub(1) as u32,
            );
        }
        Err((last_status, "upstream_error", last_error, None))
    }

    pub async fn execute_jev(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_jev_with_path(None, headers, master, req_body)
            .await
    }

    pub async fn execute_jev_with_path(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let mut hdrs = headers.clone();
        apply_gemini_client_key(&mut hdrs);
        let req_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let client = match self.authenticate(&hdrs, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
                return openai_error_response(status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
            return openai_error_response(status, err_type, &msg);
        }
        match self
            .execute_decision_internal_with_path(
                client,
                req_body,
                None,
                None,
                Some(&hdrs),
                ingress_path,
            )
            .await
        {
            Ok(res) => {
                let mut http_resp = (StatusCode::OK, Json(res["body"].clone())).into_response();
                let kl = res["key_label"].as_str();
                attach_gateway_headers(
                    http_resp.headers_mut(),
                    res["request_id"].as_str().unwrap_or(""),
                    res["headers_provider"].as_str().unwrap_or(""),
                    res["headers_model"].as_str().unwrap_or(""),
                    res["fallbacks"].as_u64().unwrap_or(0) as u32,
                    kl,
                );
                http_resp
            }
            Err((status, err_type, msg, _)) => openai_error_response(status, err_type, &msg),
        }
    }

    /// Return OpenAI-compatible `/v1/models` list
    pub fn list_models_response(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Response {
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                return openai_error_response(status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            return openai_error_response(status, err_type, &msg);
        }

        let mut data: Vec<Value> = Vec::new();
        for m in self.config.models.iter().filter(|m| m.enabled) {
            if let Some(vk) = client.virtual_key() {
                if !vk.allowed_models.is_empty()
                    && !vk.allowed_models.iter().any(|a| a == "*" || a == &m.id)
                {
                    continue;
                }
            }
            let owners: Vec<&str> = m
                .targets
                .iter()
                .filter(|t| t.enabled)
                .map(|t| t.provider.as_str())
                .collect();
            data.push(json!({
                "id": m.id,
                "object": "model",
                "created": 0,
                "owned_by": owners.first().copied().unwrap_or("open-gateway"),
                "aliases": m.aliases,
                "providers": owners,
            }));
        }

        Json(json!({
            "object": "list",
            "data": data
        }))
        .into_response()
    }

    /// Fetch available models + optional metadata live from the upstream provider.
    pub async fn fetch_provider_models_live(
        &self,
        provider_name: &str,
    ) -> Result<(Vec<String>, HashMap<String, ProviderModelMeta>), String> {
        let Some(provider_cfg) = self.config.providers.get(provider_name) else {
            return Err(format!(
                "Provider '{}' not found in active saved config",
                provider_name
            ));
        };
        self.fetch_provider_models_live_config(provider_name, provider_cfg)
            .await
    }

    /// Fetch available models + optional metadata live using an explicit (e.g. unsaved draft) provider config.
    pub async fn fetch_provider_models_live_config(
        &self,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
    ) -> Result<(Vec<String>, HashMap<String, ProviderModelMeta>), String> {
        let keys = self
            .resolve_candidate_keys(provider_name, provider_cfg)
            .await?;
        let Some(first_key) = keys.first() else {
            return Err(format!(
                "No usable credential configured for provider '{}'",
                provider_name
            ));
        };

        let req = self
            .build_upstream_request(
                provider_cfg,
                first_key,
                UpstreamEndpoint::Models,
                "list",
                false,
            )
            .map_err(|e| e.to_string())?
            .timeout(Duration::from_secs(10));

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let parsed: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let mut models: Vec<String> = Vec::new();
                let mut metadata: HashMap<String, ProviderModelMeta> = HashMap::new();
                if let Some(arr) = parsed.get("data").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(id) = item.get("id").and_then(Value::as_str) {
                            models.push(id.to_string());
                            let meta = extract_openai_model_meta(item);
                            if meta.context_window.is_some()
                                || meta.input_cost_per_million.is_some()
                                || !meta.capabilities.is_empty()
                            {
                                metadata.insert(id.to_string(), meta);
                            }
                        }
                    }
                } else if let Some(arr) = parsed.get("models").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            let bare = name.strip_prefix("models/").unwrap_or(name).to_string();
                            models.push(bare.clone());
                            let meta = extract_gemini_model_meta(item);
                            if meta.context_window.is_some()
                                || meta.max_output_tokens.is_some()
                                || !meta.capabilities.is_empty()
                            {
                                metadata.insert(bare, meta);
                            }
                        }
                    }
                }

                if models.is_empty() {
                    Err("Upstream returned empty model list".to_string())
                } else {
                    models.sort();
                    models.dedup();
                    Ok((models, metadata))
                }
            }
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body = truncate_error(&resp.text().await.unwrap_or_default());
                Err(format!("HTTP {}: {}", code, body))
            }
            Err(e) => Err(format!("Connection failed: {}", e)),
        }
    }

    /// Discover available model IDs from a configured provider (live `/models` with catalog fallback)
    pub async fn discover_provider_models(&self, provider_name: &str) -> DiscoverModelsResult {
        if let Some(cfg) = self.config.providers.get(provider_name) {
            return self
                .discover_provider_models_config(provider_name, cfg)
                .await;
        }
        let catalog_models = catalog::catalog_models_for_provider(provider_name, "");
        DiscoverModelsResult {
            provider: provider_name.to_string(),
            source: "catalog".to_string(),
            models: catalog_models,
            error: Some(format!(
                "Provider '{}' not found in active saved config",
                provider_name
            )),
        }
    }

    /// Discover available model IDs using an explicit (e.g. unsaved draft) provider config.
    pub async fn discover_provider_models_config(
        &self,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
    ) -> DiscoverModelsResult {
        if provider_cfg.format == ProviderFormat::CloudflareClef {
            return DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "catalog".to_string(),
                models: clef::CLEF_STATIC_MODELS
                    .iter()
                    .map(|m| (*m).to_string())
                    .collect(),
                error: None,
            };
        }
        let catalog_models =
            catalog::catalog_models_for_provider(provider_name, &provider_cfg.base_url);

        match self
            .fetch_provider_models_live_config(provider_name, provider_cfg)
            .await
        {
            Ok((models, _)) => DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "live".to_string(),
                models,
                error: None,
            },
            Err(err) => DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "catalog".to_string(),
                models: catalog_models,
                error: Some(err),
            },
        }
    }

    pub fn list_provider_probe_keys(
        &self,
        provider: &str,
        pools: &HashMap<String, ApiKeyPool>,
    ) -> Option<Vec<ProviderProbeKey>> {
        let config = self.config.providers.get(provider)?;
        Some(
            key_balancer::diagnostic_keys(config, pools)
                .into_iter()
                .map(|key| key.metadata)
                .collect(),
        )
    }

    /// Test the saved credential at a particular index, or all saved credentials.
    /// Tests are independent of routing cooldowns, quota and rotation.
    pub async fn test_provider_keys(
        &self,
        provider: &str,
        pools: &HashMap<String, ApiKeyPool>,
        index: Option<usize>,
    ) -> Option<Vec<ProviderKeyProbeResult>> {
        use futures::{stream, StreamExt};

        let config = self.config.providers.get(provider)?;
        let mut targets = key_balancer::diagnostic_keys(config, pools);
        if let Some(index) = index {
            targets.retain(|target| target.metadata.key_index == index);
            if targets.is_empty() {
                return None;
            }
        }
        Some(
            stream::iter(targets.into_iter().map(|target| async move {
                let (outcome, result) = if target.missing_credential {
                    (
                        ProviderProbeOutcome::MissingCredential,
                        ProviderTestResult {
                            provider: provider.to_string(),
                            ok: false,
                            status_code: None,
                            latency_ms: 0.0,
                            message: "The saved key is empty or its secret variable is unavailable"
                                .into(),
                        },
                    )
                } else {
                    self.probe_provider_key(provider, config, &target.key).await
                };
                ProviderKeyProbeResult {
                    key: target.metadata,
                    result,
                    outcome,
                }
            }))
            .buffered(4)
            .collect()
            .await,
        )
    }

    /// Probe the selected routing key for existing clients of the provider test API.
    pub async fn test_provider(&self, provider_name: &str) -> ProviderTestResult {
        let Some(config) = self.config.providers.get(provider_name) else {
            return ProviderTestResult {
                provider: provider_name.to_string(),
                ok: false,
                status_code: None,
                latency_ms: 0.0,
                message: "Provider is absent from the active configuration".into(),
            };
        };
        self.test_provider_config(provider_name, config).await
    }

    /// Probe connectivity using an explicit (e.g. unsaved draft) provider configuration.
    pub async fn test_provider_config(
        &self,
        provider_name: &str,
        config: &LlmProviderConfig,
    ) -> ProviderTestResult {
        let keys = match self.resolve_candidate_keys(provider_name, config).await {
            Ok(keys) if !keys.is_empty() => keys,
            Ok(_) => {
                return ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok: false,
                    status_code: None,
                    latency_ms: 0.0,
                    message: "No credential configured for this provider".into(),
                };
            }
            Err(err) => {
                return ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok: false,
                    status_code: None,
                    latency_ms: 0.0,
                    message: err,
                };
            }
        };
        self.probe_provider_key(provider_name, config, &keys[0])
            .await
            .1
    }

    /// Probe connectivity with optional tiny-chat fallback when OpenAI-compatible providers return 404/405 on `GET /models`.
    pub async fn test_provider_config_with_model(
        &self,
        provider_name: &str,
        config: &LlmProviderConfig,
        test_model: Option<&str>,
    ) -> ProviderTestResult {
        let res = self.test_provider_config(provider_name, config).await;
        if res.ok
            || !matches!(res.status_code, Some(404 | 405))
            || config.format != ProviderFormat::Openai
        {
            return res;
        }
        let Some(model) = test_model.map(str::trim).filter(|m| !m.is_empty()) else {
            return res;
        };
        let Ok(keys) = self.resolve_candidate_keys(provider_name, config).await else {
            return res;
        };
        let Some(key) = keys.first() else {
            return res;
        };
        let Some(client) = self.probe_client.as_ref() else {
            return res;
        };
        let started = Instant::now();
        let req_res = self
            .build_upstream_request(config, key, UpstreamEndpoint::Chat, model, false)
            .and_then(|rb| {
                let body = serde_json::json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "hi"}],
                    "max_tokens": 1
                });
                Ok(rb.json(&body).timeout(Duration::from_secs(10)).build()?)
            });
        let Ok(request) = req_res else {
            return res;
        };
        match client.execute(request).await {
            Ok(resp) => {
                let status = resp.status();
                let ok = status.is_success();
                let message = if ok {
                    "Upstream chat endpoint responded".to_string()
                } else {
                    format!("Upstream chat endpoint returned HTTP {}", status.as_u16())
                };
                ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok,
                    status_code: Some(status.as_u16()),
                    latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                    message,
                }
            }
            Err(_) => res,
        }
    }

    async fn probe_provider_key(
        &self,
        provider: &str,
        config: &LlmProviderConfig,
        key: &ResolvedProviderKey,
    ) -> (ProviderProbeOutcome, ProviderTestResult) {
        use ProviderProbeOutcome::*;

        if config.format == ProviderFormat::CloudflareClef {
            let has_acct = key.account_id.is_some() || config.base_url.contains("/accounts/");
            let has_key = key.secret.is_some();
            let (outcome, message) = if !has_key {
                (
                    MissingCredential,
                    "Cloudflare API token is missing or unresolved",
                )
            } else if !has_acct {
                (
                    RequestError,
                    "Cloudflare account_id is missing for this key",
                )
            } else {
                (
                    Connected,
                    "Cloudflare Clef account_id and API token configured (models endpoint skipped)",
                )
            };
            return (
                outcome,
                ProviderTestResult {
                    provider: provider.to_string(),
                    ok: matches!(outcome, Connected),
                    status_code: None,
                    latency_ms: 0.0,
                    message: message.into(),
                },
            );
        }

        let started = Instant::now();
        let result = self
            .build_upstream_request(config, key, UpstreamEndpoint::Models, "test", false)
            .and_then(|request| Ok(request.timeout(Duration::from_secs(10)).build()?));
        let (outcome, status, message) = match (self.probe_client.as_ref(), result) {
            (Some(client), Ok(request)) => match client.execute(request).await {
                Ok(mut response) => {
                    let status = response.status();
                    let rejected_google_key = status == StatusCode::BAD_REQUEST
                        && config.format == ProviderFormat::Gemini
                        && google_key_rejected(&mut response).await;
                    let (outcome, message) = match status {
                        code if code.is_success() => {
                            (Connected, "Upstream models endpoint responded")
                        }
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                            (Rejected, "Credential or access rejected by upstream")
                        }
                        _ if rejected_google_key => (Rejected, "Google rejected the API key"),
                        StatusCode::TOO_MANY_REQUESTS => {
                            (RateLimited, "Rate limited or quota reached")
                        }
                        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                            (Unavailable, "Upstream models endpoint is unavailable")
                        }
                        code if code.is_redirection() => {
                            (RequestError, "Upstream models endpoint redirected")
                        }
                        code if code.is_server_error() => (Unavailable, "Upstream service error"),
                        _ => (RequestError, "Upstream rejected the models request"),
                    };
                    (outcome, Some(status.as_u16()), message)
                }
                Err(error) if error.is_timeout() => (Timeout, None, "Upstream request timed out"),
                Err(_) => (
                    NetworkError,
                    None,
                    "Could not connect to the upstream provider",
                ),
            },
            _ => (
                RequestError,
                None,
                "Could not build the provider probe request",
            ),
        };
        (
            outcome,
            ProviderTestResult {
                provider: provider.to_string(),
                ok: matches!(outcome, Connected),
                status_code: status,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                message: message.into(),
            },
        )
    }

    pub(crate) fn record_live_session_usage(
        &self,
        client: &AuthenticatedClient,
        quota: Option<UpstreamQuotaCharge>,
        entry: NewUsageLog,
        usage: UsageInfo,
        audio_seconds: Option<(f64, f64)>,
    ) {
        if let Some(q) = quota {
            q.finish(&self.storage, usage.normalize());
        }
        self.record_completion(client, None, entry, None, None, audio_seconds, None);
    }

    fn record_completed_usage(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
    ) {
        self.record_completed_usage_with_capture(client, reservation, entry, None);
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

    fn record_completed_usage_with_capture(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
        capture_id: Option<String>,
    ) {
        self.record_completion(client, reservation, entry, capture_id, None, None, None);
    }

    fn record_completion(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
        capture_id: Option<String>,
        saved_cost_usd: Option<f64>,
        audio_seconds: Option<(f64, f64)>,
        tool_loop: Option<&Value>,
    ) {
        self.metrics.record_llm_usage(
            &entry.requested_model,
            &entry.resolved_provider,
            entry.status_code,
            entry.prompt_tokens,
            entry.completion_tokens,
            entry.fallback_count > 0,
        );

        if let Some(vk) = client.virtual_key() {
            record_spend(&self.storage, &vk.id, entry.cost_usd, reservation);
            if entry.total_tokens > 0 {
                if let Ok(mut rl) = self.rate_limiter.lock() {
                    if let Some(q) = rl.get_mut(&vk.id) {
                        q.push_back((Instant::now(), entry.total_tokens));
                    }
                }
            }
        }

        let _ = self.storage.insert_usage_log_with_metadata(
            &entry,
            saved_cost_usd,
            audio_seconds,
            tool_loop,
        );
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: entry.request_id,
            timestamp: now_iso(),
            gateway: entry.gateway,
            combo: entry.requested_model,
            provider: entry.resolved_provider,
            model: entry.resolved_model,
            status: entry.status_code,
            prompt_tokens: entry.prompt_tokens,
            completion_tokens: entry.completion_tokens,
            total_tokens: entry.total_tokens,
            cost_usd: entry.cost_usd,
            saved_cost_usd,
            latency_ms: entry.latency_ms,
            error: entry.error_message,
            captured: capture_id.is_some(),
            capture_id,
        });
    }

    /// Expose ordered targets for testing/diagnostics
    pub fn resolve_targets_for_test(&self, model: &str) -> anyhow::Result<Vec<ResolvedTarget>> {
        self.selector.resolve_targets(model).map(|r| r.targets)
    }
}

#[derive(Debug, Clone, Copy)]
enum UpstreamEndpoint {
    Chat,
    Decisions,
    Embeddings,
    EmbeddingsBatch,
    Jev,
    CloudflareClef,
    Models,
}

fn attach_gateway_headers(
    headers: &mut HeaderMap,
    request_id: &str,
    provider: &str,
    model: &str,
    fallbacks: u32,
    key_label: Option<&str>,
) {
    if let Ok(v) = HeaderValue::from_str(request_id) {
        headers.insert(HeaderName::from_static("x-open-gateway-request-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(provider) {
        headers.insert(HeaderName::from_static("x-open-gateway-provider"), v);
    }
    if let Ok(v) = HeaderValue::from_str(model) {
        headers.insert(HeaderName::from_static("x-open-gateway-model"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&fallbacks.to_string()) {
        headers.insert(HeaderName::from_static("x-open-gateway-fallbacks"), v);
    }
    if let Some(label) = key_label {
        if let Ok(v) = HeaderValue::from_str(label) {
            headers.insert(HeaderName::from_static("x-open-gateway-key-label"), v);
        }
    }
}

// Interpret a small structured error, never return provider text to the browser.
async fn google_key_rejected(response: &mut reqwest::Response) -> bool {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= 8192 => body.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return false,
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return false;
    };
    value["error"]["details"].as_array().is_some_and(|details| {
        details
            .iter()
            .any(|detail| detail["reason"] == "API_KEY_INVALID")
    })
}

/// Remove the credential actually sent upstream, whatever its format.
fn redact_known_secret(body: String, secret: Option<&str>) -> String {
    match secret.map(str::trim).filter(|s| s.len() >= 8) {
        Some(secret) => body.replace(secret, "[REDACTED_API_KEY]"),
        None => body,
    }
}

/// Redact Google API keys, OAuth tokens, and `key=` query parameters from error text.
pub fn redact_gemini_secrets(input: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;

    static AIZA_RE: OnceLock<Regex> = OnceLock::new();
    static YA29_RE: OnceLock<Regex> = OnceLock::new();
    static KEY_PARAM_RE: OnceLock<Regex> = OnceLock::new();

    let aiza = AIZA_RE.get_or_init(|| Regex::new(r"AIza[0-9A-Za-z_-]{30,}").unwrap());
    let ya29 = YA29_RE.get_or_init(|| Regex::new(r"ya29\.[0-9A-Za-z._-]+").unwrap());
    let key_param =
        KEY_PARAM_RE.get_or_init(|| Regex::new(r#"(?i)(^|[?&\s"'])(key=)([^&\s"'<>]+)"#).unwrap());

    let step1 = aiza.replace_all(input, "[REDACTED_API_KEY]");
    let step2 = ya29.replace_all(&step1, "[REDACTED_OAUTH_TOKEN]");
    key_param
        .replace_all(&step2, "${1}${2}[REDACTED]")
        .into_owned()
}

/// Extract diagnostic `error.status`/`error.message` from a Gemini upstream error body and redact secrets.
pub fn sanitize_gemini_error_body(status_code: u16, raw_body: &str) -> String {
    let trimmed = raw_body.trim();
    if trimmed.is_empty() {
        return format!("Gemini upstream returned HTTP {}", status_code);
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let err_obj = val.get("error").or_else(|| {
            val.as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.get("error"))
        });
        if let Some(err) = err_obj {
            let status = err
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(msg) = message {
                let redacted_msg = redact_gemini_secrets(msg);
                let formatted = match status {
                    Some(st) => format!(
                        "Gemini upstream HTTP {} ({}): {}",
                        status_code, st, redacted_msg
                    ),
                    None => format!("Gemini upstream HTTP {}: {}", status_code, redacted_msg),
                };
                return truncate_error(&formatted);
            }
        }
    }

    let redacted_raw = redact_gemini_secrets(trimmed);
    truncate_error(&format!(
        "Gemini upstream HTTP {}: {}",
        status_code,
        redacted_raw.trim()
    ))
}

fn truncate_error(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= 500 {
        trimmed.to_string()
    } else {
        let mut idx = 500;
        while idx > 0 && !trimmed.is_char_boundary(idx) {
            idx -= 1;
        }
        format!("{}…", &trimmed[..idx])
    }
}

fn client_display_name(client: &AuthenticatedClient) -> String {
    match client {
        AuthenticatedClient::VirtualKey(vk) => vk.name.clone(),
        AuthenticatedClient::Master => "master".to_string(),
        AuthenticatedClient::Retail => "retail".to_string(),
        AuthenticatedClient::Anonymous => "anonymous".to_string(),
    }
}

fn parse_per_token_price(v: Option<&Value>) -> Option<f64> {
    let raw = v?;
    let per_tok = if let Some(n) = raw.as_f64() {
        n
    } else {
        raw.as_str()?.parse::<f64>().ok()?
    };
    if per_tok >= 0.0 {
        Some(per_tok * 1_000_000.0)
    } else {
        None
    }
}

fn extract_openai_model_meta(item: &Value) -> ProviderModelMeta {
    let context_window = item
        .get("context_length")
        .or_else(|| item.get("context_window"))
        .or_else(|| item.get("max_input_tokens"))
        .and_then(Value::as_u64);
    let max_output_tokens = item
        .get("top_provider")
        .and_then(|tp| tp.get("max_completion_tokens"))
        .or_else(|| item.get("max_output_tokens"))
        .and_then(Value::as_u64);
    let input_cost_per_million = item
        .get("pricing")
        .and_then(|p| parse_per_token_price(p.get("prompt").or_else(|| p.get("input"))));
    let output_cost_per_million = item
        .get("pricing")
        .and_then(|p| parse_per_token_price(p.get("completion").or_else(|| p.get("output"))));
    let mut capabilities = Vec::new();
    if let Some(mods) = item
        .get("architecture")
        .and_then(|a| a.get("input_modalities"))
        .and_then(Value::as_array)
    {
        for m in mods {
            if let Some(s) = m.as_str() {
                capabilities.push(s.to_string());
            }
        }
    }
    ProviderModelMeta {
        context_window,
        max_output_tokens,
        input_cost_per_million,
        output_cost_per_million,
        capabilities,
    }
}

fn extract_gemini_model_meta(item: &Value) -> ProviderModelMeta {
    let context_window = item.get("inputTokenLimit").and_then(Value::as_u64);
    let max_output_tokens = item.get("outputTokenLimit").and_then(Value::as_u64);
    let capabilities = item
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ProviderModelMeta {
        context_window,
        max_output_tokens,
        input_cost_per_million: None,
        output_cost_per_million: None,
        capabilities,
    }
}

/// Mount LLM Router endpoints when `config.llm.enabled` is true
pub fn add_llm_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.llm.enabled {
        return app;
    }

    let prefix = config.llm.base_path();
    info!("  LLM Router endpoints at {}/*", prefix);

    app.route(&format!("{}/models", prefix), get(models_handler))
        .route(
            &format!("{}/models/:model_action", prefix),
            any(gemini_handler),
        )
        .route(
            &format!("{}/chat/completions", prefix),
            post(chat_completions_handler),
        )
        .route(&format!("{}/embeddings", prefix), post(embeddings_handler))
        .route(
            &format!("{}/decisions", prefix),
            post(gemini_decisions_handler),
        )
        .route(&format!("{}/messages", prefix), post(messages_handler))
        .route(&format!("{}/jev/decide", prefix), post(jev_decide_handler))
        .route(&format!("{}/systemone", prefix), post(jev_decide_handler))
}

/// Check if an incoming request path targets the LLM Router endpoints
pub fn is_llm_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.llm.enabled {
        return false;
    }
    let prefix = config.llm.base_path();
    path == format!("{}/models", prefix)
        || path == format!("{}/chat/completions", prefix)
        || path == format!("{}/embeddings", prefix)
        || path == format!("{}/decisions", prefix)
        || path == format!("{}/messages", prefix)
        || path == format!("{}/jev/decide", prefix)
        || path == format!("{}/systemone", prefix)
        || path
            .strip_prefix(&format!("{}/models/", prefix))
            .is_some_and(|segment| {
                !segment.contains('/')
                    && percent_encoding::percent_decode_str(segment)
                        .decode_utf8()
                        .is_ok_and(|decoded| gemini_model_and_action(&decoded).is_some())
            })
}

pub(crate) fn gemini_model_and_action(segment: &str) -> Option<(&str, bool)> {
    let (model, action) = segment.rsplit_once(':')?;
    if model.is_empty() {
        return None;
    }
    match action {
        "generateContent" => Some((model, false)),
        "streamGenerateContent" => Some((model, true)),
        _ => None,
    }
}

pub(crate) async fn handle_gemini_with(
    llm: &LlmRouter,
    state: &AppState,
    model_action: &str,
    request: Request,
) -> Response {
    let Some((model, stream)) = gemini_model_and_action(model_action) else {
        return crate::handlers::proxy_handler(State(state.clone()), request)
            .await
            .into_response();
    };
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let ingress = IngressFormat::Gemini;
    let ingress_path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| request.uri().path().to_string());
    let mut headers = request.headers().clone();
    let body = match axum::body::Bytes::from_request(request, state).await {
        Ok(body) => body,
        Err(error) => {
            return format_error_response(
                ingress,
                error.status(),
                "invalid_request_error",
                &error.body_text(),
            )
        }
    };
    let payload = match serde_json::from_slice::<serde_json::Map<String, Value>>(&body) {
        Ok(payload) => payload,
        Err(_) => {
            return format_error_response(
                ingress,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Expected a Gemini JSON object",
            )
        }
    };
    apply_gemini_client_key(&mut headers);
    llm.execute_chat_with_path(
        ingress,
        Some(&ingress_path),
        &headers,
        &state.master_access_token,
        json!({"model": model, "stream": stream, "native_payload": payload}),
    )
    .await
}

async fn gemini_handler(
    State(state): State<AppState>,
    Path(model_action): Path<String>,
    request: Request,
) -> Response {
    handle_gemini_with(&state.llm, &state, &model_action, request).await
}

fn apply_gemini_client_key(headers: &mut HeaderMap) {
    if !headers.contains_key("x-api-key") {
        if let Some(key) = headers.get("x-goog-api-key").cloned() {
            headers.insert("x-api-key", key);
        }
    }
}

pub(crate) async fn handle_decisions_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    handle_jev_decide_with_path(llm, master, ingress_path, headers, body).await
}

async fn gemini_decisions_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_decisions_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_models_with(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    headers: HeaderMap,
) -> Response {
    if let (Some(shop), Some(raw)) = (&llm.shop, shop::token(&headers)) {
        return match shop.models(raw).await {
            Ok(ids) => Json(json!({"object":"list","data":ids.iter().filter(|id|llm.selector.resolve_targets(id).is_ok()).map(|id|json!({"object":"model","id":id,"owned_by":"ai-shop"})).collect::<Vec<_>>() })).into_response(),
            Err(response) => response,
        };
    }
    llm.list_models_response(&headers, master)
}

async fn models_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    handle_models_with(&state.llm, &state.master_access_token, headers).await
}

pub(crate) async fn handle_chat_completions_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let bypass = response_cache::request_directive(&headers).eq_ignore_ascii_case("bypass");
    let mut response = handle_openai_chat(llm, master, ingress_path, headers, body).await;
    if bypass {
        response
            .headers_mut()
            .insert("x-og-cache", HeaderValue::from_static("bypass"));
    }
    response
}

async fn handle_openai_chat(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    if let (Some(shop), Some(raw)) = (&llm.shop, shop::token(&headers)) {
        if let Some(model) = parsed.get("model").and_then(Value::as_str) {
            if llm.selector.is_auto_model(model) {
                return openai_error_response(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "Auto routing requires a gateway master token or virtual key",
                );
            }
        }
        if let Some(route) = parsed["model"]
            .as_str()
            .and_then(|model| llm.resolve_targets_or_empty_gateway_msg(model).ok())
        {
            if let Err((status, kind, message)) = llm.mcp_loop_config(
                &route,
                IngressFormat::OpenAi,
                &AuthenticatedClient::Retail,
                parsed.get("mcp").cloned(),
                true,
            ) {
                return openai_error_response(status, kind, message);
            }
        }
        let id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let mut request = parsed;
        let hold = match shop.reserve(raw, &id, &mut request).await {
            Ok(h) => h,
            Err(response) => return response,
        };
        let router = llm.clone();
        let req_hdrs = headers.clone();
        let shop_path = ingress_path.unwrap_or("/v1/chat/completions").to_string();
        return tokio::spawn(async move {
            router
                .execute_chat_inner(
                    IngressFormat::OpenAi,
                    &req_hdrs,
                    &shop_path,
                    AuthenticatedClient::Retail,
                    request,
                    true,
                    Some(hold),
                )
                .await
        })
        .await
        .unwrap_or_else(|_| {
            openai_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Request interrupted",
            )
        });
    }
    llm.execute_chat_with_path(
        IngressFormat::OpenAi,
        ingress_path,
        &headers,
        master,
        parsed,
    )
    .await
}

async fn chat_completions_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_chat_completions_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_messages_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return format_error_response(
                IngressFormat::Anthropic,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_chat_with_path(
        IngressFormat::Anthropic,
        ingress_path,
        &headers,
        master,
        parsed,
    )
    .await
}

async fn messages_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_messages_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_embeddings_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_embeddings_with_path(ingress_path, &headers, master, parsed)
        .await
}

async fn embeddings_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_embeddings_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

pub(crate) async fn handle_jev_decide_with_path(
    llm: &LlmRouter,
    master: &MasterAccessTokenConfig,
    ingress_path: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    llm.execute_jev_with_path(ingress_path, &headers, master, parsed)
        .await
}

async fn jev_decide_handler(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    handle_jev_decide_with_path(
        &state.llm,
        &state.master_access_token,
        Some(path),
        headers,
        body,
    )
    .await
}

/// Result of discovering models from an upstream provider
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscoverModelsResult {
    pub provider: String,
    /// "live" or "catalog"
    pub source: String,
    pub models: Vec<String>,
    pub error: Option<String>,
}

/// Resolve literal API keys or `$ENV_VAR` / `${ENV_VAR}` references at runtime
pub fn resolve_env_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(var_name) = trimmed
        .strip_prefix("${")
        .and_then(|s| s.strip_suffix('}'))
        .or_else(|| trimmed.strip_prefix('$'))
    {
        let key_name = var_name.trim();
        if key_name.is_empty()
            || !key_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Some(trimmed.to_string());
        }
        return std::env::var(key_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
    Some(trimmed.to_string())
}

/// Helper used by `master_access_token_guard` or tests
pub fn dummy_body_response() -> Body {
    Body::empty()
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
