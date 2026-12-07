//! SQLite persistence layer for Virtual API Keys and LLM usage logs

pub mod alerts;
pub(crate) mod arena;
pub mod captures;
mod combo_slo;
pub mod forecast;
pub mod interactions;
pub mod oauth;
pub mod response_cache;
pub(crate) mod responses;
mod thought_signatures;
mod upstream_quota;
pub use alerts::{AlertEventRow, GatewayErrorRateStat, NewAlertEvent};
pub use combo_slo::{
    compute_combo_slo, nearest_rank_percentile, resolve_slo_window, ComboDef, ComboSloQuery,
    ComboSloReport, ComboSloResponse, ComboSloThreshold, ComboSloThresholdInput, SloSample,
    SloStatus, DEFAULT_THRESHOLD_KEY, SLO_METHOD,
};
pub use forecast::{DailyCostRow, DimensionDailyCostRow, ForecastDimension};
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

impl Storage {
    /// Open or create a SQLite database at `path`
    pub fn open(path: &str) -> anyhow::Result<Self> {
        if path != ":memory:" {
            if let Some(parent) = Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!("Failed to create parent directory for DB '{}'", path)
                    })?;
                }
            }
        }

        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite database '{}'", path))?;
        Self::init_conn(conn, (path != ":memory:").then_some(path))
    }

    /// Open an isolated in-memory SQLite database (for unit/integration tests)
    pub fn open_in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn, None)
    }

    fn init_conn(conn: Connection, db_path: Option<&str>) -> anyhow::Result<Self> {
        response_cache::init(&conn)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS virtual_keys (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                key_prefix TEXT NOT NULL,
                key_hash TEXT NOT NULL UNIQUE,
                allowed_models TEXT NOT NULL DEFAULT '[]',
                allowed_gateways TEXT NOT NULL DEFAULT '[]',
                allowed_mcp_servers TEXT NOT NULL DEFAULT '[]',
                capture_policy TEXT NOT NULL DEFAULT 'allow',
                max_budget_usd REAL,
                spend_usd REAL NOT NULL DEFAULT 0.0,
                rpm_limit INTEGER,
                tpm_limit INTEGER,
                enabled INTEGER NOT NULL DEFAULT 1,
                expires_at TEXT,
                metadata TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                last_used_at TEXT
            );

            CREATE TABLE IF NOT EXISTS llm_budget_reservations (
                request_id TEXT PRIMARY KEY,
                virtual_key_id TEXT NOT NULL,
                amount_usd REAL NOT NULL CHECK(amount_usd >= 0)
            );
            CREATE INDEX IF NOT EXISTS idx_budget_reservations_key
                ON llm_budget_reservations(virtual_key_id);

            CREATE TABLE IF NOT EXISTS llm_usage_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                request_id TEXT NOT NULL,
                gateway TEXT NOT NULL DEFAULT '',
                timestamp TEXT NOT NULL,
                virtual_key_id TEXT,
                virtual_key_name TEXT,
                ingress_format TEXT NOT NULL,
                requested_model TEXT NOT NULL,
                resolved_provider TEXT NOT NULL,
                resolved_model TEXT NOT NULL,
                upstream_key_label TEXT,
                fallback_count INTEGER NOT NULL DEFAULT 0,
                stream INTEGER NOT NULL DEFAULT 0,
                status_code INTEGER NOT NULL,
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                total_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                latency_ms REAL NOT NULL,
                ttft_ms REAL,
                error_message TEXT,
                prompt_cache_json TEXT
            );

            CREATE TABLE IF NOT EXISTS llm_upstream_key_counters (
                key_id TEXT NOT NULL,
                counter TEXT NOT NULL,
                window INTEGER NOT NULL,
                used REAL NOT NULL,
                generation INTEGER NOT NULL,
                PRIMARY KEY (key_id, counter)
            );

            CREATE TABLE IF NOT EXISTS llm_provider_attempts (
                request_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                key_label TEXT,
                outcome TEXT NOT NULL,
                status_code INTEGER,
                latency_ms REAL NOT NULL,
                timestamp TEXT,
                PRIMARY KEY (request_id, ordinal)
            );

            CREATE TABLE IF NOT EXISTS llm_combo_slo_thresholds (
                combo TEXT PRIMARY KEY,
                success_target_pct REAL NOT NULL,
                p95_target_ms REAL,
                min_samples INTEGER NOT NULL,
                updated_at TEXT
            );

            CREATE TABLE IF NOT EXISTS provider_models (
                gateway TEXT NOT NULL,
                provider TEXT NOT NULL,
                base_url_hash TEXT NOT NULL,
                models_json TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                source TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                error TEXT,
                PRIMARY KEY (gateway, provider)
            );

            CREATE TABLE IF NOT EXISTS captures (
                id TEXT PRIMARY KEY,
                request_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                gateway TEXT NOT NULL,
                combo TEXT NOT NULL,
                virtual_key_id TEXT,
                status INTEGER NOT NULL,
                latency_ms REAL NOT NULL,
                fallback_count INTEGER NOT NULL DEFAULT 0,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                truncated INTEGER NOT NULL DEFAULT 0,
                session_id TEXT,
                traffic_type TEXT NOT NULL DEFAULT '',
                split_parent_id TEXT
            );

            CREATE TABLE IF NOT EXISTS capture_parts (
                capture_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                attempt_no INTEGER NOT NULL DEFAULT 0,
                provider TEXT,
                model TEXT,
                status INTEGER,
                headers_json TEXT NOT NULL DEFAULT '{}',
                body BLOB NOT NULL,
                body_mime TEXT NOT NULL DEFAULT 'application/json',
                truncated INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (capture_id, seq),
                FOREIGN KEY (capture_id) REFERENCES captures(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_captures_request_id ON captures(request_id);
            CREATE INDEX IF NOT EXISTS idx_captures_created_at ON captures(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_captures_gateway ON captures(gateway);

            CREATE INDEX IF NOT EXISTS idx_llm_logs_request ON llm_usage_logs(request_id);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_ts ON llm_usage_logs(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_model ON llm_usage_logs(requested_model);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_provider ON llm_usage_logs(resolved_provider);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_vkey ON llm_usage_logs(virtual_key_id);

            CREATE TABLE IF NOT EXISTS oauth_connections (
                id TEXT PRIMARY KEY,
                pool_id TEXT NOT NULL,
                owner TEXT,
                label TEXT,
                subject TEXT,
                email TEXT,
                scopes TEXT NOT NULL DEFAULT '[]',
                state TEXT NOT NULL DEFAULT 'active',
                enabled INTEGER NOT NULL DEFAULT 1,
                token_preview TEXT NOT NULL DEFAULT '',
                secret_ciphertext BLOB NOT NULL,
                issued_at INTEGER,
                expires_at INTEGER,
                last_refreshed_at INTEGER,
                last_used_at INTEGER,
                use_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                metadata TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_conn_pool ON oauth_connections(pool_id);
            CREATE INDEX IF NOT EXISTS idx_oauth_conn_state ON oauth_connections(state);

            CREATE TABLE IF NOT EXISTS oauth_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                actor TEXT NOT NULL,
                action TEXT NOT NULL,
                pool_id TEXT NOT NULL,
                connection_id TEXT,
                detail TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_audit_ts ON oauth_audit(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_oauth_audit_pool ON oauth_audit(pool_id);

            CREATE TABLE IF NOT EXISTS gemini_thought_signatures (
                call_id TEXT PRIMARY KEY,
                signature TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_gemini_thought_sig_created ON gemini_thought_signatures(created_at);

            CREATE TABLE IF NOT EXISTS alert_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                at TEXT NOT NULL,
                kind TEXT NOT NULL,
                subject TEXT NOT NULL,
                status TEXT NOT NULL,
                message TEXT NOT NULL,
                channels TEXT NOT NULL,
                delivery_result TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_alert_events_at ON alert_events(at DESC, id DESC);
            ",
        )?;

        // Serialize the schema check and ALTER so concurrent reloads can both open older databases.
        let migration =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
        for (table, column, col_type) in [
            (
                "virtual_keys",
                "allowed_gateways",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "virtual_keys",
                "capture_policy",
                "TEXT NOT NULL DEFAULT 'allow'",
            ),
            (
                "virtual_keys",
                "allowed_mcp_servers",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            ("llm_usage_logs", "gateway", "TEXT NOT NULL DEFAULT ''"),
            ("llm_usage_logs", "prompt_cache_json", "TEXT"),
            ("llm_usage_logs", "upstream_key_label", "TEXT"),
            ("llm_usage_logs", "saved_cost_usd", "REAL"),
            ("llm_usage_logs", "grounded", "INTEGER NOT NULL DEFAULT 0"),
            ("llm_usage_logs", "audio_input_seconds", "REAL"),
            ("llm_usage_logs", "audio_output_seconds", "REAL"),
            ("llm_usage_logs", "tool_loop_json", "TEXT"),
            ("llm_provider_attempts", "key_label", "TEXT"),
            ("llm_provider_attempts", "timestamp", "TEXT"),
            ("captures", "traffic_type", "TEXT NOT NULL DEFAULT ''"),
            ("captures", "split_parent_id", "TEXT"),
        ] {
            let exists: bool = migration.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}')"),
                [],
                |row| row.get(0),
            )?;
            if !exists {
                migration.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {col_type}"),
                    [],
                )?;
            }
        }
        migration.commit()?;

        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_llm_logs_gateway
                ON llm_usage_logs(gateway);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_upstream_key
                ON llm_usage_logs(resolved_provider, upstream_key_label);
            CREATE INDEX IF NOT EXISTS idx_captures_traffic_type
                ON captures(traffic_type);
            CREATE INDEX IF NOT EXISTS idx_captures_split_parent
                ON captures(split_parent_id);
            CREATE INDEX IF NOT EXISTS idx_llm_attempts_ts
                ON llm_provider_attempts(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_llm_attempts_provider_key
                ON llm_provider_attempts(provider, key_label);
            ",
        )?;

        arena::init(&conn)?;
        interactions::init(&conn)?;
        responses::init(&conn)?;

        let reservation_lock = if let Some(path) = db_path {
            let mut lock_path = std::fs::canonicalize(path)?.into_os_string();
            lock_path.push(".reservations.lock");
            let lock = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)?;
            match lock.try_lock() {
                Ok(()) => {
                    // No process can own a live request. Reclaim holds abandoned by a crash.
                    conn.execute("DELETE FROM llm_budget_reservations", [])?;
                    conn.execute(
                        "UPDATE arena_runs SET status = 'interrupted' WHERE status = 'running'",
                        [],
                    )?;
                    lock.unlock()?;
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
            lock.lock_shared()?;
            Some(Arc::new(lock))
        } else {
            None
        };

        Ok(Self {
            _reservation_lock: reservation_lock,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Hash a raw virtual key to lowercase hex SHA-256
    pub fn hash_virtual_key(raw: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Generate a new virtual API key string (`sk-og-<32hex>`) and display prefix
    fn generate_raw_key() -> (String, String) {
        let hex_part = uuid::Uuid::new_v4().simple().to_string();
        let raw = format!("sk-og-{}", hex_part);
        let prefix = format!("{}…{}", &raw[..10], &raw[raw.len() - 4..]);
        (raw, prefix)
    }

    fn row_to_virtual_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<VirtualKeyRecord> {
        let allowed_raw: String = row.get(3)?;
        let allowed_gw_raw: String = row.get(13)?;
        let metadata_raw: String = row.get(10)?;
        let allowed_models: Vec<String> = serde_json::from_str(&allowed_raw).unwrap_or_default();
        let allowed_gateways: Vec<String> =
            serde_json::from_str(&allowed_gw_raw).unwrap_or_default();
        let metadata: serde_json::Value =
            serde_json::from_str(&metadata_raw).unwrap_or_else(|_| serde_json::json!({}));

        Ok(VirtualKeyRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            key_prefix: row.get(2)?,
            allowed_models,
            allowed_gateways,
            allowed_mcp_servers: serde_json::from_str(&row.get::<_, String>(15)?)
                .unwrap_or_default(),
            capture: row
                .get::<_, String>(14)
                .unwrap_or_else(|_| "allow".to_string()),
            max_budget_usd: row.get(4)?,
            spend_usd: row.get(5)?,
            rpm_limit: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u32),
            tpm_limit: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
            enabled: row.get::<_, i64>(8)? != 0,
            expires_at: row.get(9)?,
            metadata,
            created_at: row.get(11)?,
            last_used_at: row.get(12)?,
        })
    }

    /// Create a new virtual API key and return the raw secret once
    pub fn create_virtual_key(
        &self,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            anyhow::bail!("Virtual key name cannot be empty");
        }

        let id = uuid::Uuid::new_v4().to_string();
        let (raw_key, key_prefix) = Self::generate_raw_key();
        let key_hash = Self::hash_virtual_key(&raw_key);
        let allowed_models_json = serde_json::to_string(&req.allowed_models)?;
        let allowed_gateways_json = serde_json::to_string(&req.allowed_gateways)?;
        let allowed_mcp_servers_json = serde_json::to_string(&req.allowed_mcp_servers)?;
        let metadata_val = req.metadata.unwrap_or_else(|| serde_json::json!({}));
        let metadata_json = serde_json::to_string(&metadata_val)?;
        let created_at = chrono::Utc::now().to_rfc3339();

        let capture = normalize_capture_policy(req.capture.as_deref())?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        conn.execute(
            "INSERT INTO virtual_keys (
                id, name, key_prefix, key_hash, allowed_models, allowed_gateways,
                capture_policy, max_budget_usd, spend_usd, rpm_limit, tpm_limit,
                enabled, expires_at, metadata, created_at, allowed_mcp_servers
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0.0, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                id,
                name,
                key_prefix,
                key_hash,
                allowed_models_json,
                allowed_gateways_json,
                capture,
                req.max_budget_usd,
                req.rpm_limit.map(|v| v as i64),
                req.tpm_limit.map(|v| v as i64),
                if req.enabled { 1 } else { 0 },
                req.expires_at,
                metadata_json,
                created_at,
                allowed_mcp_servers_json,
            ],
        )?;

        let record = VirtualKeyRecord {
            id,
            name,
            key_prefix,
            allowed_models: req.allowed_models,
            allowed_gateways: req.allowed_gateways,
            allowed_mcp_servers: req.allowed_mcp_servers,
            capture,
            max_budget_usd: req.max_budget_usd,
            spend_usd: 0.0,
            rpm_limit: req.rpm_limit,
            tpm_limit: req.tpm_limit,
            enabled: req.enabled,
            expires_at: req.expires_at,
            metadata: metadata_val,
            created_at,
            last_used_at: None,
        };

        Ok(CreatedVirtualKey { record, raw_key })
    }

    /// List all virtual keys (newest first)
    pub fn list_virtual_keys(&self) -> anyhow::Result<Vec<VirtualKeyRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let mut stmt = conn.prepare(
            "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                    rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                    allowed_gateways, capture_policy, allowed_mcp_servers
             FROM virtual_keys
             ORDER BY created_at DESC",
        )?;

        let rows = stmt.query_map([], Self::row_to_virtual_key)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Look up a virtual key by its raw secret string
    pub fn get_virtual_key_by_raw(
        &self,
        raw_key: &str,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let hash = Self::hash_virtual_key(raw_key);
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let record = conn
            .query_row(
                "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                        allowed_gateways, capture_policy, allowed_mcp_servers
                 FROM virtual_keys
                 WHERE key_hash = ?1",
                params![hash],
                Self::row_to_virtual_key,
            )
            .optional()?;
        Ok(record)
    }

    /// Get a virtual key by ID
    pub fn get_virtual_key(&self, id: &str) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let record = conn
            .query_row(
                "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                        allowed_gateways, capture_policy, allowed_mcp_servers
                 FROM virtual_keys
                 WHERE id = ?1",
                params![id],
                Self::row_to_virtual_key,
            )
            .optional()?;
        Ok(record)
    }

    /// Update mutable fields of a virtual key
    pub fn update_virtual_key(
        &self,
        id: &str,
        req: UpdateVirtualKeyRequest,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let existing = match self.get_virtual_key(id)? {
            Some(k) => k,
            None => return Ok(None),
        };

        let name = req
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or(existing.name);
        let allowed_models = req.allowed_models.unwrap_or(existing.allowed_models);
        let allowed_gateways = req.allowed_gateways.unwrap_or(existing.allowed_gateways);
        let allowed_mcp_servers = req
            .allowed_mcp_servers
            .unwrap_or(existing.allowed_mcp_servers);
        let capture = match req.capture.as_deref() {
            Some(c) => normalize_capture_policy(Some(c))?,
            None => existing.capture,
        };
        let max_budget_usd = req.max_budget_usd.unwrap_or(existing.max_budget_usd);
        let rpm_limit = req.rpm_limit.unwrap_or(existing.rpm_limit);
        let tpm_limit = req.tpm_limit.unwrap_or(existing.tpm_limit);
        let enabled = req.enabled.unwrap_or(existing.enabled);
        let expires_at = req.expires_at.unwrap_or(existing.expires_at);
        let metadata = req.metadata.unwrap_or(existing.metadata);

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        conn.execute(
            "UPDATE virtual_keys
             SET name = ?1, allowed_models = ?2, allowed_gateways = ?3, capture_policy = ?4,
                 max_budget_usd = ?5, rpm_limit = ?6, tpm_limit = ?7, enabled = ?8,
                 expires_at = ?9, metadata = ?10, allowed_mcp_servers = ?11
             WHERE id = ?12",
            params![
                name,
                serde_json::to_string(&allowed_models)?,
                serde_json::to_string(&allowed_gateways)?,
                capture,
                max_budget_usd,
                rpm_limit.map(|v| v as i64),
                tpm_limit.map(|v| v as i64),
                if enabled { 1 } else { 0 },
                expires_at,
                serde_json::to_string(&metadata)?,
                serde_json::to_string(&allowed_mcp_servers)?,
                id,
            ],
        )?;

        drop(conn);
        self.get_virtual_key(id)
    }

    /// Reset spend_usd back to 0.0 for a virtual key
    pub fn reset_virtual_key_spend(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE virtual_keys SET spend_usd = 0.0 WHERE id = ?1",
            params![id],
        )?;
        Ok(changed > 0)
    }

    /// Delete a virtual key by ID
    pub fn delete_virtual_key(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let changed = conn.execute("DELETE FROM virtual_keys WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// A single SQLite statement serializes admission across connections and processes.
    pub(crate) fn reserve_budget(
        &self,
        request_id: &str,
        key_id: &str,
        amount: f64,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            amount.is_finite() && amount >= 0.0,
            "Invalid budget estimate"
        );
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let inserted = conn.execute(
            "INSERT INTO llm_budget_reservations(request_id, virtual_key_id, amount_usd)
             SELECT ?1, id, ?3 FROM virtual_keys
             WHERE id = ?2 AND (max_budget_usd IS NULL OR spend_usd + ?3 +
                 (SELECT COALESCE(SUM(amount_usd), 0) FROM llm_budget_reservations WHERE virtual_key_id = ?2)
                 <= max_budget_usd)",
            params![request_id, key_id, amount],
        )?;
        Ok(inserted == 1)
    }

    /// Charge reported usage and release the hold together. Replays have no effect.
    pub(crate) fn settle_budget(&self, request_id: &str, cost_usd: f64) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if cost_usd > 0.0 {
            tx.execute(
                "UPDATE virtual_keys SET spend_usd = spend_usd + ?2, last_used_at = ?3
                 WHERE id = (SELECT virtual_key_id FROM llm_budget_reservations WHERE request_id = ?1)",
                params![request_id, cost_usd, chrono::Utc::now().to_rfc3339()],
            )?;
        }
        tx.execute(
            "DELETE FROM llm_budget_reservations WHERE request_id = ?1",
            [request_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record spend and last_used_at for a virtual key
    pub fn record_virtual_key_spend(&self, id: &str, cost_usd: f64) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE virtual_keys
             SET spend_usd = spend_usd + ?1, last_used_at = ?2
             WHERE id = ?3",
            params![cost_usd, now, id],
        )?;
        Ok(())
    }

    /// Count virtual keys
    pub fn count_virtual_keys(&self) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM virtual_keys", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn insert_provider_attempt(&self, attempt: &NewProviderAttempt) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let timestamp = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO llm_provider_attempts
             (request_id, ordinal, provider, model, key_label, outcome, status_code, latency_ms, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                attempt.request_id,
                attempt.ordinal,
                attempt.provider,
                attempt.model,
                attempt.key_label,
                attempt.outcome,
                attempt.status_code,
                attempt.latency_ms,
                timestamp,
            ],
        )?;
        Ok(())
    }

    pub fn query_provider_attempts(
        &self,
        request_id: &str,
    ) -> anyhow::Result<Vec<NewProviderAttempt>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT request_id, ordinal, provider, model, key_label, outcome, status_code, latency_ms
             FROM llm_provider_attempts WHERE request_id = ?1 ORDER BY ordinal",
        )?;
        let attempts = stmt.query_map([request_id], |row| {
            Ok(NewProviderAttempt {
                request_id: row.get(0)?,
                ordinal: row.get(1)?,
                provider: row.get(2)?,
                model: row.get(3)?,
                key_label: row.get(4)?,
                outcome: row.get(5)?,
                status_code: row.get(6)?,
                latency_ms: row.get(7)?,
            })
        })?;
        Ok(attempts.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Insert a completed or failed LLM request usage log
    pub(crate) fn shop_usage(&self, id: &str) -> anyhow::Result<Option<(i64, i64, bool)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.query_row("SELECT prompt_tokens,completion_tokens,(status_code>=400 OR error_message IS NOT NULL) FROM llm_usage_logs WHERE request_id=?1 ORDER BY id DESC LIMIT 1", [id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?)
    }

    pub fn insert_usage_log(&self, entry: &NewUsageLog) -> anyhow::Result<i64> {
        self.insert_usage_log_with_metadata(entry, None, None, None)
    }

    pub(crate) fn insert_usage_log_with_metadata(
        &self,
        entry: &NewUsageLog,
        saved_cost_usd: Option<f64>,
        audio_seconds: Option<(f64, f64)>,
        tool_loop: Option<&serde_json::Value>,
    ) -> anyhow::Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let timestamp = chrono::Utc::now().to_rfc3339();

        conn.execute(
            "INSERT INTO llm_usage_logs (
                request_id, gateway, timestamp, virtual_key_id, virtual_key_name,
                ingress_format, requested_model, resolved_provider, resolved_model,
                upstream_key_label, fallback_count, stream, status_code,
                prompt_tokens, completion_tokens, total_tokens,
                cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json, saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            params![
                entry.request_id,
                entry.gateway,
                timestamp,
                entry.virtual_key_id,
                entry.virtual_key_name,
                entry.ingress_format,
                entry.requested_model,
                entry.resolved_provider,
                entry.resolved_model,
                entry.upstream_key_label,
                entry.fallback_count as i64,
                if entry.stream { 1 } else { 0 },
                entry.status_code as i64,
                entry.prompt_tokens as i64,
                entry.completion_tokens as i64,
                entry.total_tokens as i64,
                entry.cost_usd,
                entry.latency_ms,
                entry.ttft_ms,
                entry.error_message,
                entry.prompt_cache.as_ref().map(serde_json::to_string).transpose()?,
                saved_cost_usd,
                entry.grounded,
                audio_seconds.map(|(input, _)| input),
                audio_seconds.map(|(_, output)| output),
                tool_loop.map(serde_json::to_string).transpose()?,
            ],
        )?;

        Ok(conn.last_insert_rowid())
    }

    /// Build the WHERE clause and bound values shared by list and export
    pub(crate) fn has_split_usage_log(&self, request_id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {e}"))?;
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM llm_usage_logs WHERE request_id = ?1)",
            [request_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn split_usage(
        &self,
        id: &str,
        include_children: bool,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = if include_children {
            format!("{}{id}_*", crate::llm::split::CHILD_PREFIX)
        } else {
            id.to_string()
        };
        self.usage_totals(&pattern)
    }

    pub(crate) fn usage_totals(
        &self,
        pattern: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        self.linked_usage(pattern, pattern)
    }

    pub(crate) fn json_guard_usage(
        &self,
        parent: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = format!("{}{parent}_*", crate::llm::json_guard::CHILD_PREFIX);
        let split_pattern = format!("{}{pattern}", crate::llm::split::CHILD_PREFIX);
        self.linked_usage(&pattern, &split_pattern)
    }

    pub(crate) fn mcp_loop_usage(
        &self,
        parent: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = format!("{}{parent}_*", crate::llm::mcp_tool_loop::CHILD_PREFIX);
        let guard_pattern = format!("{}{pattern}", crate::llm::json_guard::CHILD_PREFIX);
        self.linked_usage(&pattern, &guard_pattern)
    }

    fn linked_usage(
        &self,
        pattern: &str,
        nested_pattern: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {e}"))?;
        let row = conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0), COALESCE(SUM(cost_usd), 0), COALESCE(MAX(grounded), 0)
             FROM llm_usage_logs WHERE request_id GLOB ?1 OR request_id GLOB ?2",
            [pattern, nested_pattern],
            |row| {
                Ok((
                    crate::llm::types::UsageInfo {
                        prompt_tokens: row.get::<_, i64>(0)?.max(0) as u64,
                        completion_tokens: row.get::<_, i64>(1)?.max(0) as u64,
                        total_tokens: row.get::<_, i64>(2)?.max(0) as u64,
                        ..Default::default()
                    },
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        Ok(row)
    }

    fn usage_where(
        filter: &UsageLogFilter,
    ) -> Result<(String, Vec<rusqlite::types::Value>), UsageQueryError> {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(ingress) = filter
            .ingress
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            values.push(ingress.to_owned().into());
            clauses.push(format!("ingress_format = ?{}", values.len()));
        }

        for (parent, prefix, label) in [
            (
                filter.split_parent_id.as_deref(),
                crate::llm::split::CHILD_PREFIX,
                "Split",
            ),
            (
                filter.tool_loop_parent_id.as_deref(),
                crate::llm::mcp_tool_loop::CHILD_PREFIX,
                "MCP tool loop",
            ),
        ] {
            let Some(parent) = parent.map(str::trim) else {
                continue;
            };
            if (!parent.starts_with("req_") && !parent.starts_with("resp_"))
                || parent.len() > 200
                || !parent
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(UsageQueryError::InvalidFilter(format!(
                    "Invalid {label} parent request ID"
                )));
            }
            values.push(format!("{prefix}{parent}_*").into());
            clauses.push(format!("request_id GLOB ?{}", values.len()));
        }

        if let Some(gw) = filter
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(gw.to_string()));
            clauses.push(format!("gateway = ?{}", values.len()));
        }

        if let Some(model) = filter
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(model.to_string()));
            clauses.push(format!("requested_model = ?{}", values.len()));
        }
        if let Some(provider) = filter
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(provider.to_string()));
            clauses.push(format!("resolved_provider = ?{}", values.len()));
        }
        if let Some(vk) = filter
            .virtual_key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if vk == "__master__" || vk == "none" {
                clauses.push("virtual_key_id IS NULL".to_string());
            } else {
                values.push(rusqlite::types::Value::Text(vk.to_string()));
                clauses.push(format!("virtual_key_id = ?{}", values.len()));
            }
        }
        if let Some(uk) = filter
            .upstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if uk == "(untracked)" {
                clauses.push(
                    "(upstream_key_label IS NULL OR upstream_key_label = '' OR EXISTS (SELECT 1 FROM llm_provider_attempts a WHERE a.request_id = llm_usage_logs.request_id AND (a.key_label IS NULL OR a.key_label = '')))".to_string(),
                );
            } else {
                values.push(rusqlite::types::Value::Text(uk.to_string()));
                let p1 = values.len();
                values.push(rusqlite::types::Value::Text(uk.to_string()));
                let p2 = values.len();
                clauses.push(format!(
                    "(upstream_key_label = ?{} OR EXISTS (SELECT 1 FROM llm_provider_attempts a WHERE a.request_id = llm_usage_logs.request_id AND a.key_label = ?{}))",
                    p1, p2
                ));
            }
        }
        if let Some(sc) = filter.status_class.as_deref() {
            match sc {
                "2xx" => clauses.push("status_code >= 200 AND status_code < 300".to_string()),
                "4xx" => clauses.push("status_code >= 400 AND status_code < 500".to_string()),
                "5xx" => clauses.push("status_code >= 500".to_string()),
                "errors" => clauses.push("status_code >= 400".to_string()),
                _ => {}
            }
        }
        if let Some(search) = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pattern = format!("%{}%", search);
            values.push(rusqlite::types::Value::Text(pattern.clone()));
            let p1 = values.len();
            values.push(rusqlite::types::Value::Text(pattern.clone()));
            let p2 = values.len();
            values.push(rusqlite::types::Value::Text(pattern));
            let p3 = values.len();
            clauses.push(format!(
                "(request_id LIKE ?{} OR requested_model LIKE ?{} OR resolved_model LIKE ?{})",
                p1, p2, p3
            ));
        }

        if let Some(from) = filter
            .from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bound = parse_utc_bound(from).map_err(UsageQueryError::InvalidFilter)?;
            values.push(rusqlite::types::Value::Text(bound));
            clauses.push(format!("timestamp >= ?{}", values.len()));
        }
        if let Some(to) = filter
            .to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bound = parse_utc_bound(to).map_err(UsageQueryError::InvalidFilter)?;
            values.push(rusqlite::types::Value::Text(bound));
            clauses.push(format!("timestamp < ?{}", values.len()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        Ok((where_sql, values))
    }

    /// Query paginated usage logs with optional filters
    pub fn query_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<UsageLogPage, UsageQueryError> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500);
        let offset = filter.offset.unwrap_or(0);
        let (where_sql, values) = Self::usage_where(filter)?;

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let count_sql = format!("SELECT COUNT(*) FROM llm_usage_logs {}", where_sql);
        let total: i64 =
            conn.query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
                r.get(0)
            })?;

        let mut query_values = values;
        query_values.push(rusqlite::types::Value::Integer(limit as i64));
        let limit_idx = query_values.len();
        query_values.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = query_values.len();

        let select_sql = format!(
            "SELECT id, request_id, timestamp, virtual_key_id, virtual_key_name,
                    ingress_format, requested_model, resolved_provider, resolved_model,
                    fallback_count, stream, status_code,
                    prompt_tokens, completion_tokens, total_tokens,
                    cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json,
                    {REPORTED_INPUT_SQL}, {reported_total}, upstream_key_label, gateway,
                    (SELECT c.id FROM captures c WHERE c.request_id = llm_usage_logs.request_id ORDER BY c.created_at DESC LIMIT 1), saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
             FROM llm_usage_logs {}
             ORDER BY id DESC
             LIMIT ?{} OFFSET ?{}",
            where_sql, limit_idx, offset_idx, reported_total = reported_total_sql()
        );

        let mut stmt = conn.prepare(&select_sql)?;
        let iter = stmt.query_map(
            rusqlite::params_from_iter(query_values.iter()),
            Self::map_usage_row,
        )?;

        let mut rows = Vec::new();
        for r in iter {
            rows.push(r?);
        }

        Ok(UsageLogPage {
            total: total.max(0) as u64,
            limit,
            offset,
            rows,
        })
    }

    /// Every usage log matching `filter` (limit/offset ignored), oldest first, for export.
    pub fn export_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<Vec<UsageLogRow>, UsageQueryError> {
        let (where_sql, values) = Self::usage_where(filter)?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let count_sql = format!("SELECT COUNT(*) FROM llm_usage_logs {}", where_sql);
        let total: i64 =
            conn.query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
                r.get(0)
            })?;
        let total = total.max(0) as u64;
        if total > USAGE_EXPORT_MAX_ROWS {
            return Err(UsageQueryError::TooManyRows(total));
        }

        let select_sql = format!(
            "SELECT id, request_id, timestamp, virtual_key_id, virtual_key_name,
                    ingress_format, requested_model, resolved_provider, resolved_model,
                    fallback_count, stream, status_code,
                    prompt_tokens, completion_tokens, total_tokens,
                    cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json,
                    {REPORTED_INPUT_SQL}, {reported_total}, upstream_key_label, gateway,
                    (SELECT c.id FROM captures c WHERE c.request_id = llm_usage_logs.request_id ORDER BY c.created_at DESC LIMIT 1), saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
             FROM llm_usage_logs {}
             ORDER BY timestamp ASC, id ASC",
            where_sql, reported_total = reported_total_sql()
        );
        let mut stmt = conn.prepare(&select_sql)?;
        let iter = stmt.query_map(
            rusqlite::params_from_iter(values.iter()),
            Self::map_usage_row,
        )?;
        let mut rows = Vec::with_capacity(total as usize);
        for r in iter {
            rows.push(r?);
        }
        Ok(rows)
    }

    fn map_usage_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UsageLogRow> {
        let request_id: String = row.get(1)?;
        let split_parent_id = crate::llm::split::parent_id(&request_id).map(str::to_owned);
        let tool_loop_parent_id =
            crate::llm::mcp_tool_loop::parent_id(&request_id).map(str::to_owned);
        Ok(UsageLogRow {
            id: row.get(0)?,
            repair_of: crate::llm::json_guard::parent_id(&request_id).map(str::to_owned),
            request_id,
            split_parent_id,
            tool_loop_parent_id,
            tool_loop: row
                .get::<_, Option<String>>(29)?
                .and_then(|value| serde_json::from_str(&value).ok()),
            gateway: row.get(23)?,
            timestamp: row.get(2)?,
            virtual_key_id: row.get(3)?,
            virtual_key_name: row.get(4)?,
            ingress_format: row.get(5)?,
            requested_model: row.get(6)?,
            resolved_provider: row.get(7)?,
            resolved_model: row.get(8)?,
            upstream_key_label: row.get(22)?,
            fallback_count: row.get::<_, i64>(9)?.max(0) as u32,
            stream: row.get::<_, i64>(10)? != 0,
            status_code: row.get::<_, i64>(11)?.clamp(0, 999) as u16,
            prompt_tokens: row.get::<_, i64>(12)?.max(0) as u64,
            completion_tokens: row.get::<_, i64>(13)?.max(0) as u64,
            total_tokens: row.get::<_, i64>(14)?.max(0) as u64,
            reported_prompt_tokens: row.get::<_, i64>(20)?.max(0) as u64,
            reported_total_tokens: row.get::<_, i64>(21)?.max(0) as u64,
            cost_usd: row.get(15)?,
            latency_ms: row.get(16)?,
            ttft_ms: row.get(17)?,
            error_message: row.get(18)?,
            capture_id: row.get(24)?,
            saved_cost_usd: row.get(25)?,
            grounded: row.get(26)?,
            audio_input_seconds: row.get(27)?,
            audio_output_seconds: row.get(28)?,
            prompt_cache: row
                .get::<_, Option<String>>(19)?
                .map(|value| serde_json::from_str(&value))
                .transpose()
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        19,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
        })
    }

    fn query_upstream_key_stats(
        conn: &Connection,
        since: &str,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        use std::collections::HashMap;

        #[derive(Default)]
        struct Acc {
            attempts: u64,
            attempt_errors: u64,
            rate_limit_errors: u64,
            auth_errors: u64,
            server_errors: u64,
            attempt_latency_sum: f64,
            requests: u64,
            request_errors: u64,
            prompt_tokens: u64,
            completion_tokens: u64,
            embedding_tokens: u64,
            total_tokens: u64,
            cost_usd: f64,
            request_latency_sum: f64,
            last_error_status: Option<u16>,
            last_error_at: Option<String>,
        }

        let mut map: HashMap<(String, String), Acc> = HashMap::new();

        // 1. Per-attempt stats (captures every failing key attempt before fallback)
        let mut att_stmt = conn.prepare(
            "SELECT
                a.provider,
                COALESCE(NULLIF(a.key_label, ''), '(untracked)') AS klabel,
                COUNT(*) AS attempts,
                COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN 1 ELSE 0 END), 0) AS att_err,
                COALESCE(SUM(CASE WHEN a.status_code = 429 THEN 1 ELSE 0 END), 0) AS rl_err,
                COALESCE(SUM(CASE WHEN a.status_code IN (401, 403) THEN 1 ELSE 0 END), 0) AS auth_err,
                COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') AND COALESCE(a.status_code, 0) NOT IN (429, 401, 403) THEN 1 ELSE 0 END), 0) AS srv_err,
                COALESCE(SUM(a.latency_ms), 0.0) AS lat_sum,
                MAX(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN COALESCE(a.timestamp, l.timestamp) ELSE NULL END) AS last_err_ts
             FROM llm_provider_attempts a
             LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
             WHERE COALESCE(a.timestamp, l.timestamp) >= ?1
             GROUP BY a.provider, klabel",
        )?;
        let att_rows = att_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.max(0) as u64,
                r.get::<_, i64>(3)?.max(0) as u64,
                r.get::<_, i64>(4)?.max(0) as u64,
                r.get::<_, i64>(5)?.max(0) as u64,
                r.get::<_, i64>(6)?.max(0) as u64,
                r.get::<_, f64>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        for row in att_rows {
            let (
                provider,
                klabel,
                attempts,
                att_err,
                rl_err,
                auth_err,
                srv_err,
                lat_sum,
                last_err_ts,
            ) = row?;
            let entry = map.entry((provider, klabel)).or_default();
            entry.attempts = attempts;
            entry.attempt_errors = att_err;
            entry.rate_limit_errors = rl_err;
            entry.auth_errors = auth_err;
            entry.server_errors = srv_err;
            entry.attempt_latency_sum = lat_sum;
            entry.last_error_at = last_err_ts;
        }

        // Latest error status code per (provider, key_label)
        let mut status_stmt = conn.prepare(
            "SELECT
                a.provider,
                COALESCE(NULLIF(a.key_label, ''), '(untracked)') AS klabel,
                a.status_code,
                COALESCE(a.timestamp, l.timestamp) AS ts
             FROM llm_provider_attempts a
             LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
             WHERE COALESCE(a.timestamp, l.timestamp) >= ?1
               AND a.outcome NOT IN ('success', 'cancelled', 'client_disconnected')
               AND a.status_code IS NOT NULL
             ORDER BY ts DESC, a.rowid DESC",
        )?;
        let status_rows = status_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in status_rows {
            let (provider, klabel, sc) = row?;
            if let Some(entry) = map.get_mut(&(provider, klabel)) {
                if entry.last_error_status.is_none() {
                    entry.last_error_status = Some(sc.clamp(0, 999) as u16);
                }
            }
        }

        // 2. Per-request usage stats (tokens, embedding tokens, cost)
        let reported_total = reported_total_sql();
        let mut log_stmt = conn.prepare(&format!(
            "SELECT
                resolved_provider,
                COALESCE(NULLIF(upstream_key_label, ''), '(untracked)') AS klabel,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(SUM(latency_ms), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1 AND resolved_provider != ''
             GROUP BY resolved_provider, klabel",
        ))?;
        let log_rows = log_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.max(0) as u64,
                r.get::<_, i64>(3)?.max(0) as u64,
                r.get::<_, i64>(4)?.max(0) as u64,
                r.get::<_, i64>(5)?.max(0) as u64,
                r.get::<_, i64>(6)?.max(0) as u64,
                r.get::<_, i64>(7)?.max(0) as u64,
                r.get::<_, f64>(8)?,
                r.get::<_, f64>(9)?,
            ))
        })?;
        for row in log_rows {
            let (
                provider,
                klabel,
                requests,
                req_err,
                prompt_tokens,
                completion_tokens,
                embedding_tokens,
                total_tokens,
                cost_usd,
                lat_sum,
            ) = row?;
            let entry = map.entry((provider, klabel)).or_default();
            entry.requests = requests;
            entry.request_errors = req_err;
            entry.prompt_tokens = prompt_tokens;
            entry.completion_tokens = completion_tokens;
            entry.embedding_tokens = embedding_tokens;
            entry.total_tokens = total_tokens;
            entry.cost_usd = cost_usd;
            entry.request_latency_sum = lat_sum;
        }

        let mut rows: Vec<UpstreamKeyUsageRow> = map
            .into_iter()
            .map(|((provider, key_label), acc)| {
                let error_count = acc.attempt_errors.max(acc.request_errors);
                let denom = if acc.attempts > 0 {
                    acc.attempts
                } else {
                    acc.requests
                };
                let error_rate = if denom > 0 {
                    error_count as f64 / denom as f64
                } else {
                    0.0
                };
                let avg_latency_ms = if acc.attempts > 0 {
                    acc.attempt_latency_sum / acc.attempts as f64
                } else if acc.requests > 0 {
                    acc.request_latency_sum / acc.requests as f64
                } else {
                    0.0
                };
                UpstreamKeyUsageRow {
                    provider,
                    key_label,
                    attempts: acc.attempts,
                    attempt_errors: acc.attempt_errors,
                    rate_limit_errors: acc.rate_limit_errors,
                    auth_errors: acc.auth_errors,
                    server_errors: acc.server_errors,
                    requests: acc.requests,
                    request_errors: acc.request_errors,
                    error_count,
                    error_rate,
                    error_rank: None,
                    is_most_failing: false,
                    prompt_tokens: acc.prompt_tokens,
                    completion_tokens: acc.completion_tokens,
                    embedding_tokens: acc.embedding_tokens,
                    total_tokens: acc.total_tokens,
                    cost_usd: acc.cost_usd,
                    avg_latency_ms,
                    last_error_status: acc.last_error_status,
                    last_error_at: acc.last_error_at,
                }
            })
            .collect();

        // Rank keys with errors > 0 by error_count DESC, error_rate DESC, denom DESC
        let mut failing_indices: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.error_count > 0)
            .map(|(i, _)| i)
            .collect();
        failing_indices.sort_by(|&a, &b| {
            let ra = &rows[a];
            let rb = &rows[b];
            rb.error_count
                .cmp(&ra.error_count)
                .then_with(|| rb.error_rate.total_cmp(&ra.error_rate))
                .then_with(|| {
                    let da = if ra.attempts > 0 {
                        ra.attempts
                    } else {
                        ra.requests
                    };
                    let db = if rb.attempts > 0 {
                        rb.attempts
                    } else {
                        rb.requests
                    };
                    db.cmp(&da)
                })
                .then_with(|| ra.provider.cmp(&rb.provider))
                .then_with(|| ra.key_label.cmp(&rb.key_label))
        });
        for (rank_idx, row_idx) in failing_indices.into_iter().enumerate() {
            let rank = (rank_idx + 1) as u32;
            rows[row_idx].error_rank = Some(rank);
            rows[row_idx].is_most_failing = rank == 1;
        }

        rows.sort_by(|a, b| {
            b.error_count
                .cmp(&a.error_count)
                .then_with(|| b.error_rate.total_cmp(&a.error_rate))
                .then_with(|| b.total_tokens.cmp(&a.total_tokens))
                .then_with(|| {
                    let da = if a.attempts > 0 {
                        a.attempts
                    } else {
                        a.requests
                    };
                    let db = if b.attempts > 0 {
                        b.attempts
                    } else {
                        b.requests
                    };
                    db.cmp(&da)
                })
                .then_with(|| a.provider.cmp(&b.provider))
                .then_with(|| a.key_label.cmp(&b.key_label))
        });

        Ok(rows)
    }

    /// Return aggregated upstream key statistics & error ranking for the last `hours` hours
    pub fn get_upstream_key_failure_stats(
        &self,
        hours: u32,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        Self::query_upstream_key_stats(&conn, &since)
    }

    /// Query time-series buckets scoped by account, provider, or upstream key label
    pub fn get_usage_timeseries(
        &self,
        filter: &UsageTimeSeriesFilter,
    ) -> anyhow::Result<UsageTimeSeries> {
        use std::collections::BTreeMap;

        let window_hours = filter.hours.unwrap_or(24).clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let bucket_len = if window_hours <= 48 { 13 } else { 10 };
        let reported_total = reported_total_sql();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let key_filter = filter
            .key_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let provider_filter = filter
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let account_filter = filter
            .account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let gateway_filter = filter
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(klabel) = key_filter {
            let mut map: BTreeMap<String, TimeSeriesBucket> = BTreeMap::new();

            // 1. Attempts per bucket (includes failed attempts before fallback)
            let mut att_clauses = vec!["COALESCE(a.timestamp, l.timestamp) >= ?1".to_string()];
            let mut att_vals: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(since.clone())];
            if klabel == "(untracked)" {
                att_clauses.push("(a.key_label IS NULL OR a.key_label = '')".to_string());
            } else {
                att_vals.push(rusqlite::types::Value::Text(klabel.to_string()));
                att_clauses.push(format!("a.key_label = ?{}", att_vals.len()));
            }
            if let Some(prov) = provider_filter {
                att_vals.push(rusqlite::types::Value::Text(prov.to_string()));
                att_clauses.push(format!("a.provider = ?{}", att_vals.len()));
            }
            if let Some(gw) = gateway_filter {
                att_vals.push(rusqlite::types::Value::Text(gw.to_string()));
                att_clauses.push(format!("l.gateway = ?{}", att_vals.len()));
            }
            let att_sql = format!(
                "SELECT
                    substr(COALESCE(a.timestamp, l.timestamp), 1, {bucket_len}) AS bucket,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN 1 ELSE 0 END), 0)
                 FROM llm_provider_attempts a
                 LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
                 WHERE {}
                 GROUP BY bucket
                 ORDER BY bucket ASC",
                att_clauses.join(" AND ")
            );
            let mut att_stmt = conn.prepare(&att_sql)?;
            let att_rows =
                att_stmt.query_map(rusqlite::params_from_iter(att_vals.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                })?;
            for row in att_rows {
                let (bucket, reqs, errs) = row?;
                let entry = map
                    .entry(bucket.clone())
                    .or_insert_with(|| TimeSeriesBucket {
                        bucket,
                        requests: 0,
                        errors: 0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        embedding_tokens: 0,
                        tokens: 0,
                        cost_usd: 0.0,
                    });
                entry.requests = reqs;
                entry.errors = errs;
            }

            // 2. Token / cost / fallback request metrics from llm_usage_logs
            let mut log_clauses = vec!["timestamp >= ?1".to_string()];
            let mut log_vals: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(since)];
            if klabel == "(untracked)" {
                log_clauses
                    .push("(upstream_key_label IS NULL OR upstream_key_label = '')".to_string());
            } else {
                log_vals.push(rusqlite::types::Value::Text(klabel.to_string()));
                log_clauses.push(format!("upstream_key_label = ?{}", log_vals.len()));
            }
            if let Some(prov) = provider_filter {
                log_vals.push(rusqlite::types::Value::Text(prov.to_string()));
                log_clauses.push(format!("resolved_provider = ?{}", log_vals.len()));
            }
            if let Some(gw) = gateway_filter {
                log_vals.push(rusqlite::types::Value::Text(gw.to_string()));
                log_clauses.push(format!("gateway = ?{}", log_vals.len()));
            }
            let log_sql = format!(
                "SELECT
                    substr(timestamp, 1, {bucket_len}) AS bucket,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                    COALESCE(SUM({reported_total}), 0),
                    COALESCE(SUM(cost_usd), 0.0)
                 FROM llm_usage_logs
                 WHERE {}
                 GROUP BY bucket
                 ORDER BY bucket ASC",
                log_clauses.join(" AND ")
            );
            let mut log_stmt = conn.prepare(&log_sql)?;
            let log_rows =
                log_stmt.query_map(rusqlite::params_from_iter(log_vals.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                        r.get::<_, i64>(3)?.max(0) as u64,
                        r.get::<_, i64>(4)?.max(0) as u64,
                        r.get::<_, i64>(5)?.max(0) as u64,
                        r.get::<_, i64>(6)?.max(0) as u64,
                        r.get::<_, f64>(7)?,
                    ))
                })?;
            for row in log_rows {
                let (bucket, reqs, errs, ptok, ctok, etok, ttok, cost) = row?;
                let entry = map
                    .entry(bucket.clone())
                    .or_insert_with(|| TimeSeriesBucket {
                        bucket,
                        requests: 0,
                        errors: 0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        embedding_tokens: 0,
                        tokens: 0,
                        cost_usd: 0.0,
                    });
                if entry.requests == 0 {
                    entry.requests = reqs;
                }
                if entry.errors == 0 {
                    entry.errors = errs;
                }
                entry.prompt_tokens = ptok;
                entry.completion_tokens = ctok;
                entry.embedding_tokens = etok;
                entry.tokens = ttok;
                entry.cost_usd = cost;
            }

            return Ok(UsageTimeSeries {
                window_hours,
                buckets: map.into_values().collect(),
            });
        }

        // Standard llm_usage_logs time-series (all, by account, or by provider)
        let mut clauses = vec!["timestamp >= ?1".to_string()];
        let mut vals: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::Text(since)];
        if let Some(acct) = account_filter {
            if acct == "__master__" || acct == "none" {
                clauses.push("virtual_key_id IS NULL".to_string());
            } else {
                vals.push(rusqlite::types::Value::Text(acct.to_string()));
                clauses.push(format!("virtual_key_id = ?{}", vals.len()));
            }
        }
        if let Some(prov) = provider_filter {
            vals.push(rusqlite::types::Value::Text(prov.to_string()));
            clauses.push(format!("resolved_provider = ?{}", vals.len()));
        }
        if let Some(gw) = gateway_filter {
            vals.push(rusqlite::types::Value::Text(gw.to_string()));
            clauses.push(format!("gateway = ?{}", vals.len()));
        }

        let sql = format!(
            "SELECT
                substr(timestamp, 1, {bucket_len}) as bucket,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0)
             FROM llm_usage_logs
             WHERE {}
             GROUP BY bucket
             ORDER BY bucket ASC",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let buckets = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), |r| {
                Ok(TimeSeriesBucket {
                    bucket: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    cost_usd: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(UsageTimeSeries {
            window_hours,
            buckets,
        })
    }

    /// Per-gateway `(requests, errors)` in the last `hours` hours.
    pub fn get_gateway_usage_counts(
        &self,
        hours: u32,
    ) -> anyhow::Result<std::collections::HashMap<String, (u64, u64)>> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT gateway,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1 AND gateway != ''
             GROUP BY gateway",
        )?;
        let rows = stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (gw, reqs, errs) = row?;
            out.insert(gw, (reqs, errs));
        }
        Ok(out)
    }

    /// Aggregate usage summary over the last `hours` hours
    pub fn get_usage_summary(&self, hours: u32) -> anyhow::Result<UsageSummary> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let reported_total = reported_total_sql();
        let (
            total_requests,
            error_requests,
            fallback_requests,
            prompt_tokens,
            completion_tokens,
            embedding_tokens,
            embedding_requests,
            total_tokens,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
            cache_read_input_tokens,
            cache_write_input_tokens,
        ) = conn.query_row(
            &format!("SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN fallback_count > 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                AVG(ttft_ms),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1"),
            params![since],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    optional_token_count(r, 11)?,
                    optional_token_count(r, 12)?,
                ))
            },
        )?;

        let mut by_model_stmt = conn.prepare(&format!(
            "SELECT
                requested_model,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY requested_model
             ORDER BY COUNT(*) DESC, SUM({reported_total}) DESC",
        ))?;
        let by_model = by_model_stmt
            .query_map(params![since], |r| {
                Ok(ModelUsageRow {
                    model: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    cost_usd: r.get(6)?,
                    avg_latency_ms: r.get(7)?,
                    cache_read_input_tokens: optional_token_count(r, 8)?,
                    cache_write_input_tokens: optional_token_count(r, 9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut by_provider_stmt = conn.prepare(&format!(
            "SELECT
                resolved_provider,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY resolved_provider
             ORDER BY COUNT(*) DESC",
        ))?;
        let by_provider = by_provider_stmt
            .query_map(params![since], |r| {
                Ok(ProviderUsageRow {
                    provider: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    cost_usd: r.get(4)?,
                    avg_latency_ms: r.get(5)?,
                    cache_read_input_tokens: optional_token_count(r, 6)?,
                    cache_write_input_tokens: optional_token_count(r, 7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut by_account_stmt = conn.prepare(&format!(
            "SELECT
                virtual_key_id,
                COALESCE(NULLIF(virtual_key_name, ''), 'master/anon') AS account_name,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY virtual_key_id, account_name
             ORDER BY COUNT(*) DESC, SUM({reported_total}) DESC",
        ))?;
        let by_account = by_account_stmt
            .query_map(params![since], |r| {
                let requests = r.get::<_, i64>(2)?.max(0) as u64;
                let errors = r.get::<_, i64>(3)?.max(0) as u64;
                let error_rate = if requests > 0 {
                    errors as f64 / requests as f64
                } else {
                    0.0
                };
                Ok(AccountUsageRow {
                    account_id: r.get(0)?,
                    account_name: r.get(1)?,
                    requests,
                    errors,
                    error_rate,
                    prompt_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                    cost_usd: r.get(8)?,
                    avg_latency_ms: r.get(9)?,
                    cache_read_input_tokens: optional_token_count(r, 10)?,
                    cache_write_input_tokens: optional_token_count(r, 11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let by_upstream_key = Self::query_upstream_key_stats(&conn, &since)?;
        let most_failing_key = by_upstream_key.iter().find(|r| r.is_most_failing).cloned();

        // Bucket by hour when window <= 48h, otherwise by day
        let bucket_len = if window_hours <= 48 { 13 } else { 10 };
        let bucket_sql = format!(
            "SELECT
                substr(timestamp, 1, {bucket_len}) as bucket,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY bucket
             ORDER BY bucket ASC"
        );
        let mut ts_stmt = conn.prepare(&bucket_sql)?;
        let timeseries = ts_stmt
            .query_map(params![since], |r| {
                Ok(TimeSeriesBucket {
                    bucket: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    cost_usd: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(UsageSummary {
            window_hours,
            total_requests: total_requests.max(0) as u64,
            error_requests: error_requests.max(0) as u64,
            fallback_requests: fallback_requests.max(0) as u64,
            prompt_tokens: prompt_tokens.max(0) as u64,
            completion_tokens: completion_tokens.max(0) as u64,
            embedding_tokens: embedding_tokens.max(0) as u64,
            embedding_requests: embedding_requests.max(0) as u64,
            total_tokens: total_tokens.max(0) as u64,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
            cache_read_input_tokens,
            cache_write_input_tokens,
            by_model,
            by_provider,
            by_account,
            by_upstream_key,
            most_failing_key,
            timeseries,
        })
    }

    pub fn get_provider_models_cache(
        &self,
        gateway: &str,
        provider: &str,
    ) -> anyhow::Result<Option<CachedProviderModels>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT gateway, provider, base_url_hash, models_json, metadata_json, source, fetched_at, error
                 FROM provider_models
                 WHERE gateway = ?1 AND provider = ?2",
                params![gateway, provider],
                |r| {
                    let models_json: String = r.get(3)?;
                    let meta_json: String = r.get(4)?;
                    let models: Vec<String> =
                        serde_json::from_str(&models_json).unwrap_or_default();
                    let metadata: std::collections::HashMap<String, ProviderModelMeta> =
                        serde_json::from_str(&meta_json).unwrap_or_default();
                    Ok(CachedProviderModels {
                        gateway: r.get(0)?,
                        provider: r.get(1)?,
                        base_url_hash: r.get(2)?,
                        models,
                        metadata,
                        source: r.get(5)?,
                        fetched_at: r.get(6)?,
                        error: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn upsert_provider_models_cache(&self, entry: &CachedProviderModels) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        let models_json = serde_json::to_string(&entry.models)?;
        let metadata_json = serde_json::to_string(&entry.metadata)?;
        conn.execute(
            "INSERT INTO provider_models (gateway, provider, base_url_hash, models_json, metadata_json, source, fetched_at, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(gateway, provider) DO UPDATE SET
               base_url_hash = excluded.base_url_hash,
               models_json = excluded.models_json,
               metadata_json = excluded.metadata_json,
               source = excluded.source,
               fetched_at = excluded.fetched_at,
               error = excluded.error",
            params![
                entry.gateway,
                entry.provider,
                entry.base_url_hash,
                models_json,
                metadata_json,
                entry.source,
                entry.fetched_at,
                entry.error
            ],
        )?;
        Ok(())
    }

    pub fn set_provider_models_error(
        &self,
        gateway: &str,
        provider: &str,
        error: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE provider_models SET error = ?3 WHERE gateway = ?1 AND provider = ?2",
            params![gateway, provider, error],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_reports_count_cache_tokens_once_and_keep_unknown_counts_blank() {
        let storage = Storage::open_in_memory().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        insert_at(
            &storage,
            &now,
            "openai-cached",
            "openai-model",
            200,
            80,
            0.01,
        );
        insert_at(
            &storage,
            &now,
            "claude-cached",
            "claude-model",
            200,
            60,
            0.01,
        );
        insert_at(&storage, &now, "legacy", "legacy-model", 200, 10, 0.01);
        {
            let conn = storage.conn.lock().unwrap();
            for (request_id, provider, uncached, read, write) in [
                ("openai-cached", "openai", 20, 15, 5),
                ("claude-cached", "anthropic", 30, 50, 10),
            ] {
                let cache = serde_json::json!({
                    "uncached_input_tokens": uncached,
                    "cache_read_input_tokens": read,
                    "cache_write_input_tokens": write
                });
                conn.execute(
                    "UPDATE llm_usage_logs SET resolved_provider = ?1, prompt_cache_json = ?2 WHERE request_id = ?3",
                    params![provider, cache.to_string(), request_id],
                ).unwrap();
            }
        }

        let summary = storage.get_usage_summary(1).unwrap();
        assert_eq!(summary.prompt_tokens, 135);
        assert_eq!(summary.total_tokens, 210);
        assert_eq!(summary.cache_read_input_tokens, Some(65));
        assert_eq!(summary.cache_write_input_tokens, Some(15));
        assert_eq!(
            summary
                .timeseries
                .iter()
                .map(|bucket| bucket.tokens)
                .sum::<u64>(),
            210
        );
        let claude = summary
            .by_model
            .iter()
            .find(|row| row.model == "claude-model")
            .unwrap();
        assert_eq!(claude.total_tokens, 120);
        assert_eq!(claude.cache_read_input_tokens, Some(50));
        let openai = summary
            .by_provider
            .iter()
            .find(|row| row.provider == "openai")
            .unwrap();
        assert_eq!(openai.total_tokens, 80);
        assert_eq!(openai.cache_write_input_tokens, Some(5));
        assert!(summary
            .by_model
            .iter()
            .find(|row| row.model == "legacy-model")
            .unwrap()
            .cache_read_input_tokens
            .is_none());

        let page = storage
            .query_usage_logs(&UsageLogFilter::default())
            .unwrap();
        let row = page
            .rows
            .iter()
            .find(|row| row.request_id == "claude-cached")
            .unwrap();
        assert_eq!(row.prompt_tokens, 30);
        assert_eq!(row.reported_prompt_tokens, 90);
        assert_eq!(row.reported_total_tokens, 120);

        let rows = storage
            .export_usage_logs(&UsageLogFilter::default())
            .unwrap();
        let csv = parse_csv(&usage_logs_to_csv(&rows));
        let csv_row = csv.iter().find(|row| row[1] == "claude-cached").unwrap();
        assert_eq!(&csv_row[6..9], ["90", "30", "120"]);
        assert_eq!(&csv_row[10..13], ["30", "50", "10"]);
    }

    #[test]
    fn test_prompt_cache_schema_upgrade_preserves_existing_usage() {
        let storage = Storage::open_in_memory().unwrap();
        insert_at(
            &storage,
            "2026-11-01T10:00:00Z",
            "legacy",
            "gpt-x",
            200,
            20,
            0.01,
        );
        let conn = Arc::try_unwrap(storage.conn).unwrap().into_inner().unwrap();
        conn.execute(
            "ALTER TABLE llm_usage_logs DROP COLUMN prompt_cache_json",
            [],
        )
        .unwrap();

        let upgraded = Storage::init_conn(conn, None).unwrap();
        let page = upgraded
            .query_usage_logs(&UsageLogFilter::default())
            .unwrap();
        assert_eq!(page.rows[0].request_id, "legacy");
        assert_eq!(page.rows[0].cost_usd, 0.01);
        assert!(page.rows[0].prompt_cache.is_none());

        let conn = Arc::try_unwrap(upgraded.conn)
            .unwrap()
            .into_inner()
            .unwrap();
        let reopened = Storage::init_conn(conn, None).unwrap();
        assert_eq!(
            reopened
                .query_usage_logs(&UsageLogFilter::default())
                .unwrap()
                .total,
            1
        );
    }

    #[test]
    fn budget_reservations_survive_reload_and_reclaim_orphans_on_cold_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("budget.db");
        let path = db.to_str().unwrap();
        let first = Storage::open(path).unwrap();
        let key = first
            .create_virtual_key(
                serde_json::from_value(serde_json::json!({
                    "name": "bounded", "max_budget_usd": 1.0
                }))
                .unwrap(),
            )
            .unwrap()
            .record
            .id;

        assert!(first.reserve_budget("r1", &key, 0.75).unwrap());
        let reloaded = Storage::open(path).unwrap();
        assert!(!reloaded.reserve_budget("r2", &key, 0.5).unwrap());
        reloaded.settle_budget("r1", 0.25).unwrap();
        first.settle_budget("r1", 0.25).unwrap();
        assert_eq!(
            first.get_virtual_key(&key).unwrap().unwrap().spend_usd,
            0.25
        );
        assert!(reloaded.reserve_budget("abandoned", &key, 0.75).unwrap());
        drop(first);
        drop(reloaded);

        let recovered = Storage::open(path).unwrap();
        assert!(recovered.reserve_budget("r3", &key, 0.75).unwrap());
        recovered.settle_budget("r3", 0.0).unwrap();
        assert!(!recovered.reserve_budget("r4", &key, 1.0).unwrap());
    }

    #[test]
    fn test_virtual_key_lifecycle() {
        let storage = Storage::open_in_memory().unwrap();
        let created = storage
            .create_virtual_key(CreateVirtualKeyRequest {
                name: "dev-team".to_string(),
                allowed_models: vec!["smart-coding".to_string()],
                allowed_gateways: vec!["llm".to_string()],
                allowed_mcp_servers: Vec::new(),
                capture: None,
                max_budget_usd: Some(10.0),
                rpm_limit: Some(60),
                tpm_limit: Some(100_000),
                enabled: true,
                expires_at: None,
                metadata: Some(serde_json::json!({"env": "dev"})),
            })
            .unwrap();

        assert!(created.raw_key.starts_with("sk-og-"));
        assert_eq!(created.record.name, "dev-team");
        assert_eq!(created.record.spend_usd, 0.0);

        // Lookup by raw key
        let found = storage
            .get_virtual_key_by_raw(&created.raw_key)
            .unwrap()
            .unwrap();
        assert_eq!(found.id, created.record.id);
        assert_eq!(found.allowed_models, vec!["smart-coding"]);

        // Invalid key returns None
        assert!(storage
            .get_virtual_key_by_raw("sk-og-nonexistent")
            .unwrap()
            .is_none());

        // Record spend
        storage.record_virtual_key_spend(&found.id, 1.25).unwrap();
        let updated = storage.get_virtual_key(&found.id).unwrap().unwrap();
        assert!((updated.spend_usd - 1.25).abs() < 1e-9);
        assert!(updated.last_used_at.is_some());

        // Update key
        let patched = storage
            .update_virtual_key(
                &found.id,
                UpdateVirtualKeyRequest {
                    name: Some("prod-team".to_string()),
                    allowed_models: None,
                    allowed_gateways: None,
                    allowed_mcp_servers: None,
                    capture: None,
                    max_budget_usd: Some(Some(25.0)),
                    rpm_limit: None,
                    tpm_limit: None,
                    enabled: Some(false),
                    expires_at: None,
                    metadata: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(patched.name, "prod-team");
        assert_eq!(patched.max_budget_usd, Some(25.0));
        assert!(!patched.enabled);

        // Reset spend & delete
        assert!(storage.reset_virtual_key_spend(&found.id).unwrap());
        assert_eq!(
            storage
                .get_virtual_key(&found.id)
                .unwrap()
                .unwrap()
                .spend_usd,
            0.0
        );
        assert!(storage.delete_virtual_key(&found.id).unwrap());
        assert!(storage.list_virtual_keys().unwrap().is_empty());
    }

    #[test]
    fn test_usage_logs_and_summary() {
        let storage = Storage::open_in_memory().unwrap();

        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "req-1".to_string(),
                gateway: "llm".to_string(),
                virtual_key_id: Some("vk-1".to_string()),
                virtual_key_name: Some("team-a".to_string()),
                ingress_format: "openai".to_string(),
                requested_model: "smart-coding".to_string(),
                resolved_provider: "anthropic".to_string(),
                resolved_model: "claude-3-5-sonnet".to_string(),
                upstream_key_label: None,
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                cost_usd: 0.001,
                grounded: false,
                prompt_cache: None,
                latency_ms: 450.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();

        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "req-2".to_string(),
                gateway: "llm".to_string(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "anthropic".to_string(),
                requested_model: "smart-coding".to_string(),
                resolved_provider: "openai".to_string(),
                resolved_model: "gpt-4o".to_string(),
                upstream_key_label: None,
                fallback_count: 1,
                stream: true,
                status_code: 502,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: 120.0,
                ttft_ms: Some(80.0),
                error_message: Some("bad gateway".to_string()),
            })
            .unwrap();

        let page = storage
            .query_usage_logs(&UsageLogFilter {
                status_class: Some("5xx".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0].request_id, "req-2");

        let summary = storage.get_usage_summary(24).unwrap();
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.fallback_requests, 1);
        assert_eq!(summary.total_tokens, 150);
        assert_eq!(summary.by_model.len(), 1);
        assert_eq!(summary.by_provider.len(), 2);
        assert!(!summary.timeseries.is_empty());
    }

    fn insert_at(
        storage: &Storage,
        ts: &str,
        req: &str,
        model: &str,
        status: u16,
        tokens: u64,
        cost: f64,
    ) {
        let conn = storage.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO llm_usage_logs (request_id, timestamp, ingress_format, requested_model,
                resolved_provider, resolved_model, status_code, prompt_tokens, completion_tokens,
                total_tokens, cost_usd, latency_ms)
             VALUES (?1, ?2, 'openai', ?3, 'prov', ?3, ?4, ?5, ?6, ?7, ?8, 10.0)",
            params![
                req,
                ts,
                model,
                status as i64,
                (tokens / 2) as i64,
                (tokens - tokens / 2) as i64,
                tokens as i64,
                cost
            ],
        )
        .unwrap();
    }

    /// Minimal RFC 4180 parser used to check that exported files round-trip.
    fn parse_csv(text: &str) -> Vec<Vec<String>> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut field = String::new();
        let mut chars = text.chars().peekable();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            if quoted {
                match c {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        field.push('"');
                    }
                    '"' => quoted = false,
                    _ => field.push(c),
                }
            } else {
                match c {
                    '"' => quoted = true,
                    ',' => row.push(std::mem::take(&mut field)),
                    '\r' => {}
                    '\n' => {
                        row.push(std::mem::take(&mut field));
                        rows.push(std::mem::take(&mut row));
                    }
                    _ => field.push(c),
                }
            }
        }
        assert!(
            field.is_empty() && row.is_empty(),
            "CSV must end with a newline"
        );
        rows
    }

    #[test]
    fn test_export_ignores_pagination_and_respects_filters() {
        let storage = Storage::open_in_memory().unwrap();
        // 60 matching 2xx rows inside [10:00, 11:00) UTC, the first exactly on the lower bound.
        for i in 0..60u64 {
            let ts = format!("2026-11-01T10:{:02}:00.5{:02}+00:00", i, i);
            let ts = if i == 0 {
                "2026-11-01T10:00:00+00:00".to_string()
            } else {
                ts
            };
            insert_at(
                &storage,
                &ts,
                &format!("ok-{i}"),
                "gpt-x",
                200,
                10 + i,
                0.001 * (i + 1) as f64,
            );
        }
        // Last nanosecond before the upper bound: included.
        insert_at(
            &storage,
            "2026-11-01T10:59:59.999999999+00:00",
            "edge-in",
            "gpt-x",
            201,
            7,
            0.5,
        );
        // Exactly on the upper bound (exclusive): excluded.
        insert_at(
            &storage,
            "2026-11-01T11:00:00+00:00",
            "edge-out",
            "gpt-x",
            200,
            1000,
            9.0,
        );
        // Before the lower bound: excluded.
        insert_at(
            &storage,
            "2026-11-01T09:59:59.999+00:00",
            "early",
            "gpt-x",
            200,
            1000,
            9.0,
        );
        // Inside the window but other statuses.
        insert_at(
            &storage,
            "2026-11-01T10:30:00+00:00",
            "bad-4",
            "gpt-x",
            429,
            3,
            0.0,
        );
        insert_at(
            &storage,
            "2026-11-01T10:31:00+00:00",
            "bad-5",
            "gpt-x",
            503,
            4,
            0.0,
        );
        // Inside the window, other model (keyword filter).
        insert_at(
            &storage,
            "2026-11-01T10:32:00+00:00",
            "other",
            "claude-y",
            200,
            5,
            0.25,
        );

        let base = UsageLogFilter {
            from: Some("2026-11-01T10:00".to_string()),
            to: Some("2026-11-01T12:00:00+01:00".to_string()), // = 11:00Z
            search: Some("gpt".to_string()),
            status_class: Some("2xx".to_string()),
            limit: Some(25),
            offset: Some(0),
            ..Default::default()
        };

        let page = storage.query_usage_logs(&base).unwrap();
        assert_eq!(page.total, 61);
        assert_eq!(page.rows.len(), 25);

        let rows = storage.export_usage_logs(&base).unwrap();
        assert_eq!(rows.len(), 61, "export must ignore limit/offset");
        assert_eq!(rows.first().unwrap().request_id, "ok-0");
        assert_eq!(rows.last().unwrap().request_id, "edge-in");

        let csv = usage_logs_to_csv(&rows);
        let parsed = parse_csv(&csv);
        assert_eq!(parsed[0].join(","), USAGE_CSV_HEADER);
        assert_eq!(parsed.len(), 62);
        let tokens: u64 = parsed[1..]
            .iter()
            .map(|r| r[8].parse::<u64>().unwrap())
            .sum();
        let cost: f64 = parsed[1..]
            .iter()
            .map(|r| r[9].parse::<f64>().unwrap())
            .sum();
        let expected_tokens: u64 = (0..60u64).map(|i| 10 + i).sum::<u64>() + 7;
        let expected_cost: f64 = (0..60u64).map(|i| 0.001 * (i + 1) as f64).sum::<f64>() + 0.5;
        assert_eq!(tokens, expected_tokens);
        assert!((cost - expected_cost).abs() < 1e-9);
        assert_eq!(parsed[1][0], "2026-11-01T10:00:00.000000Z");

        // Status filters select disjoint sets inside the same window.
        let only = |sc: &str| {
            storage
                .export_usage_logs(&UsageLogFilter {
                    status_class: Some(sc.to_string()),
                    ..base.clone()
                })
                .unwrap()
                .into_iter()
                .map(|r| r.request_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(only("4xx"), vec!["bad-4"]);
        assert_eq!(only("5xx"), vec!["bad-5"]);
        assert_eq!(only("all").len(), 63);
    }

    #[test]
    fn test_export_csv_escaping_and_empty_result() {
        let storage = Storage::open_in_memory().unwrap();
        insert_at(
            &storage,
            "2026-11-01T10:00:00+00:00",
            "r1",
            "acme, \"turbo\" v2",
            200,
            2,
            0.1,
        );
        insert_at(
            &storage,
            "2026-11-01T10:01:00+00:00",
            "r2",
            "=HYPERLINK(\"x\")",
            200,
            2,
            0.1,
        );
        insert_at(
            &storage,
            "2026-11-01T10:02:00+00:00",
            "r3",
            "mô-hình\nhai dòng",
            200,
            2,
            0.1,
        );

        let rows = storage
            .export_usage_logs(&UsageLogFilter::default())
            .unwrap();
        let csv = usage_logs_to_csv(&rows);
        let parsed = parse_csv(&csv);
        assert_eq!(parsed.len(), 4);
        assert!(parsed.iter().all(|row| row.len() == parsed[0].len()));
        assert!(parsed[1][10..].iter().all(String::is_empty));
        assert_eq!(parsed[1][2], "acme, \"turbo\" v2");
        assert_eq!(parsed[2][2], "'=HYPERLINK(\"x\")");
        assert_eq!(parsed[3][2], "mô-hình\nhai dòng");

        let empty = storage
            .export_usage_logs(&UsageLogFilter {
                search: Some("no-such-model".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(empty.is_empty());
        assert_eq!(
            usage_logs_to_csv(&empty),
            format!("{}\r\n", USAGE_CSV_HEADER)
        );
    }

    #[test]
    fn test_usage_filter_rejects_bad_time() {
        let storage = Storage::open_in_memory().unwrap();
        let err = storage
            .export_usage_logs(&UsageLogFilter {
                from: Some("yesterday".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(err, UsageQueryError::InvalidFilter(_)));
        assert_eq!(
            parse_utc_bound("2026-11-01").unwrap(),
            "2026-11-01T00:00:00+00:00"
        );
        assert_eq!(
            parse_utc_bound("2026-11-01T07:00:00-03:00").unwrap(),
            "2026-11-01T10:00:00+00:00"
        );
    }

    #[test]
    fn test_key_account_analytics_schema_upgrade_and_queries() {
        let storage = Storage::open_in_memory().unwrap();
        insert_at(
            &storage,
            "2026-11-01T10:00:00Z",
            "legacy-req",
            "gpt-x",
            200,
            20,
            0.01,
        );
        let conn = Arc::try_unwrap(storage.conn).unwrap().into_inner().unwrap();
        conn.execute_batch(
            "
            DROP INDEX IF EXISTS idx_llm_logs_upstream_key;
            DROP INDEX IF EXISTS idx_llm_attempts_ts;
            DROP INDEX IF EXISTS idx_llm_attempts_provider_key;
            ALTER TABLE llm_usage_logs DROP COLUMN upstream_key_label;
            ALTER TABLE llm_provider_attempts DROP COLUMN key_label;
            ALTER TABLE llm_provider_attempts DROP COLUMN timestamp;
            ",
        )
        .unwrap();

        let upgraded = Storage::init_conn(conn, None).unwrap();
        let page = upgraded
            .query_usage_logs(&UsageLogFilter::default())
            .unwrap();
        assert_eq!(page.total, 1);
        assert!(page.rows[0].upstream_key_label.is_none());
        let summary = upgraded.get_usage_summary(24).unwrap();
        assert!(summary.most_failing_key.is_none());
    }

    #[test]
    fn test_summary_and_timeseries_by_account_key_and_embedding() {
        let storage = Storage::open_in_memory().unwrap();

        // Account 1: chat success on key-good after key-bad failed with 429
        storage
            .insert_provider_attempt(&NewProviderAttempt {
                request_id: "r1".into(),
                ordinal: 1,
                provider: "openrouter".into(),
                model: "m1".into(),
                key_label: Some("key-bad".into()),
                outcome: "retryable_http_error".into(),
                status_code: Some(429),
                latency_ms: 40.0,
            })
            .unwrap();
        storage
            .insert_provider_attempt(&NewProviderAttempt {
                request_id: "r1".into(),
                ordinal: 2,
                provider: "openrouter".into(),
                model: "m1".into(),
                key_label: Some("key-good".into()),
                outcome: "success".into(),
                status_code: Some(200),
                latency_ms: 100.0,
            })
            .unwrap();
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "r1".into(),
                gateway: "llm".into(),
                virtual_key_id: Some("vk-1".into()),
                virtual_key_name: Some("acct-1".into()),
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "openrouter".into(),
                resolved_model: "m1".into(),
                upstream_key_label: Some("key-good".into()),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                cost_usd: 0.002,
                grounded: false,
                prompt_cache: None,
                latency_ms: 140.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();

        // Second failure on key-bad
        storage
            .insert_provider_attempt(&NewProviderAttempt {
                request_id: "r2".into(),
                ordinal: 1,
                provider: "openrouter".into(),
                model: "m1".into(),
                key_label: Some("key-bad".into()),
                outcome: "retryable_http_error".into(),
                status_code: Some(429),
                latency_ms: 30.0,
            })
            .unwrap();
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "r2".into(),
                gateway: "llm".into(),
                virtual_key_id: Some("vk-1".into()),
                virtual_key_name: Some("acct-1".into()),
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "openrouter".into(),
                resolved_model: "m1".into(),
                upstream_key_label: Some("key-bad".into()),
                fallback_count: 0,
                stream: false,
                status_code: 429,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: 30.0,
                ttft_ms: None,
                error_message: Some("rate limited".into()),
            })
            .unwrap();

        // Account 2 (memory): embedding request on gemini pool key
        storage
            .insert_provider_attempt(&NewProviderAttempt {
                request_id: "r3".into(),
                ordinal: 1,
                provider: "gemini".into(),
                model: "gemini-embedding-2".into(),
                key_label: Some("pool:gemini-free/1".into()),
                outcome: "success".into(),
                status_code: Some(200),
                latency_ms: 55.0,
            })
            .unwrap();
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "r3".into(),
                gateway: "embedding".into(),
                virtual_key_id: Some("vk-2".into()),
                virtual_key_name: Some("memory".into()),
                ingress_format: "openai_embeddings".into(),
                requested_model: "gemini-embedding-2".into(),
                resolved_provider: "gemini".into(),
                resolved_model: "gemini-embedding-2".into(),
                upstream_key_label: Some("pool:gemini-free/1".into()),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 84,
                completion_tokens: 0,
                total_tokens: 84,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: 55.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();

        // Master/anon request
        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "r4".into(),
                gateway: "llm".into(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "openai".into(),
                requested_model: "smart".into(),
                resolved_provider: "openrouter".into(),
                resolved_model: "m1".into(),
                upstream_key_label: Some("key-good".into()),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cost_usd: 0.0001,
                grounded: false,
                prompt_cache: None,
                latency_ms: 20.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();

        let summary = storage.get_usage_summary(24).unwrap();
        assert_eq!(summary.embedding_tokens, 84);
        assert_eq!(summary.embedding_requests, 1);
        assert_eq!(summary.by_account.len(), 3);
        let mem_acct = summary
            .by_account
            .iter()
            .find(|a| a.account_name == "memory")
            .unwrap();
        assert_eq!(mem_acct.embedding_tokens, 84);
        let acct1 = summary
            .by_account
            .iter()
            .find(|a| a.account_name == "acct-1")
            .unwrap();
        assert_eq!(acct1.requests, 2);
        assert_eq!(acct1.errors, 1);

        let most_bad = summary.most_failing_key.as_ref().unwrap();
        assert_eq!(most_bad.provider, "openrouter");
        assert_eq!(most_bad.key_label, "key-bad");
        assert_eq!(most_bad.error_count, 2);
        assert_eq!(most_bad.rate_limit_errors, 2);
        assert_eq!(most_bad.error_rank, Some(1));
        assert!(most_bad.is_most_failing);

        // Filtered timeseries for account vk-2
        let ts_mem = storage
            .get_usage_timeseries(&UsageTimeSeriesFilter {
                hours: Some(24),
                account_id: Some("vk-2".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ts_mem.buckets.len(), 1);
        assert_eq!(ts_mem.buckets[0].embedding_tokens, 84);

        // Filtered timeseries for master/anon
        let ts_master = storage
            .get_usage_timeseries(&UsageTimeSeriesFilter {
                hours: Some(24),
                account_id: Some("__master__".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ts_master.buckets.iter().map(|b| b.requests).sum::<u64>(), 1);

        // Filtered timeseries for failing upstream key
        let ts_bad_key = storage
            .get_usage_timeseries(&UsageTimeSeriesFilter {
                hours: Some(24),
                provider: Some("openrouter".into()),
                key_label: Some("key-bad".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ts_bad_key.buckets.iter().map(|b| b.errors).sum::<u64>(), 2);

        // Log filter by upstream_key includes r1 (failed on key-bad before failover) and r2
        let bad_logs = storage
            .query_usage_logs(&UsageLogFilter {
                upstream_key: Some("key-bad".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(bad_logs.total, 2);
    }
}
