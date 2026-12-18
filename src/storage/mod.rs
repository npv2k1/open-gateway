//! SQLite persistence layer for Virtual API Keys and LLM usage logs

pub mod alerts;
pub(crate) mod arena;
pub mod captures;
mod combo_slo;
pub mod forecast;
mod hosts;
pub mod interactions;
mod key_pool_stats;
pub mod mcp_oauth;
pub mod mcp_tool_logs;
pub mod oauth;
mod provider_models;
pub(crate) mod request_trace;
pub mod response_cache;
pub(crate) mod responses;
mod schema;
mod thought_signatures;
pub(crate) mod trace_logs;
mod upstream_quota;
mod usage_logs;
mod usage_stats;
mod virtual_keys;
pub use alerts::{AlertEventRow, GatewayErrorRateStat, NewAlertEvent};
pub use combo_slo::{
    compute_combo_slo, nearest_rank_percentile, resolve_slo_window, ComboDef, ComboSloQuery,
    ComboSloReport, ComboSloResponse, ComboSloThreshold, ComboSloThresholdInput, SloSample,
    SloStatus, DEFAULT_THRESHOLD_KEY, SLO_METHOD,
};
pub use forecast::{DailyCostRow, DimensionDailyCostRow, ForecastDimension};
pub use key_pool_stats::{KeyPoolKeyStat, KeyPoolSeriesPoint, KeyPoolStats};
pub use mcp_tool_logs::{McpToolCallLog, McpToolLogQuery, McpToolStat};
pub use oauth::{
    OAuthAuditEntry, OAuthConnectionRow, OAuthConnectionSecret, OAuthConnectionSummary,
    OAUTH_STATE_ACTIVE, OAUTH_STATE_ERROR, OAUTH_STATE_EXPIRING, OAUTH_STATE_NEEDS_REAUTH,
    OAUTH_STATE_REFRESHING, OAUTH_STATE_REVOKED,
};
pub(crate) use upstream_quota::UpstreamQuotaTicket;
pub use upstream_quota::{UpstreamCounter, UpstreamQuotaCounter};

use crate::llm::types::PromptCacheAccounting;
use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Thread-safe SQLite storage handle
#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    path: Option<std::path::PathBuf>,
    // All live handles share this advisory lock, including handles retained during reload.
    _reservation_lock: Option<Arc<File>>,
}

/// Stored virtual API key record (never includes raw key)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualKeyRecord {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_gateways: Vec<String>,
    #[serde(default)]
    pub allowed_mcp_servers: Vec<String>,
    #[serde(default = "default_capture_policy")]
    pub capture: String,
    pub max_budget_usd: Option<f64>,
    pub spend_usd: f64,
    pub rpm_limit: Option<u32>,
    pub tpm_limit: Option<u64>,
    pub enabled: bool,
    pub expires_at: Option<String>,
    pub metadata: serde_json::Value,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

/// Response returned once upon creating a virtual key
#[derive(Debug, Clone, Serialize)]
pub struct CreatedVirtualKey {
    pub record: VirtualKeyRecord,
    pub raw_key: String,
}

/// Request payload to create a virtual key
#[derive(Debug, Clone, Deserialize)]
pub struct CreateVirtualKeyRequest {
    pub name: String,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_gateways: Vec<String>,
    #[serde(default)]
    pub allowed_mcp_servers: Vec<String>,
    #[serde(default)]
    pub capture: Option<String>,
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
    #[serde(default)]
    pub rpm_limit: Option<u32>,
    #[serde(default)]
    pub tpm_limit: Option<u64>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

/// Request payload to update a virtual key
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateVirtualKeyRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_gateways: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_mcp_servers: Option<Vec<String>>,
    #[serde(default)]
    pub capture: Option<String>,
    #[serde(default)]
    pub max_budget_usd: Option<Option<f64>>,
    #[serde(default)]
    pub rpm_limit: Option<Option<u32>>,
    #[serde(default)]
    pub tpm_limit: Option<Option<u64>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub expires_at: Option<Option<String>>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

/// Metadata for a single discovered upstream provider model
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderModelMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// Persistent SQLite cache record for `(gateway, provider)` model lists
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedProviderModels {
    pub gateway: String,
    pub provider: String,
    pub base_url_hash: String,
    pub models: Vec<String>,
    pub metadata: std::collections::HashMap<String, ProviderModelMeta>,
    pub source: String,
    pub fetched_at: i64,
    pub error: Option<String>,
}

fn default_true() -> bool {
    true
}

/// One upstream provider call made while serving a request.
#[derive(Debug, Clone, Serialize)]
pub struct NewProviderAttempt {
    pub request_id: String,
    pub ordinal: u32,
    pub provider: String,
    pub model: String,
    pub key_label: Option<String>,
    pub outcome: String,
    pub status_code: Option<u16>,
    pub latency_ms: f64,
}

/// Usage log row to insert into SQLite
#[derive(Debug, Clone)]
pub struct NewUsageLog {
    pub request_id: String,
    pub gateway: String,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub ingress_format: String,
    pub requested_model: String,
    pub resolved_provider: String,
    pub resolved_model: String,
    pub upstream_key_label: Option<String>,
    pub fallback_count: u32,
    pub stream: bool,
    pub status_code: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub grounded: bool,
    pub prompt_cache: Option<PromptCacheAccounting>,
    pub latency_ms: f64,
    pub ttft_ms: Option<f64>,
    pub error_message: Option<String>,
}

/// Stored usage log entry returned to the dashboard
#[derive(Debug, Clone, Serialize)]
pub struct UsageLogRow {
    pub id: i64,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split_parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_loop_parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_loop: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_of: Option<String>,
    pub gateway: String,
    pub timestamp: String,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub ingress_format: String,
    pub requested_model: String,
    pub resolved_provider: String,
    pub resolved_model: String,
    pub upstream_key_label: Option<String>,
    pub fallback_count: u32,
    pub stream: bool,
    pub status_code: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub reported_prompt_tokens: u64,
    pub reported_total_tokens: u64,
    pub cost_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_cost_usd: Option<f64>,
    pub grounded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_input_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_output_seconds: Option<f64>,
    pub prompt_cache: Option<PromptCacheAccounting>,
    pub latency_ms: f64,
    pub ttft_ms: Option<f64>,
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
}

fn default_capture_policy() -> String {
    "allow".to_string()
}

fn normalize_capture_policy(raw: Option<&str>) -> anyhow::Result<String> {
    let v = raw.unwrap_or("allow").trim().to_ascii_lowercase();
    if v.is_empty() {
        return Ok("allow".to_string());
    }
    match v.as_str() {
        "never" | "allow" | "always" => Ok(v),
        _ => anyhow::bail!(
            "Invalid capture policy '{}' (expected 'never', 'allow', or 'always')",
            v
        ),
    }
}

/// Filter options when querying usage logs
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageLogFilter {
    pub ingress: Option<String>,
    pub tool_loop_parent_id: Option<String>,
    pub split_parent_id: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub gateway: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub virtual_key_id: Option<String>,
    pub upstream_key: Option<String>,
    /// With `upstream_key`: only requests where an attempt on that key failed
    /// (the request itself may have succeeded on another key)
    #[serde(default)]
    pub upstream_key_failed: bool,
    pub status_class: Option<String>,
    pub search: Option<String>,
    /// Inclusive lower time bound (UTC). RFC 3339, or `YYYY-MM-DD[THH:MM[:SS]]` read as UTC.
    pub from: Option<String>,
    /// Exclusive upper time bound (UTC). Same formats as `from`.
    pub to: Option<String>,
}

/// Maximum number of rows a single CSV export may contain.
pub const USAGE_EXPORT_MAX_ROWS: u64 = 200_000;

/// Header line of the usage CSV export.
pub const USAGE_CSV_HEADER: &str = "timestamp_utc,request_id,requested_model,resolved_provider,resolved_model,status_code,prompt_tokens,completion_tokens,total_tokens,cost_usd,uncached_input_tokens,cache_read_input_tokens,cache_write_input_tokens,cache_write_long_input_tokens,upstream_cost_estimate_usd,cache_savings_estimate_usd,ttft_ms,audio_input_seconds,audio_output_seconds";

/// Why a usage log query or export was rejected.
#[derive(Debug)]
pub enum UsageQueryError {
    /// The filter itself is invalid (bad time bound); maps to HTTP 400.
    InvalidFilter(String),
    /// The export would exceed [`USAGE_EXPORT_MAX_ROWS`]; maps to HTTP 413.
    TooManyRows(u64),
    /// Database failure; maps to HTTP 500.
    Storage(anyhow::Error),
}

impl std::fmt::Display for UsageQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFilter(msg) => write!(f, "{}", msg),
            Self::TooManyRows(n) => write!(
                f,
                "{} rows match; narrow the time range (export limit is {} rows)",
                n, USAGE_EXPORT_MAX_ROWS
            ),
            Self::Storage(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for UsageQueryError {}

impl From<anyhow::Error> for UsageQueryError {
    fn from(e: anyhow::Error) -> Self {
        Self::Storage(e)
    }
}

impl From<rusqlite::Error> for UsageQueryError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e.into())
    }
}

/// Parse a time bound into the same RFC 3339 UTC text form used by stored timestamps,
/// so that plain string comparison in SQLite orders correctly.
pub fn parse_utc_bound(raw: &str) -> Result<String, String> {
    use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
    let v = raw.trim();
    let dt: DateTime<Utc> = if let Ok(dt) = DateTime::parse_from_rfc3339(v) {
        dt.with_timezone(&Utc)
    } else if let Some(naive) = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|fmt| NaiveDateTime::parse_from_str(v, fmt).ok())
    {
        naive.and_utc()
    } else if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
        d.and_hms_opt(0, 0, 0).expect("midnight").and_utc()
    } else {
        return Err(format!(
            "invalid time '{}': use RFC 3339 (2026-11-29T10:00:00Z) or YYYY-MM-DDTHH:MM (UTC)",
            raw
        ));
    };
    // Same format as `Utc::now().to_rfc3339()` used on insert (AutoSi, "+00:00").
    Ok(dt.to_rfc3339_opts(SecondsFormat::AutoSi, false))
}

/// Escape one CSV field (RFC 4180). Text cells that a spreadsheet would treat as a
/// formula get a leading apostrophe (CSV injection guard).
fn csv_text(value: &str) -> String {
    let guarded = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{}", value)
    } else {
        value.to_string()
    };
    if guarded.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// Normalize a stored RFC 3339 timestamp to `YYYY-MM-DDTHH:MM:SS.ffffffZ`.
fn csv_timestamp(raw: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(raw) {
        Ok(dt) => dt
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        Err(_) => raw.to_string(),
    }
}

// The cache breakdown is a complete input count. Some providers already include it in
// prompt_tokens, while Anthropic's legacy count includes only uncached input.
const REPORTED_INPUT_SQL: &str = "
    MAX(prompt_tokens, COALESCE(
        json_extract(prompt_cache_json, '$.uncached_input_tokens') +
        json_extract(prompt_cache_json, '$.cache_read_input_tokens') +
        json_extract(prompt_cache_json, '$.cache_write_input_tokens'), 0))";
const EMBEDDING_COND_SQL: &str = "ingress_format IN ('openai_embeddings', 'task_embedding')";
const CACHE_READ_SUM_SQL: &str =
    "SUM(json_extract(prompt_cache_json, '$.cache_read_input_tokens'))";
const CACHE_WRITE_SUM_SQL: &str =
    "SUM(json_extract(prompt_cache_json, '$.cache_write_input_tokens'))";

fn reported_total_sql() -> String {
    format!(
        "MAX(total_tokens, prompt_tokens + completion_tokens) + ({REPORTED_INPUT_SQL} - prompt_tokens)"
    )
}

/// Render usage rows as a CSV document (header always present, CRLF line endings).
pub fn usage_logs_to_csv(rows: &[UsageLogRow]) -> String {
    let mut out = String::with_capacity(128 + rows.len() * 160);
    out.push_str(USAGE_CSV_HEADER);
    out.push_str("\r\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},",
            csv_timestamp(&r.timestamp),
            csv_text(&r.request_id),
            csv_text(&r.requested_model),
            csv_text(&r.resolved_provider),
            csv_text(&r.resolved_model),
            r.status_code,
            r.reported_prompt_tokens,
            r.completion_tokens,
            r.reported_total_tokens,
            r.cost_usd,
        ));
        if let Some(cache) = r.prompt_cache {
            out.push_str(&format!(
                "{},{},{},{},{},{},",
                cache.usage.uncached_input_tokens,
                cache.usage.cache_read_input_tokens,
                cache.usage.cache_write_input_tokens,
                csv_number(cache.usage.cache_write_long_input_tokens),
                csv_number(cache.upstream_cost_estimate_usd),
                csv_number(cache.cache_savings_estimate_usd),
            ));
        } else {
            out.push_str(",,,,,,");
        }
        out.push_str(&csv_number(r.ttft_ms));
        out.push(',');
        out.push_str(&csv_number(r.audio_input_seconds));
        out.push(',');
        out.push_str(&csv_number(r.audio_output_seconds));
        out.push_str("\r\n");
    }
    out
}

fn optional_token_count(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(column)
        .map(|count| count.map(|count| count.max(0) as u64))
}

fn csv_number(value: Option<impl ToString>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Paginated usage logs response
#[derive(Debug, Clone, Serialize)]
pub struct UsageLogPage {
    pub total: u64,
    pub limit: u32,
    pub offset: u32,
    pub rows: Vec<UsageLogRow>,
}

/// Aggregated usage row per model
#[derive(Debug, Clone, Serialize)]
pub struct ModelUsageRow {
    pub model: String,
    pub requests: u64,
    pub errors: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated usage row per provider
#[derive(Debug, Clone, Serialize)]
pub struct ProviderUsageRow {
    pub provider: String,
    pub requests: u64,
    pub errors: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated usage row per consumer account (virtual key or master/anon)
#[derive(Debug, Clone, Serialize)]
pub struct AccountUsageRow {
    pub account_id: Option<String>,
    pub account_name: String,
    pub requests: u64,
    pub errors: u64,
    pub error_rate: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub embedding_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated usage & error ranking row per upstream provider key
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamKeyUsageRow {
    pub provider: String,
    pub key_label: String,
    pub attempts: u64,
    pub attempt_errors: u64,
    pub rate_limit_errors: u64,
    pub auth_errors: u64,
    pub server_errors: u64,
    pub requests: u64,
    pub request_errors: u64,
    pub error_count: u64,
    pub error_rate: f64,
    pub error_rank: Option<u32>,
    pub is_most_failing: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub embedding_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
    pub last_error_status: Option<u16>,
    pub last_error_at: Option<String>,
}

/// Filter options for scoped time-series analytics charts
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageTimeSeriesFilter {
    pub hours: Option<u32>,
    pub gateway: Option<String>,
    pub account_id: Option<String>,
    pub provider: Option<String>,
    pub key_label: Option<String>,
}

/// Scoped time-series payload
#[derive(Debug, Clone, Serialize)]
pub struct UsageTimeSeries {
    pub window_hours: u32,
    pub buckets: Vec<TimeSeriesBucket>,
}

/// Time-series bucket for dashboard charts
#[derive(Debug, Clone, Serialize)]
pub struct TimeSeriesBucket {
    pub bucket: String,
    pub requests: u64,
    pub errors: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub embedding_tokens: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Summary analytics payload
#[derive(Debug, Clone, Serialize)]
pub struct UsageSummary {
    pub window_hours: u32,
    pub total_requests: u64,
    pub error_requests: u64,
    pub fallback_requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub embedding_tokens: u64,
    pub embedding_requests: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub total_cost_usd: f64,
    pub avg_latency_ms: f64,
    pub avg_ttft_ms: Option<f64>,
    pub by_model: Vec<ModelUsageRow>,
    pub by_provider: Vec<ProviderUsageRow>,
    pub by_account: Vec<AccountUsageRow>,
    pub by_upstream_key: Vec<UpstreamKeyUsageRow>,
    pub most_failing_key: Option<UpstreamKeyUsageRow>,
    pub timeseries: Vec<TimeSeriesBucket>,
}

#[cfg(test)]
mod tests;
