//! SQLite persistence layer for Virtual API Keys and LLM usage logs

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
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateVirtualKeyRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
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
    pub outcome: String,
    pub status_code: Option<u16>,
    pub latency_ms: f64,
}

/// Usage log row to insert into SQLite
#[derive(Debug, Clone)]
pub struct NewUsageLog {
    pub request_id: String,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub ingress_format: String,
    pub requested_model: String,
    pub resolved_provider: String,
    pub resolved_model: String,
    pub fallback_count: u32,
    pub stream: bool,
    pub status_code: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: f64,
    pub ttft_ms: Option<f64>,
    pub error_message: Option<String>,
}

/// Stored usage log entry returned to the dashboard
#[derive(Debug, Clone, Serialize)]
pub struct UsageLogRow {
    pub id: i64,
    pub request_id: String,
    pub timestamp: String,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub ingress_format: String,
    pub requested_model: String,
    pub resolved_provider: String,
    pub resolved_model: String,
    pub fallback_count: u32,
    pub stream: bool,
    pub status_code: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: f64,
    pub ttft_ms: Option<f64>,
    pub error_message: Option<String>,
}

/// Filter options when querying usage logs
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageLogFilter {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub virtual_key_id: Option<String>,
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
pub const USAGE_CSV_HEADER: &str = "timestamp_utc,request_id,requested_model,resolved_provider,resolved_model,status_code,prompt_tokens,completion_tokens,total_tokens,cost_usd";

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
    } else if let Some(naive) = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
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

/// Render usage rows as a CSV document (header always present, CRLF line endings).
pub fn usage_logs_to_csv(rows: &[UsageLogRow]) -> String {
    let mut out = String::with_capacity(128 + rows.len() * 160);
    out.push_str(USAGE_CSV_HEADER);
    out.push_str("\r\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\r\n",
            csv_timestamp(&r.timestamp),
            csv_text(&r.request_id),
            csv_text(&r.requested_model),
            csv_text(&r.resolved_provider),
            csv_text(&r.resolved_model),
            r.status_code,
            r.prompt_tokens,
            r.completion_tokens,
            r.total_tokens,
            r.cost_usd,
        ));
    }
    out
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
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Time-series bucket for dashboard charts
#[derive(Debug, Clone, Serialize)]
pub struct TimeSeriesBucket {
    pub bucket: String,
    pub requests: u64,
    pub errors: u64,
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
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub avg_latency_ms: f64,
    pub avg_ttft_ms: Option<f64>,
    pub by_model: Vec<ModelUsageRow>,
    pub by_provider: Vec<ProviderUsageRow>,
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
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS virtual_keys (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                key_prefix TEXT NOT NULL,
                key_hash TEXT NOT NULL UNIQUE,
                allowed_models TEXT NOT NULL DEFAULT '[]',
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
                timestamp TEXT NOT NULL,
                virtual_key_id TEXT,
                virtual_key_name TEXT,
                ingress_format TEXT NOT NULL,
                requested_model TEXT NOT NULL,
                resolved_provider TEXT NOT NULL,
                resolved_model TEXT NOT NULL,
                fallback_count INTEGER NOT NULL DEFAULT 0,
                stream INTEGER NOT NULL DEFAULT 0,
                status_code INTEGER NOT NULL,
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                total_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                latency_ms REAL NOT NULL,
                ttft_ms REAL,
                error_message TEXT
            );

            CREATE TABLE IF NOT EXISTS llm_provider_attempts (
                request_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                outcome TEXT NOT NULL,
                status_code INTEGER,
                latency_ms REAL NOT NULL,
                PRIMARY KEY (request_id, ordinal)
            );

            CREATE INDEX IF NOT EXISTS idx_llm_logs_request ON llm_usage_logs(request_id);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_ts ON llm_usage_logs(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_model ON llm_usage_logs(requested_model);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_provider ON llm_usage_logs(resolved_provider);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_vkey ON llm_usage_logs(virtual_key_id);
            ",
        )?;

        let reservation_lock = if let Some(path) = db_path {
            let mut lock_path = std::fs::canonicalize(path)?.into_os_string();
            lock_path.push(".reservations.lock");
            let lock = File::options().read(true).write(true).create(true).truncate(false).open(lock_path)?;
            match lock.try_lock() {
                Ok(()) => {
                    // No process can own a live request. Reclaim holds abandoned by a crash.
                    conn.execute("DELETE FROM llm_budget_reservations", [])?;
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
        let metadata_raw: String = row.get(10)?;
        let allowed_models: Vec<String> = serde_json::from_str(&allowed_raw).unwrap_or_default();
        let metadata: serde_json::Value =
            serde_json::from_str(&metadata_raw).unwrap_or_else(|_| serde_json::json!({}));

        Ok(VirtualKeyRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            key_prefix: row.get(2)?,
            allowed_models,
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
        let metadata_val = req.metadata.unwrap_or_else(|| serde_json::json!({}));
        let metadata_json = serde_json::to_string(&metadata_val)?;
        let created_at = chrono::Utc::now().to_rfc3339();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        conn.execute(
            "INSERT INTO virtual_keys (
                id, name, key_prefix, key_hash, allowed_models,
                max_budget_usd, spend_usd, rpm_limit, tpm_limit,
                enabled, expires_at, metadata, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0.0, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                name,
                key_prefix,
                key_hash,
                allowed_models_json,
                req.max_budget_usd,
                req.rpm_limit.map(|v| v as i64),
                req.tpm_limit.map(|v| v as i64),
                if req.enabled { 1 } else { 0 },
                req.expires_at,
                metadata_json,
                created_at,
            ],
        )?;

        let record = VirtualKeyRecord {
            id,
            name,
            key_prefix,
            allowed_models: req.allowed_models,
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
                    rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at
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
    pub fn get_virtual_key_by_raw(&self, raw_key: &str) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let hash = Self::hash_virtual_key(raw_key);
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let record = conn
            .query_row(
                "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at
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
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at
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
             SET name = ?1, allowed_models = ?2, max_budget_usd = ?3,
                 rpm_limit = ?4, tpm_limit = ?5, enabled = ?6,
                 expires_at = ?7, metadata = ?8
             WHERE id = ?9",
            params![
                name,
                serde_json::to_string(&allowed_models)?,
                max_budget_usd,
                rpm_limit.map(|v| v as i64),
                tpm_limit.map(|v| v as i64),
                if enabled { 1 } else { 0 },
                expires_at,
                serde_json::to_string(&metadata)?,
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
    pub(crate) fn reserve_budget(&self, request_id: &str, key_id: &str, amount: f64) -> anyhow::Result<bool> {
        anyhow::ensure!(amount.is_finite() && amount >= 0.0, "Invalid budget estimate");
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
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
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if cost_usd > 0.0 {
            tx.execute(
                "UPDATE virtual_keys SET spend_usd = spend_usd + ?2, last_used_at = ?3
                 WHERE id = (SELECT virtual_key_id FROM llm_budget_reservations WHERE request_id = ?1)",
                params![request_id, cost_usd, chrono::Utc::now().to_rfc3339()],
            )?;
        }
        tx.execute("DELETE FROM llm_budget_reservations WHERE request_id = ?1", [request_id])?;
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
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM virtual_keys", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn insert_provider_attempt(&self, attempt: &NewProviderAttempt) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        conn.execute(
            "INSERT INTO llm_provider_attempts
             (request_id, ordinal, provider, model, outcome, status_code, latency_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                attempt.request_id,
                attempt.ordinal,
                attempt.provider,
                attempt.model,
                attempt.outcome,
                attempt.status_code,
                attempt.latency_ms,
            ],
        )?;
        Ok(())
    }

    pub fn query_provider_attempts(&self, request_id: &str) -> anyhow::Result<Vec<NewProviderAttempt>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT request_id, ordinal, provider, model, outcome, status_code, latency_ms
             FROM llm_provider_attempts WHERE request_id = ?1 ORDER BY ordinal",
        )?;
        let attempts = stmt.query_map([request_id], |row| {
            Ok(NewProviderAttempt {
                request_id: row.get(0)?,
                ordinal: row.get(1)?,
                provider: row.get(2)?,
                model: row.get(3)?,
                outcome: row.get(4)?,
                status_code: row.get(5)?,
                latency_ms: row.get(6)?,
            })
        })?;
        Ok(attempts.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Insert a completed or failed LLM request usage log
    pub(crate) fn shop_usage(&self, id: &str) -> anyhow::Result<Option<(i64,i64,bool)>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.query_row("SELECT prompt_tokens,completion_tokens,(status_code>=400 OR error_message IS NOT NULL) FROM llm_usage_logs WHERE request_id=?1 ORDER BY id DESC LIMIT 1", [id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?)
    }

    pub fn insert_usage_log(&self, entry: &NewUsageLog) -> anyhow::Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let timestamp = chrono::Utc::now().to_rfc3339();

        conn.execute(
            "INSERT INTO llm_usage_logs (
                request_id, timestamp, virtual_key_id, virtual_key_name,
                ingress_format, requested_model, resolved_provider, resolved_model,
                fallback_count, stream, status_code,
                prompt_tokens, completion_tokens, total_tokens,
                cost_usd, latency_ms, ttft_ms, error_message
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                entry.request_id,
                timestamp,
                entry.virtual_key_id,
                entry.virtual_key_name,
                entry.ingress_format,
                entry.requested_model,
                entry.resolved_provider,
                entry.resolved_model,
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
            ],
        )?;

        Ok(conn.last_insert_rowid())
    }

    /// Build the WHERE clause and bound values shared by list and export
    fn usage_where(
        filter: &UsageLogFilter,
    ) -> Result<(String, Vec<rusqlite::types::Value>), UsageQueryError> {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(model) = filter.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
            values.push(rusqlite::types::Value::Text(vk.to_string()));
            clauses.push(format!("virtual_key_id = ?{}", values.len()));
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

        if let Some(from) = filter.from.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let bound = parse_utc_bound(from).map_err(UsageQueryError::InvalidFilter)?;
            values.push(rusqlite::types::Value::Text(bound));
            clauses.push(format!("timestamp >= ?{}", values.len()));
        }
        if let Some(to) = filter.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
    pub fn query_usage_logs(&self, filter: &UsageLogFilter) -> Result<UsageLogPage, UsageQueryError> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500);
        let offset = filter.offset.unwrap_or(0);
        let (where_sql, values) = Self::usage_where(filter)?;


        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let count_sql = format!("SELECT COUNT(*) FROM llm_usage_logs {}", where_sql);
        let total: i64 = conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(values.iter()),
            |r| r.get(0),
        )?;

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
                    cost_usd, latency_ms, ttft_ms, error_message
             FROM llm_usage_logs {}
             ORDER BY id DESC
             LIMIT ?{} OFFSET ?{}",
            where_sql, limit_idx, offset_idx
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
        let total: i64 = conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(values.iter()),
            |r| r.get(0),
        )?;
        let total = total.max(0) as u64;
        if total > USAGE_EXPORT_MAX_ROWS {
            return Err(UsageQueryError::TooManyRows(total));
        }

        let select_sql = format!(
            "SELECT id, request_id, timestamp, virtual_key_id, virtual_key_name,
                    ingress_format, requested_model, resolved_provider, resolved_model,
                    fallback_count, stream, status_code,
                    prompt_tokens, completion_tokens, total_tokens,
                    cost_usd, latency_ms, ttft_ms, error_message
             FROM llm_usage_logs {}
             ORDER BY timestamp ASC, id ASC",
            where_sql
        );
        let mut stmt = conn.prepare(&select_sql)?;
        let iter = stmt.query_map(rusqlite::params_from_iter(values.iter()), Self::map_usage_row)?;
        let mut rows = Vec::with_capacity(total as usize);
        for r in iter {
            rows.push(r?);
        }
        Ok(rows)
    }

    fn map_usage_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UsageLogRow> {
            Ok(UsageLogRow {
                id: row.get(0)?,
                request_id: row.get(1)?,
                timestamp: row.get(2)?,
                virtual_key_id: row.get(3)?,
                virtual_key_name: row.get(4)?,
                ingress_format: row.get(5)?,
                requested_model: row.get(6)?,
                resolved_provider: row.get(7)?,
                resolved_model: row.get(8)?,
                fallback_count: row.get::<_, i64>(9)?.max(0) as u32,
                stream: row.get::<_, i64>(10)? != 0,
                status_code: row.get::<_, i64>(11)?.clamp(0, 999) as u16,
                prompt_tokens: row.get::<_, i64>(12)?.max(0) as u64,
                completion_tokens: row.get::<_, i64>(13)?.max(0) as u64,
                total_tokens: row.get::<_, i64>(14)?.max(0) as u64,
                cost_usd: row.get(15)?,
                latency_ms: row.get(16)?,
                ttft_ms: row.get(17)?,
                error_message: row.get(18)?,
            })
    }

    /// Aggregate usage summary over the last `hours` hours
    pub fn get_usage_summary(&self, hours: u32) -> anyhow::Result<UsageSummary> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since = (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let (
            total_requests,
            error_requests,
            fallback_requests,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
        ): (i64, i64, i64, i64, i64, i64, f64, f64, Option<f64>) = conn.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN fallback_count > 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(prompt_tokens), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(total_tokens), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                AVG(ttft_ms)
             FROM llm_usage_logs
             WHERE timestamp >= ?1",
            params![since],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )?;

        let mut by_model_stmt = conn.prepare(
            "SELECT
                requested_model,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(prompt_tokens), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(total_tokens), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY requested_model
             ORDER BY COUNT(*) DESC, SUM(total_tokens) DESC",
        )?;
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
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut by_provider_stmt = conn.prepare(
            "SELECT
                resolved_provider,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(total_tokens), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY resolved_provider
             ORDER BY COUNT(*) DESC",
        )?;
        let by_provider = by_provider_stmt
            .query_map(params![since], |r| {
                Ok(ProviderUsageRow {
                    provider: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    cost_usd: r.get(4)?,
                    avg_latency_ms: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        // Bucket by hour when window <= 48h, otherwise by day
        let bucket_len = if window_hours <= 48 { 13 } else { 10 };
        let bucket_sql = format!(
            "SELECT
                substr(timestamp, 1, {bucket_len}) as bucket,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(total_tokens), 0),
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
                    tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    cost_usd: r.get(4)?,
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
            total_tokens: total_tokens.max(0) as u64,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
            by_model,
            by_provider,
            timeseries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_reservations_survive_reload_and_reclaim_orphans_on_cold_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("budget.db");
        let path = db.to_str().unwrap();
        let first = Storage::open(path).unwrap();
        let key = first.create_virtual_key(serde_json::from_value(serde_json::json!({
            "name": "bounded", "max_budget_usd": 1.0
        })).unwrap()).unwrap().record.id;

        assert!(first.reserve_budget("r1", &key, 0.75).unwrap());
        let reloaded = Storage::open(path).unwrap();
        assert!(!reloaded.reserve_budget("r2", &key, 0.5).unwrap());
        reloaded.settle_budget("r1", 0.25).unwrap();
        first.settle_budget("r1", 0.25).unwrap();
        assert_eq!(first.get_virtual_key(&key).unwrap().unwrap().spend_usd, 0.25);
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
        storage
            .record_virtual_key_spend(&found.id, 1.25)
            .unwrap();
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
            storage.get_virtual_key(&found.id).unwrap().unwrap().spend_usd,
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
                virtual_key_id: Some("vk-1".to_string()),
                virtual_key_name: Some("team-a".to_string()),
                ingress_format: "openai".to_string(),
                requested_model: "smart-coding".to_string(),
                resolved_provider: "anthropic".to_string(),
                resolved_model: "claude-3-5-sonnet".to_string(),
                fallback_count: 0,
                stream: false,
                status_code: 200,
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                cost_usd: 0.001,
                latency_ms: 450.0,
                ttft_ms: None,
                error_message: None,
            })
            .unwrap();

        storage
            .insert_usage_log(&NewUsageLog {
                request_id: "req-2".to_string(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "anthropic".to_string(),
                requested_model: "smart-coding".to_string(),
                resolved_provider: "openai".to_string(),
                resolved_model: "gpt-4o".to_string(),
                fallback_count: 1,
                stream: true,
                status_code: 502,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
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

    fn insert_at(storage: &Storage, ts: &str, req: &str, model: &str, status: u16, tokens: u64, cost: f64) {
        let conn = storage.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO llm_usage_logs (request_id, timestamp, ingress_format, requested_model,
                resolved_provider, resolved_model, status_code, prompt_tokens, completion_tokens,
                total_tokens, cost_usd, latency_ms)
             VALUES (?1, ?2, 'openai', ?3, 'prov', ?3, ?4, ?5, ?6, ?7, ?8, 10.0)",
            params![req, ts, model, status as i64, (tokens / 2) as i64, (tokens - tokens / 2) as i64, tokens as i64, cost],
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
        assert!(field.is_empty() && row.is_empty(), "CSV must end with a newline");
        rows
    }

    #[test]
    fn test_export_ignores_pagination_and_respects_filters() {
        let storage = Storage::open_in_memory().unwrap();
        // 60 matching 2xx rows inside [10:00, 11:00) UTC, the first exactly on the lower bound.
        for i in 0..60u64 {
            let ts = format!("2026-11-01T10:{:02}:00.5{:02}+00:00", i, i);
            let ts = if i == 0 { "2026-11-01T10:00:00+00:00".to_string() } else { ts };
            insert_at(&storage, &ts, &format!("ok-{i}"), "gpt-x", 200, 10 + i, 0.001 * (i + 1) as f64);
        }
        // Last nanosecond before the upper bound: included.
        insert_at(&storage, "2026-11-01T10:59:59.999999999+00:00", "edge-in", "gpt-x", 201, 7, 0.5);
        // Exactly on the upper bound (exclusive): excluded.
        insert_at(&storage, "2026-11-01T11:00:00+00:00", "edge-out", "gpt-x", 200, 1000, 9.0);
        // Before the lower bound: excluded.
        insert_at(&storage, "2026-11-01T09:59:59.999+00:00", "early", "gpt-x", 200, 1000, 9.0);
        // Inside the window but other statuses.
        insert_at(&storage, "2026-11-01T10:30:00+00:00", "bad-4", "gpt-x", 429, 3, 0.0);
        insert_at(&storage, "2026-11-01T10:31:00+00:00", "bad-5", "gpt-x", 503, 4, 0.0);
        // Inside the window, other model (keyword filter).
        insert_at(&storage, "2026-11-01T10:32:00+00:00", "other", "claude-y", 200, 5, 0.25);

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
        let tokens: u64 = parsed[1..].iter().map(|r| r[8].parse::<u64>().unwrap()).sum();
        let cost: f64 = parsed[1..].iter().map(|r| r[9].parse::<f64>().unwrap()).sum();
        let expected_tokens: u64 = (0..60u64).map(|i| 10 + i).sum::<u64>() + 7;
        let expected_cost: f64 = (0..60u64).map(|i| 0.001 * (i + 1) as f64).sum::<f64>() + 0.5;
        assert_eq!(tokens, expected_tokens);
        assert!((cost - expected_cost).abs() < 1e-9);
        assert_eq!(parsed[1][0], "2026-11-01T10:00:00.000000Z");

        // Status filters select disjoint sets inside the same window.
        let only = |sc: &str| {
            storage
                .export_usage_logs(&UsageLogFilter { status_class: Some(sc.to_string()), ..base.clone() })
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
        insert_at(&storage, "2026-11-01T10:00:00+00:00", "r1", "acme, \"turbo\" v2", 200, 2, 0.1);
        insert_at(&storage, "2026-11-01T10:01:00+00:00", "r2", "=HYPERLINK(\"x\")", 200, 2, 0.1);
        insert_at(&storage, "2026-11-01T10:02:00+00:00", "r3", "mô-hình\nhai dòng", 200, 2, 0.1);

        let rows = storage.export_usage_logs(&UsageLogFilter::default()).unwrap();
        let csv = usage_logs_to_csv(&rows);
        let parsed = parse_csv(&csv);
        assert_eq!(parsed.len(), 4);
        assert!(parsed.iter().all(|r| r.len() == 10));
        assert_eq!(parsed[1][2], "acme, \"turbo\" v2");
        assert_eq!(parsed[2][2], "'=HYPERLINK(\"x\")");
        assert_eq!(parsed[3][2], "mô-hình\nhai dòng");

        let empty = storage
            .export_usage_logs(&UsageLogFilter { search: Some("no-such-model".into()), ..Default::default() })
            .unwrap();
        assert!(empty.is_empty());
        assert_eq!(usage_logs_to_csv(&empty), format!("{}\r\n", USAGE_CSV_HEADER));
    }

    #[test]
    fn test_usage_filter_rejects_bad_time() {
        let storage = Storage::open_in_memory().unwrap();
        let err = storage
            .export_usage_logs(&UsageLogFilter { from: Some("yesterday".into()), ..Default::default() })
            .unwrap_err();
        assert!(matches!(err, UsageQueryError::InvalidFilter(_)));
        assert_eq!(parse_utc_bound("2026-11-01").unwrap(), "2026-11-01T00:00:00+00:00");
        assert_eq!(parse_utc_bound("2026-11-01T07:00:00-03:00").unwrap(), "2026-11-01T10:00:00+00:00");
    }
}
