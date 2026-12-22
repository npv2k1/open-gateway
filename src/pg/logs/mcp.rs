//! MCP tool call log reads. Port of `storage/mcp_tool_logs.rs`.

use super::*;
use crate::storage::{McpToolCallLog, McpToolLogQuery, McpToolStat};
use sqlx::postgres::PgRow;
use sqlx::Row;

fn columns() -> String {
    format!(
        "m.id::bigint AS id, m.call_id, m.parent_id, {ts} AS ts, m.tool, m.server, m.original_tool,
         m.combo, m.source, m.key_label, m.ok, m.latency_ms, m.error, m.arguments, m.result_preview",
        ts = ts_out("m.\"timestamp\""),
    )
}

fn log_row(row: &PgRow) -> Result<McpToolCallLog, sqlx::Error> {
    Ok(McpToolCallLog {
        id: row.try_get("id")?,
        call_id: row.try_get("call_id")?,
        parent_id: row.try_get("parent_id")?,
        timestamp: row.try_get("ts")?,
        tool: row.try_get("tool")?,
        server: row.try_get("server")?,
        original_tool: row.try_get("original_tool")?,
        combo: row.try_get("combo")?,
        source: row.try_get("source")?,
        key_label: row.try_get("key_label")?,
        ok: row.try_get("ok")?,
        latency_ms: row.try_get("latency_ms")?,
        error: row.try_get("error")?,
        arguments: row.try_get("arguments")?,
        result_preview: row.try_get("result_preview")?,
    })
}

/// WHERE clause and bound values for [`PgLogs::list_mcp_tool_calls`].
pub(crate) fn mcp_where(q: &McpToolLogQuery) -> (String, Binds) {
    let mut binds = Binds::default();
    let mut clauses = vec!["TRUE".to_owned()];
    if let Some(tool) = q.tool.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("m.tool = {}", binds.text(tool)));
    }
    if let Some(server) = q.server.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("m.server = {}", binds.text(server)));
    }
    if let Some(combo) = q.combo.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("m.combo = {}", binds.text(combo)));
    }
    if let Some(parent) = q.parent_id.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("m.parent_id = {}", binds.text(parent)));
    }
    match q.status.as_deref() {
        Some("ok") => clauses.push("m.ok".to_owned()),
        Some("error") => clauses.push("NOT m.ok".to_owned()),
        _ => {}
    }
    if let Some(before) = q.before_id {
        clauses.push(format!("m.id < {}", binds.int(before)));
    }
    (clauses.join(" AND "), binds)
}

impl PgLogs {
    /// Newest-first tool call rows matching `q`.
    pub async fn list_mcp_tool_calls(
        &self,
        q: &McpToolLogQuery,
    ) -> anyhow::Result<Vec<McpToolCallLog>> {
        let limit = i64::from(q.limit.unwrap_or(200).clamp(1, 2000));
        let (conditions, binds) = mcp_where(q);
        let sql = format!(
            "SELECT {} FROM logs.mcp_tool_calls m WHERE {conditions} ORDER BY m.id DESC LIMIT {limit}",
            columns()
        );
        bound(&sql, &binds.0)
            .fetch_all(self.pool())
            .await?
            .iter()
            .map(log_row)
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Into::into)
    }

    /// Oldest-first top-level calls (no parent) for sequence mining.
    pub async fn recent_mcp_tool_calls_ascending(
        &self,
        limit: u32,
    ) -> anyhow::Result<Vec<McpToolCallLog>> {
        let limit = i64::from(limit.clamp(1, 20000));
        let sql = format!(
            "SELECT * FROM (SELECT {} FROM logs.mcp_tool_calls m WHERE m.parent_id IS NULL
                 ORDER BY m.id DESC LIMIT {limit}) t ORDER BY t.id ASC",
            columns()
        );
        sqlx::query(&sql)
            .fetch_all(self.pool())
            .await?
            .iter()
            .map(log_row)
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Into::into)
    }

    /// Per-tool call totals.
    pub async fn mcp_tool_call_stats(&self) -> anyhow::Result<Vec<McpToolStat>> {
        let sql = format!(
            "SELECT m.tool, m.server, COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN NOT m.ok THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(AVG(m.latency_ms), 0)::float8, {last_at}
             FROM logs.mcp_tool_calls m GROUP BY m.tool, m.server ORDER BY COUNT(*) DESC, m.tool",
            last_at = ts_out("MAX(m.\"timestamp\")"),
        );
        sqlx::query(&sql)
            .fetch_all(self.pool())
            .await?
            .iter()
            .map(|row| {
                Ok(McpToolStat {
                    tool: row.try_get(0)?,
                    server: row.try_get(1)?,
                    calls: row.try_get::<i64, _>(2)?.max(0) as u64,
                    errors: row.try_get::<i64, _>(3)?.max(0) as u64,
                    avg_latency_ms: row.try_get(4)?,
                    last_at: row.try_get(5)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Into::into)
    }

    /// Delete every tool call log row.
    pub async fn clear_mcp_tool_calls(&self) -> anyhow::Result<usize> {
        Ok(sqlx::query("DELETE FROM logs.mcp_tool_calls")
            .execute(self.pool())
            .await?
            .rows_affected() as usize)
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn mcp_where_numbers_placeholders() {
        let (sql, binds) = mcp_where(&McpToolLogQuery {
            tool: Some("t".into()),
            status: Some("error".into()),
            before_id: Some(10),
            ..Default::default()
        });
        assert_eq!(
            sql,
            "TRUE AND m.tool = $1::text AND NOT m.ok AND m.id < $2::bigint"
        );
        assert_eq!(binds.0, vec![Bind::Text("t".into()), Bind::Int(10)]);
    }
}
