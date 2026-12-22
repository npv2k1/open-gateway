//! SQLite persistence for Gemini Antigravity Agent interactions & key affinity.

use super::Storage;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_interactions (
            id TEXT PRIMARY KEY,
            gateway TEXT NOT NULL,
            combo TEXT NOT NULL,
            provider TEXT NOT NULL,
            model TEXT NOT NULL,
            key_id TEXT NOT NULL,
            key_index INTEGER,
            key_pool TEXT,
            status TEXT NOT NULL,
            environment_id TEXT,
            previous_interaction_id TEXT,
            caller TEXT,
            caller_key_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            duration_ms REAL NOT NULL DEFAULT 0.0,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            total_tokens INTEGER NOT NULL DEFAULT 0,
            cost_usd REAL NOT NULL DEFAULT 0.0,
            usage_logged INTEGER NOT NULL DEFAULT 0,
            output_text TEXT,
            error_message TEXT,
            usage_json TEXT,
            last_response_json TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_agent_interactions_created
            ON agent_interactions(created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_interactions_status
            ON agent_interactions(status, gateway);",
    )?;
    let mut stmt = conn.prepare("PRAGMA table_info(agent_interactions)")?;
    let has_caller_key_id = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|col| col == "caller_key_id");
    if !has_caller_key_id {
        conn.execute(
            "ALTER TABLE agent_interactions ADD COLUMN caller_key_id TEXT",
            [],
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInteractionRecord {
    pub id: String,
    pub gateway: String,
    pub combo: String,
    pub provider: String,
    pub model: String,
    pub key_id: String,
    pub key_index: Option<usize>,
    pub key_pool: Option<String>,
    pub status: String,
    pub environment_id: Option<String>,
    pub previous_interaction_id: Option<String>,
    pub caller: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_key_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub duration_ms: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub usage_logged: bool,
    pub output_text: Option<String>,
    pub error_message: Option<String>,
    pub usage_json: Option<Value>,
    pub last_response_json: Option<Value>,
}

const COLS: &str = "id, gateway, combo, provider, model, key_id, key_index, key_pool, status, \
    environment_id, previous_interaction_id, caller, caller_key_id, created_at, updated_at, \
    duration_ms, input_tokens, output_tokens, total_tokens, cost_usd, usage_logged, output_text, \
    error_message, usage_json, last_response_json";

fn parse_opt_json(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<AgentInteractionRecord> {
    let key_index_raw: Option<i64> = row.get(6)?;
    let usage_logged_raw: i64 = row.get(20)?;
    Ok(AgentInteractionRecord {
        id: row.get(0)?,
        gateway: row.get(1)?,
        combo: row.get(2)?,
        provider: row.get(3)?,
        model: row.get(4)?,
        key_id: row.get(5)?,
        key_index: key_index_raw.and_then(|v| usize::try_from(v).ok()),
        key_pool: row.get(7)?,
        status: row.get(8)?,
        environment_id: row.get(9)?,
        previous_interaction_id: row.get(10)?,
        caller: row.get(11)?,
        caller_key_id: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        duration_ms: row.get(15)?,
        input_tokens: row.get::<_, i64>(16)?.max(0) as u64,
        output_tokens: row.get::<_, i64>(17)?.max(0) as u64,
        total_tokens: row.get::<_, i64>(18)?.max(0) as u64,
        cost_usd: row.get(19)?,
        usage_logged: usage_logged_raw != 0,
        output_text: row.get(21)?,
        error_message: row.get(22)?,
        usage_json: parse_opt_json(row.get(23)?),
        last_response_json: parse_opt_json(row.get(24)?),
    })
}

impl Storage {
    pub fn upsert_agent_interaction(&self, rec: &AgentInteractionRecord) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.upsert_agent_interaction(rec));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage mutex poisoned"))?;
        let usage_str = rec
            .usage_json
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        let resp_str = rec
            .last_response_json
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        conn.execute(
            "INSERT INTO agent_interactions (
                id, gateway, combo, provider, model, key_id, key_index, key_pool, status,
                environment_id, previous_interaction_id, caller, caller_key_id, created_at, updated_at,
                duration_ms, input_tokens, output_tokens, total_tokens, cost_usd, usage_logged,
                output_text, error_message, usage_json, last_response_json
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20, ?21,
                ?22, ?23, ?24, ?25
             )
             ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                environment_id = COALESCE(excluded.environment_id, agent_interactions.environment_id),
                updated_at = excluded.updated_at,
                duration_ms = MAX(agent_interactions.duration_ms, excluded.duration_ms),
                input_tokens = CASE WHEN excluded.input_tokens > 0 THEN excluded.input_tokens ELSE agent_interactions.input_tokens END,
                output_tokens = CASE WHEN excluded.output_tokens > 0 THEN excluded.output_tokens ELSE agent_interactions.output_tokens END,
                total_tokens = CASE WHEN excluded.total_tokens > 0 THEN excluded.total_tokens ELSE agent_interactions.total_tokens END,
                cost_usd = CASE WHEN excluded.cost_usd > 0.0 THEN excluded.cost_usd ELSE agent_interactions.cost_usd END,
                output_text = COALESCE(excluded.output_text, agent_interactions.output_text),
                error_message = COALESCE(excluded.error_message, agent_interactions.error_message),
                usage_json = COALESCE(excluded.usage_json, agent_interactions.usage_json),
                last_response_json = COALESCE(excluded.last_response_json, agent_interactions.last_response_json)",
            params![
                rec.id,
                rec.gateway,
                rec.combo,
                rec.provider,
                rec.model,
                rec.key_id,
                rec.key_index.and_then(|v| i64::try_from(v).ok()),
                rec.key_pool,
                rec.status,
                rec.environment_id,
                rec.previous_interaction_id,
                rec.caller,
                rec.caller_key_id,
                rec.created_at,
                rec.updated_at,
                rec.duration_ms,
                rec.input_tokens as i64,
                rec.output_tokens as i64,
                rec.total_tokens as i64,
                rec.cost_usd,
                if rec.usage_logged { 1i64 } else { 0i64 },
                rec.output_text,
                rec.error_message,
                usage_str,
                resp_str,
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_agent_interaction(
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
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.update_agent_interaction(
                id,
                status,
                environment_id,
                updated_at,
                duration_ms,
                input_tokens,
                output_tokens,
                total_tokens,
                cost_usd,
                output_text,
                error_message,
                usage_json,
                last_response_json,
            ));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage mutex poisoned"))?;
        let usage_str = usage_json.and_then(|v| serde_json::to_string(v).ok());
        let resp_str = last_response_json.and_then(|v| serde_json::to_string(v).ok());
        conn.execute(
            "UPDATE agent_interactions SET
                status = ?2,
                environment_id = COALESCE(?3, environment_id),
                updated_at = ?4,
                duration_ms = MAX(duration_ms, ?5),
                input_tokens = CASE WHEN ?6 > 0 THEN ?6 ELSE input_tokens END,
                output_tokens = CASE WHEN ?7 > 0 THEN ?7 ELSE output_tokens END,
                total_tokens = CASE WHEN ?8 > 0 THEN ?8 ELSE total_tokens END,
                cost_usd = CASE WHEN ?9 > 0.0 THEN ?9 ELSE cost_usd END,
                output_text = COALESCE(?10, output_text),
                error_message = COALESCE(?11, error_message),
                usage_json = COALESCE(?12, usage_json),
                last_response_json = COALESCE(?13, last_response_json)
             WHERE id = ?1",
            params![
                id,
                status,
                environment_id,
                updated_at,
                duration_ms,
                input_tokens as i64,
                output_tokens as i64,
                total_tokens as i64,
                cost_usd,
                output_text,
                error_message,
                usage_str,
                resp_str,
            ],
        )?;
        Ok(())
    }

    /// Atomically claim usage-log settlement for a terminal interaction so spend is logged once.
    pub fn mark_agent_interaction_usage_logged(&self, id: &str) -> anyhow::Result<bool> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mark_agent_interaction_usage_logged(id));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage mutex poisoned"))?;
        let changed = conn.execute(
            "UPDATE agent_interactions SET usage_logged = 1 WHERE id = ?1 AND usage_logged = 0",
            params![id],
        )?;
        Ok(changed == 1)
    }

    pub fn get_agent_interaction(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<AgentInteractionRecord>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.get_agent_interaction(id));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage mutex poisoned"))?;
        let sql = format!("SELECT {COLS} FROM agent_interactions WHERE id = ?1");
        let rec = conn.query_row(&sql, params![id], read_row).optional()?;
        Ok(rec)
    }

    pub fn list_agent_interactions(
        &self,
        limit: usize,
        status: Option<&str>,
        gateway: Option<&str>,
    ) -> anyhow::Result<Vec<AgentInteractionRecord>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.list_agent_interactions(limit, status, gateway));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage mutex poisoned"))?;
        let lim = limit.clamp(1, 500) as i64;
        let sql = format!(
            "SELECT {COLS} FROM agent_interactions
             WHERE (?1 IS NULL OR status = ?1)
               AND (?2 IS NULL OR gateway = ?2)
             ORDER BY created_at DESC
             LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![status, gateway, lim], read_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
