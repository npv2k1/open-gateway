//! SQLite persistence for the MCP gateway tool call log.

use super::Storage;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mcp_tool_calls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            call_id TEXT NOT NULL,
            parent_id TEXT,
            timestamp TEXT NOT NULL,
            tool TEXT NOT NULL,
            server TEXT NOT NULL DEFAULT '',
            original_tool TEXT NOT NULL DEFAULT '',
            combo TEXT,
            source TEXT NOT NULL,
            key_label TEXT,
            ok INTEGER NOT NULL,
            latency_ms REAL NOT NULL,
            error TEXT,
            arguments TEXT,
            result_preview TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_mcp_tool_calls_ts ON mcp_tool_calls(timestamp DESC);
        CREATE INDEX IF NOT EXISTS idx_mcp_tool_calls_tool ON mcp_tool_calls(tool);",
    )
}

/// One MCP tool call, as written to and read from the log
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolCallLog {
    #[serde(default)]
    pub id: i64,
    pub call_id: String,
    /// Workflow call id when this call is a workflow step
    pub parent_id: Option<String>,
    pub timestamp: String,
    /// Tool name as the client sent it (namespaced, workflow or runner tool)
    pub tool: String,
    /// Upstream server ("" for workflow calls)
    pub server: String,
    pub original_tool: String,
    pub combo: Option<String>,
    /// `rpc`, `dashboard`, `workflow`
    pub source: String,
    pub key_label: Option<String>,
    pub ok: bool,
    pub latency_ms: f64,
    pub error: Option<String>,
    /// Arguments JSON, truncated
    pub arguments: Option<String>,
    /// Result JSON, truncated
    pub result_preview: Option<String>,
}

/// Filters for listing tool call logs
#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpToolLogQuery {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub combo: Option<String>,
    /// `ok` or `error`
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Return rows with id below this (paging)
    #[serde(default)]
    pub before_id: Option<i64>,
}

/// Per-tool totals over the log
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolStat {
    pub tool: String,
    pub server: String,
    pub calls: u64,
    pub errors: u64,
    pub avg_latency_ms: f64,
    pub last_at: String,
}

const LOG_COLUMNS: &str = "id, call_id, parent_id, timestamp, tool, server, original_tool, combo, source, key_label, ok, latency_ms, error, arguments, result_preview";

fn row_to_log(row: &rusqlite::Row<'_>) -> rusqlite::Result<McpToolCallLog> {
    Ok(McpToolCallLog {
        id: row.get(0)?,
        call_id: row.get(1)?,
        parent_id: row.get(2)?,
        timestamp: row.get(3)?,
        tool: row.get(4)?,
        server: row.get(5)?,
        original_tool: row.get(6)?,
        combo: row.get(7)?,
        source: row.get(8)?,
        key_label: row.get(9)?,
        ok: row.get::<_, i64>(10)? != 0,
        latency_ms: row.get(11)?,
        error: row.get(12)?,
        arguments: row.get(13)?,
        result_preview: row.get(14)?,
    })
}

impl Storage {
    /// Append one tool call and drop rows beyond `retention`
    pub fn insert_mcp_tool_call(&self, log: &McpToolCallLog, retention: u32) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        conn.execute(
            "INSERT INTO mcp_tool_calls (call_id, parent_id, timestamp, tool, server, original_tool, combo, source, key_label, ok, latency_ms, error, arguments, result_preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                log.call_id,
                log.parent_id,
                log.timestamp,
                log.tool,
                log.server,
                log.original_tool,
                log.combo,
                log.source,
                log.key_label,
                i64::from(log.ok),
                log.latency_ms,
                log.error,
                log.arguments,
                log.result_preview,
            ],
        )?;
        if let Some(logs) = crate::pg::logs::global() {
            logs.log_mcp_call(log);
        }
        let id = conn.last_insert_rowid();
        let keep = i64::from(retention.max(100));
        if id > keep {
            conn.execute(
                "DELETE FROM mcp_tool_calls WHERE id <= ?1",
                params![id - keep],
            )?;
        }
        Ok(())
    }

    /// Newest-first tool call rows matching `q`
    pub fn list_mcp_tool_calls(&self, q: &McpToolLogQuery) -> anyhow::Result<Vec<McpToolCallLog>> {
        let limit = i64::from(q.limit.unwrap_or(200).clamp(1, 2000));
        let mut sql = format!("SELECT {LOG_COLUMNS} FROM mcp_tool_calls WHERE 1=1");
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let mut push = |clause: &str, v: Box<dyn rusqlite::ToSql>| {
            args.push(v);
            sql.push_str(&format!(" AND {} ?{}", clause, args.len()));
        };
        if let Some(t) = q.tool.as_deref().filter(|s| !s.is_empty()) {
            push("tool =", Box::new(t.to_string()));
        }
        if let Some(s) = q.server.as_deref().filter(|s| !s.is_empty()) {
            push("server =", Box::new(s.to_string()));
        }
        if let Some(c) = q.combo.as_deref().filter(|s| !s.is_empty()) {
            push("combo =", Box::new(c.to_string()));
        }
        if let Some(p) = q.parent_id.as_deref().filter(|s| !s.is_empty()) {
            push("parent_id =", Box::new(p.to_string()));
        }
        match q.status.as_deref() {
            Some("ok") => push("ok =", Box::new(1i64)),
            Some("error") => push("ok =", Box::new(0i64)),
            _ => {}
        }
        if let Some(b) = q.before_id {
            push("id <", Box::new(b));
        }
        args.push(Box::new(limit));
        sql.push_str(&format!(" ORDER BY id DESC LIMIT ?{}", args.len()));

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(args.iter().map(|b| b.as_ref())),
                row_to_log,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Oldest-first top-level calls (no parent) for sequence mining
    pub fn recent_mcp_tool_calls_ascending(
        &self,
        limit: u32,
    ) -> anyhow::Result<Vec<McpToolCallLog>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT * FROM (SELECT {LOG_COLUMNS} FROM mcp_tool_calls WHERE parent_id IS NULL ORDER BY id DESC LIMIT ?1) ORDER BY id ASC"
        ))?;
        let rows = stmt
            .query_map(params![i64::from(limit.clamp(1, 20000))], row_to_log)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Per-tool call totals across the kept log
    pub fn mcp_tool_call_stats(&self) -> anyhow::Result<Vec<McpToolStat>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT tool, server, COUNT(*), SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), AVG(latency_ms), MAX(timestamp)
             FROM mcp_tool_calls GROUP BY tool, server ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(McpToolStat {
                    tool: row.get(0)?,
                    server: row.get(1)?,
                    calls: row.get::<_, i64>(2)?.max(0) as u64,
                    errors: row.get::<_, i64>(3)?.max(0) as u64,
                    avg_latency_ms: row.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                    last_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Delete every tool call log row
    pub fn clear_mcp_tool_calls(&self) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        Ok(conn.execute("DELETE FROM mcp_tool_calls", [])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(tool: &str, ok: bool, parent: Option<&str>) -> McpToolCallLog {
        McpToolCallLog {
            id: 0,
            call_id: uuid::Uuid::new_v4().to_string(),
            parent_id: parent.map(str::to_string),
            timestamp: chrono::Utc::now().to_rfc3339(),
            tool: tool.into(),
            server: "gh".into(),
            original_tool: tool.trim_start_matches("gh__").into(),
            combo: Some("dev".into()),
            source: "rpc".into(),
            key_label: None,
            ok,
            latency_ms: 12.5,
            error: (!ok).then(|| "boom".to_string()),
            arguments: Some("{}".into()),
            result_preview: None,
        }
    }

    #[test]
    fn insert_list_filter_stats_and_retention() {
        let st = Storage::open_in_memory().unwrap();
        st.insert_mcp_tool_call(&log("gh__a", true, None), 5000)
            .unwrap();
        st.insert_mcp_tool_call(&log("gh__b", false, None), 5000)
            .unwrap();
        st.insert_mcp_tool_call(&log("gh__a", true, Some("wf1")), 5000)
            .unwrap();

        let all = st.list_mcp_tool_calls(&McpToolLogQuery::default()).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].parent_id.as_deref(), Some("wf1"));

        let errs = st
            .list_mcp_tool_calls(&McpToolLogQuery {
                status: Some("error".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].tool, "gh__b");

        let by_tool = st
            .list_mcp_tool_calls(&McpToolLogQuery {
                tool: Some("gh__a".into()),
                combo: Some("dev".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_tool.len(), 2);

        let asc = st.recent_mcp_tool_calls_ascending(10).unwrap();
        assert_eq!(
            asc.iter().map(|r| r.tool.as_str()).collect::<Vec<_>>(),
            vec!["gh__a", "gh__b"]
        );

        let stats = st.mcp_tool_call_stats().unwrap();
        assert_eq!(stats[0].tool, "gh__a");
        assert_eq!(stats[0].calls, 2);

        for _ in 0..150 {
            st.insert_mcp_tool_call(&log("gh__c", true, None), 100)
                .unwrap();
        }
        let kept = st
            .list_mcp_tool_calls(&McpToolLogQuery {
                limit: Some(2000),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(kept.len(), 100);

        assert_eq!(st.clear_mcp_tool_calls().unwrap(), 100);
    }
}
