use super::Storage;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

const DAY_MS: i64 = 86_400_000;

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS response_cache_entries (
            key TEXT PRIMARY KEY,
            gateway TEXT NOT NULL,
            combo TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            hits INTEGER NOT NULL DEFAULT 0,
            last_hit_at INTEGER,
            response_json TEXT NOT NULL,
            prompt_tokens INTEGER NOT NULL,
            completion_tokens INTEGER NOT NULL,
            total_tokens INTEGER NOT NULL,
            cost_usd REAL NOT NULL,
            embedding BLOB,
            context_hash TEXT,
            prompt_preview TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS response_cache_scope ON response_cache_entries(gateway, combo, context_hash, expires_at);
        CREATE INDEX IF NOT EXISTS response_cache_expiry ON response_cache_entries(expires_at);
        CREATE TABLE IF NOT EXISTS response_cache_totals (
            gateway TEXT NOT NULL,
            combo TEXT NOT NULL,
            hits INTEGER NOT NULL,
            misses INTEGER NOT NULL,
            tokens_saved INTEGER NOT NULL,
            saved_cost_usd REAL NOT NULL,
            PRIMARY KEY (gateway, combo)
        );
        CREATE TABLE IF NOT EXISTS response_cache_recent (
            gateway TEXT NOT NULL,
            combo TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            hit INTEGER NOT NULL,
            tokens_saved INTEGER NOT NULL,
            saved_cost_usd REAL NOT NULL
        );
        CREATE INDEX IF NOT EXISTS response_cache_recent_time ON response_cache_recent(timestamp);",
    )
}

pub(crate) struct CacheWrite<'a> {
    pub key: &'a str,
    pub gateway: &'a str,
    pub combo: &'a str,
    pub ttl_secs: u64,
    pub max_entries: u32,
    pub response_json: &'a str,
    pub tokens: [u64; 3],
    pub cost_usd: f64,
    pub embedding: Option<&'a [u8]>,
    pub context_hash: Option<&'a str>,
    pub prompt_preview: &'a str,
}

pub(crate) struct CachedCompletion {
    pub response_json: String,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Default, Serialize)]
pub struct CacheCounters {
    pub hits: u64,
    pub misses: u64,
    pub tokens_saved: u64,
    pub saved_cost_usd: f64,
    pub hit_rate: f64,
}

impl CacheCounters {
    fn read(row: &rusqlite::Row<'_>, start: usize) -> rusqlite::Result<Self> {
        let hits = count(row, start)?;
        let misses = count(row, start + 1)?;
        let requests = hits + misses;
        Ok(Self {
            hits,
            misses,
            tokens_saved: count(row, start + 2)?,
            saved_cost_usd: row.get(start + 3)?,
            hit_rate: if requests == 0 {
                0.0
            } else {
                hits as f64 / requests as f64
            },
        })
    }
}

#[derive(Serialize)]
pub struct CacheStats {
    pub gateway: String,
    pub combo: String,
    pub entries: u64,
    #[serde(flatten)]
    pub totals: CacheCounters,
    pub last_24h: CacheCounters,
}

#[derive(Serialize)]
pub struct CacheEntry {
    pub key: String,
    pub gateway: String,
    pub combo: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub hits: u64,
    pub last_hit_at: Option<i64>,
    pub prompt_preview: String,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

fn count(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(index)?.max(0) as u64)
}

fn sql_count(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn record_event(
    tx: &rusqlite::Transaction<'_>,
    gateway: &str,
    combo: &str,
    now: i64,
    hit: bool,
    tokens: u64,
    cost: f64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO response_cache_totals VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(gateway, combo) DO UPDATE SET
             hits = hits + excluded.hits, misses = misses + excluded.misses,
             tokens_saved = tokens_saved + excluded.tokens_saved,
             saved_cost_usd = saved_cost_usd + excluded.saved_cost_usd",
        params![gateway, combo, hit, !hit, sql_count(tokens), cost],
    )?;
    tx.execute(
        "DELETE FROM response_cache_recent WHERE timestamp <= ?1",
        [now - DAY_MS],
    )?;
    tx.execute(
        "INSERT INTO response_cache_recent VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![gateway, combo, now, hit, sql_count(tokens), cost],
    )?;
    Ok(())
}

impl Storage {
    pub(crate) fn response_cache_hit(
        &self,
        key: &str,
        gateway: &str,
        combo: &str,
        context_hash: Option<&str>,
    ) -> anyhow::Result<Option<CachedCompletion>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let tx = conn.transaction()?;
        let now = now_ms();
        let entry = tx
            .query_row(
                "UPDATE response_cache_entries SET hits = hits + 1, last_hit_at = ?4
             WHERE key = ?1 AND gateway = ?2 AND combo = ?3 AND expires_at > ?4
               AND (?5 IS NULL OR context_hash = ?5)
             RETURNING response_json, total_tokens, cost_usd",
                params![key, gateway, combo, now, context_hash],
                |row| {
                    Ok(CachedCompletion {
                        response_json: row.get(0)?,
                        total_tokens: count(row, 1)?,
                        cost_usd: row.get(2)?,
                    })
                },
            )
            .optional()?;
        if let Some(entry) = &entry {
            record_event(
                &tx,
                gateway,
                combo,
                now,
                true,
                entry.total_tokens,
                entry.cost_usd,
            )?;
        }
        tx.commit()?;
        Ok(entry)
    }

    pub(crate) fn response_cache_miss(&self, gateway: &str, combo: &str) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let tx = conn.transaction()?;
        record_event(&tx, gateway, combo, now_ms(), false, 0, 0.0)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn response_cache_vectors(
        &self,
        gateway: &str,
        combo: &str,
        context_hash: &str,
        max_entries: u32,
    ) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let mut stmt = conn.prepare_cached(
            "SELECT key, embedding FROM response_cache_entries
             WHERE gateway = ?1 AND combo = ?2 AND context_hash = ?3 AND expires_at > ?4
               AND embedding IS NOT NULL
             ORDER BY MAX(created_at, COALESCE(last_hit_at, created_at)) DESC, key LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![gateway, combo, context_hash, now_ms(), max_entries],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn store_response_cache(&self, entry: CacheWrite<'_>) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let tx = conn.transaction()?;
        let now = now_ms();
        tx.execute(
            "DELETE FROM response_cache_entries WHERE expires_at <= ?1",
            [now],
        )?;
        tx.execute(
            "INSERT INTO response_cache_entries (key, gateway, combo, created_at, expires_at,
                response_json, prompt_tokens, completion_tokens, total_tokens, cost_usd,
                embedding, context_hash, prompt_preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(key) DO UPDATE SET
                created_at = excluded.created_at, expires_at = excluded.expires_at,
                response_json = excluded.response_json, prompt_tokens = excluded.prompt_tokens,
                completion_tokens = excluded.completion_tokens, total_tokens = excluded.total_tokens,
                cost_usd = excluded.cost_usd, embedding = excluded.embedding,
                context_hash = excluded.context_hash, prompt_preview = excluded.prompt_preview",
            params![entry.key, entry.gateway, entry.combo, now,
                now.saturating_add((entry.ttl_secs as i64).saturating_mul(1000)), entry.response_json,
                sql_count(entry.tokens[0]), sql_count(entry.tokens[1]), sql_count(entry.tokens[2]), entry.cost_usd,
                entry.embedding, entry.context_hash, entry.prompt_preview],
        )?;
        tx.execute(
            "DELETE FROM response_cache_entries WHERE key IN (
                SELECT key FROM response_cache_entries WHERE gateway = ?1 AND combo = ?2
                ORDER BY MAX(created_at, COALESCE(last_hit_at, created_at)) DESC, rowid DESC
                LIMIT -1 OFFSET ?3
            )",
            params![entry.gateway, entry.combo, entry.max_entries],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn response_cache_stats(&self) -> anyhow::Result<Vec<CacheStats>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let now = now_ms();
        let mut stmt = conn.prepare(
            "WITH recent AS (
                SELECT gateway, combo, SUM(hit) AS hits, SUM(1 - hit) AS misses,
                       SUM(tokens_saved) AS tokens_saved, SUM(saved_cost_usd) AS saved_cost_usd
                FROM response_cache_recent WHERE timestamp > ?1 GROUP BY gateway, combo
            ), entries AS (
                SELECT gateway, combo, COUNT(*) AS count FROM response_cache_entries
                WHERE expires_at > ?2 GROUP BY gateway, combo
            )
            SELECT t.gateway, t.combo, COALESCE(e.count, 0),
                   t.hits, t.misses, t.tokens_saved, t.saved_cost_usd,
                   COALESCE(r.hits, 0), COALESCE(r.misses, 0),
                   COALESCE(r.tokens_saved, 0), COALESCE(r.saved_cost_usd, 0)
            FROM response_cache_totals t
            LEFT JOIN recent r USING (gateway, combo) LEFT JOIN entries e USING (gateway, combo)
            ORDER BY t.gateway, t.combo",
        )?;
        let rows = stmt.query_map([now - DAY_MS, now], |row| {
            Ok(CacheStats {
                gateway: row.get(0)?,
                combo: row.get(1)?,
                entries: count(row, 2)?,
                totals: CacheCounters::read(row, 3)?,
                last_24h: CacheCounters::read(row, 7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn response_cache_entries(
        &self,
        gateway: Option<&str>,
        combo: Option<&str>,
        query: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<Vec<CacheEntry>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let mut stmt = conn.prepare(
            "SELECT key, gateway, combo, created_at, expires_at, hits, last_hit_at,
                    prompt_preview, total_tokens, cost_usd
             FROM response_cache_entries
             WHERE expires_at > ?1 AND (?2 IS NULL OR gateway = ?2) AND (?3 IS NULL OR combo = ?3)
               AND (?4 IS NULL OR instr(lower(prompt_preview), lower(?4)) > 0)
             ORDER BY created_at DESC, rowid DESC LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![now_ms(), gateway, combo, query, limit.clamp(1, 500)],
            |r| {
                Ok(CacheEntry {
                    key: r.get(0)?,
                    gateway: r.get(1)?,
                    combo: r.get(2)?,
                    created_at: r.get(3)?,
                    expires_at: r.get(4)?,
                    hits: count(r, 5)?,
                    last_hit_at: r.get(6)?,
                    prompt_preview: r.get(7)?,
                    total_tokens: count(r, 8)?,
                    cost_usd: r.get(9)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_response_cache_entry(&self, key: &str) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.execute("DELETE FROM response_cache_entries WHERE key = ?1", [key])?)
    }

    pub fn purge_response_cache(
        &self,
        gateway: Option<&str>,
        combo: Option<&str>,
    ) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.execute(
            "DELETE FROM response_cache_entries WHERE (?1 IS NULL OR gateway = ?1) AND (?2 IS NULL OR combo = ?2)",
            params![gateway, combo],
        )?)
    }
}
