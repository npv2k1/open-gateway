//! Operational state, part B, on PostgreSQL (schema `ops`), plus the leader lock
//! and the `pg copy-sqlite` tool.
//!
//! Covers `mcp_oauth_*`, `host_secrets`, `host_metrics`, `arena_*`,
//! `llm_combo_slo_thresholds`, `alert_events` and `agent_interactions`.
//! See docs/pg-migration-contract.md for the owner and scope of this module.
//!
//! Wiring: `OG_STORAGE_BACKEND=postgres` makes [`init_from_env`] publish one
//! process-wide [`PgOpsB`] and [`LeaderLock`]. The sync `Storage` methods for the
//! tables above check [`global`] and forward to Postgres through [`block_on`];
//! without the variable nothing here is ever reached and SQLite behaves as before.

use crate::arena::{ArenaItem, ArenaRun, ArenaSummary, TargetRef};
use crate::pg::PgDb;
use crate::storage::arena::{ArenaDetail, RunChange};
use crate::storage::interactions::AgentInteractionRecord;
use crate::storage::mcp_oauth::{
    hash_secret, McpOAuthClientRow, McpOAuthCode, McpOAuthToken, RefreshLookup,
};
use crate::storage::{AlertEventRow, ComboSloThreshold, NewAlertEvent};
use serde_json::Value;
use sqlx::{postgres::PgRow, PgPool, Row};
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

/// Selects the operational-data backend: `sqlite` (default) or `postgres`.
pub const STORAGE_BACKEND_ENV: &str = "OG_STORAGE_BACKEND";

/// Advisory lock key held by the leader replica ("og-leade").
pub const LEADER_LOCK_KEY: i64 = 0x6f67_2d6c_6561_6465;

/// How often a follower retries the lock and the leader checks its connection.
pub const LEADER_RETRY: Duration = Duration::from_secs(5);

static OPS_B: OnceLock<Arc<PgOpsB>> = OnceLock::new();
static LEADER: OnceLock<Arc<LeaderLock>> = OnceLock::new();

/// True when `OG_STORAGE_BACKEND=postgres`.
pub fn postgres_backend_requested() -> bool {
    std::env::var(STORAGE_BACKEND_ENV)
        .map(|v| v.trim().eq_ignore_ascii_case("postgres"))
        .unwrap_or(false)
}

/// The process-wide Postgres handle, `None` in SQLite mode.
pub fn global() -> Option<Arc<PgOpsB>> {
    OPS_B.get().cloned()
}

/// Whether this replica may run background jobs. Always true in SQLite mode.
pub fn is_leader() -> bool {
    LEADER.get().is_none_or(|lock| lock.is_leader())
}

/// Connect, migrate and publish the Postgres handle and leader lock when
/// `OG_STORAGE_BACKEND=postgres`. `Ok(None)` in SQLite mode. Idempotent.
pub async fn init_from_env() -> anyhow::Result<Option<Arc<PgOpsB>>> {
    if !postgres_backend_requested() {
        return Ok(None);
    }
    if let Some(existing) = OPS_B.get() {
        return Ok(Some(existing.clone()));
    }
    let db = PgDb::from_env().ok_or_else(|| {
        anyhow::anyhow!(
            "{STORAGE_BACKEND_ENV}=postgres requires {} to be a postgres URL",
            crate::pg::DATABASE_URL_ENV
        )
    })??;
    db.migrate().await?;
    let ops = Arc::new(PgOpsB::new(&db));
    let _ = LEADER.set(LeaderLock::start(db.pool.clone()));
    let _ = OPS_B.set(ops.clone());
    Ok(Some(OPS_B.get().cloned().unwrap_or(ops)))
}

/// Run a Postgres future from synchronous `Storage` code.
///
/// TODO(pg-sync): the callers are sync; convert them to async and call `PgOpsB`
/// directly, then delete this helper. Needs a multi-thread tokio runtime.
pub fn block_on<T>(fut: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    let handle = tokio::runtime::Handle::try_current()
        .map_err(|_| anyhow::anyhow!("postgres storage needs a tokio runtime"))?;
    anyhow::ensure!(
        handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread,
        "postgres storage needs a multi-thread tokio runtime"
    );
    tokio::task::block_in_place(|| handle.block_on(fut))
}

// ---------------------------------------------------------------------------
// Leader election
// ---------------------------------------------------------------------------

/// Holds `pg_try_advisory_lock` on a dedicated connection. The lock is released
/// by Postgres when that session ends, so a crashed leader is replaced by a
/// follower on its next retry.
pub struct LeaderLock {
    rx: watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl LeaderLock {
    /// Start with the shared key and the default 5 s retry.
    pub fn start(pool: PgPool) -> Arc<Self> {
        Self::start_with(pool, LEADER_LOCK_KEY, LEADER_RETRY)
    }

    pub fn start_with(pool: PgPool, key: i64, retry: Duration) -> Arc<Self> {
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            loop {
                // `detach` takes the connection out of the pool: dropping it closes
                // the session (and so the lock) instead of recycling it.
                let mut conn = match pool.acquire().await {
                    Ok(conn) => conn.detach(),
                    Err(e) => {
                        tracing::warn!("leader lock: no database connection: {e}");
                        tx.send_replace(false);
                        tokio::time::sleep(retry).await;
                        continue;
                    }
                };
                let got = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                    .bind(key)
                    .fetch_one(&mut conn)
                    .await;
                match got {
                    Ok(true) => {}
                    Ok(false) => {
                        drop(conn);
                        tx.send_replace(false);
                        tokio::time::sleep(retry).await;
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!("leader lock: lock query failed: {e}");
                        drop(conn);
                        tx.send_replace(false);
                        tokio::time::sleep(retry).await;
                        continue;
                    }
                }
                if !*tx.borrow() {
                    tracing::info!("leader lock acquired: this replica runs background jobs");
                }
                tx.send_replace(true);
                // Hold the session; a failed ping means the lock is gone.
                loop {
                    tokio::time::sleep(retry).await;
                    if sqlx::query("SELECT 1").execute(&mut conn).await.is_err() {
                        break;
                    }
                }
                tracing::warn!("leader lock lost: connection to postgres failed");
                tx.send_replace(false);
                drop(conn);
            }
        });
        Arc::new(Self { rx, task })
    }

    pub fn is_leader(&self) -> bool {
        *self.rx.borrow()
    }

    /// A receiver that changes whenever leadership changes.
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }
}

impl Drop for LeaderLock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// Repository
// ---------------------------------------------------------------------------

const MAX_DCR_CLIENTS: i64 = 500;

/// Postgres implementation of the `Storage` methods for the part-B tables.
#[derive(Clone)]
pub struct PgOpsB {
    pool: PgPool,
}

fn opt_json(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

impl PgOpsB {
    pub fn new(db: &PgDb) -> Self {
        Self {
            pool: db.pool.clone(),
        }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // ----- MCP OAuth (codes, tokens and client secrets are SHA-256 hashes) -----

    pub async fn mcp_oauth_register_client(
        &self,
        row: &McpOAuthClientRow,
        now: i64,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops.mcp_oauth_clients")
            .fetch_one(&mut *tx)
            .await?;
        if count >= MAX_DCR_CLIENTS {
            // Drop clients that never completed a sign-in, oldest first.
            sqlx::query(
                "DELETE FROM ops.mcp_oauth_clients WHERE client_id IN (
                    SELECT client_id FROM ops.mcp_oauth_clients WHERE last_used_at IS NULL
                    ORDER BY created_at LIMIT 50)",
            )
            .execute(&mut *tx)
            .await?;
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops.mcp_oauth_clients")
                .fetch_one(&mut *tx)
                .await?;
            anyhow::ensure!(count < MAX_DCR_CLIENTS, "too many registered clients");
        }
        sqlx::query(
            "INSERT INTO ops.mcp_oauth_clients (client_id, secret_hash, client_name, redirect_uris, created_at)
             VALUES ($1, $2, $3, $4::text::jsonb, $5)",
        )
        .bind(&row.client_id)
        .bind(row.secret_hash.as_deref())
        .bind(&row.client_name)
        .bind(serde_json::to_string(&row.redirect_uris)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn mcp_oauth_client(
        &self,
        client_id: &str,
    ) -> anyhow::Result<Option<McpOAuthClientRow>> {
        let row = sqlx::query(
            "SELECT client_id, secret_hash, client_name, redirect_uris::text AS redirect_uris
             FROM ops.mcp_oauth_clients WHERE client_id = $1",
        )
        .bind(client_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let uris: String = row.try_get("redirect_uris")?;
        Ok(Some(McpOAuthClientRow {
            client_id: row.try_get("client_id")?,
            secret_hash: row.try_get("secret_hash")?,
            client_name: row.try_get("client_name")?,
            redirect_uris: serde_json::from_str(&uris).unwrap_or_default(),
        }))
    }

    pub async fn mcp_oauth_save_code(
        &self,
        code: &str,
        row: &McpOAuthCode,
        expires_at: i64,
    ) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM ops.mcp_oauth_codes WHERE expires_at <= $1")
            .bind(expires_at - 3600)
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO ops.mcp_oauth_codes (code_hash, client_id, redirect_uri, code_challenge, scope, subject, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(hash_secret(code))
        .bind(&row.client_id)
        .bind(&row.redirect_uri)
        .bind(&row.code_challenge)
        .bind(&row.scope)
        .bind(&row.subject)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Take a code: one atomic `DELETE ... RETURNING`, so it is redeemed at most
    /// once even when several replicas race for it.
    pub async fn mcp_oauth_take_code(
        &self,
        code: &str,
        now: i64,
    ) -> anyhow::Result<Option<McpOAuthCode>> {
        let row = sqlx::query(
            "DELETE FROM ops.mcp_oauth_codes WHERE code_hash = $1
             RETURNING client_id, redirect_uri, code_challenge, scope, subject, expires_at",
        )
        .bind(hash_secret(code))
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let expires: i64 = row.try_get("expires_at")?;
        let code = McpOAuthCode {
            client_id: row.try_get("client_id")?,
            redirect_uri: row.try_get("redirect_uri")?,
            code_challenge: row.try_get("code_challenge")?,
            scope: row.try_get("scope")?,
            subject: row.try_get("subject")?,
        };
        Ok((expires > now).then_some(code))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn mcp_oauth_save_tokens(
        &self,
        access: &str,
        access_expires: i64,
        refresh: &str,
        refresh_expires: i64,
        token: &McpOAuthToken,
        now: i64,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        // Keep rotated-out refresh tokens until they expire (reuse detection).
        sqlx::query("DELETE FROM ops.mcp_oauth_tokens WHERE expires_at <= $1")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        for (secret, kind, expires) in [
            (access, "access", access_expires),
            (refresh, "refresh", refresh_expires),
        ] {
            sqlx::query(
                "INSERT INTO ops.mcp_oauth_tokens (token_hash, kind, client_id, subject, scope, family, expires_at, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(hash_secret(secret))
            .bind(kind)
            .bind(&token.client_id)
            .bind(&token.subject)
            .bind(&token.scope)
            .bind(&token.family)
            .bind(expires)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE ops.mcp_oauth_clients SET last_used_at = $2 WHERE client_id = $1")
            .bind(&token.client_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn mcp_oauth_access_token(
        &self,
        token: &str,
        now: i64,
    ) -> anyhow::Result<Option<McpOAuthToken>> {
        let row = sqlx::query(
            "SELECT client_id, subject, scope, family FROM ops.mcp_oauth_tokens
             WHERE token_hash = $1 AND kind = 'access' AND NOT revoked AND expires_at > $2",
        )
        .bind(hash_secret(token))
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(McpOAuthToken {
            client_id: row.try_get("client_id")?,
            subject: row.try_get("subject")?,
            scope: row.try_get("scope")?,
            family: row.try_get("family")?,
        }))
    }

    /// Redeem a refresh token for rotation. `FOR UPDATE` serialises replicas so a
    /// token can only be rotated once.
    pub async fn mcp_oauth_use_refresh_token(
        &self,
        token: &str,
        client_id: &str,
        now: i64,
    ) -> anyhow::Result<RefreshLookup> {
        let mut tx = self.pool.begin().await?;
        let hash = hash_secret(token);
        let row = sqlx::query(
            "SELECT client_id, subject, scope, family, revoked, expires_at FROM ops.mcp_oauth_tokens
             WHERE token_hash = $1 AND kind = 'refresh' AND client_id = $2 FOR UPDATE",
        )
        .bind(&hash)
        .bind(client_id)
        .fetch_optional(&mut *tx)
        .await?;
        let out = match row {
            None => RefreshLookup::Invalid,
            Some(row) => {
                let grant = McpOAuthToken {
                    client_id: row.try_get("client_id")?,
                    subject: row.try_get("subject")?,
                    scope: row.try_get("scope")?,
                    family: row.try_get("family")?,
                };
                let revoked: bool = row.try_get("revoked")?;
                let expires: i64 = row.try_get("expires_at")?;
                if expires <= now {
                    RefreshLookup::Invalid
                } else if revoked {
                    sqlx::query("UPDATE ops.mcp_oauth_tokens SET revoked = true WHERE family = $1")
                        .bind(&grant.family)
                        .execute(&mut *tx)
                        .await?;
                    RefreshLookup::Reused
                } else {
                    sqlx::query(
                        "UPDATE ops.mcp_oauth_tokens SET revoked = true WHERE token_hash = $1",
                    )
                    .bind(&hash)
                    .execute(&mut *tx)
                    .await?;
                    // The access token issued with it is superseded too.
                    sqlx::query(
                        "UPDATE ops.mcp_oauth_tokens SET revoked = true WHERE family = $1 AND kind = 'access'",
                    )
                    .bind(&grant.family)
                    .execute(&mut *tx)
                    .await?;
                    RefreshLookup::Live(grant)
                }
            }
        };
        tx.commit().await?;
        Ok(out)
    }

    pub async fn mcp_oauth_revoke(&self, token: &str, client_id: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE ops.mcp_oauth_tokens SET revoked = true WHERE family IN (
                SELECT family FROM ops.mcp_oauth_tokens WHERE token_hash = $1 AND client_id = $2)",
        )
        .bind(hash_secret(token))
        .bind(client_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Delete expired codes and tokens. Returns `(codes, tokens)` removed.
    pub async fn cleanup_expired_mcp_oauth(&self, now: i64) -> anyhow::Result<(u64, u64)> {
        let codes = sqlx::query("DELETE FROM ops.mcp_oauth_codes WHERE expires_at <= $1")
            .bind(now)
            .execute(&self.pool)
            .await?
            .rows_affected();
        let tokens = sqlx::query("DELETE FROM ops.mcp_oauth_tokens WHERE expires_at <= $1")
            .bind(now)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok((codes, tokens))
    }

    // ----- Compute host credentials and metrics -----

    /// Delete credentials of changed hosts, run `save`, and keep the deletion only
    /// if `save` succeeds.
    pub async fn save_host_changes<F>(&self, changed: &[String], save: F) -> anyhow::Result<()>
    where
        F: FnOnce() -> std::io::Result<()>,
    {
        if changed.is_empty() {
            return Ok(save()?);
        }
        let mut tx = self.pool.begin().await?;
        for name in changed {
            sqlx::query("DELETE FROM ops.host_secrets WHERE name = $1")
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        save()?;
        tx.commit().await?;
        Ok(())
    }

    /// Store an already encrypted credential blob (the cipher stays in `Storage`).
    pub async fn put_host_secret_blob(&self, name: &str, blob: &[u8]) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO ops.host_secrets (name, ciphertext) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET ciphertext = EXCLUDED.ciphertext",
        )
        .bind(name)
        .bind(blob)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn host_secret_blob(&self, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT ciphertext FROM ops.host_secrets WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn delete_host_secret(&self, name: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM ops.host_secrets WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// `identity` is the SSH-identity key `Storage` derives; `sample_json` the sample.
    pub async fn record_host_sample(
        &self,
        identity: &[u8],
        at: i64,
        sample_json: &str,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"INSERT INTO ops.host_metrics (identity, "at", sample) VALUES ($1, $2, $3::text::jsonb)
               ON CONFLICT (identity, "at") DO UPDATE SET sample = EXCLUDED.sample"#,
        )
        .bind(identity)
        .bind(at)
        .bind(sample_json)
        .execute(&mut *tx)
        .await?;
        sqlx::query(r#"DELETE FROM ops.host_metrics WHERE "at" < $1"#)
            .bind(at - 3_600_000)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            r#"DELETE FROM ops.host_metrics WHERE identity = $1 AND "at" <= (
                SELECT "at" FROM ops.host_metrics WHERE identity = $1 ORDER BY "at" DESC LIMIT 1 OFFSET 240
            )"#,
        )
        .bind(identity)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Raw sample JSON documents of one identity since `since_ms`, oldest first.
    pub async fn host_history(
        &self,
        identity: &[u8],
        since_ms: i64,
    ) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            r#"SELECT sample::text FROM ops.host_metrics WHERE identity = $1 AND "at" >= $2 ORDER BY "at""#,
        )
        .bind(identity)
        .bind(since_ms)
        .fetch_all(&self.pool)
        .await?)
    }

    // ----- Arena -----

    fn read_arena_run(row: &PgRow) -> anyhow::Result<ArenaRun> {
        fn json<T: serde::de::DeserializeOwned>(row: &PgRow, col: &str) -> anyhow::Result<T> {
            let raw: String = row.try_get(col)?;
            Ok(serde_json::from_str(&raw)?)
        }
        let n: i64 = row.try_get("n")?;
        let concurrency: i64 = row.try_get("concurrency")?;
        Ok(ArenaRun {
            id: row.try_get("id")?,
            created_at: row.try_get("created_at")?,
            status: row.try_get("status")?,
            baseline: json::<TargetRef>(row, "baseline")?,
            candidate: json::<TargetRef>(row, "candidate")?,
            judge: json::<TargetRef>(row, "judge")?,
            source: json::<Value>(row, "source")?,
            n: u32::try_from(n).unwrap_or(0),
            concurrency: u32::try_from(concurrency).unwrap_or(0),
            summary: json(row, "summary_json")?,
        })
    }

    const ARENA_RUN_FIELDS: &'static str = "id, created_at, status, baseline::text AS baseline, \
        candidate::text AS candidate, judge::text AS judge, source::text AS source, n, concurrency, \
        summary_json::text AS summary_json";

    pub(crate) async fn create_arena_run(&self, run: &ArenaRun) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO ops.arena_runs (id, created_at, status, baseline, candidate, judge, source, n, concurrency, summary_json)
             VALUES ($1, $2, 'running', $3::text::jsonb, $4::text::jsonb, $5::text::jsonb, $6::text::jsonb, $7, $8, $9::text::jsonb)",
        )
        .bind(&run.id)
        .bind(&run.created_at)
        .bind(serde_json::to_string(&run.baseline)?)
        .bind(serde_json::to_string(&run.candidate)?)
        .bind(serde_json::to_string(&run.judge)?)
        .bind(serde_json::to_string(&run.source)?)
        .bind(i64::from(run.n))
        .bind(i64::from(run.concurrency))
        .bind(serde_json::to_string(&run.summary)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn list_arena_runs(
        &self,
        limit: u32,
        offset: u32,
    ) -> anyhow::Result<Vec<ArenaRun>> {
        let rows = sqlx::query(&format!(
            "SELECT {} FROM ops.arena_runs ORDER BY created_at DESC, id DESC LIMIT $1 OFFSET $2",
            Self::ARENA_RUN_FIELDS
        ))
        .bind(i64::from(limit.clamp(1, 200)))
        .bind(i64::from(offset))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(Self::read_arena_run).collect()
    }

    pub(crate) async fn arena_detail(&self, id: &str) -> anyhow::Result<Option<ArenaDetail>> {
        let row = sqlx::query(&format!(
            "SELECT {} FROM ops.arena_runs WHERE id = $1",
            Self::ARENA_RUN_FIELDS
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let run = Self::read_arena_run(&row)?;
        let rows = sqlx::query(
            "SELECT idx, prompt_preview, baseline_answer, candidate_answer, winner, reason,
             baseline_latency_ms, candidate_latency_ms, judge_latency_ms,
             baseline_cost_usd, candidate_cost_usd, judge_cost_usd,
             baseline_error, candidate_error, judge_error
             FROM ops.arena_items WHERE run_id = $1 ORDER BY idx",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let idx: i64 = row.try_get("idx")?;
            let winner: Option<String> = row.try_get("winner")?;
            items.push(ArenaItem {
                idx: u32::try_from(idx).unwrap_or(0),
                prompt_preview: row.try_get("prompt_preview")?,
                baseline_answer: row.try_get("baseline_answer")?,
                candidate_answer: row.try_get("candidate_answer")?,
                winner: winner.as_deref().and_then(crate::arena::Winner::parse),
                reason: row.try_get("reason")?,
                baseline_latency_ms: row.try_get("baseline_latency_ms")?,
                candidate_latency_ms: row.try_get("candidate_latency_ms")?,
                judge_latency_ms: row.try_get("judge_latency_ms")?,
                baseline_cost_usd: row.try_get("baseline_cost_usd")?,
                candidate_cost_usd: row.try_get("candidate_cost_usd")?,
                judge_cost_usd: row.try_get("judge_cost_usd")?,
                baseline_error: row.try_get("baseline_error")?,
                candidate_error: row.try_get("candidate_error")?,
                judge_error: row.try_get("judge_error")?,
            });
        }
        Ok(Some(ArenaDetail { run, items }))
    }

    pub(crate) async fn arena_is_running(&self, id: &str) -> anyhow::Result<bool> {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM ops.arena_runs WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(status.as_deref() == Some("running"))
    }

    pub(crate) async fn append_arena_item(
        &self,
        id: &str,
        item: &ArenaItem,
        summary: &ArenaSummary,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE ops.arena_runs SET summary_json = $2::text::jsonb WHERE id = $1 AND status = 'running'",
        )
        .bind(id)
        .bind(serde_json::to_string(summary)?)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO ops.arena_items (run_id, idx, prompt_preview, baseline_answer, candidate_answer,
               winner, reason, baseline_latency_ms, candidate_latency_ms, judge_latency_ms,
               baseline_cost_usd, candidate_cost_usd, judge_cost_usd, baseline_error, candidate_error, judge_error)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(id)
        .bind(i64::from(item.idx))
        .bind(&item.prompt_preview)
        .bind(item.baseline_answer.as_deref())
        .bind(item.candidate_answer.as_deref())
        .bind(item.winner.map(crate::arena::Winner::as_str))
        .bind(item.reason.as_deref())
        .bind(item.baseline_latency_ms)
        .bind(item.candidate_latency_ms)
        .bind(item.judge_latency_ms)
        .bind(item.baseline_cost_usd)
        .bind(item.candidate_cost_usd)
        .bind(item.judge_cost_usd)
        .bind(item.baseline_error.as_deref())
        .bind(item.candidate_error.as_deref())
        .bind(item.judge_error.as_deref())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub(crate) async fn finish_arena(
        &self,
        id: &str,
        completed: bool,
        summary: &ArenaSummary,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE ops.arena_runs SET status = $2, summary_json = $3::text::jsonb WHERE id = $1 AND status = 'running'",
        )
        .bind(id)
        .bind(if completed { "completed" } else { "failed" })
        .bind(serde_json::to_string(summary)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn change_arena_run(
        &self,
        id: &str,
        cancel: bool,
    ) -> anyhow::Result<RunChange> {
        let mut tx = self.pool.begin().await?;
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM ops.arena_runs WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(status) = status else {
            return Ok(RunChange::Missing);
        };
        if cancel && status == "cancelled" {
            return Ok(RunChange::Changed);
        }
        if (status == "running") != cancel {
            return Ok(RunChange::Conflict);
        }
        if cancel {
            sqlx::query("UPDATE ops.arena_runs SET status = 'cancelled' WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("DELETE FROM ops.arena_runs WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(RunChange::Changed)
    }

    // ----- Combo SLO thresholds -----

    pub async fn list_combo_slo_thresholds(&self) -> anyhow::Result<Vec<ComboSloThreshold>> {
        let rows = sqlx::query(
            "SELECT combo, success_target_pct, p95_target_ms, min_samples, updated_at
             FROM ops.llm_combo_slo_thresholds ORDER BY combo",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| -> anyhow::Result<ComboSloThreshold> {
                let min_samples: i64 = row.try_get("min_samples")?;
                Ok(ComboSloThreshold {
                    combo: row.try_get("combo")?,
                    success_target_pct: row.try_get("success_target_pct")?,
                    p95_target_ms: row.try_get("p95_target_ms")?,
                    min_samples: min_samples.max(1) as u32,
                    updated_at: row.try_get("updated_at")?,
                })
            })
            .collect()
    }

    pub async fn upsert_combo_slo_threshold(
        &self,
        threshold: &ComboSloThreshold,
    ) -> anyhow::Result<ComboSloThreshold> {
        let stored = ComboSloThreshold {
            combo: threshold.combo.trim().to_string(),
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
            ..threshold.clone()
        };
        sqlx::query(
            "INSERT INTO ops.llm_combo_slo_thresholds (combo, success_target_pct, p95_target_ms, min_samples, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (combo) DO UPDATE SET
                success_target_pct = EXCLUDED.success_target_pct,
                p95_target_ms = EXCLUDED.p95_target_ms,
                min_samples = EXCLUDED.min_samples,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(&stored.combo)
        .bind(stored.success_target_pct)
        .bind(stored.p95_target_ms)
        .bind(i64::from(stored.min_samples))
        .bind(stored.updated_at.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(stored)
    }

    pub async fn delete_combo_slo_threshold(&self, combo: &str) -> anyhow::Result<bool> {
        Ok(
            sqlx::query("DELETE FROM ops.llm_combo_slo_thresholds WHERE combo = $1")
                .bind(combo)
                .execute(&self.pool)
                .await?
                .rows_affected()
                > 0,
        )
    }

    // ----- Alert events -----

    pub async fn insert_alert_event(&self, event: &NewAlertEvent) -> anyhow::Result<i64> {
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO ops.alert_events ("at", kind, subject, status, message, channels, delivery_result)
               VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7) RETURNING id"#,
        )
        .bind(&event.at)
        .bind(&event.kind)
        .bind(&event.subject)
        .bind(&event.status)
        .bind(&event.message)
        .bind(serde_json::to_string(&event.channels)?)
        .bind(&event.delivery_result)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn list_alert_events(&self, limit: u32) -> anyhow::Result<Vec<AlertEventRow>> {
        let capped = i64::from(limit.clamp(1, 500));
        let rows = sqlx::query(
            r#"SELECT id, "at", kind, subject, status, message, channels::text AS channels, delivery_result
               FROM ops.alert_events ORDER BY id DESC LIMIT $1"#,
        )
        .bind(capped)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| -> anyhow::Result<AlertEventRow> {
                let channels_raw: String = row.try_get("channels")?;
                Ok(AlertEventRow {
                    id: row.try_get("id")?,
                    at: row.try_get("at")?,
                    kind: row.try_get("kind")?,
                    subject: row.try_get("subject")?,
                    status: row.try_get("status")?,
                    message: row.try_get("message")?,
                    channels: serde_json::from_str(&channels_raw).unwrap_or_default(),
                    delivery_result: row.try_get("delivery_result")?,
                })
            })
            .collect()
    }

    // ----- Agent interactions -----

    const INTERACTION_COLS: &'static str = "id, gateway, combo, provider, model, key_id, key_index, \
        key_pool, status, environment_id, previous_interaction_id, caller, caller_key_id, created_at, \
        updated_at, duration_ms, input_tokens, output_tokens, total_tokens, cost_usd, usage_logged, \
        output_text, error_message, usage_json::text AS usage_json, \
        last_response_json::text AS last_response_json";

    fn read_interaction(row: &PgRow) -> anyhow::Result<AgentInteractionRecord> {
        let key_index: Option<i64> = row.try_get("key_index")?;
        let input: i64 = row.try_get("input_tokens")?;
        let output: i64 = row.try_get("output_tokens")?;
        let total: i64 = row.try_get("total_tokens")?;
        Ok(AgentInteractionRecord {
            id: row.try_get("id")?,
            gateway: row.try_get("gateway")?,
            combo: row.try_get("combo")?,
            provider: row.try_get("provider")?,
            model: row.try_get("model")?,
            key_id: row.try_get("key_id")?,
            key_index: key_index.and_then(|v| usize::try_from(v).ok()),
            key_pool: row.try_get("key_pool")?,
            status: row.try_get("status")?,
            environment_id: row.try_get("environment_id")?,
            previous_interaction_id: row.try_get("previous_interaction_id")?,
            caller: row.try_get("caller")?,
            caller_key_id: row.try_get("caller_key_id")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            duration_ms: row.try_get("duration_ms")?,
            input_tokens: input.max(0) as u64,
            output_tokens: output.max(0) as u64,
            total_tokens: total.max(0) as u64,
            cost_usd: row.try_get("cost_usd")?,
            usage_logged: row.try_get("usage_logged")?,
            output_text: row.try_get("output_text")?,
            error_message: row.try_get("error_message")?,
            usage_json: opt_json(row.try_get("usage_json")?),
            last_response_json: opt_json(row.try_get("last_response_json")?),
        })
    }

    pub async fn upsert_agent_interaction(
        &self,
        rec: &AgentInteractionRecord,
    ) -> anyhow::Result<()> {
        let usage = rec
            .usage_json
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        let resp = rec
            .last_response_json
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        sqlx::query(
            "INSERT INTO ops.agent_interactions AS t (
                id, gateway, combo, provider, model, key_id, key_index, key_pool, status,
                environment_id, previous_interaction_id, caller, caller_key_id, created_at, updated_at,
                duration_ms, input_tokens, output_tokens, total_tokens, cost_usd, usage_logged,
                output_text, error_message, usage_json, last_response_json
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9,
                $10, $11, $12, $13, $14, $15,
                $16, $17, $18, $19, $20, $21,
                $22, $23, $24::text::jsonb, $25::text::jsonb
             )
             ON CONFLICT (id) DO UPDATE SET
                status = EXCLUDED.status,
                environment_id = COALESCE(EXCLUDED.environment_id, t.environment_id),
                updated_at = EXCLUDED.updated_at,
                duration_ms = GREATEST(t.duration_ms, EXCLUDED.duration_ms),
                input_tokens = CASE WHEN EXCLUDED.input_tokens > 0 THEN EXCLUDED.input_tokens ELSE t.input_tokens END,
                output_tokens = CASE WHEN EXCLUDED.output_tokens > 0 THEN EXCLUDED.output_tokens ELSE t.output_tokens END,
                total_tokens = CASE WHEN EXCLUDED.total_tokens > 0 THEN EXCLUDED.total_tokens ELSE t.total_tokens END,
                cost_usd = CASE WHEN EXCLUDED.cost_usd > 0.0 THEN EXCLUDED.cost_usd ELSE t.cost_usd END,
                output_text = COALESCE(EXCLUDED.output_text, t.output_text),
                error_message = COALESCE(EXCLUDED.error_message, t.error_message),
                usage_json = COALESCE(EXCLUDED.usage_json, t.usage_json),
                last_response_json = COALESCE(EXCLUDED.last_response_json, t.last_response_json)",
        )
        .bind(&rec.id)
        .bind(&rec.gateway)
        .bind(&rec.combo)
        .bind(&rec.provider)
        .bind(&rec.model)
        .bind(&rec.key_id)
        .bind(rec.key_index.and_then(|v| i64::try_from(v).ok()))
        .bind(rec.key_pool.as_deref())
        .bind(&rec.status)
        .bind(rec.environment_id.as_deref())
        .bind(rec.previous_interaction_id.as_deref())
        .bind(rec.caller.as_deref())
        .bind(rec.caller_key_id.as_deref())
        .bind(&rec.created_at)
        .bind(&rec.updated_at)
        .bind(rec.duration_ms)
        .bind(rec.input_tokens as i64)
        .bind(rec.output_tokens as i64)
        .bind(rec.total_tokens as i64)
        .bind(rec.cost_usd)
        .bind(rec.usage_logged)
        .bind(rec.output_text.as_deref())
        .bind(rec.error_message.as_deref())
        .bind(usage)
        .bind(resp)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_agent_interaction(
        &self,
        id: &str,
        status: &str,
        environment_id: Option<&str>,
        updated_at: &str,
        duration_ms: f64,
        input_tokens: u64,
        output_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        output_text: Option<&str>,
        error_message: Option<&str>,
        usage_json: Option<&Value>,
        last_response_json: Option<&Value>,
    ) -> anyhow::Result<()> {
        let usage = usage_json.and_then(|v| serde_json::to_string(v).ok());
        let resp = last_response_json.and_then(|v| serde_json::to_string(v).ok());
        sqlx::query(
            "UPDATE ops.agent_interactions SET
                status = $2::text,
                environment_id = COALESCE($3::text, environment_id),
                updated_at = $4::text,
                duration_ms = GREATEST(duration_ms, $5::double precision),
                input_tokens = CASE WHEN $6::bigint > 0 THEN $6::bigint ELSE input_tokens END,
                output_tokens = CASE WHEN $7::bigint > 0 THEN $7::bigint ELSE output_tokens END,
                total_tokens = CASE WHEN $8::bigint > 0 THEN $8::bigint ELSE total_tokens END,
                cost_usd = CASE WHEN $9::double precision > 0.0 THEN $9::double precision ELSE cost_usd END,
                output_text = COALESCE($10::text, output_text),
                error_message = COALESCE($11::text, error_message),
                usage_json = COALESCE($12::text::jsonb, usage_json),
                last_response_json = COALESCE($13::text::jsonb, last_response_json)
             WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .bind(environment_id)
        .bind(updated_at)
        .bind(duration_ms)
        .bind(input_tokens as i64)
        .bind(output_tokens as i64)
        .bind(total_tokens as i64)
        .bind(cost_usd)
        .bind(output_text)
        .bind(error_message)
        .bind(usage)
        .bind(resp)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Atomically claim usage-log settlement; exactly one replica gets `true`.
    pub async fn mark_agent_interaction_usage_logged(&self, id: &str) -> anyhow::Result<bool> {
        let changed = sqlx::query(
            "UPDATE ops.agent_interactions SET usage_logged = true WHERE id = $1 AND NOT usage_logged",
        )
        .bind(id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(changed == 1)
    }

    pub async fn get_agent_interaction(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<AgentInteractionRecord>> {
        let row = sqlx::query(&format!(
            "SELECT {} FROM ops.agent_interactions WHERE id = $1",
            Self::INTERACTION_COLS
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(Self::read_interaction).transpose()
    }

    pub async fn list_agent_interactions(
        &self,
        limit: usize,
        status: Option<&str>,
        gateway: Option<&str>,
    ) -> anyhow::Result<Vec<AgentInteractionRecord>> {
        let lim = limit.clamp(1, 500) as i64;
        let rows = sqlx::query(&format!(
            "SELECT {} FROM ops.agent_interactions
             WHERE ($1::text IS NULL OR status = $1::text)
               AND ($2::text IS NULL OR gateway = $2::text)
             ORDER BY created_at DESC LIMIT $3",
            Self::INTERACTION_COLS
        ))
        .bind(status)
        .bind(gateway)
        .bind(lim)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(Self::read_interaction).collect()
    }
}

// ---------------------------------------------------------------------------
// `open-gateway pg copy-sqlite`
// ---------------------------------------------------------------------------

/// One SQLite table and where it lands in Postgres. `pg` lists candidate table
/// names in order; the first that exists is used.
struct CopySpec {
    sqlite: &'static str,
    schema: &'static str,
    pg: &'static [&'static str],
}

/// Parents come before children (arena_runs before arena_items).
const COPY_TABLES: &[CopySpec] = &[
    // agent 3 (ops_a)
    CopySpec {
        sqlite: "virtual_keys",
        schema: "ops",
        pg: &["virtual_keys"],
    },
    CopySpec {
        sqlite: "llm_budget_reservations",
        schema: "ops",
        pg: &["llm_budget_reservations"],
    },
    CopySpec {
        sqlite: "llm_upstream_key_counters",
        schema: "ops",
        pg: &["llm_upstream_key_counters"],
    },
    CopySpec {
        sqlite: "oauth_connections",
        schema: "ops",
        pg: &["oauth_connections"],
    },
    CopySpec {
        sqlite: "oauth_audit",
        schema: "ops",
        pg: &["oauth_audit"],
    },
    // agent 4 (ops_b)
    CopySpec {
        sqlite: "mcp_oauth_clients",
        schema: "ops",
        pg: &["mcp_oauth_clients"],
    },
    CopySpec {
        sqlite: "mcp_oauth_codes",
        schema: "ops",
        pg: &["mcp_oauth_codes"],
    },
    CopySpec {
        sqlite: "mcp_oauth_tokens",
        schema: "ops",
        pg: &["mcp_oauth_tokens"],
    },
    CopySpec {
        sqlite: "host_secrets",
        schema: "ops",
        pg: &["host_secrets"],
    },
    CopySpec {
        sqlite: "host_metrics",
        schema: "ops",
        pg: &["host_metrics"],
    },
    CopySpec {
        sqlite: "arena_runs",
        schema: "ops",
        pg: &["arena_runs"],
    },
    CopySpec {
        sqlite: "arena_items",
        schema: "ops",
        pg: &["arena_items"],
    },
    CopySpec {
        sqlite: "llm_combo_slo_thresholds",
        schema: "ops",
        pg: &["llm_combo_slo_thresholds"],
    },
    CopySpec {
        sqlite: "alert_events",
        schema: "ops",
        pg: &["alert_events"],
    },
    CopySpec {
        sqlite: "agent_interactions",
        schema: "ops",
        pg: &["agent_interactions"],
    },
    // agent 6 (logs); the SQLite table is llm_usage_logs
    CopySpec {
        sqlite: "llm_usage_logs",
        schema: "logs",
        pg: &["usage_logs", "llm_usage_logs"],
    },
    CopySpec {
        sqlite: "request_traces",
        schema: "logs",
        pg: &["request_traces"],
    },
    CopySpec {
        sqlite: "request_trace_steps",
        schema: "logs",
        pg: &["request_trace_steps"],
    },
    CopySpec {
        sqlite: "llm_provider_attempts",
        schema: "logs",
        pg: &["llm_provider_attempts"],
    },
    CopySpec {
        sqlite: "captures",
        schema: "logs",
        pg: &["captures"],
    },
    CopySpec {
        sqlite: "capture_parts",
        schema: "logs",
        pg: &["capture_parts"],
    },
    CopySpec {
        sqlite: "mcp_tool_calls",
        schema: "logs",
        pg: &["mcp_tool_calls"],
    },
];

const COPY_BATCH: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Bool,
    Bytea,
    Timestamp,
    Other,
}

struct CopyColumn {
    name: String,
    kind: Kind,
    /// SQL expression with `$n` placeholder replaced at build time.
    cast: String,
}

struct CopyReport {
    table: String,
    sqlite_count: Option<i64>,
    pg_count: Option<i64>,
    status: String,
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn epoch_to_rfc3339(value: i64) -> String {
    let parsed = if value.abs() >= 100_000_000_000 {
        chrono::DateTime::from_timestamp_millis(value)
    } else {
        chrono::DateTime::from_timestamp(value, 0)
    };
    parsed
        .map(|d| d.to_rfc3339())
        .unwrap_or_else(|| value.to_string())
}

/// Convert one SQLite value to the text form bound to `$n::text::<type>`.
fn convert_value(value: rusqlite::types::ValueRef<'_>, kind: Kind) -> Option<String> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(match kind {
            Kind::Bool => (i != 0).to_string(),
            Kind::Timestamp => epoch_to_rfc3339(i),
            Kind::Bytea => hex_encode(i.to_string().as_bytes()),
            _ => i.to_string(),
        }),
        ValueRef::Real(f) => Some(match kind {
            Kind::Bool => (f != 0.0).to_string(),
            Kind::Bytea => hex_encode(f.to_string().as_bytes()),
            _ => f.to_string(),
        }),
        ValueRef::Text(t) => Some(if kind == Kind::Bytea {
            hex_encode(t)
        } else {
            String::from_utf8_lossy(t).replace('\0', "")
        }),
        ValueRef::Blob(b) => Some(if kind == Kind::Bytea {
            hex_encode(b)
        } else {
            String::from_utf8_lossy(b).replace('\0', "")
        }),
    }
}

/// Error text that can never contain row data (Postgres messages echo values).
fn safe_sql_error(e: &sqlx::Error) -> String {
    match e {
        sqlx::Error::Database(db) => format!(
            "sqlstate {}",
            db.code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into())
        ),
        other => other.to_string(),
    }
}

fn column_for(name: String, data_type: &str, udt_name: &str, not_null: bool) -> CopyColumn {
    // Placeholder index is substituted by `insert_sql`.
    let (kind, cast) = match data_type {
        "text" | "character varying" | "character" | "name" => (Kind::Text, "$#::text".to_string()),
        "boolean" => (Kind::Bool, "$#::text::boolean".to_string()),
        "bytea" => (Kind::Bytea, "decode($#::text, 'hex')".to_string()),
        // SQLite rows may lack a time the hypertable requires: fall back to now().
        "timestamp with time zone" | "timestamp without time zone" if not_null => (
            Kind::Timestamp,
            format!("coalesce($#::text::{data_type}, now())"),
        ),
        "timestamp with time zone" | "timestamp without time zone" => {
            (Kind::Timestamp, format!("$#::text::{data_type}"))
        }
        "ARRAY" | "USER-DEFINED" => (Kind::Other, format!("$#::text::{}", quote_ident(udt_name))),
        other => (Kind::Other, format!("$#::text::{other}")),
    };
    CopyColumn { name, kind, cast }
}

fn insert_sql(schema: &str, table: &str, columns: &[CopyColumn]) -> String {
    let names: Vec<String> = columns.iter().map(|c| quote_ident(&c.name)).collect();
    let values: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| c.cast.replace('#', &(i + 1).to_string()))
        .collect();
    format!(
        "INSERT INTO {}.{} ({}) VALUES ({}) ON CONFLICT DO NOTHING",
        quote_ident(schema),
        quote_ident(table),
        names.join(", "),
        values.join(", ")
    )
}

async fn pg_table_exists(pool: &PgPool, schema: &str, table: &str) -> anyhow::Result<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema::text = $1 AND table_name::text = $2",
    )
    .bind(schema)
    .bind(table)
    .fetch_one(pool)
    .await?;
    Ok(count > 0)
}

async fn pg_row_count(pool: &PgPool, schema: &str, table: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM {}.{}",
        quote_ident(schema),
        quote_ident(table)
    ))
    .fetch_one(pool)
    .await?)
}

/// Entry point of `open-gateway pg copy-sqlite`: connects with `OG_DATABASE_URL`.
pub async fn copy_sqlite(path: &str, only: &[String], dry_run: bool) -> anyhow::Result<()> {
    let db = PgDb::from_env().ok_or_else(|| {
        anyhow::anyhow!(
            "{} must be set to a postgres URL",
            crate::pg::DATABASE_URL_ENV
        )
    })??;
    copy_sqlite_into(&db, path, only, dry_run).await
}

/// Copy the operational and log tables of a SQLite file into Postgres.
///
/// The SQLite file is opened read-only. Rows are inserted in batches of 1000 per
/// transaction with `ON CONFLICT DO NOTHING`, so reruns are idempotent. Row
/// contents are never printed. Errors out when a table's row counts disagree.
pub async fn copy_sqlite_into(
    db: &PgDb,
    path: &str,
    only: &[String],
    dry_run: bool,
) -> anyhow::Result<()> {
    let sqlite =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| anyhow::anyhow!("cannot open SQLite database '{path}' read-only: {e}"))?;

    let mut selected: Vec<&CopySpec> = Vec::new();
    for name in only {
        anyhow::ensure!(
            COPY_TABLES
                .iter()
                .any(|s| s.sqlite == name || s.pg.contains(&name.as_str())),
            "unknown table '{name}'"
        );
    }
    for spec in COPY_TABLES {
        if only.is_empty()
            || only
                .iter()
                .any(|n| spec.sqlite == n || spec.pg.contains(&n.as_str()))
        {
            selected.push(spec);
        }
    }

    if dry_run {
        println!("dry run: nothing is written and migrations are not applied");
    } else {
        db.migrate().await?;
    }

    let mut reports: Vec<CopyReport> = Vec::new();
    for spec in selected {
        let label = format!("{}.{}", spec.schema, spec.sqlite);
        let in_sqlite: i64 = sqlite.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [spec.sqlite],
            |r| r.get(0),
        )?;
        if in_sqlite == 0 {
            eprintln!(
                "warning: table {} does not exist in SQLite, skipped",
                spec.sqlite
            );
            reports.push(CopyReport {
                table: label,
                sqlite_count: None,
                pg_count: None,
                status: "skipped (not in sqlite)".into(),
            });
            continue;
        }
        let mut pg_table = None;
        for candidate in spec.pg {
            if pg_table_exists(&db.pool, spec.schema, candidate).await? {
                pg_table = Some(*candidate);
                break;
            }
        }
        let Some(pg_table) = pg_table else {
            eprintln!(
                "warning: no Postgres table {}.{} found, skipped",
                spec.schema, spec.pg[0]
            );
            reports.push(CopyReport {
                table: label,
                sqlite_count: None,
                pg_count: None,
                status: "skipped (not in postgres)".into(),
            });
            continue;
        };

        let sqlite_count: i64 = sqlite.query_row(
            &format!("SELECT COUNT(*) FROM {}", quote_ident(spec.sqlite)),
            [],
            |r| r.get(0),
        )?;

        // Columns present on both sides, in SQLite order.
        let pg_cols = sqlx::query(
            "SELECT column_name::text AS column_name, data_type::text AS data_type, udt_name::text AS udt_name, (is_nullable = 'NO') AS not_null
             FROM information_schema.columns WHERE table_schema::text = $1 AND table_name::text = $2",
        )
        .bind(spec.schema)
        .bind(pg_table)
        .fetch_all(&db.pool)
        .await?;
        let mut pg_types: std::collections::HashMap<String, (String, String, bool)> =
            std::collections::HashMap::new();
        for row in &pg_cols {
            let name: String = row.try_get("column_name")?;
            let data_type: String = row.try_get("data_type")?;
            let udt: String = row.try_get("udt_name")?;
            let not_null: bool = row.try_get("not_null")?;
            pg_types.insert(name, (data_type, udt, not_null));
        }
        let mut columns: Vec<CopyColumn> = Vec::new();
        {
            let mut info =
                sqlite.prepare(&format!("PRAGMA table_info({})", quote_ident(spec.sqlite)))?;
            let names = info.query_map([], |r| r.get::<_, String>(1))?;
            for name in names {
                let name = name?;
                match pg_types.get(&name) {
                    Some((data_type, udt, not_null)) => {
                        columns.push(column_for(name, data_type, udt, *not_null))
                    }
                    None => eprintln!(
                        "warning: column {}.{} has no Postgres counterpart, not copied",
                        spec.sqlite, name
                    ),
                }
            }
        }
        if columns.is_empty() {
            eprintln!(
                "warning: table {} has no matching columns, skipped",
                spec.sqlite
            );
            reports.push(CopyReport {
                table: label,
                sqlite_count: Some(sqlite_count),
                pg_count: None,
                status: "skipped (no matching columns)".into(),
            });
            continue;
        }

        if dry_run {
            let pg_count = pg_row_count(&db.pool, spec.schema, pg_table).await?;
            reports.push(CopyReport {
                table: label,
                sqlite_count: Some(sqlite_count),
                pg_count: Some(pg_count),
                status: "dry-run".into(),
            });
            continue;
        }

        let select_sql = format!(
            "SELECT {} FROM {}",
            columns
                .iter()
                .map(|c| quote_ident(&c.name))
                .collect::<Vec<_>>()
                .join(", "),
            quote_ident(spec.sqlite)
        );
        let insert = insert_sql(spec.schema, pg_table, &columns);
        let mut stmt = sqlite.prepare(&select_sql)?;
        let mut rows = stmt.query([])?;
        let mut seen: u64 = 0;
        loop {
            let mut batch: Vec<Vec<Option<String>>> = Vec::with_capacity(COPY_BATCH);
            while batch.len() < COPY_BATCH {
                let Some(row) = rows.next()? else { break };
                let mut values = Vec::with_capacity(columns.len());
                for (i, column) in columns.iter().enumerate() {
                    values.push(convert_value(row.get_ref(i)?, column.kind));
                }
                batch.push(values);
            }
            if batch.is_empty() {
                break;
            }
            let mut tx = db.pool.begin().await?;
            for (n, values) in batch.iter().enumerate() {
                let mut query = sqlx::query(&insert);
                for value in values {
                    query = query.bind(value.clone());
                }
                if let Err(e) = query.execute(&mut *tx).await {
                    anyhow::bail!(
                        "copy of {} failed at row {} of the batch starting at row {}: {}",
                        spec.sqlite,
                        n + 1,
                        seen + 1,
                        safe_sql_error(&e)
                    );
                }
            }
            tx.commit().await?;
            seen += batch.len() as u64;
        }
        drop(rows);
        drop(stmt);

        // Identity/serial columns must continue after the copied ids.
        for column in &columns {
            let sequence: Option<String> =
                sqlx::query_scalar("SELECT pg_get_serial_sequence($1, $2)")
                    .bind(format!(
                        "{}.{}",
                        quote_ident(spec.schema),
                        quote_ident(pg_table)
                    ))
                    .bind(&column.name)
                    .fetch_one(&db.pool)
                    .await?;
            if let Some(sequence) = sequence {
                let col = quote_ident(&column.name);
                let table = format!("{}.{}", quote_ident(spec.schema), quote_ident(pg_table));
                sqlx::query(&format!(
                    "SELECT setval($1::text::regclass, COALESCE((SELECT MAX({col}) FROM {table}), 1), (SELECT MAX({col}) FROM {table}) IS NOT NULL)"
                ))
                .bind(sequence)
                .execute(&db.pool)
                .await?;
            }
        }

        let pg_count = pg_row_count(&db.pool, spec.schema, pg_table).await?;
        let status = if seen as i64 != sqlite_count || pg_count < sqlite_count {
            "MISMATCH"
        } else if pg_count > sqlite_count {
            "ok (+extra rows in pg)"
        } else {
            "ok"
        };
        reports.push(CopyReport {
            table: label,
            sqlite_count: Some(sqlite_count),
            pg_count: Some(pg_count),
            status: status.into(),
        });
    }

    let width = reports
        .iter()
        .map(|r| r.table.len())
        .max()
        .unwrap_or(5)
        .max(5);
    println!(
        "{:<width$}  {:>12}  {:>12}  status",
        "table", "sqlite_count", "pg_count"
    );
    let fmt = |n: Option<i64>| n.map_or("-".to_string(), |n| n.to_string());
    for r in &reports {
        println!(
            "{:<width$}  {:>12}  {:>12}  {}",
            r.table,
            fmt(r.sqlite_count),
            fmt(r.pg_count),
            r.status
        );
    }
    let bad = reports.iter().filter(|r| r.status == "MISMATCH").count();
    anyhow::ensure!(bad == 0, "{bad} table(s) have mismatching row counts");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    fn uniq(prefix: &str) -> String {
        format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
    }

    async fn wait_for(mut cond: impl FnMut() -> bool, secs: u64) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if cond() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cond()
    }

    #[tokio::test]
    async fn mcp_oauth_lifecycle() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = PgOpsB::new(&db);
        let client_id = uniq("mcp_dcr_t");
        let now = 1_000_000i64;
        ops.mcp_oauth_register_client(
            &McpOAuthClientRow {
                client_id: client_id.clone(),
                secret_hash: Some(hash_secret("s3cret")),
                client_name: "Test client".into(),
                redirect_uris: vec!["https://example.com/cb".into()],
            },
            now,
        )
        .await
        .unwrap();
        let stored = ops.mcp_oauth_client(&client_id).await.unwrap().unwrap();
        assert_eq!(stored.client_name, "Test client");
        assert_eq!(
            stored.redirect_uris,
            vec!["https://example.com/cb".to_string()]
        );
        assert_eq!(stored.secret_hash, Some(hash_secret("s3cret")));
        assert!(ops.mcp_oauth_client("nope").await.unwrap().is_none());

        // Authorization code: single use.
        let code = uniq("code");
        let grant = McpOAuthCode {
            client_id: client_id.clone(),
            redirect_uri: "https://example.com/cb".into(),
            code_challenge: "challenge".into(),
            scope: "mcp".into(),
            subject: "alice".into(),
        };
        ops.mcp_oauth_save_code(&code, &grant, now + 60)
            .await
            .unwrap();
        let taken = ops.mcp_oauth_take_code(&code, now).await.unwrap().unwrap();
        assert_eq!(taken.subject, "alice");
        assert!(ops.mcp_oauth_take_code(&code, now).await.unwrap().is_none());

        // An expired code is consumed but not returned.
        let stale = uniq("code");
        ops.mcp_oauth_save_code(&stale, &grant, now + 5)
            .await
            .unwrap();
        assert!(ops
            .mcp_oauth_take_code(&stale, now + 10)
            .await
            .unwrap()
            .is_none());

        // Tokens and refresh rotation.
        let (access, refresh) = (uniq("at"), uniq("rt"));
        let token = McpOAuthToken {
            client_id: client_id.clone(),
            subject: "alice".into(),
            scope: "mcp".into(),
            family: uniq("fam"),
        };
        ops.mcp_oauth_save_tokens(&access, now + 60, &refresh, now + 600, &token, now)
            .await
            .unwrap();
        let live = ops
            .mcp_oauth_access_token(&access, now + 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.family, token.family);
        assert!(ops
            .mcp_oauth_access_token(&access, now + 61)
            .await
            .unwrap()
            .is_none());
        assert!(ops
            .mcp_oauth_access_token(&refresh, now + 1)
            .await
            .unwrap()
            .is_none());

        match ops
            .mcp_oauth_use_refresh_token(&refresh, &client_id, now + 2)
            .await
            .unwrap()
        {
            RefreshLookup::Live(t) => assert_eq!(t.subject, "alice"),
            other => panic!("expected a live refresh token, got {other:?}"),
        }
        // The access token of the superseded grant is dead.
        assert!(ops
            .mcp_oauth_access_token(&access, now + 3)
            .await
            .unwrap()
            .is_none());
        // Presenting the rotated token again is reuse.
        assert!(matches!(
            ops.mcp_oauth_use_refresh_token(&refresh, &client_id, now + 4)
                .await
                .unwrap(),
            RefreshLookup::Reused
        ));
        assert!(matches!(
            ops.mcp_oauth_use_refresh_token("unknown", &client_id, now + 4)
                .await
                .unwrap(),
            RefreshLookup::Invalid
        ));

        // Revocation by the owning client only.
        let (access2, refresh2) = (uniq("at"), uniq("rt"));
        let token2 = McpOAuthToken {
            family: uniq("fam"),
            ..token.clone()
        };
        ops.mcp_oauth_save_tokens(&access2, now + 60, &refresh2, now + 600, &token2, now)
            .await
            .unwrap();
        ops.mcp_oauth_revoke(&access2, "someone-else")
            .await
            .unwrap();
        assert!(ops
            .mcp_oauth_access_token(&access2, now + 1)
            .await
            .unwrap()
            .is_some());
        ops.mcp_oauth_revoke(&access2, &client_id).await.unwrap();
        assert!(ops
            .mcp_oauth_access_token(&access2, now + 1)
            .await
            .unwrap()
            .is_none());

        // Expiry cleanup removes our expired rows (other tests may add more).
        let expired = uniq("code");
        ops.mcp_oauth_save_code(&expired, &grant, now + 5)
            .await
            .unwrap();
        ops.cleanup_expired_mcp_oauth(now + 100).await.unwrap();
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ops.mcp_oauth_codes WHERE code_hash = $1")
                .bind(hash_secret(&expired))
                .fetch_one(ops.pool())
                .await
                .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn host_secret_roundtrip() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let ops = PgOpsB::new(&db);
        let name = uniq("host");
        assert!(ops.host_secret_blob(&name).await.unwrap().is_none());
        let blob: Vec<u8> = (0u8..=255).collect();
        ops.put_host_secret_blob(&name, &blob).await.unwrap();
        assert_eq!(ops.host_secret_blob(&name).await.unwrap().unwrap(), blob);
        ops.put_host_secret_blob(&name, &[1, 2, 3]).await.unwrap();
        assert_eq!(
            ops.host_secret_blob(&name).await.unwrap().unwrap(),
            vec![1, 2, 3]
        );

        // A failed config write keeps the credential; a good one removes it.
        let changed = vec![name.clone()];
        let failed = ops
            .save_host_changes(&changed, || Err(std::io::Error::other("write failed")))
            .await;
        assert!(failed.is_err());
        assert!(ops.host_secret_blob(&name).await.unwrap().is_some());
        ops.save_host_changes(&changed, || Ok(())).await.unwrap();
        assert!(ops.host_secret_blob(&name).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn leader_lock_has_one_leader_and_fails_over() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let key = uuid::Uuid::new_v4().as_u128() as i64;
        let retry = Duration::from_millis(100);
        let first = LeaderLock::start_with(db.pool.clone(), key, retry);
        assert!(
            wait_for(|| first.is_leader(), 10).await,
            "first never became leader"
        );
        let second = LeaderLock::start_with(db.pool.clone(), key, retry);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(first.is_leader());
        assert!(!second.is_leader());
        drop(first);
        assert!(
            wait_for(|| second.is_leader(), 15).await,
            "second did not take over"
        );
    }

    #[tokio::test]
    async fn copy_sqlite_moves_rows_and_is_idempotent() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("open-gateway.db");
        let path = path.to_str().unwrap().to_string();
        let client_id = uniq("mcp_dcr_copy");
        let host = uniq("copyhost");
        {
            let storage = Storage::open(&path).unwrap();
            storage
                .mcp_oauth_register_client(
                    &McpOAuthClientRow {
                        client_id: client_id.clone(),
                        secret_hash: None,
                        client_name: "Copied".into(),
                        redirect_uris: vec!["https://example.com/cb".into()],
                    },
                    42,
                )
                .unwrap();
            storage
                .insert_alert_event(&NewAlertEvent {
                    at: chrono::Utc::now().to_rfc3339(),
                    kind: "test".into(),
                    subject: "copy".into(),
                    status: "firing".into(),
                    message: "hello".into(),
                    channels: vec!["email".into()],
                    delivery_result: "ok".into(),
                })
                .unwrap();
            // Raw insert so the test needs no cipher key.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute(
                "INSERT INTO host_secrets(name, ciphertext) VALUES (?1, x'00ff10')",
                [&host],
            )
            .unwrap();
        }
        let only = vec![
            "mcp_oauth_clients".to_string(),
            "host_secrets".to_string(),
            "alert_events".to_string(),
        ];
        copy_sqlite_into(&db, &path, &only, true).await.unwrap();
        let ops = PgOpsB::new(&db);
        assert!(ops.mcp_oauth_client(&client_id).await.unwrap().is_none());

        copy_sqlite_into(&db, &path, &only, false).await.unwrap();
        let copied = ops.mcp_oauth_client(&client_id).await.unwrap().unwrap();
        assert_eq!(copied.client_name, "Copied");
        assert_eq!(
            copied.redirect_uris,
            vec!["https://example.com/cb".to_string()]
        );
        assert_eq!(
            ops.host_secret_blob(&host).await.unwrap().unwrap(),
            vec![0x00, 0xff, 0x10]
        );
        // Second run: nothing changes and it still succeeds.
        copy_sqlite_into(&db, &path, &only, false).await.unwrap();
        let clients: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ops.mcp_oauth_clients WHERE client_id = $1")
                .bind(&client_id)
                .fetch_one(ops.pool())
                .await
                .unwrap();
        assert_eq!(clients, 1);
        assert!(
            copy_sqlite_into(&db, &path, &["no_such_table".to_string()], true)
                .await
                .is_err()
        );
    }
}
