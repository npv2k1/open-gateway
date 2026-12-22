//! High-volume logs on PostgreSQL / TimescaleDB (schema `logs`, migration 0005).
//!
//! Enabled with `OG_LOGS_BACKEND=timescale`. Writes go through a bounded in-memory queue
//! and a background task that flushes every second or every 500 rows with multi-row
//! `INSERT ... SELECT FROM UNNEST(text[], ...)` statements, so the request path never
//! blocks (a full queue drops the row and bumps a counter). Reads mirror the SQLite
//! `Storage` methods used by the UI endpoints and keep their JSON shapes.
//!
//! sqlx has no `chrono`/`uuid`/`json` features here, so every value is bound as text (or
//! native ints/floats/bytes) and cast in SQL.

mod captures;
mod mcp;
mod traces;
mod usage;

use crate::pg::PgDb;
use crate::storage::captures::{CapturePartRecord, CaptureSummary};
use crate::storage::{McpToolCallLog, NewProviderAttempt, NewUsageLog};
use sqlx::PgPool;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Selects the logs backend: `sqlite` (default) or `timescale`.
pub const BACKEND_ENV: &str = "OG_LOGS_BACKEND";
/// Database URL for logs; falls back to `OG_DATABASE_URL`.
pub const LOGS_DB_URL_ENV: &str = "OG_LOGS_DB_URL";

const QUEUE_CAPACITY: usize = 16_384;
const BATCH_ROWS: usize = 500;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const CARRY_CAP: usize = 20_000;
const CARRY_MAX_AGE: u32 = 5;
const RETENTION_INTERVAL: Duration = Duration::from_secs(3600);

/// Hypertable (or plain table) name and its time column.
pub(crate) const TABLES: &[(&str, &str)] = &[
    ("llm_usage_logs", "timestamp"),
    ("llm_provider_attempts", "timestamp"),
    ("request_traces", "started_at"),
    ("request_trace_steps", "started_at"),
    ("captures", "created_at"),
    ("capture_parts", "created_at"),
    ("mcp_tool_calls", "timestamp"),
];

// ---------------------------------------------------------------------------
// Process-wide handle
// ---------------------------------------------------------------------------

static GLOBAL: OnceLock<Arc<PgLogs>> = OnceLock::new();

/// The active logs backend, `None` unless `OG_LOGS_BACKEND=timescale` initialised it.
pub fn global() -> Option<Arc<PgLogs>> {
    GLOBAL.get().cloned()
}

/// Whether the environment asks for the TimescaleDB logs backend.
pub fn backend_requested() -> bool {
    std::env::var(BACKEND_ENV)
        .map(|v| v.trim().eq_ignore_ascii_case("timescale"))
        .unwrap_or(false)
}

/// Connect, migrate and start the backend when `OG_LOGS_BACKEND=timescale`.
/// Returns `Ok(None)` when the backend is not requested.
pub async fn init_from_env(retention_days: u32) -> anyhow::Result<Option<Arc<PgLogs>>> {
    if let Some(existing) = global() {
        return Ok(Some(existing));
    }
    if !backend_requested() {
        return Ok(None);
    }
    let url = std::env::var(LOGS_DB_URL_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(crate::pg::DATABASE_URL_ENV).ok())
        .ok_or_else(|| {
            anyhow::anyhow!("{BACKEND_ENV}=timescale needs {LOGS_DB_URL_ENV} or OG_DATABASE_URL")
        })?;
    anyhow::ensure!(
        url.starts_with("postgres://") || url.starts_with("postgresql://"),
        "logs database URL must be a postgres URL"
    );
    let db = PgDb::connect_lazy(&url, 8)?;
    db.migrate().await?;
    let logs = PgLogs::start(db, retention_days).await?;
    let _ = GLOBAL.set(logs.clone());
    Ok(Some(global().unwrap_or(logs)))
}

/// Tell the backend the current `tracing.retention_days` (no-op when disabled).
pub fn set_retention_days(days: u32) {
    if let Some(logs) = GLOBAL.get() {
        logs.set_retention_days(days);
    }
}

// ---------------------------------------------------------------------------
// Binding helpers shared by the read modules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Bind {
    Text(String),
    Int(i64),
}

/// Numbered placeholders; every one carries an explicit cast so the SQL stays valid
/// even when a statement does not reference a bound value.
#[derive(Debug, Default)]
pub(crate) struct Binds(pub Vec<Bind>);

impl Binds {
    pub(crate) fn text(&mut self, value: impl Into<String>) -> String {
        self.0.push(Bind::Text(value.into()));
        format!("${}::text", self.0.len())
    }

    /// RFC 3339 text bound as `timestamptz`.
    pub(crate) fn time(&mut self, value: impl Into<String>) -> String {
        self.0.push(Bind::Text(value.into()));
        format!("${}::text::timestamptz", self.0.len())
    }

    pub(crate) fn int(&mut self, value: i64) -> String {
        self.0.push(Bind::Int(value));
        format!("${}::bigint", self.0.len())
    }
}

/// Typed column access without a comma in the turbofish (keeps `serde_json::json!` happy).
pub(crate) fn col<'r, T>(row: &'r sqlx::postgres::PgRow, name: &str) -> Result<T, sqlx::Error>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    sqlx::Row::try_get(row, name)
}

pub(crate) fn nth<'r, T>(row: &'r sqlx::postgres::PgRow, index: usize) -> Result<T, sqlx::Error>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    sqlx::Row::try_get(row, index)
}

pub(crate) type PgQuery<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

pub(crate) fn bound<'q>(sql: &'q str, binds: &'q [Bind]) -> PgQuery<'q> {
    let mut query = sqlx::query(sql);
    for bind in binds {
        query = match bind {
            Bind::Text(value) => query.bind(value.as_str()),
            Bind::Int(value) => query.bind(*value),
        };
    }
    query
}

/// SQL expression formatting a `timestamptz` like the SQLite RFC 3339 text.
pub(crate) fn ts_out(column: &str) -> String {
    format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"+00:00\"')")
}

/// UTC bucket label (`YYYY-MM-DDTHH` or `YYYY-MM-DD`) grouped with `time_bucket` when
/// TimescaleDB is present and `date_trunc` otherwise.
pub(crate) fn bucket_expr(timescale: bool, hourly: bool, column: &str) -> String {
    let utc = format!("({column} AT TIME ZONE 'UTC')");
    let (interval, unit, format) = if hourly {
        ("1 hour", "hour", "YYYY-MM-DD\"T\"HH24")
    } else {
        ("1 day", "day", "YYYY-MM-DD")
    };
    let truncated = if timescale {
        format!("time_bucket(INTERVAL '{interval}', {utc})")
    } else {
        format!("date_trunc('{unit}', {utc})")
    };
    format!("to_char({truncated}, '{format}')")
}

/// Cutoff `now - hours` as RFC 3339.
pub(crate) fn since_rfc3339(hours: u32) -> String {
    (chrono::Utc::now() - chrono::Duration::hours(i64::from(hours))).to_rfc3339()
}

// ---------------------------------------------------------------------------
// Row encoding for the writer
// ---------------------------------------------------------------------------

pub(crate) struct TableSpec {
    pub name: &'static str,
    pub columns: &'static [(&'static str, &'static str)],
}

pub(crate) const USAGE: TableSpec = TableSpec {
    name: "llm_usage_logs",
    columns: &[
        ("request_id", "text"),
        ("gateway", "text"),
        ("timestamp", "timestamptz"),
        ("virtual_key_id", "text"),
        ("virtual_key_name", "text"),
        ("ingress_format", "text"),
        ("requested_model", "text"),
        ("resolved_provider", "text"),
        ("resolved_model", "text"),
        ("upstream_key_label", "text"),
        ("fallback_count", "integer"),
        ("stream", "boolean"),
        ("status_code", "integer"),
        ("prompt_tokens", "bigint"),
        ("completion_tokens", "bigint"),
        ("total_tokens", "bigint"),
        ("cost_usd", "double precision"),
        ("latency_ms", "double precision"),
        ("ttft_ms", "double precision"),
        ("error_message", "text"),
        ("prompt_cache_json", "jsonb"),
        ("saved_cost_usd", "double precision"),
        ("grounded", "boolean"),
        ("audio_input_seconds", "double precision"),
        ("audio_output_seconds", "double precision"),
        ("tool_loop_json", "jsonb"),
    ],
};

pub(crate) const ATTEMPT: TableSpec = TableSpec {
    name: "llm_provider_attempts",
    columns: &[
        ("request_id", "text"),
        ("ordinal", "integer"),
        ("provider", "text"),
        ("model", "text"),
        ("key_label", "text"),
        ("outcome", "text"),
        ("status_code", "integer"),
        ("latency_ms", "double precision"),
        ("timestamp", "timestamptz"),
        ("trace_history", "text"),
        ("trace_gateway", "text"),
    ],
};

pub(crate) const TRACE_REQUEST: TableSpec = TableSpec {
    name: "request_traces",
    columns: &[
        ("trace_id", "text"),
        ("started_at", "timestamptz"),
        ("operation", "text"),
        ("request_id", "text"),
        ("gateway", "text"),
        ("combo", "text"),
        ("virtual_key_id", "text"),
        ("http_status", "integer"),
        ("outcome", "text"),
        ("cache_hit", "boolean"),
        ("latency_ms", "double precision"),
        ("upstream_sends", "integer"),
    ],
};

pub(crate) const TRACE_STEP: TableSpec = TableSpec {
    name: "request_trace_steps",
    columns: &[
        ("trace_id", "text"),
        ("seq", "integer"),
        ("span_id", "text"),
        ("parent_span_id", "text"),
        ("kind", "text"),
        ("started_at", "timestamptz"),
        ("request_id", "text"),
        ("gateway", "text"),
        ("combo_path", "jsonb"),
        ("provider", "text"),
        ("model", "text"),
        ("key_label", "text"),
        ("host", "text"),
        ("http_status", "integer"),
        ("error_type", "text"),
        ("error_message", "text"),
        ("latency_ms", "double precision"),
    ],
};

pub(crate) const MCP_CALL: TableSpec = TableSpec {
    name: "mcp_tool_calls",
    columns: &[
        ("call_id", "text"),
        ("parent_id", "text"),
        ("timestamp", "timestamptz"),
        ("tool", "text"),
        ("server", "text"),
        ("original_tool", "text"),
        ("combo", "text"),
        ("source", "text"),
        ("key_label", "text"),
        ("ok", "boolean"),
        ("latency_ms", "double precision"),
        ("error", "text"),
        ("arguments", "text"),
        ("result_preview", "text"),
    ],
};

/// `INSERT INTO logs.t (cols) SELECT casts FROM UNNEST($1::text[], ...) AS t(cols) <tail>`.
pub(crate) fn insert_sql(spec: &TableSpec, tail: &str) -> String {
    let names: Vec<String> = spec
        .columns
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect();
    let casts: Vec<String> = spec
        .columns
        .iter()
        .map(|(name, ty)| format!("t.\"{name}\"::{ty}"))
        .collect();
    let arrays: Vec<String> = (1..=spec.columns.len())
        .map(|i| format!("${i}::text[]"))
        .collect();
    format!(
        "INSERT INTO logs.{table} ({names}) SELECT {casts} FROM UNNEST({arrays}) AS t({names}) {tail}",
        table = spec.name,
        names = names.join(", "),
        casts = casts.join(", "),
        arrays = arrays.join(", "),
    )
}

type Cells = Vec<Option<String>>;

/// PostgreSQL text cannot hold NUL.
fn clean(value: &str) -> String {
    if value.contains('\0') {
        value.replace('\0', "")
    } else {
        value.to_owned()
    }
}

fn text(value: &str) -> Option<String> {
    Some(clean(value))
}

fn text_opt(value: &Option<String>) -> Option<String> {
    value.as_deref().map(clean)
}

fn num(value: impl ToString) -> Option<String> {
    Some(value.to_string())
}

fn num_opt<T: ToString>(value: Option<T>) -> Option<String> {
    value.map(|v| v.to_string())
}

fn flag(value: bool) -> Option<String> {
    Some(if value { "true" } else { "false" }.to_owned())
}

/// Normalise to RFC 3339 UTC so one malformed timestamp can never fail a batch.
pub(crate) fn norm_ts(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

pub(crate) struct PartWrite {
    seq: i64,
    kind: String,
    attempt_no: i64,
    provider: Option<String>,
    model: Option<String>,
    status: Option<i32>,
    headers_json: String,
    body: Vec<u8>,
    body_mime: String,
    truncated: bool,
}

pub(crate) struct CaptureWrite {
    id: String,
    request_id: String,
    created_at: String,
    gateway: String,
    combo: String,
    virtual_key_id: Option<String>,
    status: i32,
    latency_ms: f64,
    fallback_count: i32,
    size_bytes: i64,
    truncated: bool,
    session_id: Option<String>,
    traffic_type: String,
    split_parent_id: Option<String>,
    parts: Vec<PartWrite>,
}

pub(crate) enum LogRow {
    Usage(Cells),
    Attempt(Cells),
    TraceRequest(Cells),
    TraceStep(Cells),
    Mcp(Cells),
    Capture(Box<CaptureWrite>),
}

enum Msg {
    Row(LogRow),
    Flush(oneshot::Sender<()>),
}

enum RetentionCmd {
    Days(u32),
    Captures { days: u32, max_mb: u64 },
}

pub(crate) fn usage_cells(
    entry: &NewUsageLog,
    timestamp: &str,
    saved_cost_usd: Option<f64>,
    audio_seconds: Option<(f64, f64)>,
    tool_loop: Option<&serde_json::Value>,
) -> anyhow::Result<Cells> {
    let prompt_cache = entry
        .prompt_cache
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let tool_loop = tool_loop.map(serde_json::to_string).transpose()?;
    Ok(vec![
        text(&entry.request_id),
        text(&entry.gateway),
        Some(norm_ts(timestamp)),
        text_opt(&entry.virtual_key_id),
        text_opt(&entry.virtual_key_name),
        text(&entry.ingress_format),
        text(&entry.requested_model),
        text(&entry.resolved_provider),
        text(&entry.resolved_model),
        text_opt(&entry.upstream_key_label),
        num(entry.fallback_count),
        flag(entry.stream),
        num(entry.status_code),
        num(entry.prompt_tokens),
        num(entry.completion_tokens),
        num(entry.total_tokens),
        num(entry.cost_usd),
        num(entry.latency_ms),
        num_opt(entry.ttft_ms),
        text_opt(&entry.error_message),
        prompt_cache.as_deref().map(clean),
        num_opt(saved_cost_usd),
        flag(entry.grounded),
        num_opt(audio_seconds.map(|(input, _)| input)),
        num_opt(audio_seconds.map(|(_, output)| output)),
        tool_loop.as_deref().map(clean),
    ])
}

pub(crate) fn attempt_cells(attempt: &NewProviderAttempt, timestamp: &str) -> Cells {
    vec![
        text(&attempt.request_id),
        num(attempt.ordinal),
        text(&attempt.provider),
        text(&attempt.model),
        text_opt(&attempt.key_label),
        text(&attempt.outcome),
        num_opt(attempt.status_code),
        num(attempt.latency_ms),
        Some(norm_ts(timestamp)),
        None,
        None,
    ]
}

pub(crate) fn mcp_cells(log: &McpToolCallLog) -> Cells {
    vec![
        text(&log.call_id),
        text_opt(&log.parent_id),
        Some(norm_ts(&log.timestamp)),
        text(&log.tool),
        text(&log.server),
        text(&log.original_tool),
        text_opt(&log.combo),
        text(&log.source),
        text_opt(&log.key_label),
        flag(log.ok),
        num(log.latency_ms),
        text_opt(&log.error),
        text_opt(&log.arguments),
        text_opt(&log.result_preview),
    ]
}

fn trace_row(record: &crate::request_trace::Record) -> LogRow {
    use crate::request_trace::Record;
    match record {
        Record::Request(row) => LogRow::TraceRequest(vec![
            Some(row.trace_id.to_string()),
            Some(norm_ts(&row.started_at)),
            text(row.operation),
            text_opt(&row.request_id),
            text_opt(&row.gateway),
            text_opt(&row.combo),
            text_opt(&row.virtual_key_id),
            num_opt(row.http_status),
            text(row.outcome),
            flag(row.cache_hit),
            num(row.latency_ms),
            num(row.upstream_sends),
        ]),
        Record::Step(row) => LogRow::TraceStep(vec![
            Some(row.trace_id.to_string()),
            num(row.seq),
            row.span_id.map(|id| id.to_string()),
            Some(row.parent_span_id.to_string()),
            text(row.kind),
            Some(norm_ts(&row.started_at)),
            text_opt(&row.request_id),
            text_opt(&row.gateway),
            Some(
                if serde_json::from_str::<serde_json::Value>(&row.combo_path).is_ok() {
                    clean(&row.combo_path)
                } else {
                    "[]".to_owned()
                },
            ),
            text_opt(&row.provider),
            text_opt(&row.model),
            text_opt(&row.key_label),
            text_opt(&row.host),
            num_opt(row.http_status),
            row.error_type.map(clean),
            text_opt(&row.error_message),
            num_opt(row.latency_ms),
        ]),
    }
}

// ---------------------------------------------------------------------------
// PgLogs
// ---------------------------------------------------------------------------

/// Async, batched logs backend on PostgreSQL / TimescaleDB.
pub struct PgLogs {
    pub(crate) db: PgDb,
    tx: mpsc::Sender<Msg>,
    retention_tx: mpsc::UnboundedSender<RetentionCmd>,
    timescale: bool,
    retention_days: AtomicU32,
    dropped: AtomicU64,
    failed: AtomicU64,
    written: AtomicU64,
    capture_bytes: AtomicU64,
}

impl PgLogs {
    /// Start the writer and retention tasks on an already migrated database.
    pub async fn start(db: PgDb, retention_days: u32) -> anyhow::Result<Arc<Self>> {
        let timescale: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname = 'timescaledb')",
        )
        .fetch_one(&db.pool)
        .await?;
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let (retention_tx, retention_rx) = mpsc::unbounded_channel();
        let retention_days = retention_days.max(1);
        let logs = Arc::new(Self {
            db,
            tx,
            retention_tx,
            timescale,
            retention_days: AtomicU32::new(retention_days),
            dropped: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            written: AtomicU64::new(0),
            capture_bytes: AtomicU64::new(0),
        });
        if let Ok(bytes) = logs.capture_bytes_query().await {
            logs.capture_bytes.store(bytes, Ordering::Relaxed);
        }
        tokio::spawn(writer_task(Arc::downgrade(&logs), rx));
        tokio::spawn(retention_task(Arc::downgrade(&logs), retention_rx));
        let _ = logs.retention_tx.send(RetentionCmd::Days(retention_days));
        Ok(logs)
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.db.pool
    }

    /// Whether TimescaleDB was detected at startup.
    pub fn timescale(&self) -> bool {
        self.timescale
    }

    /// Rows dropped because the queue was full.
    pub fn dropped_rows(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Rows lost after repeated insert failures.
    pub fn failed_rows(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    /// Rows successfully written.
    pub fn written_rows(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Last known compressed capture size, refreshed after every capture flush.
    pub fn capture_bytes_hint(&self) -> u64 {
        self.capture_bytes.load(Ordering::Relaxed)
    }

    pub fn retention_days(&self) -> u32 {
        self.retention_days.load(Ordering::Relaxed)
    }

    pub fn set_retention_days(&self, days: u32) {
        let days = days.max(1);
        if self.retention_days.swap(days, Ordering::Relaxed) != days {
            let _ = self.retention_tx.send(RetentionCmd::Days(days));
        }
    }

    /// Ask the retention task to prune captures by age and total size.
    pub fn request_capture_cleanup(&self, days: u32, max_mb: u64) {
        let _ = self.retention_tx.send(RetentionCmd::Captures {
            days: days.max(1),
            max_mb,
        });
    }

    fn enqueue(&self, row: LogRow) {
        if self.tx.try_send(Msg::Row(row)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue one usage log (called from the synchronous request path).
    pub fn log_usage(
        &self,
        entry: &NewUsageLog,
        timestamp: &str,
        saved_cost_usd: Option<f64>,
        audio_seconds: Option<(f64, f64)>,
        tool_loop: Option<&serde_json::Value>,
    ) {
        match usage_cells(entry, timestamp, saved_cost_usd, audio_seconds, tool_loop) {
            Ok(cells) => self.enqueue(LogRow::Usage(cells)),
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn log_attempt(&self, attempt: &NewProviderAttempt, timestamp: &str) {
        self.enqueue(LogRow::Attempt(attempt_cells(attempt, timestamp)));
    }

    pub fn log_mcp_call(&self, log: &McpToolCallLog) {
        self.enqueue(LogRow::Mcp(mcp_cells(log)));
    }

    pub(crate) fn log_trace_records(&self, batch: &[crate::request_trace::Record]) {
        for record in batch {
            self.enqueue(trace_row(record));
        }
    }

    /// Queue one capture whose part bodies are already zstd-compressed.
    pub fn log_capture(
        &self,
        summary: &CaptureSummary,
        compressed_bytes: u64,
        parts: Vec<(&CapturePartRecord, Vec<u8>)>,
    ) {
        let created_at = norm_ts(&summary.created_at);
        self.enqueue(LogRow::Capture(Box::new(CaptureWrite {
            id: clean(&summary.id),
            request_id: clean(&summary.request_id),
            created_at,
            gateway: clean(&summary.gateway),
            combo: clean(&summary.combo),
            virtual_key_id: text_opt(&summary.virtual_key_id),
            status: i32::from(summary.status),
            latency_ms: summary.latency_ms,
            fallback_count: summary.fallback_count.min(i32::MAX as u32) as i32,
            size_bytes: compressed_bytes.min(i64::MAX as u64) as i64,
            truncated: summary.truncated,
            session_id: text_opt(&summary.session_id),
            traffic_type: clean(&summary.traffic_type),
            split_parent_id: text_opt(&summary.split_parent_id),
            parts: parts
                .into_iter()
                .map(|(part, body)| PartWrite {
                    seq: part.seq,
                    kind: clean(&part.kind),
                    attempt_no: i64::from(part.attempt_no),
                    provider: text_opt(&part.provider),
                    model: text_opt(&part.model),
                    status: part.status.map(i32::from),
                    headers_json: clean(&part.headers_json),
                    body,
                    body_mime: clean(&part.body_mime),
                    truncated: part.truncated,
                })
                .collect(),
        })));
    }

    /// Wait until everything queued so far has been written (or given up on).
    pub async fn flush(&self) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.tx.send(Msg::Flush(done_tx)).await.is_ok() {
            let _ = done_rx.await;
        }
    }

    // -- retention ---------------------------------------------------------

    /// Drop data older than `days` from every log table: `drop_chunks` with
    /// TimescaleDB, `DELETE` otherwise. Returns the number of chunks dropped or rows deleted.
    pub async fn cleanup_retention(&self, days: u32) -> anyhow::Result<u64> {
        let days = i32::try_from(days.max(1)).unwrap_or(i32::MAX);
        let mut removed = 0u64;
        for (table, time_col) in TABLES {
            if self.timescale {
                let sql = format!(
                    "SELECT drop_chunks('logs.{table}'::regclass, older_than => now() - make_interval(days => $1))::text"
                );
                // drop_chunks can deadlock with concurrent inserts into the same
                // hypertable; the loser is safe to retry.
                let mut attempt = 0;
                let dropped = loop {
                    match sqlx::query(&sql).bind(days).fetch_all(self.pool()).await {
                        Err(sqlx::Error::Database(e))
                            if e.code().as_deref() == Some("40P01") && attempt < 4 =>
                        {
                            attempt += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(
                                100 * attempt as u64,
                            ))
                            .await;
                        }
                        other => break other?,
                    }
                };
                removed += dropped.len() as u64;
            } else {
                let sql = format!(
                    "DELETE FROM logs.{table} WHERE \"{time_col}\" < now() - make_interval(days => $1)"
                );
                removed += sqlx::query(&sql)
                    .bind(days)
                    .execute(self.pool())
                    .await?
                    .rows_affected();
            }
        }
        Ok(removed)
    }

    /// Re-register the TimescaleDB retention policies with the configured interval so the
    /// default 30 days of the migration never prunes data the operator wants to keep.
    pub async fn sync_retention_policy(&self, days: u32) -> anyhow::Result<()> {
        if !self.timescale {
            return Ok(());
        }
        let days = i32::try_from(days.max(1)).unwrap_or(i32::MAX);
        for (table, _) in TABLES {
            sqlx::query(&format!(
                "SELECT remove_retention_policy('logs.{table}'::regclass, if_exists => true)"
            ))
            .execute(self.pool())
            .await?;
            sqlx::query(&format!(
                "SELECT add_retention_policy('logs.{table}'::regclass, make_interval(days => $1), if_not_exists => true)"
            ))
            .bind(days)
            .execute(self.pool())
            .await?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Background tasks
// ---------------------------------------------------------------------------

async fn writer_task(logs: std::sync::Weak<PgLogs>, mut rx: mpsc::Receiver<Msg>) {
    let mut pending: Vec<LogRow> = Vec::new();
    let mut carry: Vec<LogRow> = Vec::new();
    let mut carry_age = 0u32;
    let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let mut waiters: Vec<oneshot::Sender<()>> = Vec::new();
        let mut closed = false;
        let mut ticked = false;
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(Msg::Row(row)) => {
                    pending.push(row);
                    // Drain whatever is already queued, up to one batch.
                    while pending.len() < BATCH_ROWS {
                        match rx.try_recv() {
                            Ok(Msg::Row(row)) => pending.push(row),
                            Ok(Msg::Flush(done)) => {
                                waiters.push(done);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                }
                Some(Msg::Flush(done)) => {
                    waiters.push(done);
                    while let Ok(msg) = rx.try_recv() {
                        match msg {
                            Msg::Row(row) => pending.push(row),
                            Msg::Flush(done) => waiters.push(done),
                        }
                    }
                }
                None => closed = true,
            },
            _ = ticker.tick() => ticked = true,
        }
        if closed || ticked || !waiters.is_empty() || pending.len() >= BATCH_ROWS {
            let Some(logs) = logs.upgrade() else { break };
            let mut rows = std::mem::take(&mut carry);
            rows.append(&mut pending);
            if !rows.is_empty() {
                let total = rows.len();
                let failed = flush_rows(&logs, rows).await;
                logs.written
                    .fetch_add((total - failed.len()) as u64, Ordering::Relaxed);
                if failed.is_empty() {
                    carry_age = 0;
                } else {
                    carry_age += 1;
                    if carry_age >= CARRY_MAX_AGE || failed.len() > CARRY_CAP {
                        logs.failed
                            .fetch_add(failed.len() as u64, Ordering::Relaxed);
                        tracing::warn!(
                            rows = failed.len(),
                            "Dropping log rows after repeated insert failures"
                        );
                        carry_age = 0;
                    } else {
                        carry = failed;
                    }
                }
            }
        }
        for done in waiters {
            let _ = done.send(());
        }
        if closed {
            break;
        }
    }
}

/// Insert one batch grouped by table; returns the rows whose insert failed.
async fn flush_rows(logs: &PgLogs, rows: Vec<LogRow>) -> Vec<LogRow> {
    let mut usage = Vec::new();
    let mut attempts = Vec::new();
    let mut requests = Vec::new();
    let mut steps = Vec::new();
    let mut mcp = Vec::new();
    let mut captures = Vec::new();
    for row in rows {
        match row {
            LogRow::Usage(cells) => usage.push(cells),
            LogRow::Attempt(cells) => attempts.push(cells),
            LogRow::TraceRequest(cells) => requests.push(cells),
            LogRow::TraceStep(cells) => steps.push(cells),
            LogRow::Mcp(cells) => mcp.push(cells),
            LogRow::Capture(capture) => captures.push(capture),
        }
    }
    let pool = logs.pool();
    let mut failed = Vec::new();
    for (spec, tail, rows, wrap) in [
        (&USAGE, "", usage, LogRow::Usage as fn(Cells) -> LogRow),
        (
            &ATTEMPT,
            "",
            attempts,
            LogRow::Attempt as fn(Cells) -> LogRow,
        ),
        (
            &TRACE_REQUEST,
            "ON CONFLICT DO NOTHING",
            requests,
            LogRow::TraceRequest as fn(Cells) -> LogRow,
        ),
        (
            &TRACE_STEP,
            "ON CONFLICT DO NOTHING",
            steps,
            LogRow::TraceStep as fn(Cells) -> LogRow,
        ),
        (&MCP_CALL, "", mcp, LogRow::Mcp as fn(Cells) -> LogRow),
    ] {
        if rows.is_empty() {
            continue;
        }
        if let Err(error) = insert_unnest(pool, spec, &rows, tail).await {
            tracing::warn!(table = spec.name, %error, "Failed to write log batch");
            failed.extend(rows.into_iter().map(wrap));
        }
    }
    if !captures.is_empty() {
        match insert_captures(pool, &captures).await {
            Ok(()) => {
                if let Ok(bytes) = logs.capture_bytes_query().await {
                    logs.capture_bytes.store(bytes, Ordering::Relaxed);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Failed to write capture batch");
                failed.extend(captures.into_iter().map(LogRow::Capture));
            }
        }
    }
    failed
}

async fn insert_unnest(
    pool: &PgPool,
    spec: &TableSpec,
    rows: &[Cells],
    tail: &str,
) -> Result<(), sqlx::Error> {
    let sql = insert_sql(spec, tail);
    let mut query = sqlx::query(&sql);
    for column in 0..spec.columns.len() {
        let values: Cells = rows.iter().map(|row| row[column].clone()).collect();
        query = query.bind(values);
    }
    query.execute(pool).await?;
    Ok(())
}

async fn insert_captures(pool: &PgPool, captures: &[Box<CaptureWrite>]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for capture in captures {
        sqlx::query(
            "INSERT INTO logs.captures (id, request_id, created_at, gateway, combo, virtual_key_id,
                status, latency_ms, fallback_count, size_bytes, truncated, session_id,
                traffic_type, split_parent_id)
             VALUES ($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             ON CONFLICT DO NOTHING",
        )
        .bind(&capture.id)
        .bind(&capture.request_id)
        .bind(&capture.created_at)
        .bind(&capture.gateway)
        .bind(&capture.combo)
        .bind(&capture.virtual_key_id)
        .bind(capture.status)
        .bind(capture.latency_ms)
        .bind(capture.fallback_count)
        .bind(capture.size_bytes)
        .bind(capture.truncated)
        .bind(&capture.session_id)
        .bind(&capture.traffic_type)
        .bind(&capture.split_parent_id)
        .execute(&mut *tx)
        .await?;
        for part in &capture.parts {
            sqlx::query(
                "INSERT INTO logs.capture_parts (capture_id, seq, created_at, kind, attempt_no,
                    provider, model, status, headers_json, body, body_mime, truncated)
                 VALUES ($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                 ON CONFLICT DO NOTHING",
            )
            .bind(&capture.id)
            .bind(part.seq as i32)
            .bind(&capture.created_at)
            .bind(&part.kind)
            .bind(part.attempt_no as i32)
            .bind(&part.provider)
            .bind(&part.model)
            .bind(part.status)
            .bind(&part.headers_json)
            .bind(&part.body)
            .bind(&part.body_mime)
            .bind(part.truncated)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await
}

async fn retention_task(
    logs: std::sync::Weak<PgLogs>,
    mut rx: mpsc::UnboundedReceiver<RetentionCmd>,
) {
    let mut ticker = tokio::time::interval(RETENTION_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                let Some(logs) = logs.upgrade() else { break };
                match cmd {
                    RetentionCmd::Days(days) => {
                        if let Err(error) = logs.sync_retention_policy(days).await {
                            tracing::warn!(%error, "Failed to sync log retention policy");
                        }
                    }
                    RetentionCmd::Captures { days, max_mb } => {
                        if let Err(error) = logs.cleanup_captures(days, max_mb).await {
                            tracing::warn!(%error, "Capture cleanup failed");
                        }
                    }
                }
            }
            _ = ticker.tick() => {
                let Some(logs) = logs.upgrade() else { break };
                if let Err(error) = logs.cleanup_retention(logs.retention_days()).await {
                    tracing::warn!(%error, "Log retention cleanup failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
