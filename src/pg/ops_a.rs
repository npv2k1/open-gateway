//! Operational state part A on PostgreSQL (schema `ops`): virtual keys, budget
//! reservations, upstream key counters, OAuth connections and OAuth audit.
//!
//! `OG_STORAGE_BACKEND=postgres` selects this backend. Call sites go through
//! [`ops_a`], a thin dispatcher that forwards to SQLite (`Storage`, default) or to
//! [`PgOpsA`]. See docs/pg-migration-contract.md.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use futures::FutureExt;
use sqlx::postgres::PgRow;
use sqlx::Row;
use tracing::warn;

use crate::config::UpstreamKeyLimits;
use crate::pg::PgDb;
use crate::storage::oauth::{OAuthAuditEntry, OAuthConnectionRow, OAuthConnectionSummary};
use crate::storage::{
    CreateVirtualKeyRequest, CreatedVirtualKey, Storage, UpdateVirtualKeyRequest, UpstreamCounter,
    UpstreamQuotaCounter, UpstreamQuotaTicket, VirtualKeyRecord,
};

/// Environment variable selecting the operational storage backend.
pub const STORAGE_BACKEND_ENV: &str = "OG_STORAGE_BACKEND";

/// How often in-memory counters and usage deltas are written to Postgres.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);
/// Budget holds older than this are considered abandoned (crashed replica).
const STALE_RESERVATION_HOURS: i64 = 6;

static GLOBAL: OnceLock<Arc<PgOpsA>> = OnceLock::new();

/// The process-wide Postgres backend, `None` in SQLite mode (default).
pub fn pg() -> Option<Arc<PgOpsA>> {
    GLOBAL.get().cloned()
}

/// Initialise the Postgres backend when `OG_STORAGE_BACKEND=postgres`.
/// Idempotent. Returns `None` (and does nothing) in the default SQLite mode.
pub async fn init_from_env() -> anyhow::Result<Option<Arc<PgOpsA>>> {
    if let Some(existing) = GLOBAL.get() {
        return Ok(Some(existing.clone()));
    }
    let wanted = std::env::var(STORAGE_BACKEND_ENV)
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if wanted != "postgres" {
        return Ok(None);
    }
    let db = PgDb::from_env().ok_or_else(|| {
        anyhow::anyhow!("{STORAGE_BACKEND_ENV}=postgres requires OG_DATABASE_URL (postgres://...)")
    })??;
    db.migrate().await?;
    let ops = Arc::new(PgOpsA::new(db));
    ops.spawn_flusher();
    let _ = GLOBAL.set(ops.clone());
    Ok(Some(GLOBAL.get().cloned().unwrap_or(ops)))
}

/// Run a Postgres future from synchronous code.
// TODO(pg-sync): callers on the request path that are still synchronous. Needs a
// multi-thread tokio runtime (the gateway's default `#[tokio::main]`).
pub fn block_on_pg<F: Future>(fut: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fut))
}

/// Bridge for synchronous callers of [`OpsA`]'s async methods. In SQLite mode the
/// future never suspends, so it is polled once inline; in Postgres mode it blocks
/// the current worker thread.
// TODO(pg-sync): convert the remaining synchronous callers to async.
pub fn block<F: Future>(fut: F) -> F::Output {
    if GLOBAL.get().is_none() {
        return fut
            .now_or_never()
            .expect("sqlite ops backend never suspends");
    }
    block_on_pg(fut)
}

/// Dispatcher used by call sites: SQLite `Storage` or the Postgres backend.
pub struct OpsA<'a> {
    storage: &'a Storage,
    pg: Option<Arc<PgOpsA>>,
}

/// Dispatcher for the given SQLite storage (used when Postgres is not selected).
pub fn ops_a(storage: &Storage) -> OpsA<'_> {
    OpsA { storage, pg: pg() }
}

/// Admission ticket of either backend.
pub(crate) enum QuotaTicket {
    Sqlite(UpstreamQuotaTicket),
    Pg(PgQuotaTicket),
}

impl<'a> OpsA<'a> {
    // ---- virtual keys ----

    pub async fn create_virtual_key(
        &self,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        match &self.pg {
            Some(pg) => pg.create_virtual_key(req).await,
            None => self.storage.create_virtual_key(req),
        }
    }

    /// The primary key, rather than a check-then-insert, serializes competing
    /// provision requests. The generated long-lived secret is never handed out.
    pub(crate) async fn create_room_policy(
        &self,
        id: &str,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => pg.create_virtual_key_with_id(id.to_owned(), req).await?,
            None => self
                .storage
                .create_virtual_key_with_id(id.to_owned(), req)?,
        };
        Ok(())
    }

    pub async fn list_virtual_keys(&self) -> anyhow::Result<Vec<VirtualKeyRecord>> {
        match &self.pg {
            Some(pg) => pg.list_virtual_keys().await,
            None => self.storage.list_virtual_keys(),
        }
    }

    pub async fn get_virtual_key_by_raw(
        &self,
        raw_key: &str,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        match &self.pg {
            Some(pg) => pg.get_virtual_key_by_raw(raw_key).await,
            None => self.storage.get_virtual_key_by_raw(raw_key),
        }
    }

    pub async fn get_virtual_key(&self, id: &str) -> anyhow::Result<Option<VirtualKeyRecord>> {
        match &self.pg {
            Some(pg) => pg.get_virtual_key(id).await,
            None => self.storage.get_virtual_key(id),
        }
    }

    pub async fn update_virtual_key(
        &self,
        id: &str,
        req: UpdateVirtualKeyRequest,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        match &self.pg {
            Some(pg) => pg.update_virtual_key(id, req).await,
            None => self.storage.update_virtual_key(id, req),
        }
    }

    pub async fn reset_virtual_key_spend(&self, id: &str) -> anyhow::Result<bool> {
        match &self.pg {
            Some(pg) => pg.reset_virtual_key_spend(id).await,
            None => self.storage.reset_virtual_key_spend(id),
        }
    }

    pub async fn delete_virtual_key(&self, id: &str) -> anyhow::Result<bool> {
        match &self.pg {
            Some(pg) => pg.delete_virtual_key(id).await,
            None => self.storage.delete_virtual_key(id),
        }
    }

    pub async fn record_virtual_key_spend(&self, id: &str, cost_usd: f64) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => pg.record_virtual_key_spend(id, cost_usd).await,
            None => self.storage.record_virtual_key_spend(id, cost_usd),
        }
    }

    /// Fire-and-forget spend recording for synchronous contexts (errors are logged).
    pub fn record_virtual_key_spend_detached(&self, id: &str, cost_usd: f64) {
        match &self.pg {
            Some(pg) => {
                let pg = pg.clone();
                let id = id.to_owned();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        if let Err(error) = pg.record_virtual_key_spend(&id, cost_usd).await {
                            warn!(%error, "Failed to record virtual key spend");
                        }
                    });
                }
            }
            None => {
                let _ = self.storage.record_virtual_key_spend(id, cost_usd);
            }
        }
    }

    pub async fn count_virtual_keys(&self) -> anyhow::Result<usize> {
        match &self.pg {
            Some(pg) => pg.count_virtual_keys().await,
            None => self.storage.count_virtual_keys(),
        }
    }

    // ---- budget reservations ----

    pub async fn reserve_budget(
        &self,
        request_id: &str,
        key_id: &str,
        amount: f64,
    ) -> anyhow::Result<bool> {
        match &self.pg {
            Some(pg) => pg.reserve_budget(request_id, key_id, amount).await,
            None => self.storage.reserve_budget(request_id, key_id, amount),
        }
    }

    pub async fn settle_budget(&self, request_id: &str, cost_usd: f64) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => pg.settle_budget(request_id, cost_usd).await,
            None => self.storage.settle_budget(request_id, cost_usd),
        }
    }

    // ---- upstream key counters (memory-first in Postgres mode) ----

    pub(crate) fn admit_upstream_key(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
        now: i64,
    ) -> anyhow::Result<Option<QuotaTicket>> {
        match &self.pg {
            Some(pg) => Ok(pg
                .admit_upstream_key(key_id, limits, now)?
                .map(QuotaTicket::Pg)),
            None => Ok(self
                .storage
                .admit_upstream_key(key_id, limits, now)?
                .map(QuotaTicket::Sqlite)),
        }
    }

    pub(crate) fn settle_upstream_key(
        &self,
        ticket: QuotaTicket,
        total_tokens: u64,
        cost_usd: Option<f64>,
    ) -> anyhow::Result<()> {
        self.settle_upstream_key_with_audio(ticket, total_tokens, 0.0, cost_usd)
    }

    pub(crate) fn settle_upstream_key_with_audio(
        &self,
        ticket: QuotaTicket,
        total_tokens: u64,
        audio_seconds: f64,
        cost_usd: Option<f64>,
    ) -> anyhow::Result<()> {
        match ticket {
            QuotaTicket::Sqlite(ticket) => self.storage.settle_upstream_key_with_audio(
                ticket,
                total_tokens,
                audio_seconds,
                cost_usd,
            ),
            QuotaTicket::Pg(ticket) => {
                if let Some(pg) = &self.pg {
                    pg.settle_upstream_key_with_audio(
                        ticket,
                        total_tokens,
                        audio_seconds,
                        cost_usd,
                    );
                }
                Ok(())
            }
        }
    }

    pub fn upstream_quota_counters(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> anyhow::Result<Vec<UpstreamQuotaCounter>> {
        match &self.pg {
            Some(pg) => pg.upstream_quota_counters(key_id, limits),
            None => self.storage.upstream_quota_counters(key_id, limits),
        }
    }

    pub fn reset_upstream_quota(
        &self,
        key_id: &str,
        counter: UpstreamCounter,
    ) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => block_on_pg(pg.reset_upstream_quota(key_id, counter)),
            None => self.storage.reset_upstream_quota(key_id, counter),
        }
    }

    // ---- oauth connections and audit ----

    pub async fn upsert_oauth_connection(&self, row: &OAuthConnectionRow) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => pg.upsert_oauth_connection(row).await,
            None => self.storage.upsert_oauth_connection(row),
        }
    }

    pub async fn get_oauth_connection_row(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<OAuthConnectionRow>> {
        match &self.pg {
            Some(pg) => pg.get_oauth_connection_row(id).await,
            None => self.storage.get_oauth_connection_row(id),
        }
    }

    pub async fn list_oauth_connection_rows(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionRow>> {
        match &self.pg {
            Some(pg) => pg.list_oauth_connection_rows(pool_id).await,
            None => self.storage.list_oauth_connection_rows(pool_id),
        }
    }

    pub async fn list_oauth_connections(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionSummary>> {
        match &self.pg {
            Some(pg) => pg.list_oauth_connections(pool_id).await,
            None => self.storage.list_oauth_connections(pool_id),
        }
    }

    /// Usage accounting; batched in memory in Postgres mode (flushed every 2 s).
    pub fn record_oauth_connection_used(&self, id: &str, now_unix: i64) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => {
                pg.record_oauth_connection_used(id, now_unix);
                Ok(())
            }
            None => self.storage.record_oauth_connection_used(id, now_unix),
        }
    }

    pub async fn update_oauth_connection_state(
        &self,
        id: &str,
        state: &str,
        last_error: Option<&str>,
        updated_at: &str,
    ) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => {
                pg.update_oauth_connection_state(id, state, last_error, updated_at)
                    .await
            }
            None => self
                .storage
                .update_oauth_connection_state(id, state, last_error, updated_at),
        }
    }

    pub async fn set_oauth_connection_enabled(
        &self,
        id: &str,
        enabled: bool,
        updated_at: &str,
    ) -> anyhow::Result<bool> {
        match &self.pg {
            Some(pg) => {
                pg.set_oauth_connection_enabled(id, enabled, updated_at)
                    .await
            }
            None => self
                .storage
                .set_oauth_connection_enabled(id, enabled, updated_at),
        }
    }

    pub async fn delete_oauth_connection(&self, id: &str) -> anyhow::Result<bool> {
        match &self.pg {
            Some(pg) => pg.delete_oauth_connection(id).await,
            None => self.storage.delete_oauth_connection(id),
        }
    }

    pub async fn count_oauth_connections_by_state(
        &self,
    ) -> anyhow::Result<Vec<(String, String, usize)>> {
        match &self.pg {
            Some(pg) => pg.count_oauth_connections_by_state().await,
            None => self.storage.count_oauth_connections_by_state(),
        }
    }

    pub async fn count_oauth_needs_reauth(&self) -> anyhow::Result<usize> {
        match &self.pg {
            Some(pg) => pg.count_oauth_needs_reauth().await,
            None => self.storage.count_oauth_needs_reauth(),
        }
    }

    pub async fn insert_oauth_audit(
        &self,
        timestamp: &str,
        actor: &str,
        action: &str,
        pool_id: &str,
        connection_id: Option<&str>,
        detail: Option<&str>,
    ) -> anyhow::Result<()> {
        match &self.pg {
            Some(pg) => {
                pg.insert_oauth_audit(timestamp, actor, action, pool_id, connection_id, detail)
                    .await
            }
            None => self.storage.insert_oauth_audit(
                timestamp,
                actor,
                action,
                pool_id,
                connection_id,
                detail,
            ),
        }
    }

    pub async fn list_oauth_audit(
        &self,
        pool_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<OAuthAuditEntry>> {
        match &self.pg {
            Some(pg) => pg.list_oauth_audit(pool_id, limit).await,
            None => self.storage.list_oauth_audit(pool_id, limit),
        }
    }
}

// ---------------------------------------------------------------------------
// SQL helpers
// ---------------------------------------------------------------------------

const TS_FMT: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'"#;

/// SQL expression rendering a timestamptz column as an RFC 3339 UTC string.
fn ts(col: &str) -> String {
    format!("to_char({col} AT TIME ZONE 'UTC', {TS_FMT})")
}

fn vk_columns() -> String {
    format!(
        "id, name, key_prefix, allowed_models::text AS allowed_models, max_budget_usd, \
         spend_usd, rpm_limit, tpm_limit, enabled, {exp} AS expires_at, \
         metadata::text AS metadata, {created} AS created_at, {used} AS last_used_at, \
         allowed_gateways::text AS allowed_gateways, capture_policy, \
         allowed_mcp_servers::text AS allowed_mcp_servers",
        exp = ts("expires_at"),
        created = ts("created_at"),
        used = ts("last_used_at"),
    )
}

fn vk_from_row(row: &PgRow) -> anyhow::Result<VirtualKeyRecord> {
    let list = |col: &str| -> anyhow::Result<Vec<String>> {
        let raw: String = row.try_get(col)?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    };
    let metadata_raw: String = row.try_get("metadata")?;
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata_raw).unwrap_or_else(|_| serde_json::json!({}));
    let rpm: Option<i64> = row.try_get("rpm_limit")?;
    let tpm: Option<i64> = row.try_get("tpm_limit")?;
    Ok(VirtualKeyRecord {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        key_prefix: row.try_get("key_prefix")?,
        allowed_models: list("allowed_models")?,
        allowed_gateways: list("allowed_gateways")?,
        allowed_mcp_servers: list("allowed_mcp_servers")?,
        capture: row.try_get("capture_policy")?,
        max_budget_usd: row.try_get("max_budget_usd")?,
        spend_usd: row.try_get("spend_usd")?,
        rpm_limit: rpm.map(|v| v.max(0) as u32),
        tpm_limit: tpm.map(|v| v.max(0) as u64),
        enabled: row.try_get("enabled")?,
        expires_at: row.try_get("expires_at")?,
        metadata,
        created_at: row.try_get("created_at")?,
        last_used_at: row.try_get("last_used_at")?,
    })
}

fn oauth_columns() -> String {
    format!(
        "id, pool_id, owner, label, subject, email, scopes::text AS scopes, state, enabled, \
         token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at, \
         last_used_at, use_count, last_error, metadata::text AS metadata, \
         {created} AS created_at, {updated} AS updated_at",
        created = ts("created_at"),
        updated = ts("updated_at"),
    )
}

fn oauth_from_row(row: &PgRow) -> anyhow::Result<OAuthConnectionRow> {
    let scopes_raw: String = row.try_get("scopes")?;
    let meta_raw: String = row.try_get("metadata")?;
    let use_count: i64 = row.try_get("use_count")?;
    Ok(OAuthConnectionRow {
        id: row.try_get("id")?,
        pool_id: row.try_get("pool_id")?,
        owner: row.try_get("owner")?,
        label: row.try_get("label")?,
        subject: row.try_get("subject")?,
        email: row.try_get("email")?,
        scopes: serde_json::from_str(&scopes_raw).unwrap_or_default(),
        state: row.try_get("state")?,
        enabled: row.try_get("enabled")?,
        token_preview: row.try_get("token_preview")?,
        secret_ciphertext: row.try_get("secret_ciphertext")?,
        issued_at: row.try_get("issued_at")?,
        expires_at: row.try_get("expires_at")?,
        last_refreshed_at: row.try_get("last_refreshed_at")?,
        last_used_at: row.try_get("last_used_at")?,
        use_count: use_count.max(0) as u64,
        last_error: row.try_get("last_error")?,
        metadata: serde_json::from_str(&meta_raw).unwrap_or_else(|_| serde_json::json!({})),
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn audit_from_row(row: &PgRow) -> anyhow::Result<OAuthAuditEntry> {
    Ok(OAuthAuditEntry {
        id: row.try_get("id")?,
        timestamp: row.try_get("timestamp")?,
        actor: row.try_get("actor")?,
        action: row.try_get("action")?,
        pool_id: row.try_get("pool_id")?,
        connection_id: row.try_get("connection_id")?,
        detail: row.try_get("detail")?,
    })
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

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Upstream key counter accumulator
// ---------------------------------------------------------------------------

/// Local view of one `(key_id, counter)` row: last value read from Postgres plus the
/// not-yet-flushed delta for one window.
#[derive(Debug, Clone, Default)]
struct Slot {
    db_window: i64,
    db_used: f64,
    generation: i64,
    delta_window: i64,
    delta: f64,
}

impl Slot {
    fn used_at(&self, window: i64) -> f64 {
        let db = if self.db_window == window {
            self.db_used
        } else {
            0.0
        };
        let delta = if self.delta_window == window {
            self.delta
        } else {
            0.0
        };
        db + delta
    }

    fn latest_window(&self) -> i64 {
        self.db_window.max(self.delta_window)
    }

    fn add(&mut self, window: i64, amount: f64) {
        if self.delta_window == window {
            self.delta += amount;
        } else if window > self.delta_window {
            self.delta_window = window;
            self.delta = amount;
        }
    }
}

/// Admission ticket for the Postgres counters.
pub struct PgQuotaTicket {
    key_id: String,
    counters: Vec<(UpstreamCounter, i64, i64)>,
}

const UPSERT_COUNTER: &str = r#"
INSERT INTO ops.llm_upstream_key_counters AS c (key_id, counter, "window", used, generation)
VALUES ($1, $2, $3, $4, $5)
ON CONFLICT (key_id, counter) DO UPDATE
SET used = CASE WHEN c."window" = EXCLUDED."window" THEN c.used + EXCLUDED.used ELSE EXCLUDED.used END,
    "window" = EXCLUDED."window"
WHERE c.generation = EXCLUDED.generation AND c."window" <= EXCLUDED."window"
RETURNING "window", used, generation"#;

// ---------------------------------------------------------------------------
// PgOpsA
// ---------------------------------------------------------------------------

/// Postgres implementation of the part-A operational tables.
pub struct PgOpsA {
    db: PgDb,
    slots: Mutex<HashMap<(String, String), Slot>>,
    /// connection id -> (uses since last flush, latest use unix time)
    oauth_used: Mutex<HashMap<String, (i64, i64)>>,
}

impl PgOpsA {
    pub fn new(db: PgDb) -> Self {
        Self {
            db,
            slots: Mutex::new(HashMap::new()),
            oauth_used: Mutex::new(HashMap::new()),
        }
    }

    /// Spawn the background flusher (every 2 s) and stale-hold reaper.
    pub fn spawn_flusher(self: &Arc<Self>) {
        let ops = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(FLUSH_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut n: u64 = 0;
            loop {
                tick.tick().await;
                n += 1;
                if let Err(error) = ops.flush().await {
                    warn!(%error, "ops_a flush failed");
                }
                if n.is_multiple_of(30) {
                    if let Err(error) = ops.reap_stale_reservations().await {
                        warn!(%error, "ops_a stale reservation reaper failed");
                    }
                }
            }
        });
    }

    /// Delete budget holds abandoned by crashed replicas.
    pub async fn reap_stale_reservations(&self) -> anyhow::Result<u64> {
        let done = sqlx::query(
            "DELETE FROM ops.llm_budget_reservations
             WHERE created_at < now() - make_interval(hours => $1::int)",
        )
        .bind(STALE_RESERVATION_HOURS as i32)
        .execute(&self.db.pool)
        .await?;
        Ok(done.rows_affected())
    }

    // ---- virtual keys ----

    pub async fn create_virtual_key(
        &self,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        self.create_virtual_key_with_id(uuid::Uuid::new_v4().to_string(), req)
            .await
    }

    pub(crate) async fn create_virtual_key_with_id(
        &self,
        id: String,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            anyhow::bail!("Virtual key name cannot be empty");
        }
        let raw_key = format!("sk-og-{}", uuid::Uuid::new_v4().simple());
        let key_prefix = format!("{}…{}", &raw_key[..10], &raw_key[raw_key.len() - 4..]);
        let key_hash = Storage::hash_virtual_key(&raw_key);
        let metadata_val = req
            .metadata
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        let created_at = chrono::Utc::now().to_rfc3339();
        let capture = normalize_capture_policy(req.capture.as_deref())?;

        sqlx::query(
            "INSERT INTO ops.virtual_keys (
                id, name, key_prefix, key_hash, allowed_models, allowed_gateways,
                capture_policy, max_budget_usd, spend_usd, rpm_limit, tpm_limit,
                enabled, expires_at, metadata, created_at, allowed_mcp_servers
            ) VALUES ($1, $2, $3, $4, $5::text::jsonb, $6::text::jsonb, $7, $8, 0, $9, $10,
                      $11, $12::text::timestamptz, $13::text::jsonb, $14::text::timestamptz,
                      $15::text::jsonb)",
        )
        .bind(id.as_str())
        .bind(name.as_str())
        .bind(key_prefix.as_str())
        .bind(key_hash.as_str())
        .bind(serde_json::to_string(&req.allowed_models)?)
        .bind(serde_json::to_string(&req.allowed_gateways)?)
        .bind(capture.as_str())
        .bind(req.max_budget_usd)
        .bind(req.rpm_limit.map(|v| v as i64))
        .bind(req.tpm_limit.map(|v| v as i64))
        .bind(req.enabled)
        .bind(req.expires_at.clone())
        .bind(serde_json::to_string(&metadata_val)?)
        .bind(created_at.as_str())
        .bind(serde_json::to_string(&req.allowed_mcp_servers)?)
        .execute(&self.db.pool)
        .await?;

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

    pub async fn list_virtual_keys(&self) -> anyhow::Result<Vec<VirtualKeyRecord>> {
        let sql = format!(
            "SELECT {} FROM ops.virtual_keys ORDER BY created_at DESC",
            vk_columns()
        );
        let rows = sqlx::query(&sql).fetch_all(&self.db.pool).await?;
        rows.iter().map(vk_from_row).collect()
    }

    pub async fn get_virtual_key_by_raw(
        &self,
        raw_key: &str,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let hash = Storage::hash_virtual_key(raw_key);
        let sql = format!(
            "SELECT {} FROM ops.virtual_keys WHERE key_hash = $1",
            vk_columns()
        );
        let row = sqlx::query(&sql)
            .bind(hash.as_str())
            .fetch_optional(&self.db.pool)
            .await?;
        row.as_ref().map(vk_from_row).transpose()
    }

    pub async fn get_virtual_key(&self, id: &str) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let sql = format!(
            "SELECT {} FROM ops.virtual_keys WHERE id = $1",
            vk_columns()
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.as_ref().map(vk_from_row).transpose()
    }

    pub async fn update_virtual_key(
        &self,
        id: &str,
        req: UpdateVirtualKeyRequest,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let existing = match self.get_virtual_key(id).await? {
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

        sqlx::query(
            "UPDATE ops.virtual_keys
             SET name = $1, allowed_models = $2::text::jsonb, allowed_gateways = $3::text::jsonb,
                 capture_policy = $4, max_budget_usd = $5, rpm_limit = $6, tpm_limit = $7,
                 enabled = $8, expires_at = $9::text::timestamptz, metadata = $10::text::jsonb,
                 allowed_mcp_servers = $11::text::jsonb
             WHERE id = $12 AND (enabled OR id NOT LIKE 'vdaily-room-%')",
        )
        .bind(name.as_str())
        .bind(serde_json::to_string(&allowed_models)?)
        .bind(serde_json::to_string(&allowed_gateways)?)
        .bind(capture.as_str())
        .bind(max_budget_usd)
        .bind(rpm_limit.map(|v| v as i64))
        .bind(tpm_limit.map(|v| v as i64))
        .bind(enabled)
        .bind(expires_at)
        .bind(serde_json::to_string(&metadata)?)
        .bind(serde_json::to_string(&allowed_mcp_servers)?)
        .bind(id)
        .execute(&self.db.pool)
        .await?;
        self.get_virtual_key(id).await
    }

    pub async fn reset_virtual_key_spend(&self, id: &str) -> anyhow::Result<bool> {
        let done = sqlx::query("UPDATE ops.virtual_keys SET spend_usd = 0 WHERE id = $1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn delete_virtual_key(&self, id: &str) -> anyhow::Result<bool> {
        let done = sqlx::query("DELETE FROM ops.virtual_keys WHERE id = $1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn record_virtual_key_spend(&self, id: &str, cost_usd: f64) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE ops.virtual_keys SET spend_usd = spend_usd + $1, last_used_at = now()
             WHERE id = $2",
        )
        .bind(cost_usd)
        .bind(id)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn count_virtual_keys(&self) -> anyhow::Result<usize> {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops.virtual_keys")
            .fetch_one(&self.db.pool)
            .await?;
        Ok(n.max(0) as usize)
    }

    // ---- budget reservations ----

    /// Admit a request against the key budget. The key row is locked with
    /// `SELECT ... FOR UPDATE` so concurrent reservations (across replicas) are
    /// serialized per key; each statement takes a fresh READ COMMITTED snapshot, so
    /// the holds sum below sees every reservation committed before the lock.
    pub async fn reserve_budget(
        &self,
        request_id: &str,
        key_id: &str,
        amount: f64,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            amount.is_finite() && amount >= 0.0,
            "Invalid budget estimate"
        );
        let mut tx = self.db.pool.begin().await?;
        let key = sqlx::query(
            "SELECT max_budget_usd, spend_usd FROM ops.virtual_keys WHERE id = $1 FOR UPDATE",
        )
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(key) = key else {
            return Ok(false);
        };
        let max_budget: Option<f64> = key.try_get("max_budget_usd")?;
        let spend: f64 = key.try_get("spend_usd")?;
        if let Some(max_budget) = max_budget {
            let held: f64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(amount_usd), 0)::double precision
                 FROM ops.llm_budget_reservations WHERE virtual_key_id = $1",
            )
            .bind(key_id)
            .fetch_one(&mut *tx)
            .await?;
            if spend + amount + held > max_budget {
                return Ok(false);
            }
        }
        let inserted = sqlx::query(
            "INSERT INTO ops.llm_budget_reservations (request_id, virtual_key_id, amount_usd)
             VALUES ($1, $2, $3) ON CONFLICT (request_id) DO NOTHING",
        )
        .bind(request_id)
        .bind(key_id)
        .bind(amount)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(inserted == 1)
    }

    /// Charge reported usage and release the hold together. Replays have no effect
    /// because the hold is deleted with `DELETE ... RETURNING` inside the transaction.
    pub async fn settle_budget(&self, request_id: &str, cost_usd: f64) -> anyhow::Result<()> {
        let mut tx = self.db.pool.begin().await?;
        let key: Option<String> = sqlx::query_scalar(
            "DELETE FROM ops.llm_budget_reservations WHERE request_id = $1
             RETURNING virtual_key_id",
        )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let (Some(key), true) = (key, cost_usd > 0.0) {
            sqlx::query(
                "UPDATE ops.virtual_keys SET spend_usd = spend_usd + $2, last_used_at = now()
                 WHERE id = $1",
            )
            .bind(key.as_str())
            .bind(cost_usd)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // ---- upstream key counters ----

    async fn load_slots(&self, key_id: &str, names: &[&'static str]) -> anyhow::Result<()> {
        let rows = sqlx::query(
            r#"SELECT counter, "window", used, generation
               FROM ops.llm_upstream_key_counters WHERE key_id = $1"#,
        )
        .bind(key_id)
        .fetch_all(&self.db.pool)
        .await?;
        let mut db: HashMap<String, (i64, f64, i64)> = HashMap::new();
        for row in &rows {
            let counter: String = row.try_get("counter")?;
            let window: i64 = row.try_get("window")?;
            let used: f64 = row.try_get("used")?;
            let generation: i64 = row.try_get("generation")?;
            db.insert(counter, (window, used, generation));
        }
        let mut slots = lock(&self.slots);
        for name in names {
            let loaded = db.get(*name).copied();
            slots
                .entry((key_id.to_owned(), (*name).to_owned()))
                .or_insert_with(|| match loaded {
                    Some((window, used, generation)) => Slot {
                        db_window: window,
                        db_used: used,
                        generation,
                        ..Slot::default()
                    },
                    None => Slot::default(),
                });
        }
        Ok(())
    }

    fn missing_slots(&self, key_id: &str, names: &[&'static str]) -> bool {
        let slots = lock(&self.slots);
        names
            .iter()
            .any(|name| !slots.contains_key(&(key_id.to_owned(), (*name).to_owned())))
    }

    /// Load counters of `key_id` from Postgres the first time they are used.
    pub async fn ensure_loaded(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> anyhow::Result<()> {
        let names: Vec<&'static str> = limits.counters().map(|(c, _)| c.name()).collect();
        if self.missing_slots(key_id, &names) {
            self.load_slots(key_id, &names).await?;
        }
        Ok(())
    }

    /// Admit a request using local state (async cold-load of counters).
    pub async fn admit_upstream_key_async(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
        now: i64,
    ) -> anyhow::Result<Option<PgQuotaTicket>> {
        self.ensure_loaded(key_id, limits).await?;
        Ok(self.admit_loaded(key_id, limits, now))
    }

    /// Synchronous admission. Memory only, except for the first use of a key which
    /// reads its counters from Postgres.
    // TODO(pg-sync): the cold load blocks the worker thread once per key and counter.
    pub fn admit_upstream_key(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
        now: i64,
    ) -> anyhow::Result<Option<PgQuotaTicket>> {
        let names: Vec<&'static str> = limits.counters().map(|(c, _)| c.name()).collect();
        if self.missing_slots(key_id, &names) {
            block_on_pg(self.load_slots(key_id, &names))?;
        }
        Ok(self.admit_loaded(key_id, limits, now))
    }

    fn admit_loaded(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
        now: i64,
    ) -> Option<PgQuotaTicket> {
        let mut slots = lock(&self.slots);
        let mut ticket = PgQuotaTicket {
            key_id: key_id.to_owned(),
            counters: Vec::new(),
        };
        let mut bump: Vec<(String, i64)> = Vec::new();
        for (counter, limit) in limits.counters() {
            let window = counter.window(now);
            let slot = slots
                .entry((key_id.to_owned(), counter.name().to_owned()))
                .or_default();
            if slot.used_at(window) >= limit {
                return None;
            }
            if counter.counts_requests() {
                bump.push((counter.name().to_owned(), window));
            } else {
                ticket.counters.push((counter, window, slot.generation));
            }
        }
        for (name, window) in bump {
            if let Some(slot) = slots.get_mut(&(key_id.to_owned(), name)) {
                slot.add(window, 1.0);
            }
        }
        Some(ticket)
    }

    pub fn settle_upstream_key_with_audio(
        &self,
        ticket: PgQuotaTicket,
        total_tokens: u64,
        audio_seconds: f64,
        cost_usd: Option<f64>,
    ) {
        if ticket.counters.is_empty() {
            return;
        }
        let mut slots = lock(&self.slots);
        for (counter, window, generation) in ticket.counters {
            let amount = match counter {
                UpstreamCounter::MaxBudgetUsd => cost_usd
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or_default(),
                UpstreamCounter::Ash | UpstreamCounter::Asd => {
                    if audio_seconds.is_finite() && audio_seconds >= 0.0 {
                        audio_seconds
                    } else {
                        0.0
                    }
                }
                UpstreamCounter::Tpm | UpstreamCounter::Tpd | UpstreamCounter::MaxTokens => {
                    total_tokens as f64
                }
                UpstreamCounter::Rpm | UpstreamCounter::Rpd => 0.0,
            };
            let Some(slot) = slots.get_mut(&(ticket.key_id.clone(), counter.name().to_owned()))
            else {
                continue;
            };
            // A reset or a newer window must not take usage from an older request.
            if generation != slot.generation || window < slot.latest_window() {
                continue;
            }
            slot.add(window, amount);
        }
    }

    pub async fn upstream_quota_counters_async(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> anyhow::Result<Vec<UpstreamQuotaCounter>> {
        self.ensure_loaded(key_id, limits).await?;
        Ok(self.counters_loaded(key_id, limits))
    }

    // TODO(pg-sync): cold load blocks once per key.
    pub fn upstream_quota_counters(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> anyhow::Result<Vec<UpstreamQuotaCounter>> {
        let names: Vec<&'static str> = limits.counters().map(|(c, _)| c.name()).collect();
        if self.missing_slots(key_id, &names) {
            block_on_pg(self.load_slots(key_id, &names))?;
        }
        Ok(self.counters_loaded(key_id, limits))
    }

    fn counters_loaded(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> Vec<UpstreamQuotaCounter> {
        let now = chrono::Utc::now().timestamp();
        let slots = lock(&self.slots);
        limits
            .counters()
            .map(|(counter, limit)| {
                let used = slots
                    .get(&(key_id.to_owned(), counter.name().to_owned()))
                    .map(|slot| slot.used_at(counter.window(now)))
                    .unwrap_or(0.0);
                UpstreamQuotaCounter {
                    counter,
                    used,
                    limit,
                    exhausted: used >= limit,
                }
            })
            .collect()
    }

    /// Zero a counter and bump its generation so in-flight tickets are ignored.
    pub async fn reset_upstream_quota(
        &self,
        key_id: &str,
        counter: UpstreamCounter,
    ) -> anyhow::Result<()> {
        let window = counter.window(chrono::Utc::now().timestamp());
        let row = sqlx::query(
            r#"INSERT INTO ops.llm_upstream_key_counters AS c (key_id, counter, "window", used, generation)
               VALUES ($1, $2, $3, 0, 1)
               ON CONFLICT (key_id, counter) DO UPDATE
               SET "window" = EXCLUDED."window", used = 0, generation = c.generation + 1
               RETURNING "window", used, generation"#,
        )
        .bind(key_id)
        .bind(counter.name())
        .bind(window)
        .fetch_one(&self.db.pool)
        .await?;
        let slot = Slot {
            db_window: row.try_get("window")?,
            db_used: row.try_get("used")?,
            generation: row.try_get("generation")?,
            ..Slot::default()
        };
        lock(&self.slots).insert((key_id.to_owned(), counter.name().to_owned()), slot);
        Ok(())
    }

    async fn flush_slot(&self, key_id: &str, counter: &str) -> anyhow::Result<()> {
        let map_key = (key_id.to_owned(), counter.to_owned());
        let (delta_window, delta, generation) = {
            let mut slots = lock(&self.slots);
            let Some(slot) = slots.get_mut(&map_key) else {
                return Ok(());
            };
            let taken = (slot.delta_window, slot.delta, slot.generation);
            slot.delta = 0.0;
            taken
        };
        let mut row: Option<PgRow> = None;
        if delta > 0.0 {
            let res = sqlx::query(UPSERT_COUNTER)
                .bind(key_id)
                .bind(counter)
                .bind(delta_window)
                .bind(delta)
                .bind(generation)
                .fetch_optional(&self.db.pool)
                .await;
            match res {
                Ok(r) => row = r,
                Err(error) => {
                    // Put the delta back so the next flush retries it.
                    let mut slots = lock(&self.slots);
                    if let Some(slot) = slots.get_mut(&map_key) {
                        slot.add(delta_window, delta);
                    }
                    return Err(error.into());
                }
            }
        }
        if row.is_none() {
            row = sqlx::query(
                r#"SELECT "window", used, generation FROM ops.llm_upstream_key_counters
                   WHERE key_id = $1 AND counter = $2"#,
            )
            .bind(key_id)
            .bind(counter)
            .fetch_optional(&self.db.pool)
            .await?;
        }
        let (window, used, generation) = match &row {
            Some(r) => (
                r.try_get::<i64, _>("window")?,
                r.try_get::<f64, _>("used")?,
                r.try_get::<i64, _>("generation")?,
            ),
            None => (0, 0.0, 0),
        };
        let mut slots = lock(&self.slots);
        if let Some(slot) = slots.get_mut(&map_key) {
            slot.db_window = window;
            slot.db_used = used;
            slot.generation = generation;
        }
        Ok(())
    }

    async fn flush_oauth_usage(&self) -> anyhow::Result<()> {
        let pending: Vec<(String, (i64, i64))> = {
            let mut used = lock(&self.oauth_used);
            used.drain().collect()
        };
        let mut first_err: Option<anyhow::Error> = None;
        for (id, (count, last)) in pending {
            let res = sqlx::query(
                "UPDATE ops.oauth_connections
                 SET use_count = use_count + $2, last_used_at = GREATEST(COALESCE(last_used_at, 0), $3)
                 WHERE id = $1",
            )
            .bind(id.as_str())
            .bind(count)
            .bind(last)
            .execute(&self.db.pool)
            .await;
            if let Err(error) = res {
                let mut used = lock(&self.oauth_used);
                let entry = used.entry(id).or_insert((0, 0));
                entry.0 += count;
                entry.1 = entry.1.max(last);
                first_err.get_or_insert(error.into());
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Write accumulated counter deltas and OAuth usage to Postgres, and refresh the
    /// local view of every counter (picking up other replicas' usage).
    pub async fn flush(&self) -> anyhow::Result<()> {
        let keys: Vec<(String, String)> = lock(&self.slots).keys().cloned().collect();
        let mut first_err: Option<anyhow::Error> = None;
        for (key_id, counter) in keys {
            if let Err(error) = self.flush_slot(&key_id, &counter).await {
                first_err.get_or_insert(error);
            }
        }
        if let Err(error) = self.flush_oauth_usage().await {
            first_err.get_or_insert(error);
        }
        first_err.map_or(Ok(()), Err)
    }

    // ---- oauth connections ----

    pub async fn upsert_oauth_connection(&self, row: &OAuthConnectionRow) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO ops.oauth_connections (
                id, pool_id, owner, label, subject, email, scopes, state, enabled,
                token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at,
                last_used_at, use_count, last_error, metadata, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7::text::jsonb, $8, $9, $10, $11, $12, $13, $14,
                       $15, $16, $17, $18::text::jsonb, $19::text::timestamptz,
                       $20::text::timestamptz)
             ON CONFLICT (id) DO UPDATE SET
                pool_id = EXCLUDED.pool_id,
                owner = EXCLUDED.owner,
                label = EXCLUDED.label,
                subject = EXCLUDED.subject,
                email = EXCLUDED.email,
                scopes = EXCLUDED.scopes,
                state = EXCLUDED.state,
                enabled = EXCLUDED.enabled,
                token_preview = EXCLUDED.token_preview,
                secret_ciphertext = EXCLUDED.secret_ciphertext,
                issued_at = EXCLUDED.issued_at,
                expires_at = EXCLUDED.expires_at,
                last_refreshed_at = EXCLUDED.last_refreshed_at,
                last_used_at = EXCLUDED.last_used_at,
                use_count = EXCLUDED.use_count,
                last_error = EXCLUDED.last_error,
                metadata = EXCLUDED.metadata,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(row.id.as_str())
        .bind(row.pool_id.as_str())
        .bind(row.owner.as_deref())
        .bind(row.label.as_deref())
        .bind(row.subject.as_deref())
        .bind(row.email.as_deref())
        .bind(serde_json::to_string(&row.scopes)?)
        .bind(row.state.as_str())
        .bind(row.enabled)
        .bind(row.token_preview.as_str())
        // Already encrypted by the OAuth manager (same as SQLite); never plaintext.
        .bind(row.secret_ciphertext.as_slice())
        .bind(row.issued_at)
        .bind(row.expires_at)
        .bind(row.last_refreshed_at)
        .bind(row.last_used_at)
        .bind(row.use_count as i64)
        .bind(row.last_error.as_deref())
        .bind(serde_json::to_string(&row.metadata)?)
        .bind(row.created_at.as_str())
        .bind(row.updated_at.as_str())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn get_oauth_connection_row(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<OAuthConnectionRow>> {
        let sql = format!(
            "SELECT {} FROM ops.oauth_connections WHERE id = $1",
            oauth_columns()
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.as_ref().map(oauth_from_row).transpose()
    }

    pub async fn list_oauth_connection_rows(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionRow>> {
        let rows = if let Some(pid) = pool_id {
            let sql = format!(
                "SELECT {} FROM ops.oauth_connections WHERE pool_id = $1
                 ORDER BY created_at ASC, id ASC",
                oauth_columns()
            );
            sqlx::query(&sql).bind(pid).fetch_all(&self.db.pool).await?
        } else {
            let sql = format!(
                "SELECT {} FROM ops.oauth_connections
                 ORDER BY pool_id ASC, created_at ASC, id ASC",
                oauth_columns()
            );
            sqlx::query(&sql).fetch_all(&self.db.pool).await?
        };
        rows.iter().map(oauth_from_row).collect()
    }

    pub async fn list_oauth_connections(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionSummary>> {
        let rows = self.list_oauth_connection_rows(pool_id).await?;
        Ok(rows.iter().map(OAuthConnectionSummary::from).collect())
    }

    /// Batched: accumulates in memory and is written by [`PgOpsA::flush`].
    pub fn record_oauth_connection_used(&self, id: &str, now_unix: i64) {
        let mut used = lock(&self.oauth_used);
        let entry = used.entry(id.to_owned()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.max(now_unix);
    }

    pub async fn update_oauth_connection_state(
        &self,
        id: &str,
        state: &str,
        last_error: Option<&str>,
        updated_at: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE ops.oauth_connections
             SET state = $2, last_error = $3, updated_at = $4::text::timestamptz WHERE id = $1",
        )
        .bind(id)
        .bind(state)
        .bind(last_error)
        .bind(updated_at)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn set_oauth_connection_enabled(
        &self,
        id: &str,
        enabled: bool,
        updated_at: &str,
    ) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE ops.oauth_connections
             SET enabled = $2, updated_at = $3::text::timestamptz WHERE id = $1",
        )
        .bind(id)
        .bind(enabled)
        .bind(updated_at)
        .execute(&self.db.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn delete_oauth_connection(&self, id: &str) -> anyhow::Result<bool> {
        let done = sqlx::query("DELETE FROM ops.oauth_connections WHERE id = $1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn count_oauth_connections_by_state(
        &self,
    ) -> anyhow::Result<Vec<(String, String, usize)>> {
        let rows = sqlx::query(
            "SELECT pool_id, state, COUNT(*)::bigint AS n
             FROM ops.oauth_connections GROUP BY pool_id, state",
        )
        .fetch_all(&self.db.pool)
        .await?;
        let mut out: Vec<(String, String, usize)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let n: i64 = row.try_get("n")?;
            out.push((
                row.try_get("pool_id")?,
                row.try_get("state")?,
                n.max(0) as usize,
            ));
        }
        Ok(out)
    }

    pub async fn count_oauth_needs_reauth(&self) -> anyhow::Result<usize> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ops.oauth_connections WHERE enabled AND state = $1",
        )
        .bind(crate::storage::oauth::OAUTH_STATE_NEEDS_REAUTH)
        .fetch_one(&self.db.pool)
        .await?;
        Ok(n.max(0) as usize)
    }

    pub async fn insert_oauth_audit(
        &self,
        timestamp: &str,
        actor: &str,
        action: &str,
        pool_id: &str,
        connection_id: Option<&str>,
        detail: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO ops.oauth_audit ("timestamp", actor, action, pool_id, connection_id, detail)
               VALUES ($1::text::timestamptz, $2, $3, $4, $5, $6)"#,
        )
        .bind(timestamp)
        .bind(actor)
        .bind(action)
        .bind(pool_id)
        .bind(connection_id)
        .bind(detail)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list_oauth_audit(
        &self,
        pool_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<OAuthAuditEntry>> {
        let cap = limit.clamp(1, 500) as i64;
        let cols = format!(
            "id, {t} AS timestamp, actor, action, pool_id, connection_id, detail",
            t = ts("\"timestamp\"")
        );
        let rows = if let Some(pid) = pool_id {
            let sql = format!(
                "SELECT {cols} FROM ops.oauth_audit WHERE pool_id = $1 ORDER BY id DESC LIMIT $2"
            );
            sqlx::query(&sql)
                .bind(pid)
                .bind(cap)
                .fetch_all(&self.db.pool)
                .await?
        } else {
            let sql = format!("SELECT {cols} FROM ops.oauth_audit ORDER BY id DESC LIMIT $1");
            sqlx::query(&sql).bind(cap).fetch_all(&self.db.pool).await?
        };
        rows.iter().map(audit_from_row).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rid(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    fn new_key_req(name: &str, budget: Option<f64>) -> CreateVirtualKeyRequest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "allowed_models": ["gpt-x"],
            "max_budget_usd": budget,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn virtual_key_create_lookup_revoke() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = PgOpsA::new(db);
        let created = ops
            .create_virtual_key(new_key_req(&rid("vk"), None))
            .await
            .unwrap();
        let by_raw = ops
            .get_virtual_key_by_raw(&created.raw_key)
            .await
            .unwrap()
            .expect("found by hash");
        assert_eq!(by_raw.id, created.record.id);
        assert_eq!(by_raw.allowed_models, vec!["gpt-x".to_string()]);
        assert!(by_raw.enabled);
        assert!(ops
            .get_virtual_key_by_raw("sk-og-does-not-exist")
            .await
            .unwrap()
            .is_none());

        let revoked = ops
            .update_virtual_key(
                &created.record.id,
                UpdateVirtualKeyRequest {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!revoked.enabled);

        ops.record_virtual_key_spend(&created.record.id, 1.25)
            .await
            .unwrap();
        let spent = ops
            .get_virtual_key(&created.record.id)
            .await
            .unwrap()
            .unwrap();
        assert!((spent.spend_usd - 1.25).abs() < 1e-9);
        assert!(spent.last_used_at.is_some());
        assert!(ops
            .reset_virtual_key_spend(&created.record.id)
            .await
            .unwrap());
        assert!(ops.delete_virtual_key(&created.record.id).await.unwrap());
        assert!(ops
            .get_virtual_key(&created.record.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn concurrent_reservations_compete_for_one_budget() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = Arc::new(PgOpsA::new(db));
        let key = ops
            .create_virtual_key(new_key_req(&rid("budget"), Some(1.0)))
            .await
            .unwrap()
            .record
            .id;
        let (r1, r2) = (rid("req"), rid("req"));
        let spawn_reserve = |request_id: String| {
            let ops = ops.clone();
            let key = key.clone();
            tokio::spawn(async move { ops.reserve_budget(&request_id, &key, 0.7).await.unwrap() })
        };
        let (a, b) = (spawn_reserve(r1.clone()), spawn_reserve(r2.clone()));
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert!(a ^ b, "exactly one reservation must win: {a} {b}");

        let (winner, loser) = if a { (r1, r2) } else { (r2, r1) };
        // The loser can still not fit while the winner is held.
        assert!(!ops.reserve_budget(&loser, &key, 0.7).await.unwrap());
        // Settling charges the actual cost; a replay has no effect.
        ops.settle_budget(&winner, 0.2).await.unwrap();
        ops.settle_budget(&winner, 0.2).await.unwrap();
        let rec = ops.get_virtual_key(&key).await.unwrap().unwrap();
        assert!((rec.spend_usd - 0.2).abs() < 1e-9);
        // 0.2 spent + 0.7 now fits (0.9 <= 1.0), another 0.7 does not.
        assert!(ops.reserve_budget(&loser, &key, 0.7).await.unwrap());
        assert!(!ops.reserve_budget(&rid("req"), &key, 0.7).await.unwrap());
        ops.settle_budget(&loser, 0.0).await.unwrap();
        ops.delete_virtual_key(&key).await.unwrap();
    }

    #[tokio::test]
    async fn counters_accumulate_and_flush() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = PgOpsA::new(db.clone());
        let key = rid("quota");
        let limits = UpstreamKeyLimits {
            rpm: Some(2),
            max_tokens: Some(1000),
            ..Default::default()
        };
        let now = chrono::Utc::now().timestamp();
        let t1 = ops
            .admit_upstream_key_async(&key, limits, now)
            .await
            .unwrap()
            .expect("first");
        ops.settle_upstream_key_with_audio(t1, 100, 0.0, None);
        let t2 = ops
            .admit_upstream_key_async(&key, limits, now)
            .await
            .unwrap()
            .expect("second");
        ops.settle_upstream_key_with_audio(t2, 50, 0.0, None);
        assert!(ops
            .admit_upstream_key_async(&key, limits, now)
            .await
            .unwrap()
            .is_none());

        let before = ops
            .upstream_quota_counters_async(&key, limits)
            .await
            .unwrap();
        ops.flush().await.unwrap();
        ops.flush().await.unwrap(); // second flush has nothing new and must not double count
        let after = ops
            .upstream_quota_counters_async(&key, limits)
            .await
            .unwrap();
        for (b, a) in before.iter().zip(after.iter()) {
            assert!((b.used - a.used).abs() < 1e-9);
        }

        // A fresh instance (another replica) sees the flushed totals.
        let other = PgOpsA::new(db);
        let seen = other
            .upstream_quota_counters_async(&key, limits)
            .await
            .unwrap();
        let tokens = seen
            .iter()
            .find(|c| c.counter == UpstreamCounter::MaxTokens)
            .unwrap();
        assert!((tokens.used - 150.0).abs() < 1e-9);
        let rpm = seen.iter().find(|c| c.counter == UpstreamCounter::Rpm);
        // The minute window may have rolled over during the test; only check if current.
        if let Some(rpm) = rpm {
            assert!(rpm.used == 2.0 || rpm.used == 0.0);
        }

        // Reset zeroes the counter and invalidates older tickets.
        other
            .reset_upstream_quota(&key, UpstreamCounter::MaxTokens)
            .await
            .unwrap();
        let seen = other
            .upstream_quota_counters_async(&key, limits)
            .await
            .unwrap();
        let tokens = seen
            .iter()
            .find(|c| c.counter == UpstreamCounter::MaxTokens)
            .unwrap();
        assert_eq!(tokens.used, 0.0);
    }

    #[tokio::test]
    async fn oauth_connection_crud_and_audit() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = PgOpsA::new(db);
        let id = rid("conn");
        let pool = rid("pool");
        let now = chrono::Utc::now().to_rfc3339();
        let row = OAuthConnectionRow {
            id: id.clone(),
            pool_id: pool.clone(),
            owner: Some("owner".into()),
            label: Some("label".into()),
            subject: None,
            email: Some("a@example.test".into()),
            scopes: vec!["read".into(), "write".into()],
            state: "active".into(),
            enabled: true,
            token_preview: "abc…xyz".into(),
            secret_ciphertext: vec![1, 2, 3, 4, 255],
            issued_at: Some(100),
            expires_at: Some(200),
            last_refreshed_at: None,
            last_used_at: None,
            use_count: 0,
            last_error: None,
            metadata: serde_json::json!({"k": "v"}),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        ops.upsert_oauth_connection(&row).await.unwrap();
        let got = ops.get_oauth_connection_row(&id).await.unwrap().unwrap();
        assert_eq!(got.secret_ciphertext, vec![1, 2, 3, 4, 255]);
        assert_eq!(got.scopes, vec!["read".to_string(), "write".to_string()]);
        assert_eq!(got.metadata, serde_json::json!({"k": "v"}));
        assert_eq!(
            ops.list_oauth_connections(Some(pool.as_str()))
                .await
                .unwrap()
                .len(),
            1
        );

        ops.update_oauth_connection_state(&id, "needs_reauth", Some("boom"), &now)
            .await
            .unwrap();
        let got = ops.get_oauth_connection_row(&id).await.unwrap().unwrap();
        assert_eq!(got.state, "needs_reauth");
        assert_eq!(got.last_error.as_deref(), Some("boom"));
        assert!(ops.count_oauth_needs_reauth().await.unwrap() >= 1);

        assert!(ops
            .set_oauth_connection_enabled(&id, false, &now)
            .await
            .unwrap());
        ops.record_oauth_connection_used(&id, 777);
        ops.record_oauth_connection_used(&id, 778);
        ops.flush().await.unwrap();
        let got = ops.get_oauth_connection_row(&id).await.unwrap().unwrap();
        assert!(!got.enabled);
        assert_eq!(got.use_count, 2);
        assert_eq!(got.last_used_at, Some(778));

        ops.insert_oauth_audit(
            &now,
            "tester",
            "create",
            &pool,
            Some(id.as_str()),
            Some("d"),
        )
        .await
        .unwrap();
        let audit = ops.list_oauth_audit(Some(pool.as_str()), 10).await.unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].actor, "tester");
        assert_eq!(audit[0].connection_id.as_deref(), Some(id.as_str()));

        assert!(ops.delete_oauth_connection(&id).await.unwrap());
        assert!(ops.get_oauth_connection_row(&id).await.unwrap().is_none());
    }
}
