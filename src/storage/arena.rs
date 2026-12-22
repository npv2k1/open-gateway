use super::Storage;
use crate::arena::{ArenaItem, ArenaRun, ArenaSummary, TargetRef};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS arena_runs (
            id TEXT PRIMARY KEY,
            created_at TEXT NOT NULL,
            status TEXT NOT NULL,
            baseline TEXT NOT NULL,
            candidate TEXT NOT NULL,
            judge TEXT NOT NULL,
            source TEXT NOT NULL,
            n INTEGER NOT NULL,
            concurrency INTEGER NOT NULL,
            summary_json TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_arena_runs_created ON arena_runs(created_at DESC);
         CREATE TABLE IF NOT EXISTS arena_items (
            run_id TEXT NOT NULL REFERENCES arena_runs(id) ON DELETE CASCADE,
            idx INTEGER NOT NULL,
            prompt_preview TEXT NOT NULL,
            baseline_answer TEXT,
            candidate_answer TEXT,
            winner TEXT,
            reason TEXT,
            baseline_latency_ms REAL,
            candidate_latency_ms REAL,
            judge_latency_ms REAL,
            baseline_cost_usd REAL,
            candidate_cost_usd REAL,
            judge_cost_usd REAL,
            baseline_error TEXT,
            candidate_error TEXT,
            judge_error TEXT,
            PRIMARY KEY (run_id, idx)
         );",
    )
}

#[derive(Serialize)]
pub(crate) struct ArenaDetail {
    #[serde(flatten)]
    pub run: ArenaRun,
    pub items: Vec<ArenaItem>,
}

#[derive(PartialEq, Eq)]
pub(crate) enum RunChange {
    Changed,
    Missing,
    Conflict,
}

const RUN_FIELDS: &str =
    "id, created_at, status, baseline, candidate, judge, source, n, concurrency, summary_json";

fn read_json<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&row.get::<_, String>(index)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn read_run(row: &Row<'_>) -> rusqlite::Result<ArenaRun> {
    Ok(ArenaRun {
        id: row.get(0)?,
        created_at: row.get(1)?,
        status: row.get(2)?,
        baseline: read_json::<TargetRef>(row, 3)?,
        candidate: read_json::<TargetRef>(row, 4)?,
        judge: read_json::<TargetRef>(row, 5)?,
        source: read_json::<Value>(row, 6)?,
        n: row.get(7)?,
        concurrency: row.get(8)?,
        summary: read_json(row, 9)?,
    })
}

impl Storage {
    pub(crate) fn create_arena_run(&self, run: &ArenaRun) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.create_arena_run(run));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        conn.execute(
            "INSERT INTO arena_runs (id, created_at, status, baseline, candidate, judge, source, n, concurrency, summary_json)
             VALUES (?1, ?2, 'running', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![run.id, run.created_at, serde_json::to_string(&run.baseline)?, serde_json::to_string(&run.candidate)?,
                serde_json::to_string(&run.judge)?, serde_json::to_string(&run.source)?,
                run.n, run.concurrency, serde_json::to_string(&run.summary)?],
        )?;
        Ok(())
    }

    pub(crate) fn list_arena_runs(&self, limit: u32, offset: u32) -> anyhow::Result<Vec<ArenaRun>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.list_arena_runs(limit, offset));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let mut stmt = conn.prepare(&format!("SELECT {RUN_FIELDS} FROM arena_runs ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2"))?;
        let rows = stmt.query_map(params![limit.clamp(1, 200), offset], read_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn arena_detail(&self, id: &str) -> anyhow::Result<Option<ArenaDetail>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.arena_detail(id));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let Some(run) = conn
            .query_row(
                &format!("SELECT {RUN_FIELDS} FROM arena_runs WHERE id = ?1"),
                [id],
                read_run,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut stmt = conn.prepare(
            "SELECT idx, prompt_preview, baseline_answer, candidate_answer, winner, reason,
             baseline_latency_ms, candidate_latency_ms, judge_latency_ms,
             baseline_cost_usd, candidate_cost_usd, judge_cost_usd,
             baseline_error, candidate_error, judge_error
             FROM arena_items WHERE run_id = ?1 ORDER BY idx",
        )?;
        let items = stmt
            .query_map([id], |row| {
                Ok(ArenaItem {
                    idx: row.get(0)?,
                    prompt_preview: row.get(1)?,
                    baseline_answer: row.get(2)?,
                    candidate_answer: row.get(3)?,
                    winner: row
                        .get::<_, Option<String>>(4)?
                        .as_deref()
                        .and_then(crate::arena::Winner::parse),
                    reason: row.get(5)?,
                    baseline_latency_ms: row.get(6)?,
                    candidate_latency_ms: row.get(7)?,
                    judge_latency_ms: row.get(8)?,
                    baseline_cost_usd: row.get(9)?,
                    candidate_cost_usd: row.get(10)?,
                    judge_cost_usd: row.get(11)?,
                    baseline_error: row.get(12)?,
                    candidate_error: row.get(13)?,
                    judge_error: row.get(14)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(ArenaDetail { run, items }))
    }

    pub(crate) fn arena_is_running(&self, id: &str) -> anyhow::Result<bool> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.arena_is_running(id));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn
            .query_row(
                "SELECT status = 'running' FROM arena_runs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub(crate) fn append_arena_item(
        &self,
        id: &str,
        item: &ArenaItem,
        summary: &ArenaSummary,
    ) -> anyhow::Result<bool> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.append_arena_item(id, item, summary));
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE arena_runs SET summary_json = ?2 WHERE id = ?1 AND status = 'running'",
            params![id, serde_json::to_string(summary)?],
        )?;
        if updated == 0 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO arena_items (run_id, idx, prompt_preview, baseline_answer, candidate_answer,
               winner, reason, baseline_latency_ms, candidate_latency_ms, judge_latency_ms,
               baseline_cost_usd, candidate_cost_usd, judge_cost_usd, baseline_error, candidate_error, judge_error)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![id, item.idx, item.prompt_preview, item.baseline_answer, item.candidate_answer,
                item.winner.map(crate::arena::Winner::as_str), item.reason, item.baseline_latency_ms,
                item.candidate_latency_ms, item.judge_latency_ms, item.baseline_cost_usd,
                item.candidate_cost_usd, item.judge_cost_usd, item.baseline_error, item.candidate_error,
                item.judge_error],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn finish_arena(
        &self,
        id: &str,
        completed: bool,
        summary: &ArenaSummary,
    ) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.finish_arena(id, completed, summary));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        conn.execute(
            "UPDATE arena_runs SET status = ?2, summary_json = ?3 WHERE id = ?1 AND status = 'running'",
            params![id, if completed { "completed" } else { "failed" }, serde_json::to_string(summary)?],
        )?;
        Ok(())
    }

    pub(crate) fn change_arena_run(&self, id: &str, cancel: bool) -> anyhow::Result<RunChange> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.change_arena_run(id, cancel));
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        let tx = conn.transaction()?;
        let status: Option<String> = tx
            .query_row("SELECT status FROM arena_runs WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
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
            tx.execute(
                "UPDATE arena_runs SET status = 'cancelled' WHERE id = ?1",
                [id],
            )?;
        } else {
            tx.execute("DELETE FROM arena_runs WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(RunChange::Changed)
    }

    pub(crate) fn arena_call_cost(&self, prefix: &str) -> anyhow::Result<Option<f64>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.query_row(
            "SELECT SUM(l.cost_usd) FROM llm_usage_logs l WHERE l.request_id GLOB ?1
             AND l.id = (SELECT MAX(d.id) FROM llm_usage_logs d WHERE d.request_id = l.request_id)",
            [format!("{prefix}*")],
            |row| row.get(0),
        )?)
    }
}
