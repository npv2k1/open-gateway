//! Unified MCP Gateway module
//!
//! Aggregates multiple upstream MCP HTTP/SSE servers behind a single JSON-RPC 2.0
//! endpoint (`/mcp`), providing:
//! - Per-server multi-key load balancing (`round_robin`, `weight`, `random`) & failover
//! - Parallel `tools/list`, `resources/list`, and `prompts/list` tool/capability merging
//! - Prefix namespacing & allow/deny tool filtering
//! - Session initialization & SSE/JSON upstream transport handling

pub mod code_mode;
pub mod codemode;
pub mod combo;
pub mod oauth_server;
pub mod sandbox_js;
mod ts_types;

pub use combo::McpCallContext;

use crate::api_key::SharedApiKeySelector;
use crate::capture::{redact::redact_headers, CaptureCollector, CaptureService};
use crate::config::{
    ApiKeyStrategy, GatewayConfig, McpGatewayConfig, McpServerConfig, McpWorkflowConfig,
    ProviderApiKeyConfig,
};
use crate::llm::resolve_env_value;
use crate::llm::selector::is_retryable_status;
use crate::llm::types::{openai_error_response, AuthenticatedClient};
use crate::storage::{McpToolCallLog, Storage};
use crate::AppState;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::future::join_all;
use rand::Rng;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Resolved credential selected for an upstream MCP server request
#[derive(Debug, Clone)]
pub struct ResolvedMcpKey {
    pub key_index: Option<usize>,
    pub label: String,
    pub secret: Option<String>,
    pub header_name: String,
    pub header_prefix: String,
    pub query_param_name: Option<String>,
    pub oauth_connection_id: Option<String>,
    pub oauth_extra_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
struct McpKeyRuntimeState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_status: Option<u16>,
    last_error: Option<String>,
    total_requests: u64,
    total_failures: u64,
}

/// Masked per-key health snapshot for Dashboard diagnostics
#[derive(Debug, Clone, Serialize)]
pub struct McpKeyHealthSnapshot {
    pub server: String,
    pub key_index: usize,
    pub label: String,
    pub key_hint: String,
    pub weight: u32,
    pub enabled: bool,
    pub healthy: bool,
    pub cooldown_remaining_secs: u64,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
}

/// Manages per-MCP-server API key rotation and per-key cooldowns
pub struct McpKeyBalancer {
    rr_counters: HashMap<String, AtomicUsize>,
    states: RwLock<HashMap<(String, usize), McpKeyRuntimeState>>,
}

impl McpKeyBalancer {
    pub fn new(config: &McpGatewayConfig) -> Self {
        let mut rr_counters = HashMap::new();
        for name in config.servers.keys() {
            rr_counters.insert(name.clone(), AtomicUsize::new(0));
        }
        Self {
            rr_counters,
            states: RwLock::new(HashMap::new()),
        }
    }

    /// Return ordered candidate keys for `server_name`
    pub fn candidate_keys(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        pools: &HashMap<String, SharedApiKeySelector>,
    ) -> Vec<ResolvedMcpKey> {
        if !server.api_keys.is_empty() {
            let now = Instant::now();
            let states = self.states.read().ok();
            let mut healthy: Vec<(usize, &ProviderApiKeyConfig, String)> = Vec::new();
            let mut cooled: Vec<(usize, &ProviderApiKeyConfig, String, Instant)> = Vec::new();

            for (idx, k) in server.api_keys.iter().enumerate() {
                if !k.enabled {
                    continue;
                }
                let Some(secret) = resolve_env_value(&k.key) else {
                    continue;
                };
                let until = states
                    .as_ref()
                    .and_then(|s| s.get(&(server_name.to_string(), idx)))
                    .and_then(|st| st.cooldown_until)
                    .filter(|u| *u > now);
                if let Some(u) = until {
                    cooled.push((idx, k, secret, u));
                } else {
                    healthy.push((idx, k, secret));
                }
            }

            if healthy.is_empty() && cooled.is_empty() {
                return vec![ResolvedMcpKey {
                    key_index: None,
                    label: "unresolved".to_string(),
                    secret: None,
                    header_name: server.auth_header.clone(),
                    header_prefix: server.auth_prefix.clone(),
                    query_param_name: None,
                    oauth_connection_id: None,
                    oauth_extra_headers: Vec::new(),
                }];
            }

            match server.key_strategy {
                ApiKeyStrategy::RoundRobin => {
                    if !healthy.is_empty() {
                        let offset = self
                            .rr_counters
                            .get(server_name)
                            .map(|c| c.fetch_add(1, Ordering::Relaxed) % healthy.len())
                            .unwrap_or(0);
                        healthy.rotate_left(offset);
                    }
                }
                ApiKeyStrategy::Weight => {
                    healthy = weighted_order_mcp_keys(healthy);
                }
                ApiKeyStrategy::Random => {
                    let mut rng = rand::thread_rng();
                    for i in (1..healthy.len()).rev() {
                        let j = rng.gen_range(0..=i);
                        healthy.swap(i, j);
                    }
                }
            }

            cooled.sort_by_key(|(_, _, _, u)| *u);

            let make_item = |idx: usize, k: &ProviderApiKeyConfig, secret: String| ResolvedMcpKey {
                key_index: Some(idx),
                label: key_label(idx, k),
                secret: Some(secret),
                header_name: server.auth_header.clone(),
                header_prefix: server.auth_prefix.clone(),
                query_param_name: None,
                oauth_connection_id: None,
                oauth_extra_headers: Vec::new(),
            };

            let mut out: Vec<ResolvedMcpKey> = healthy
                .into_iter()
                .map(|(i, k, s)| make_item(i, k, s))
                .collect();
            out.extend(cooled.into_iter().map(|(i, k, s, _)| make_item(i, k, s)));
            return out;
        }

        if let Some(pool_name) = &server.api_key_pool {
            if let Some(sel) = pools.get(pool_name) {
                let attempts = sel.len().max(1);
                let mut seen = Vec::with_capacity(attempts);
                for _ in 0..attempts {
                    if let Some(raw) = sel.get_key() {
                        if let Some(secret) = resolve_env_value(raw) {
                            if !seen.iter().any(|s: &ResolvedMcpKey| {
                                s.secret.as_deref() == Some(secret.as_str())
                            }) {
                                seen.push(ResolvedMcpKey {
                                    key_index: None,
                                    label: format!("pool:{}", pool_name),
                                    secret: Some(secret),
                                    header_name: sel.header_name.clone(),
                                    header_prefix: if sel
                                        .header_name
                                        .eq_ignore_ascii_case("authorization")
                                    {
                                        "Bearer ".to_string()
                                    } else {
                                        String::new()
                                    },
                                    query_param_name: sel.query_param_name.clone(),
                                    oauth_connection_id: None,
                                    oauth_extra_headers: Vec::new(),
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

        let secret = server.api_key.as_deref().and_then(resolve_env_value);
        vec![ResolvedMcpKey {
            key_index: None,
            label: if secret.is_some() {
                "default".to_string()
            } else {
                "keyless".to_string()
            },
            secret,
            header_name: server.auth_header.clone(),
            header_prefix: server.auth_prefix.clone(),
            query_param_name: None,
            oauth_connection_id: None,
            oauth_extra_headers: Vec::new(),
        }]
    }

    pub fn record_success(&self, server: &str, key_index: Option<usize>) {
        let Some(idx) = key_index else {
            return;
        };
        if let Ok(mut states) = self.states.write() {
            let entry = states.entry((server.to_string(), idx)).or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_status = Some(200);
            entry.last_error = None;
            entry.total_requests += 1;
        }
    }

    pub fn record_failure(
        &self,
        server: &str,
        key_index: Option<usize>,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        let Some(idx) = key_index else {
            return;
        };
        if let Ok(mut states) = self.states.write() {
            let entry = states.entry((server.to_string(), idx)).or_default();
            entry.consecutive_failures += 1;
            entry.total_requests += 1;
            entry.total_failures += 1;
            entry.last_status = status;
            entry.last_error = Some(error);
            if cooldown_secs > 0 {
                entry.cooldown_until = Some(Instant::now() + Duration::from_secs(cooldown_secs));
            }
        }
    }

    pub fn reset_cooldown(&self, server: Option<&str>) {
        if let Ok(mut states) = self.states.write() {
            for ((s, _), st) in states.iter_mut() {
                if server.map(|x| x == s).unwrap_or(true) {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    pub fn health_snapshot(&self, config: &McpGatewayConfig) -> Vec<McpKeyHealthSnapshot> {
        let now = Instant::now();
        let states = self.states.read().ok();
        let mut out = Vec::new();
        let mut server_names: Vec<&String> = config.servers.keys().collect();
        server_names.sort();

        for s_name in server_names {
            let srv = &config.servers[s_name];
            for (idx, k) in srv.api_keys.iter().enumerate() {
                let st = states.as_ref().and_then(|s| s.get(&(s_name.clone(), idx)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);
                out.push(McpKeyHealthSnapshot {
                    server: s_name.clone(),
                    key_index: idx,
                    label: key_label(idx, k),
                    key_hint: mask_hint(&k.key),
                    weight: k.weight,
                    enabled: k.enabled,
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
}

fn key_label(idx: usize, k: &ProviderApiKeyConfig) -> String {
    k.label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("key#{}", idx + 1))
}

fn mask_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('$') {
        return trimmed.to_string();
    }
    if trimmed.len() <= 8 {
        return "••••".to_string();
    }
    format!("{}…{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
}

fn weighted_order_mcp_keys(
    mut items: Vec<(usize, &ProviderApiKeyConfig, String)>,
) -> Vec<(usize, &ProviderApiKeyConfig, String)> {
    let mut rng = rand::thread_rng();
    let mut ordered = Vec::with_capacity(items.len());
    while !items.is_empty() {
        let total_w: u32 = items.iter().map(|(_, k, _)| k.weight.max(1)).sum();
        let pick = rng.gen_range(0..total_w);
        let mut acc = 0u32;
        let mut chosen_idx = 0;
        for (i, (_, k, _)) in items.iter().enumerate() {
            acc += k.weight.max(1);
            if pick < acc {
                chosen_idx = i;
                break;
            }
        }
        ordered.push(items.remove(chosen_idx));
    }
    ordered
}

/// Summary status for a single upstream MCP server during tool discovery
#[derive(Debug, Clone, Serialize)]
pub struct McpServerStatus {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub tool_prefix: String,
    pub ok: bool,
    pub tools_count: usize,
    pub total_tools_count: usize,
    pub latency_ms: f64,
    pub key_label: Option<String>,
    pub error: Option<String>,
}

/// Single aggregated tool exposed by the MCP Gateway (Dashboard sees all tools + `enabled` policy flag)
#[derive(Debug, Clone, Serialize)]
pub struct AggregatedToolInfo {
    pub name: String,
    pub original_name: String,
    pub server: String,
    pub enabled: bool,
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(rename = "outputSchema", skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Snapshot returned by `/_gateway/api/mcp/tools`
#[derive(Debug, Clone, Serialize)]
pub struct McpToolsSnapshot {
    pub servers: Vec<McpServerStatus>,
    pub tools: Vec<AggregatedToolInfo>,
}

/// Detailed live inspection result returned by `/_gateway/api/mcp/servers/inspect`
#[derive(Debug, Clone, Serialize)]
pub struct McpServerInspectResult {
    pub ok: bool,
    pub server: String,
    pub url: String,
    pub latency_ms: f64,
    pub key_label: Option<String>,
    pub protocol_version: Option<String>,
    pub server_info: Option<Value>,
    pub capabilities: Option<Value>,
    pub tools: Vec<AggregatedToolInfo>,
    pub enabled_tools_count: usize,
    pub resources_count: usize,
    pub prompts_count: usize,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_discovery: Option<crate::oauth::McpOAuthProbeResult>,
}

/// Direct tool invocation result for the Dashboard tester
#[derive(Debug, Clone, Serialize)]
pub struct McpToolCallResult {
    pub ok: bool,
    pub server: String,
    pub original_tool: String,
    pub key_label: Option<String>,
    pub latency_ms: f64,
    pub result: Option<Value>,
    pub error: Option<String>,
}

/// Core Unified MCP Gateway coordinating key load balancing and tool aggregation
pub struct McpGateway {
    config: McpGatewayConfig,
    api_key_selectors: HashMap<String, SharedApiKeySelector>,
    key_balancer: Arc<McpKeyBalancer>,
    client: reqwest::Client,
    /// `aggregated_tool_name -> (server_name, original_tool_name)`
    tool_route_cache: RwLock<HashMap<String, (String, String)>>,
    /// Cached upstream `Mcp-Session-Id` per `(server_name, key_label)`
    session_ids: RwLock<HashMap<(String, String), String>>,
    tool_schemas: RwLock<HashMap<String, CachedTools>>,
    oauth: Option<Arc<crate::oauth::OAuthManager>>,
    capture: Option<Arc<CaptureService>>,
    /// Tool call log sink (`None` disables logging)
    storage: Option<Arc<Storage>>,
    /// Limits code mode executions running at once
    code_mode_runs: tokio::sync::Semaphore,
    /// Program started as the code mode sandbox
    sandbox_program: std::path::PathBuf,
}

struct CachedTools {
    fetched: Instant,
    tools: Vec<AggregatedToolInfo>,
}

impl McpGateway {
    pub fn new(
        config: McpGatewayConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
    ) -> Self {
        let key_balancer = Arc::new(McpKeyBalancer::new(&config));
        let client = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10
                    || attempt
                        .previous()
                        .last()
                        .is_some_and(|url| url.origin() != attempt.url().origin())
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            api_key_selectors,
            key_balancer,
            client,
            tool_route_cache: RwLock::new(HashMap::new()),
            session_ids: RwLock::new(HashMap::new()),
            tool_schemas: RwLock::new(HashMap::new()),
            oauth: None,
            capture: None,
            storage: None,
            code_mode_runs: tokio::sync::Semaphore::new(code_mode::MAX_EXECUTIONS),
            sandbox_program: sandbox_js::default_program(),
        }
    }

    /// Record tool calls in `storage` (when `log_tool_calls` is on)
    pub fn with_storage(mut self, storage: Arc<Storage>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Use another program as the code mode sandbox; for callers that are not `open-gateway`
    pub fn with_sandbox_program(mut self, program: impl Into<std::path::PathBuf>) -> Self {
        self.sandbox_program = program.into();
        self
    }

    pub fn config(&self) -> &McpGatewayConfig {
        &self.config
    }

    /// Workflow name when `tool_name` is a saved workflow tool (`<prefix>__<name>`)
    fn workflow_name<'a>(&self, tool_name: &'a str) -> Option<&'a str> {
        if !self.config.codemode.enabled {
            return None;
        }
        let (prefix, name) = tool_name.split_once("__")?;
        (prefix == self.config.codemode.workflow_prefix.trim()
            && self.config.workflows.contains_key(name))
        .then_some(name)
    }

    fn is_runner_tool(&self, tool_name: &str) -> bool {
        self.config.codemode.enabled
            && self.config.codemode.expose_runner
            && tool_name == self.config.codemode.runner_tool
    }

    /// Whether `tool_name` is a workflow tool, the ad-hoc runner or a code mode tool
    pub fn is_codemode_tool(&self, tool_name: &str) -> bool {
        self.workflow_name(tool_name).is_some()
            || self.is_runner_tool(tool_name)
            || code_mode::is_code_mode_tool(tool_name)
    }

    fn record_call(
        &self,
        ctx: &McpCallContext,
        call_id: &str,
        tool: &str,
        arguments: &Value,
        outcome: &Result<McpToolCallResult, String>,
        latency_ms: f64,
    ) {
        if !self.config.log_tool_calls {
            return;
        }
        let Some(storage) = &self.storage else {
            return;
        };
        let (server, original_tool, key_label, ok, error, result_preview) = match outcome {
            Ok(r) => {
                let tool_err = r.result.as_ref().filter(|v| codemode::result_is_error(v));
                (
                    r.server.clone(),
                    r.original_tool.clone(),
                    r.key_label.clone(),
                    r.ok && tool_err.is_none(),
                    r.error.clone().or_else(|| {
                        tool_err.map(|v| truncate_chars(&codemode::extract_text(v), 500))
                    }),
                    r.result
                        .as_ref()
                        .map(|v| truncate_chars(&v.to_string(), 2000)),
                )
            }
            Err(e) => (
                String::new(),
                String::new(),
                None,
                false,
                Some(e.clone()),
                None,
            ),
        };
        let entry = McpToolCallLog {
            id: 0,
            call_id: call_id.to_string(),
            parent_id: ctx.parent_id.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            tool: tool.to_string(),
            server,
            original_tool,
            combo: ctx.combo_name(),
            source: ctx.source.to_string(),
            key_label,
            ok,
            latency_ms,
            error,
            arguments: Some(truncate_chars(&arguments.to_string(), 4000)),
            result_preview,
        };
        if let Err(e) = storage.insert_mcp_tool_call(&entry, self.config.log_retention) {
            warn!("Failed to record MCP tool call: {}", e);
        }
    }

    pub fn with_oauth(mut self, oauth: Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    pub fn with_capture(mut self, capture: Arc<CaptureService>) -> Self {
        self.capture = Some(capture);
        self
    }

    async fn resolve_keys(
        &self,
        server_name: &str,
        server: &McpServerConfig,
    ) -> Result<Vec<ResolvedMcpKey>, String> {
        if let Some(ref pool_id) = server.oauth_pool {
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
            return Ok(tokens
                .into_iter()
                .map(|t| {
                    let suffix: String = t
                        .connection_id
                        .chars()
                        .rev()
                        .take(6)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    ResolvedMcpKey {
                        key_index: None,
                        label: format!("oauth:{}/{}", pool_id, suffix),
                        secret: Some(t.access_token),
                        header_name: t.header_name,
                        header_prefix: t.header_prefix,
                        query_param_name: None,
                        oauth_connection_id: Some(t.connection_id),
                        oauth_extra_headers: t.extra_headers.into_iter().collect(),
                    }
                })
                .collect());
        }
        Ok(self
            .key_balancer
            .candidate_keys(server_name, server, &self.api_key_selectors))
    }

    pub fn key_health_snapshot(&self) -> Vec<McpKeyHealthSnapshot> {
        self.key_balancer.health_snapshot(&self.config)
    }

    pub fn reset_key_cooldown(&self, server: Option<&str>) {
        self.key_balancer.reset_cooldown(server);
    }

    pub fn effective_prefix(server_name: &str, server: &McpServerConfig) -> String {
        match &server.tool_prefix {
            Some(p) => p.trim().to_string(),
            None => server_name.to_string(),
        }
    }

    pub fn namespace_name(prefix: &str, orig: &str) -> String {
        if prefix.is_empty() {
            orig.to_string()
        } else {
            format!("{}__{}", prefix, orig)
        }
    }

    /// Check if `orig_name` passes `allowed_tools` / `denied_tools` wildcard rules
    pub fn is_tool_allowed(orig_name: &str, server: &McpServerConfig) -> bool {
        let matches_pat = |pat: &str| {
            let p = pat.trim();
            if let Some(stem) = p.strip_suffix('*') {
                orig_name.starts_with(stem)
            } else {
                orig_name == p
            }
        };

        if !server.allowed_tools.is_empty() && !server.allowed_tools.iter().any(|p| matches_pat(p))
        {
            return false;
        }
        if server.denied_tools.iter().any(|p| matches_pat(p)) {
            return false;
        }
        true
    }

    async fn send_single_rpc(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        key: &ResolvedMcpKey,
        rpc_body: &Value,
        is_notification: bool,
    ) -> Result<(Value, Option<String>), (Option<u16>, String, bool)> {
        let mut url = server.url.trim().to_string();
        if let (Some(qp), Some(ref sec)) = (&key.query_param_name, &key.secret) {
            let encoded =
                percent_encoding::utf8_percent_encode(sec, percent_encoding::NON_ALPHANUMERIC)
                    .to_string();
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&format!("{}={}", qp, encoded));
        }

        let timeout = Duration::from_secs(
            server
                .timeout_seconds
                .unwrap_or(self.config.default_timeout_seconds)
                .max(1),
        );

        let mut req = self
            .client
            .post(&url)
            .timeout(timeout)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");

        if key.query_param_name.is_none() {
            if let Some(ref sec) = key.secret {
                let val = if key.header_prefix.is_empty()
                    || sec
                        .to_ascii_lowercase()
                        .starts_with(&key.header_prefix.to_ascii_lowercase())
                {
                    sec.clone()
                } else {
                    format!("{}{}", key.header_prefix, sec)
                };
                req = req.header(key.header_name.as_str(), val);
            }
        }

        // `initialize` opens a new session, so it must not carry the cached one: upstreams
        // answer 404 to an expired id, which would make the session impossible to replace.
        let is_initialize = rpc_body["method"] == "initialize";
        let session_key = (server_name.to_string(), key.label.clone());
        if !is_initialize {
            if let Ok(sess_guard) = self.session_ids.read() {
                if let Some(sid) = sess_guard.get(&session_key) {
                    req = req.header("mcp-session-id", sid.as_str());
                }
            }
        }

        for (k, v) in &key.oauth_extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        for (k, v) in &server.headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let (result, mut span) = crate::request_trace::send(
            req.json(rpc_body),
            crate::request_trace::Target {
                provider: Some(server_name),
                key_label: Some(&key.label),
                ..Default::default()
            },
        )
        .await;
        let mut resp = result.map_err(|e| (None, e.without_url().to_string(), true))?;

        let status = resp.status();
        let sc = status.as_u16();
        let new_session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        const RPC_BODY_LIMIT: usize = 4 * 1024 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            if let Some(span) = &mut span {
                span.finish(Some(crate::request_trace::transport_error(&e)));
                span.error_detail(&e.to_string(), key.secret.as_deref());
            }
            (
                Some(sc),
                format!("Failed reading MCP body: {}", e.without_url()),
                true,
            )
        })? {
            if body.len().saturating_add(chunk.len()) > RPC_BODY_LIMIT {
                if let Some(span) = &mut span {
                    span.finish(Some("response_limit"));
                }
                return Err((
                    Some(sc),
                    "MCP response exceeded the transport limit".into(),
                    false,
                ));
            }
            body.extend_from_slice(&chunk);
            if content_type.contains("text/event-stream")
                && (body.ends_with(b"\n\n") || body.ends_with(b"\r\n\r\n"))
            {
                if let Ok(text) = std::str::from_utf8(&body) {
                    if let Ok(message) = extract_json_rpc_from_sse(text) {
                        if rpc_body.get("id").is_some_and(|id| message["id"] == *id) {
                            break;
                        }
                    }
                }
            }
        }
        let body_text = String::from_utf8_lossy(&body);

        if let Some(ref sid) = new_session_id {
            if let Ok(mut guard) = self.session_ids.write() {
                guard.insert(session_key, sid.clone());
            }
        } else if is_initialize && status.is_success() {
            // The upstream issues no session, so a cached id is stale
            if let Ok(mut guard) = self.session_ids.write() {
                guard.remove(&session_key);
            }
        }

        if !status.is_success() {
            if let Some(span) = &mut span {
                span.finish(Some("http_error"));
                span.error_body(&body, key.secret.as_deref());
            }
            let retryable = is_retryable_status(sc);
            return Err((
                Some(sc),
                format!("HTTP {}: {}", sc, truncate_msg(&body_text)),
                retryable,
            ));
        }

        if is_notification || body_text.trim().is_empty() {
            if let Some(span) = &mut span {
                span.finish(None);
            }
            return Ok((json!({}), new_session_id));
        }

        if let Some(span) = &mut span {
            span.finish(Some("invalid_json"));
        }
        let parsed = if content_type.contains("text/event-stream")
            || body_text.trim_start().starts_with("event:")
            || body_text.trim_start().starts_with("data:")
        {
            extract_json_rpc_from_sse(&body_text).map_err(|e| (Some(sc), e.to_string(), false))?
        } else {
            serde_json::from_str::<Value>(&body_text).map_err(|e| {
                (
                    Some(sc),
                    format!("Upstream MCP returned invalid JSON: {}", e),
                    false,
                )
            })?
        };

        if let Some(span) = &mut span {
            span.finish(parsed.get("error").is_some().then_some("rpc_error"));
            if let Some(detail) = crate::capture::redact::upstream_error_detail(&parsed) {
                if parsed.get("error").is_some() {
                    span.error_detail(detail, key.secret.as_deref());
                }
            }
        }
        Ok((parsed, new_session_id))
    }

    /// Call an upstream MCP JSON-RPC method using key load balancing & automatic failover
    async fn call_upstream_rpc(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        method: &str,
        params: Option<Value>,
    ) -> Result<(Value, String), String> {
        self.call_upstream_rpc_with_options(server_name, server, method, params, None, true)
            .await
    }

    async fn call_upstream_rpc_with_capture(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        method: &str,
        params: Option<Value>,
        collector: Option<&mut CaptureCollector>,
    ) -> Result<(Value, String), String> {
        self.call_upstream_rpc_with_options(server_name, server, method, params, collector, true)
            .await
    }

    async fn call_upstream_rpc_with_policy(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        method: &str,
        params: Option<Value>,
        retry_ambiguous: bool,
    ) -> Result<(Value, String), String> {
        self.call_upstream_rpc_with_options(
            server_name,
            server,
            method,
            params,
            None,
            retry_ambiguous,
        )
        .await
    }

    async fn call_upstream_rpc_with_options(
        &self,
        server_name: &str,
        server: &McpServerConfig,
        method: &str,
        params: Option<Value>,
        mut collector: Option<&mut CaptureCollector>,
        retry_ambiguous: bool,
    ) -> Result<(Value, String), String> {
        let keys = self.resolve_keys(server_name, server).await?;
        let req_id = uuid::Uuid::new_v4().simple().to_string();
        let mut rpc = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
        });
        if let Some(p) = params {
            rpc["params"] = p;
        }
        let rpc_bytes = if collector.as_ref().is_some_and(|c| c.is_active()) {
            serde_json::to_vec(&rpc).unwrap_or_default()
        } else {
            Vec::new()
        };

        let send_with_init_retry = |key: ResolvedMcpKey| {
            let rpc_clone = rpc.clone();
            async move {
                let res = self
                    .send_single_rpc(server_name, server, &key, &rpc_clone, false)
                    .await;
                match res {
                    Err((Some(400 | 404), _, _)) => {
                        let init_payload = json!({
                            "jsonrpc": "2.0",
                            "id": format!("init-{}", uuid::Uuid::new_v4().simple()),
                            "method": "initialize",
                            "params": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {},
                                "clientInfo": {
                                    "name": self.config.server_name,
                                    "version": self.config.server_version
                                }
                            }
                        });
                        if self
                            .send_single_rpc(server_name, server, &key, &init_payload, false)
                            .await
                            .is_ok()
                        {
                            let notif = json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/initialized"
                            });
                            let _ = self
                                .send_single_rpc(server_name, server, &key, &notif, true)
                                .await;
                            self.send_single_rpc(server_name, server, &key, &rpc_clone, false)
                                .await
                        } else {
                            res
                        }
                    }
                    other => other,
                }
            }
        };

        let mut last_err = String::from("No MCP server keys available");
        for (idx, key) in keys.iter().enumerate() {
            let attempt_no = (idx + 1) as u32;
            if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                let mut pairs: Vec<(String, String)> = server
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if let Some(ref sec) = key.secret {
                    pairs.push((key.header_name.clone(), sec.clone()));
                }
                let hdr_json = serde_json::to_string(&redact_headers(
                    pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    c.redact_headers_config(),
                ))
                .unwrap_or_else(|_| "{}".to_string());
                c.record_attempt_request(
                    attempt_no,
                    server_name,
                    method,
                    &server.url,
                    hdr_json,
                    &rpc_bytes,
                    "application/json",
                );
            }
            if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
                oauth.mark_connection_used(cid);
            }
            let mut final_res = send_with_init_retry(key.clone()).await;

            // On HTTP 401 with an OAuth connection, force-refresh once and retry before failing over.
            if let Err((Some(401), _, _)) = &final_res {
                if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
                    if let Ok(refreshed) = oauth
                        .force_refresh_connection(cid, Some("mcp_401"), key.secret.as_deref())
                        .await
                    {
                        let mut refreshed_key = key.clone();
                        refreshed_key.secret = Some(refreshed.access_token);
                        final_res = send_with_init_retry(refreshed_key).await;
                    }
                }
            }

            match final_res {
                Ok((parsed, _)) => {
                    if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                        let resp_bytes = serde_json::to_vec(&parsed).unwrap_or_default();
                        c.record_attempt_response(
                            attempt_no,
                            server_name,
                            method,
                            Some(200),
                            "{}".to_string(),
                            &resp_bytes,
                            "application/json",
                        );
                    }
                    if let Some(err_obj) = parsed.get("error") {
                        let msg = err_obj
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("Upstream MCP JSON-RPC error")
                            .to_string();
                        return Err(msg);
                    }
                    self.key_balancer.record_success(server_name, key.key_index);
                    let result_val = parsed.get("result").cloned().unwrap_or_else(|| json!({}));
                    return Ok((result_val, key.label.clone()));
                }
                Err((status_opt, err_msg, retryable)) => {
                    if let Some(c) = collector.as_deref_mut().filter(|c| c.is_active()) {
                        c.record_attempt_response(
                            attempt_no,
                            server_name,
                            method,
                            status_opt,
                            "{}".to_string(),
                            err_msg.as_bytes(),
                            "text/plain",
                        );
                    }
                    last_err = err_msg.clone();
                    let should_failover = if retry_ambiguous {
                        retryable || key.oauth_connection_id.is_some()
                    } else {
                        matches!(status_opt, Some(401 | 403 | 429))
                    };
                    if should_failover {
                        warn!(
                            server = server_name, key_label = key.label, status = ?status_opt,
                            "MCP upstream key failed, failing over"
                        );
                        self.key_balancer.record_failure(
                            server_name,
                            key.key_index,
                            status_opt,
                            err_msg,
                            self.config.default_cooldown_seconds,
                        );
                        continue;
                    }
                    return Err(err_msg);
                }
            }
        }

        Err(last_err)
    }

    pub(crate) fn tool_server_enabled(&self, name: &str) -> bool {
        self.config.enabled
            && self
                .config
                .servers
                .get(name)
                .is_some_and(|server| server.enabled)
    }

    /// Discover only the selected server. The chat ACL is checked before this method is called.
    pub(crate) async fn chat_tools(&self, name: &str) -> Result<Vec<AggregatedToolInfo>, String> {
        if !self.tool_server_enabled(name) {
            return Err("MCP server is unavailable".into());
        }
        if let Some(tools) = self.tool_schemas.read().ok().and_then(|cache| {
            cache
                .get(name)
                .filter(|entry| entry.fetched.elapsed() < Duration::from_secs(60))
                .map(|entry| entry.tools.clone())
        }) {
            return Ok(tools);
        }
        let server = &self.config.servers[name];
        let prefix = Self::effective_prefix(name, server);
        let mut tools = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..8 {
            let params = if cursor.is_null() {
                json!({})
            } else {
                json!({"cursor":cursor})
            };
            let (page, _) = self
                .call_upstream_rpc(name, server, "tools/list", Some(params))
                .await?;
            tools.extend(
                Self::extract_tools_from_result(name, server, &prefix, &page)
                    .into_iter()
                    .filter(|tool| tool.enabled && tool.input_schema.is_object())
                    .take(256usize.saturating_sub(tools.len())),
            );
            let next = &page["nextCursor"];
            if !next.is_string() || next == &cursor || tools.len() >= 256 {
                break;
            }
            cursor = next.clone();
        }
        if let Ok(mut cache) = self.tool_schemas.write() {
            cache.insert(
                name.into(),
                CachedTools {
                    fetched: Instant::now(),
                    tools: tools.clone(),
                },
            );
        }
        Ok(tools)
    }

    pub(crate) async fn call_chat_tool(
        &self,
        tool: &AggregatedToolInfo,
        arguments: Value,
    ) -> Result<McpToolCallResult, String> {
        if !self.tool_server_enabled(&tool.server)
            || !Self::is_tool_allowed(&tool.original_name, &self.config.servers[&tool.server])
        {
            return Err("MCP tool is disabled by server policy".into());
        }
        self.call_tool_with_policy(&tool.server, &tool.original_name, arguments, None, false)
            .await
    }

    /// Discover & inspect all tools across all enabled upstream MCP servers in parallel.
    /// Returns all upstream tools with `enabled` reflecting `allowed_tools` / `denied_tools` policies;
    /// only enabled tools are cached and exposed on `/mcp`.
    pub async fn aggregated_tools_snapshot(&self) -> McpToolsSnapshot {
        let mut server_names: Vec<String> = self.config.servers.keys().cloned().collect();
        server_names.sort();

        let futures = server_names.into_iter().map(|s_name| {
            let srv = self.config.servers[&s_name].clone();
            async move {
                let prefix = Self::effective_prefix(&s_name, &srv);
                if !srv.enabled {
                    return (
                        McpServerStatus {
                            name: s_name,
                            url: srv.url,
                            enabled: false,
                            tool_prefix: prefix,
                            ok: true,
                            tools_count: 0,
                            total_tools_count: 0,
                            latency_ms: 0.0,
                            key_label: None,
                            error: Some("Disabled".to_string()),
                        },
                        Vec::new(),
                    );
                }

                let started = Instant::now();
                match self
                    .call_upstream_rpc(&s_name, &srv, "tools/list", Some(json!({})))
                    .await
                {
                    Ok((res_val, key_lbl)) => {
                        let tools_list =
                            Self::extract_tools_from_result(&s_name, &srv, &prefix, &res_val);
                        let total_tools_count = tools_list.len();
                        let enabled_count = tools_list.iter().filter(|t| t.enabled).count();
                        (
                            McpServerStatus {
                                name: s_name,
                                url: srv.url,
                                enabled: true,
                                tool_prefix: prefix,
                                ok: true,
                                tools_count: enabled_count,
                                total_tools_count,
                                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                                key_label: Some(key_lbl),
                                error: None,
                            },
                            tools_list,
                        )
                    }
                    Err(e) => (
                        McpServerStatus {
                            name: s_name,
                            url: srv.url,
                            enabled: true,
                            tool_prefix: prefix,
                            ok: false,
                            tools_count: 0,
                            total_tools_count: 0,
                            latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                            key_label: None,
                            error: Some(e),
                        },
                        Vec::new(),
                    ),
                }
            }
        });

        let results = join_all(futures).await;
        let mut servers = Vec::with_capacity(results.len());
        let mut tools = Vec::new();
        let mut new_cache = HashMap::new();

        for (st, srv_tools) in results {
            servers.push(st);
            for t in srv_tools {
                if t.enabled {
                    new_cache.insert(t.name.clone(), (t.server.clone(), t.original_name.clone()));
                }
                tools.push(t);
            }
        }

        if let Ok(mut cache) = self.tool_route_cache.write() {
            *cache = new_cache;
        }

        McpToolsSnapshot { servers, tools }
    }

    fn extract_tools_from_result(
        server_name: &str,
        srv: &McpServerConfig,
        prefix: &str,
        res_val: &Value,
    ) -> Vec<AggregatedToolInfo> {
        res_val
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| {
                let orig_name = t.get("name").and_then(Value::as_str)?;
                let namespaced = Self::namespace_name(prefix, orig_name);
                Some(AggregatedToolInfo {
                    name: namespaced,
                    original_name: orig_name.to_string(),
                    server: server_name.to_string(),
                    enabled: Self::is_tool_allowed(orig_name, srv),
                    description: t
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    input_schema: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    output_schema: t.get("outputSchema").filter(|s| s.is_object()).cloned(),
                })
            })
            .collect()
    }

    /// Inspect connectivity, MCP `initialize` handshake, tools, resources, and prompts for one server
    /// (supports unsaved draft `override_cfg` from the Dashboard drawer).
    pub async fn inspect_server(
        &self,
        server_name: &str,
        override_cfg: Option<McpServerConfig>,
    ) -> McpServerInspectResult {
        let started = Instant::now();
        let Some(srv) = override_cfg.or_else(|| self.config.servers.get(server_name).cloned())
        else {
            return McpServerInspectResult {
                ok: false,
                server: server_name.to_string(),
                url: String::new(),
                latency_ms: 0.0,
                key_label: None,
                protocol_version: None,
                server_info: None,
                capabilities: None,
                tools: Vec::new(),
                enabled_tools_count: 0,
                resources_count: 0,
                prompts_count: 0,
                error: Some(format!("MCP server '{}' not found", server_name)),
                oauth_discovery: None,
            };
        };

        let url = srv.url.trim().to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return McpServerInspectResult {
                ok: false,
                server: server_name.to_string(),
                url,
                latency_ms: 0.0,
                key_label: None,
                protocol_version: None,
                server_info: None,
                capabilities: None,
                tools: Vec::new(),
                enabled_tools_count: 0,
                resources_count: 0,
                prompts_count: 0,
                error: Some("MCP server URL must start with http:// or https://".to_string()),
                oauth_discovery: None,
            };
        }

        // Best-effort MCP initialize handshake (some stateless upstreams skip/reject `initialize`)
        let init_res = self
            .call_upstream_rpc(
                server_name,
                &srv,
                "initialize",
                Some(json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {
                        "name": self.config.server_name,
                        "version": self.config.server_version
                    }
                })),
            )
            .await;

        let (protocol_version, server_info, capabilities) = match init_res {
            Ok((v, _)) => (
                v.get("protocolVersion")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                v.get("serverInfo").cloned(),
                v.get("capabilities").cloned(),
            ),
            Err(_) => (None, None, None),
        };

        let prefix = Self::effective_prefix(server_name, &srv);
        let tools_res = self
            .call_upstream_rpc(server_name, &srv, "tools/list", Some(json!({})))
            .await;

        let (ok, key_label, tools, error) = match tools_res {
            Ok((res_val, kl)) => {
                let list = Self::extract_tools_from_result(server_name, &srv, &prefix, &res_val);
                (true, Some(kl), list, None)
            }
            Err(e) => (false, None, Vec::new(), Some(e)),
        };

        let oauth_discovery = if !ok
            && srv.oauth_pool.is_none()
            && error
                .as_deref()
                .is_some_and(|m| m.contains("HTTP 401") || m.contains("HTTP 403"))
        {
            let probe = crate::oauth::discovery::probe_mcp_oauth(&self.client, &url).await;
            probe.requires_oauth.then_some(probe)
        } else {
            None
        };

        let resources_count = if ok {
            self.call_upstream_rpc(server_name, &srv, "resources/list", Some(json!({})))
                .await
                .ok()
                .and_then(|(v, _)| {
                    v.get("resources")
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                })
                .unwrap_or(0)
        } else {
            0
        };

        let prompts_count = if ok {
            self.call_upstream_rpc(server_name, &srv, "prompts/list", Some(json!({})))
                .await
                .ok()
                .and_then(|(v, _)| v.get("prompts").and_then(Value::as_array).map(|a| a.len()))
                .unwrap_or(0)
        } else {
            0
        };

        let enabled_tools_count = tools.iter().filter(|t| t.enabled).count();
        McpServerInspectResult {
            ok,
            server: server_name.to_string(),
            url,
            latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            key_label,
            protocol_version,
            server_info,
            capabilities,
            tools,
            enabled_tools_count,
            resources_count,
            prompts_count,
            error,
            oauth_discovery,
        }
    }

    /// Invoke a specific upstream MCP tool directly by server + original tool name
    /// (also accepts optional unsaved `override_cfg` for testing from the Dashboard UI).
    pub async fn call_tool_on_server(
        &self,
        server_name: &str,
        original_tool: &str,
        arguments: Value,
        override_cfg: Option<McpServerConfig>,
    ) -> Result<McpToolCallResult, String> {
        self.call_tool_with_policy(server_name, original_tool, arguments, override_cfg, true)
            .await
    }

    async fn call_tool_with_policy(
        &self,
        server_name: &str,
        original_tool: &str,
        arguments: Value,
        override_cfg: Option<McpServerConfig>,
        retry_ambiguous: bool,
    ) -> Result<McpToolCallResult, String> {
        let started = Instant::now();
        let is_preview = override_cfg.is_some();
        let srv = override_cfg
            .or_else(|| self.config.servers.get(server_name).cloned())
            .ok_or_else(|| format!("MCP server '{}' not found", server_name))?;
        if !is_preview && !srv.enabled {
            return Err(format!("MCP server '{}' is disabled", server_name));
        }

        let log_args = arguments.clone();
        let out = match self
            .call_upstream_rpc_with_policy(
                server_name,
                &srv,
                "tools/call",
                Some(json!({
                    "name": original_tool,
                    "arguments": arguments
                })),
                retry_ambiguous,
            )
            .await
        {
            Ok((res, key_label)) => Ok(McpToolCallResult {
                ok: true,
                server: server_name.to_string(),
                original_tool: original_tool.to_string(),
                key_label: Some(key_label),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                result: Some(res),
                error: None,
            }),
            Err(e) => Ok(McpToolCallResult {
                ok: false,
                server: server_name.to_string(),
                original_tool: original_tool.to_string(),
                key_label: None,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                result: None,
                error: Some(e),
            }),
        };
        if !is_preview {
            let prefix = Self::effective_prefix(server_name, &srv);
            self.record_call(
                &McpCallContext::dashboard(None),
                &new_call_id(),
                &Self::namespace_name(&prefix, original_tool),
                &log_args,
                &out,
                started.elapsed().as_secs_f64() * 1000.0,
            );
        }
        out
    }

    async fn resolve_tool_target(&self, tool_name: &str) -> Result<(String, String), String> {
        if let Ok(cache) = self.tool_route_cache.read() {
            if let Some(hit) = cache.get(tool_name) {
                return Ok(hit.clone());
            }
        }

        // Prefix-based resolution: `<prefix>__<original_name>`
        if let Some((prefix, orig)) = tool_name.split_once("__") {
            for (s_name, srv) in &self.config.servers {
                if srv.enabled && Self::effective_prefix(s_name, srv) == prefix {
                    return Ok((s_name.clone(), orig.to_string()));
                }
            }
        }

        // Refresh tools cache once across upstreams
        let snap = self.aggregated_tools_snapshot().await;
        if let Some(t) = snap
            .tools
            .into_iter()
            .find(|t| t.enabled && t.name == tool_name)
        {
            return Ok((t.server, t.original_name));
        }

        Err(format!("Unknown or disabled MCP tool '{}'", tool_name))
    }

    /// Invoke an aggregated MCP tool from the Dashboard (no combo, logged as `dashboard`)
    pub async fn call_tool_direct(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, String> {
        self.call_tool_ctx(tool_name, arguments, &McpCallContext::dashboard(None))
            .await
    }

    /// Invoke any exposed tool (upstream, workflow or runner) under `ctx`, with logging
    pub async fn call_tool_ctx(
        &self,
        tool_name: &str,
        arguments: Value,
        ctx: &McpCallContext,
    ) -> Result<McpToolCallResult, String> {
        self.call_tool_ctx_with_capture(tool_name, arguments, ctx, None)
            .await
    }

    /// Like [`Self::call_tool_ctx`]; upstream traffic is recorded into `collector`
    async fn call_tool_ctx_with_capture(
        &self,
        tool_name: &str,
        arguments: Value,
        ctx: &McpCallContext,
        collector: Option<&mut CaptureCollector>,
    ) -> Result<McpToolCallResult, String> {
        if ctx.source == "room" {
            return self
                .call_upstream_tool_logged(tool_name, arguments, ctx, collector)
                .await;
        }
        if ctx.code_mode && code_mode::is_code_mode_tool(tool_name) {
            return self.call_code_mode_logged(tool_name, arguments, ctx).await;
        }
        if let Some(wf_name) = self.workflow_name(tool_name) {
            if !ctx.allows_workflow(wf_name) {
                let out = Err(format!(
                    "Workflow '{}' is not available in this combo",
                    wf_name
                ));
                self.record_call(ctx, &new_call_id(), tool_name, &arguments, &out, 0.0);
                return out;
            }
            let wf = self.config.workflows[wf_name].clone();
            if !wf.enabled {
                return Err(format!("Workflow '{}' is disabled", wf_name));
            }
            return Ok(self
                .run_workflow_logged(tool_name, wf_name, &wf, arguments, ctx)
                .await);
        }
        if self.is_runner_tool(tool_name) {
            let wf: McpWorkflowConfig = match serde_json::from_value(json!({
                "steps": arguments.get("steps").cloned().unwrap_or_else(|| json!([])),
                "output": arguments.get("output").cloned(),
            })) {
                Ok(wf) => wf,
                Err(e) => return Err(format!("Invalid codemode steps: {}", e)),
            };
            let input = arguments.get("input").cloned().unwrap_or_else(|| json!({}));
            let started = Instant::now();
            let call_id = new_call_id();
            let run = self.run_workflow(&wf, input, ctx, &call_id).await;
            let out = Ok(Self::workflow_call_result(tool_name, run, started));
            self.record_call(
                ctx,
                &call_id,
                tool_name,
                &arguments,
                &out,
                started.elapsed().as_secs_f64() * 1000.0,
            );
            return out;
        }
        self.call_upstream_tool_logged(tool_name, arguments, ctx, collector)
            .await
    }

    /// Run `codemode__search` or `codemode__execute` and log the call itself
    async fn call_code_mode_logged(
        &self,
        tool_name: &str,
        arguments: Value,
        ctx: &McpCallContext,
    ) -> Result<McpToolCallResult, String> {
        let started = Instant::now();
        let call_id = new_call_id();
        let result = if tool_name == code_mode::SEARCH_TOOL {
            self.code_mode_search(&arguments, ctx).await
        } else {
            let code = arguments["code"]
                .as_str()
                .ok_or("Missing required argument 'code'")?;
            self.code_mode_execute(code, ctx, &call_id).await
        };
        let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
        let out = Ok(McpToolCallResult {
            ok: true,
            server: String::new(),
            original_tool: tool_name.to_string(),
            key_label: None,
            latency_ms,
            result: Some(result),
            error: None,
        });
        self.record_call(ctx, &call_id, tool_name, &arguments, &out, latency_ms);
        out
    }

    /// Run a saved or draft workflow and log the workflow call itself
    pub async fn run_workflow_logged(
        &self,
        tool_name: &str,
        _wf_name: &str,
        wf: &McpWorkflowConfig,
        arguments: Value,
        ctx: &McpCallContext,
    ) -> McpToolCallResult {
        let started = Instant::now();
        let call_id = new_call_id();
        let run = self
            .run_workflow(wf, arguments.clone(), ctx, &call_id)
            .await;
        let result = Self::workflow_call_result(tool_name, run, started);
        self.record_call(
            ctx,
            &call_id,
            tool_name,
            &arguments,
            &Ok(result.clone()),
            started.elapsed().as_secs_f64() * 1000.0,
        );
        result
    }

    fn workflow_call_result(
        tool_name: &str,
        run: codemode::WorkflowRunResult,
        started: Instant,
    ) -> McpToolCallResult {
        McpToolCallResult {
            ok: true,
            server: String::new(),
            original_tool: tool_name.to_string(),
            key_label: None,
            latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            result: Some(run.result),
            error: None,
        }
    }

    /// Call an upstream tool after checking the combo, and log it
    async fn call_upstream_tool_logged(
        &self,
        tool_name: &str,
        arguments: Value,
        ctx: &McpCallContext,
        collector: Option<&mut CaptureCollector>,
    ) -> Result<McpToolCallResult, String> {
        let started = Instant::now();
        let call_id = new_call_id();
        let args_for_log = arguments.clone();
        let out = self
            .call_upstream_tool(tool_name, arguments, ctx, collector)
            .await;
        self.record_call(
            ctx,
            &call_id,
            tool_name,
            &args_for_log,
            &out,
            started.elapsed().as_secs_f64() * 1000.0,
        );
        out
    }

    async fn call_upstream_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        ctx: &McpCallContext,
        collector: Option<&mut CaptureCollector>,
    ) -> Result<McpToolCallResult, String> {
        let started = Instant::now();
        let (server_name, original_tool) = self.resolve_tool_target(tool_name).await?;
        if !ctx.key_allows_server(&server_name) {
            return Err(format!(
                "Tool '{}' is not allowed for this API key",
                tool_name
            ));
        }
        if !ctx.allows_tool(&server_name, tool_name) {
            return Err(format!(
                "Tool '{}' is not available in combo '{}'",
                tool_name,
                ctx.combo_name().unwrap_or_default()
            ));
        }
        let srv = self
            .config
            .servers
            .get(&server_name)
            .ok_or_else(|| format!("MCP server '{}' not found", server_name))?;
        if !srv.enabled {
            return Err(format!("MCP server '{}' is disabled", server_name));
        }
        if !Self::is_tool_allowed(&original_tool, srv) {
            return Err(format!(
                "Tool '{}' is blocked by policy on MCP server '{}'",
                original_tool, server_name
            ));
        }

        match self
            .call_upstream_rpc_with_capture(
                &server_name,
                srv,
                "tools/call",
                Some(json!({
                    "name": original_tool,
                    "arguments": arguments
                })),
                collector,
            )
            .await
        {
            Ok((res, key_label)) => Ok(McpToolCallResult {
                ok: true,
                server: server_name,
                original_tool,
                key_label: Some(key_label),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                result: Some(res),
                error: None,
            }),
            Err(e) => Ok(McpToolCallResult {
                ok: false,
                server: server_name,
                original_tool,
                key_label: None,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                result: None,
                error: Some(e),
            }),
        }
    }

    async fn aggregate_resources_list(&self, ctx: &McpCallContext) -> Value {
        let futures = self
            .config
            .servers
            .iter()
            .filter(|(n, s)| s.enabled && ctx.allows_server(n))
            .map(|(s_name, srv)| async move {
                let Ok((res, _)) = self
                    .call_upstream_rpc(s_name, srv, "resources/list", Some(json!({})))
                    .await
                else {
                    return Vec::new();
                };
                res.get("resources")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut item| {
                        if let Some(uri) = item.get("uri").and_then(Value::as_str) {
                            item["uri"] = json!(format!("mcp://{}/{}", s_name, uri));
                        }
                        item
                    })
                    .collect::<Vec<_>>()
            });
        let merged: Vec<Value> = join_all(futures).await.into_iter().flatten().collect();
        json!({ "resources": merged })
    }

    async fn aggregate_prompts_list(&self, ctx: &McpCallContext) -> Value {
        let futures = self
            .config
            .servers
            .iter()
            .filter(|(n, s)| s.enabled && ctx.allows_server(n))
            .map(|(s_name, srv)| async move {
                let prefix = Self::effective_prefix(s_name, srv);
                let Ok((res, _)) = self
                    .call_upstream_rpc(s_name, srv, "prompts/list", Some(json!({})))
                    .await
                else {
                    return Vec::new();
                };
                res.get("prompts")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut item| {
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            item["name"] = json!(Self::namespace_name(&prefix, name));
                        }
                        item
                    })
                    .collect::<Vec<_>>()
            });
        let merged: Vec<Value> = join_all(futures).await.into_iter().flatten().collect();
        json!({ "prompts": merged })
    }

    /// Tools visible under `ctx`: upstream tools, workflow tools and the runner tool
    pub async fn list_tools_json(&self, ctx: &McpCallContext) -> Vec<Value> {
        // Code mode without direct tools needs nothing from the upstream servers.
        let upstream = if ctx.code_mode && self.config.codemode.direct_tools.is_empty() {
            Vec::new()
        } else {
            self.aggregated_tools_snapshot().await.tools
        };
        let mut tools: Vec<Value> = upstream
            .into_iter()
            .filter(|t| t.enabled && ctx.allows_tool(&t.server, &t.name))
            .filter(|t| !ctx.code_mode || self.is_direct_tool(&t.name))
            .map(|t| {
                let mut obj = json!({
                    "name": t.name,
                    "inputSchema": t.input_schema
                });
                if let Some(d) = t.description {
                    obj["description"] = json!(d);
                }
                obj
            })
            .collect();
        if ctx.source == "room" {
            return tools;
        }
        if ctx.code_mode {
            tools.extend(self.code_mode_tools(ctx));
        }
        if self.config.codemode.enabled {
            let prefix = self.config.codemode.workflow_prefix.trim();
            let mut names: Vec<&String> = self.config.workflows.keys().collect();
            names.sort();
            for name in names {
                let wf = &self.config.workflows[name];
                if !wf.enabled || !ctx.allows_workflow(name) {
                    continue;
                }
                tools.push(json!({
                    "name": Self::namespace_name(prefix, name),
                    "description": wf.description.clone().unwrap_or_else(|| format!(
                        "Workflow: {}",
                        wf.steps.iter().map(|s| s.tool.as_str()).collect::<Vec<_>>().join(" → ")
                    )),
                    "inputSchema": wf.input_schema.clone().unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                }));
            }
            if self.config.codemode.expose_runner && ctx.key_allows_any() {
                tools.push(json!({
                    "name": self.config.codemode.runner_tool,
                    "description": codemode::RUNNER_DESCRIPTION,
                    "inputSchema": codemode::runner_input_schema(),
                }));
            }
        }
        tools
    }

    /// Handle incoming MCP JSON-RPC 2.0 request at `/mcp`
    pub async fn handle_rpc_request(&self, body: Value) -> Response {
        self.handle_rpc_request_ctx(body, &McpCallContext::rpc(None))
            .await
    }

    /// Handle an MCP JSON-RPC 2.0 request under a combo context
    pub async fn handle_rpc_request_ctx(&self, body: Value, ctx: &McpCallContext) -> Response {
        self.handle_rpc_request_with_context(
            body,
            ctx,
            &HeaderMap::new(),
            &self.config.base_path(),
            &AuthenticatedClient::Master,
        )
        .await
    }

    /// Handle an MCP JSON-RPC 2.0 request under a combo context, capturing the traffic
    pub async fn handle_rpc_request_with_context(
        &self,
        body: Value,
        ctx: &McpCallContext,
        headers: &HeaderMap,
        path: &str,
        client: &AuthenticatedClient,
    ) -> Response {
        let request_id = format!("mcp_{}", uuid::Uuid::new_v4().simple());
        crate::request_trace::identify(
            "mcp",
            Some(&request_id),
            client.virtual_key().map(|key| key.id.as_str()),
        );
        let started_at = Instant::now();
        let combo = if body.is_array() {
            "batch".to_string()
        } else {
            let method = body
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if method == "tools/call" {
                body.get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tools/call")
                    .to_string()
            } else {
                method.to_string()
            }
        };
        let mut collector = self.capture.as_ref().map(|svc| {
            let mut c = svc
                .begin_request(
                    &request_id,
                    "mcp",
                    &combo,
                    client.virtual_key().map(|k| k.id.as_str()),
                    client.virtual_key().map(|k| k.capture.as_str()),
                    headers,
                )
                .with_traffic_type("mcp");
            if c.is_active() {
                let raw = serde_json::to_vec(&body).unwrap_or_default();
                c.record_ingress_request("POST", path, headers, &raw, "application/json");
            }
            c
        });

        if let Some(arr) = body.as_array() {
            let mut responses = Vec::new();
            for item in arr {
                if let Some(r) = self
                    .dispatch_single_rpc(item, ctx, collector.as_mut())
                    .await
                    .0
                {
                    responses.push(r);
                }
            }
            let out = Value::Array(responses);
            let http = (StatusCode::OK, Json(out.clone())).into_response();
            if let (Some(svc), Some(mut c)) = (self.capture.as_ref(), collector) {
                if c.is_active() {
                    let raw = serde_json::to_vec(&out).unwrap_or_default();
                    c.record_ingress_response(200, http.headers(), &raw, "application/json");
                    c.finish(svc, 200, started_at.elapsed().as_secs_f64() * 1000.0, 0);
                }
            }
            return http;
        }

        let (resp_opt, diag) = self
            .dispatch_single_rpc(&body, ctx, collector.as_mut())
            .await;
        match resp_opt {
            Some(payload) => {
                let mut http = (StatusCode::OK, Json(payload.clone())).into_response();
                if let Some((srv, key_lbl)) = diag {
                    if let Ok(v) = HeaderValue::from_str(&srv) {
                        http.headers_mut()
                            .insert(HeaderName::from_static("x-open-gateway-mcp-server"), v);
                    }
                    if let Ok(v) = HeaderValue::from_str(&key_lbl) {
                        http.headers_mut()
                            .insert(HeaderName::from_static("x-open-gateway-mcp-key-label"), v);
                    }
                }
                if let (Some(svc), Some(mut c)) = (self.capture.as_ref(), collector) {
                    if c.is_active() {
                        let status_code = if payload.get("error").is_some() {
                            502
                        } else {
                            200
                        };
                        let raw = serde_json::to_vec(&payload).unwrap_or_default();
                        c.record_ingress_response(
                            status_code,
                            http.headers(),
                            &raw,
                            "application/json",
                        );
                        c.finish(
                            svc,
                            status_code,
                            started_at.elapsed().as_secs_f64() * 1000.0,
                            0,
                        );
                    }
                }
                http
            }
            None => {
                if let (Some(svc), Some(mut c)) = (self.capture.as_ref(), collector) {
                    if c.is_active() {
                        c.record_ingress_response(202, &HeaderMap::new(), &[], "application/json");
                        c.finish(svc, 202, started_at.elapsed().as_secs_f64() * 1000.0, 0);
                    }
                }
                StatusCode::ACCEPTED.into_response()
            }
        }
    }

    async fn dispatch_single_rpc(
        &self,
        req: &Value,
        ctx: &McpCallContext,
        collector: Option<&mut CaptureCollector>,
    ) -> (Option<Value>, Option<(String, String)>) {
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notification (no id)
        if id.is_none() || method.starts_with("notifications/") {
            return (None, None);
        }
        let req_id = id.unwrap();

        match method {
            "initialize" => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": negotiate_protocol_version(&params),
                        "capabilities": {
                            "tools": { "listChanged": true },
                            "resources": {},
                            "prompts": {}
                        },
                        "serverInfo": {
                            "name": self.config.server_name,
                            "version": self.config.server_version
                        }
                    }
                })),
                None,
            ),
            "ping" => (
                Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })),
                None,
            ),
            "tools/list" => {
                let tools_json = self.list_tools_json(ctx).await;
                (
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "tools": tools_json }
                    })),
                    None,
                )
            }
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if tool_name.is_empty() {
                    return (
                        Some(jsonrpc_error(
                            req_id,
                            -32602,
                            "Missing required params.name",
                        )),
                        None,
                    );
                }
                match self
                    .call_tool_ctx_with_capture(tool_name, arguments, ctx, collector)
                    .await
                {
                    Ok(call_res) if call_res.ok => {
                        let diag = (
                            if call_res.server.is_empty() {
                                "codemode".to_string()
                            } else {
                                call_res.server
                            },
                            call_res.key_label.unwrap_or_else(|| "default".to_string()),
                        );
                        (
                            Some(json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": call_res.result.unwrap_or_else(|| json!({}))
                            })),
                            Some(diag),
                        )
                    }
                    Ok(call_res) => (
                        Some(jsonrpc_error(
                            req_id,
                            -32000,
                            &call_res
                                .error
                                .unwrap_or_else(|| "MCP upstream call failed".into()),
                        )),
                        None,
                    ),
                    Err(msg) => (Some(jsonrpc_error(req_id, -32602, &msg)), None),
                }
            }
            "resources/list" => {
                let result = self.aggregate_resources_list(ctx).await;
                (
                    Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": result })),
                    None,
                )
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let Some(rest) = uri.strip_prefix("mcp://") else {
                    return (
                        Some(jsonrpc_error(
                            req_id,
                            -32602,
                            "Expected aggregated resource URI mcp://<server>/<uri>",
                        )),
                        None,
                    );
                };
                let Some((s_name, orig_uri)) = rest.split_once('/') else {
                    return (
                        Some(jsonrpc_error(
                            req_id,
                            -32602,
                            "Malformed aggregated resource URI",
                        )),
                        None,
                    );
                };
                let Some(srv) = self
                    .config
                    .servers
                    .get(s_name)
                    .filter(|s| s.enabled && ctx.allows_server(s_name))
                else {
                    return (
                        Some(jsonrpc_error(
                            req_id,
                            -32602,
                            "Unknown or disabled MCP server",
                        )),
                        None,
                    );
                };
                match self
                    .call_upstream_rpc_with_capture(
                        s_name,
                        srv,
                        "resources/read",
                        Some(json!({ "uri": orig_uri })),
                        collector,
                    )
                    .await
                {
                    Ok((res, key_lbl)) => (
                        Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": res })),
                        Some((s_name.to_string(), key_lbl)),
                    ),
                    Err(e) => (Some(jsonrpc_error(req_id, -32000, &e)), None),
                }
            }
            "prompts/list" => {
                let result = self.aggregate_prompts_list(ctx).await;
                (
                    Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": result })),
                    None,
                )
            }
            "prompts/get" => {
                let pname = params.get("name").and_then(Value::as_str).unwrap_or("");
                let mut found: Option<(String, &McpServerConfig, String)> = None;
                if let Some((prefix, orig)) = pname.split_once("__") {
                    for (s_name, srv) in &self.config.servers {
                        if srv.enabled
                            && ctx.allows_server(s_name)
                            && Self::effective_prefix(s_name, srv) == prefix
                        {
                            found = Some((s_name.clone(), srv, orig.to_string()));
                            break;
                        }
                    }
                }
                let Some((s_name, srv, orig)) = found else {
                    return (
                        Some(jsonrpc_error(
                            req_id,
                            -32602,
                            "Unknown aggregated prompt name",
                        )),
                        None,
                    );
                };
                let mut fwd_params = params.clone();
                fwd_params["name"] = json!(orig);
                match self
                    .call_upstream_rpc_with_capture(
                        &s_name,
                        srv,
                        "prompts/get",
                        Some(fwd_params),
                        collector,
                    )
                    .await
                {
                    Ok((res, key_lbl)) => (
                        Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": res })),
                        Some((s_name, key_lbl)),
                    ),
                    Err(e) => (Some(jsonrpc_error(req_id, -32000, &e)), None),
                }
            }
            other => (
                Some(jsonrpc_error(
                    req_id,
                    -32601,
                    &format!("Method '{}' not supported", other),
                )),
                None,
            ),
        }
    }
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn new_call_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Truncate to at most `max` characters on a char boundary, adding `…`
fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_string(),
    }
}

fn truncate_msg(s: &str) -> String {
    let t = s.trim();
    if t.len() <= 300 {
        t.to_string()
    } else {
        format!("{}…", &t[..300])
    }
}

/// Parse an SSE `text/event-stream` response body to extract the JSON-RPC message payload
pub fn extract_json_rpc_from_sse(sse_text: &str) -> anyhow::Result<Value> {
    let mut last_json: Option<Value> = None;
    let mut data_buf = Vec::new();

    for raw_line in sse_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_buf.is_empty() {
                let joined = data_buf.join("\n");
                data_buf.clear();
                if let Ok(v) = serde_json::from_str::<Value>(joined.trim()) {
                    if v.get("result").is_some() || v.get("error").is_some() {
                        return Ok(v);
                    }
                    last_json = Some(v);
                }
            }
        } else if let Some(d) = line.strip_prefix("data:") {
            data_buf.push(d.trim_start().to_string());
        }
    }

    if !data_buf.is_empty() {
        let joined = data_buf.join("\n");
        if let Ok(v) = serde_json::from_str::<Value>(joined.trim()) {
            return Ok(v);
        }
    }

    last_json.ok_or_else(|| anyhow::anyhow!("No JSON-RPC payload found in MCP SSE stream"))
}

/// Mount the unified MCP Gateway endpoint when `config.mcp.enabled` is true
pub fn add_mcp_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !config.mcp.enabled {
        return app;
    }
    let path = config.mcp.base_path();
    info!("  MCP Gateway endpoint at {}", path);
    let app = app.route(&path, get(mcp_info_handler).post(mcp_rpc_handler));
    oauth_server::add_routes(app, config)
}

/// Whether an incoming path targets the unified MCP Gateway endpoint
pub fn is_mcp_path(config: &GatewayConfig, path: &str) -> bool {
    if !config.mcp.enabled {
        return false;
    }
    path == config.mcp.base_path()
}

/// Protocol versions this endpoint speaks; `initialize` echoes the client's
/// version when it is one of them, else answers with the newest.
const MCP_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn negotiate_protocol_version(params: &Value) -> &'static str {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    MCP_PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == requested)
        .copied()
        .unwrap_or(MCP_PROTOCOL_VERSIONS[0])
}

async fn mcp_info_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    // Streamable HTTP clients GET the endpoint to open a server-to-client SSE
    // stream. This server sends none, which the spec says to signal with 405.
    let wants_sse = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/event-stream"));
    if wants_sse {
        info!("MCP: GET with Accept: text/event-stream answered 405 (no server stream)");
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(axum::http::header::ALLOW, "POST")],
        )
            .into_response();
    }
    let mut servers: Vec<Value> = state
        .config
        .mcp
        .servers
        .iter()
        .map(|(name, s)| {
            json!({
                "name": name,
                "enabled": s.enabled,
                "tool_prefix": McpGateway::effective_prefix(name, s),
                "keys_count": s.api_keys.len().max(usize::from(s.api_key.is_some())),
            })
        })
        .collect();
    servers.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut combos: Vec<&String> = state.config.mcp.combos.keys().collect();
    combos.sort();
    let mut workflows: Vec<&String> = state.config.mcp.workflows.keys().collect();
    workflows.sort();

    Json(json!({
        "name": state.config.mcp.server_name,
        "version": state.config.mcp.server_version,
        "protocol": "mcp-jsonrpc-2.0",
        "endpoint": state.config.mcp.base_path(),
        "servers": servers,
        "combo_header": state.config.mcp.combo_header_name(),
        "combos": combos,
        "workflows": workflows,
        "codemode": state.config.mcp.codemode.mode
    }))
    .into_response()
}

/// Whether this request uses code mode: the configured mode, the `codemode` query parameter,
/// and whether the caller may run code
fn code_mode_active(config: &McpGatewayConfig, query: &str, client: &AuthenticatedClient) -> bool {
    let cm = &config.codemode;
    let param = query.split('&').find_map(|p| p.strip_prefix("codemode="));
    cm.mode.active(param) && (cm.allow_non_master || matches!(client, AuthenticatedClient::Master))
}

async fn mcp_rpc_handler(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let room_token = crate::rooms::room_token(&headers);
    let identity = if let Some(token) = room_token {
        let Some(("mcp", id)) = crate::rooms::verify(token) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        match state.llm.authenticate_oauth_subject(
            &format!("vk:{id}"),
            token,
            &state.master_access_token,
        ) {
            Ok(client)
                if client
                    .virtual_key()
                    .is_some_and(|k| !k.allowed_mcp_servers.is_empty()) =>
            {
                Some(Ok(client))
            }
            Ok(_) => return StatusCode::FORBIDDEN.into_response(),
            Err((status, kind, msg)) => return openai_error_response(status, kind, &msg),
        }
    } else {
        oauth_server::authenticate(&state, &headers)
    };
    let client = match identity {
        Some(Ok(c)) => c,
        Some(Err(resp)) => {
            warn!("MCP: OAuth access token rejected ({})", resp.status());
            return resp;
        }
        None => match state.llm.authenticate(&headers, &state.master_access_token) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                info!("MCP: request without a valid credential: {status} {msg}");
                let mut resp = openai_error_response(status, err_type, &msg);
                oauth_server::add_challenge(&state.config, &headers, &mut resp);
                return resp;
            }
        },
    };

    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(jsonrpc_error(
                    Value::Null,
                    -32700,
                    &format!("Parse error: {}", e),
                )),
            )
                .into_response();
        }
    };

    let combo = match combo::resolve_combo(&state.config.mcp, &headers) {
        Ok(c) => c,
        Err(msg) => {
            let id = parsed.get("id").cloned().unwrap_or(Value::Null);
            return (
                StatusCode::BAD_REQUEST,
                Json(jsonrpc_error(id, -32602, &msg)),
            )
                .into_response();
        }
    };
    let combo_name = combo.as_ref().map(|(n, _)| n.clone());
    let mut ctx = McpCallContext::rpc(combo).for_client(&client);
    if room_token.is_some() {
        // No batch, resources, prompts, code mode, local workflows or runner.
        match parsed["method"].as_str() {
            Some(
                "initialize"
                | "ping"
                | "notifications/initialized"
                | "notifications/cancelled"
                | "tools/list"
                | "tools/call",
            ) => ctx.source = "room",
            _ => return StatusCode::FORBIDDEN.into_response(),
        }
    } else {
        ctx.code_mode = code_mode_active(
            &state.config.mcp,
            query.as_deref().unwrap_or_default(),
            &client,
        );
    }
    let mut resp = state
        .mcp
        .handle_rpc_request_with_context(
            parsed,
            &ctx,
            &headers,
            &state.config.mcp.base_path(),
            &client,
        )
        .await;
    if let Some(v) = combo_name.and_then(|n| HeaderValue::from_str(&n).ok()) {
        resp.headers_mut()
            .insert(HeaderName::from_static("x-open-gateway-mcp-combo"), v);
    }
    resp
}

/// Keep unused `Body` import satisfied if needed in tests
#[allow(dead_code)]
fn _unused_body_check() -> Body {
    Body::empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_tool_filtering_and_prefix() {
        let srv = McpServerConfig {
            url: "https://mcp.example.com/mcp".into(),
            auth_header: "Authorization".into(),
            auth_prefix: "Bearer ".into(),
            api_key: None,
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            headers: HashMap::new(),
            tool_prefix: Some("gh".into()),
            allowed_tools: vec!["repo_*".into(), "search_issues".into()],
            denied_tools: vec!["repo_delete".into()],
            timeout_seconds: None,
            description: None,
            enabled: true,
        };

        assert_eq!(McpGateway::effective_prefix("github", &srv), "gh");
        assert_eq!(
            McpGateway::namespace_name("gh", "search_issues"),
            "gh__search_issues"
        );
        assert!(McpGateway::is_tool_allowed("repo_list", &srv));
        assert!(McpGateway::is_tool_allowed("search_issues", &srv));
        assert!(!McpGateway::is_tool_allowed("repo_delete", &srv));
        assert!(!McpGateway::is_tool_allowed("other_tool", &srv));
    }

    #[test]
    fn test_extract_json_rpc_from_sse() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"1\",\"result\":{\"tools\":[{\"name\":\"ping\"}]}}\n\n";
        let v = extract_json_rpc_from_sse(sse).unwrap();
        assert_eq!(v["result"]["tools"][0]["name"], "ping");
    }

    #[test]
    fn test_mcp_key_balancer_rotation_and_cooldown() {
        let mut servers = HashMap::new();
        servers.insert(
            "docs".into(),
            McpServerConfig {
                url: "https://mcp.example.com".into(),
                auth_header: "Authorization".into(),
                auth_prefix: "Bearer ".into(),
                api_key: None,
                api_keys: vec![
                    ProviderApiKeyConfig {
                        label: Some("m1".into()),
                        key: "tok-11111111".into(),
                        account_id: None,
                        limits: Default::default(),
                        weight: 1,
                        enabled: true,
                    },
                    ProviderApiKeyConfig {
                        label: Some("m2".into()),
                        key: "tok-22222222".into(),
                        account_id: None,
                        limits: Default::default(),
                        weight: 1,
                        enabled: true,
                    },
                ],
                key_strategy: ApiKeyStrategy::RoundRobin,
                api_key_pool: None,
                oauth_pool: None,
                headers: HashMap::new(),
                tool_prefix: None,
                allowed_tools: vec![],
                denied_tools: vec![],
                timeout_seconds: None,
                description: None,
                enabled: true,
            },
        );
        let cfg = McpGatewayConfig {
            enabled: true,
            servers,
            ..Default::default()
        };
        let bal = McpKeyBalancer::new(&cfg);
        let pools = HashMap::new();

        let k1 = bal.candidate_keys("docs", &cfg.servers["docs"], &pools);
        assert_eq!(k1[0].label, "m1");
        let k2 = bal.candidate_keys("docs", &cfg.servers["docs"], &pools);
        assert_eq!(k2[0].label, "m2");

        bal.record_failure("docs", Some(0), Some(429), "rate limited".into(), 60);
        let k3 = bal.candidate_keys("docs", &cfg.servers["docs"], &pools);
        assert_eq!(k3[0].label, "m2");
    }

    /// Upstream that, like the Swift MCP SDK, answers 404 to every request carrying an
    /// unknown session id, `initialize` included. `session` holds the only live session;
    /// `initialize` sets it to `next_session` (`None`: the upstream issues no session).
    #[derive(Default)]
    struct SessionUpstream {
        session: Option<String>,
        next_session: Option<String>,
    }

    async fn session_upstream_handler(
        State(state): State<Arc<std::sync::Mutex<SessionUpstream>>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        let mut up = state.lock().unwrap();
        let sent = headers
            .get("mcp-session-id")
            .map(|v| v.to_str().unwrap().to_string());
        if sent.is_some() && sent != up.session {
            return (StatusCode::NOT_FOUND, "Session not found").into_response();
        }
        let result = json!({ "jsonrpc": "2.0", "id": body["id"], "result": {} });
        if body["method"] == "initialize" {
            up.session = up.next_session.clone();
            return match &up.session {
                Some(sid) => ([("mcp-session-id", sid.clone())], Json(result)).into_response(),
                None => Json(result).into_response(),
            };
        }
        if sent != up.session {
            return (StatusCode::BAD_REQUEST, "Session required").into_response();
        }
        Json(result).into_response()
    }

    /// Open session `s1`, make the upstream forget it, then call again.
    async fn call_after_session_loss(
        next_session: Option<&str>,
    ) -> (McpGateway, Result<(), String>) {
        let state = Arc::new(std::sync::Mutex::new(SessionUpstream {
            session: Some("unopened".into()),
            next_session: Some("s1".into()),
        }));
        let app = Router::new()
            .route("/mcp", axum::routing::post(session_upstream_handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let server: McpServerConfig = serde_json::from_value(json!({ "url": url })).unwrap();
        let gw = McpGateway::new(
            McpGatewayConfig {
                enabled: true,
                ..Default::default()
            },
            HashMap::new(),
        );
        gw.call_upstream_rpc("up", &server, "tools/list", None)
            .await
            .expect("first call opens a session");

        {
            let mut up = state.lock().unwrap();
            up.session = None;
            up.next_session = next_session.map(str::to_string);
        }
        let res = gw
            .call_upstream_rpc("up", &server, "tools/list", None)
            .await
            .map(|_| ());
        (gw, res)
    }

    fn cached_sessions(gw: &McpGateway) -> Vec<String> {
        gw.session_ids.read().unwrap().values().cloned().collect()
    }

    #[tokio::test]
    async fn opens_a_new_session_when_the_upstream_forgot_the_cached_one() {
        let (gw, res) = call_after_session_loss(Some("s2")).await;
        assert_eq!(res, Ok(()));
        assert_eq!(cached_sessions(&gw), ["s2"]);
    }

    #[tokio::test]
    async fn drops_the_cached_session_when_the_upstream_no_longer_issues_one() {
        let (gw, res) = call_after_session_loss(None).await;
        assert_eq!(res, Ok(()));
        assert!(cached_sessions(&gw).is_empty());
    }
}
