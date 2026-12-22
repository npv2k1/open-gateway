//! Request trace reads (`/api/logs/flow` and the trace timeline). Port of
//! `storage/trace_logs.rs`; results are returned as JSON with exactly the shape the SQLite
//! implementation serialises.

use super::*;
use crate::live_flow::NodeKind;
use crate::storage::trace_logs::TraceLogFilter;
use serde_json::{json, Value};
use sqlx::postgres::PgRow;
use sqlx::Row;

const PAGE_SIZE: i64 = 25;
const FAILED: &str =
    "error_type IS NOT NULL AND error_type NOT IN ('cancelled','client_disconnected')";

fn conditions(items: &[String]) -> String {
    if items.is_empty() {
        String::from("TRUE")
    } else {
        items.join(" AND ")
    }
}

fn optional_equal(
    binds: &mut Binds,
    conditions: &mut Vec<String>,
    column: &str,
    value: Option<&str>,
) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        conditions.push(format!("{column} = {}", binds.text(value)));
    }
}

fn http_error_type(status: &str) -> String {
    format!(
        "CASE
        WHEN {status} = 429 THEN 'rate_limit'
        WHEN {status} IN (401,403) THEN 'auth'
        WHEN {status} >= 400 AND {status} < 500 THEN 'client_4xx'
        WHEN {status} >= 500 AND {status} < 600 THEN 'server_5xx'
        END"
    )
}

fn legacy_candidates(range: &str) -> String {
    format!(
        "SELECT request_id FROM logs.llm_usage_logs WHERE {range}
             UNION
             SELECT request_id FROM logs.llm_provider_attempts WHERE {range}"
    )
}

const LEGACY_ROOT: &str = "
    SELECT 'legacy:' || ids.request_id AS id, NULL::text AS trace_id, ids.request_id,
        COALESCE(u.\"timestamp\", (SELECT MIN(a.\"timestamp\") FROM logs.llm_provider_attempts a
                 WHERE a.request_id = ids.request_id)) AS started_at,
        COALESCE(u.ingress_format, 'legacy')::text AS operation,
        COALESCE(NULLIF(u.gateway,''), (SELECT a.trace_gateway FROM logs.llm_provider_attempts a
                 WHERE a.request_id = ids.request_id AND a.trace_gateway IS NOT NULL LIMIT 1)) AS gateway,
        u.requested_model AS combo, u.virtual_key_id, u.status_code AS http_status,
        'legacy'::text AS outcome, u.latency_ms, NULL::integer AS upstream_sends,
        COALESCE(u.fallback_count, 0) AS legacy_fallback
    FROM legacy_ids ids
    LEFT JOIN LATERAL (
        SELECT * FROM logs.llm_usage_logs recent WHERE recent.request_id = ids.request_id
        ORDER BY recent.id DESC LIMIT 1) u ON TRUE
    WHERE NOT EXISTS (SELECT 1 FROM logs.request_traces r WHERE r.request_id = ids.request_id)
      AND NOT EXISTS (SELECT 1 FROM logs.request_trace_steps s JOIN logs.request_traces r USING(trace_id)
                      WHERE s.request_id = ids.request_id)";

const TRACED_ROOT: &str = "
    SELECT 'trace:' || trace_id AS id, trace_id, request_id, started_at, operation, gateway,
        combo, virtual_key_id, http_status, outcome, latency_ms, upstream_sends, 0 AS legacy_fallback
    FROM logs.request_traces";

fn root_scope(
    filter: &TraceLogFilter,
    binds: &mut Binds,
    root: &mut Vec<String>,
    step: &mut Vec<String>,
) {
    optional_equal(binds, root, "r.gateway", filter.gateway.as_deref());
    optional_equal(binds, root, "r.combo", filter.combo.as_deref());
    optional_equal(binds, step, "s.provider", filter.provider.as_deref());
    optional_equal(binds, step, "s.key_label", filter.upstream_key.as_deref());
    if let Some((kind, label)) = filter.kind.zip(filter.label.as_deref()) {
        let label = binds.text(label);
        match kind {
            NodeKind::VirtualKey => root.push(format!("r.virtual_key_id = {label}")),
            NodeKind::Application => root.push(format!(
                "r.virtual_key_id IS NULL AND r.operation = {label}"
            )),
            NodeKind::Gateway => root.push(if filter.node_gateway.is_some() {
                format!("r.gateway = {label}")
            } else {
                format!("r.gateway IS NULL AND {label} = 'Unresolved gateway'")
            }),
            NodeKind::Combo => {
                optional_equal(binds, root, "r.gateway", filter.node_gateway.as_deref());
                let depth = filter.depth.unwrap_or_default().min(7);
                let child = format!(
                    "EXISTS (SELECT 1 FROM logs.request_trace_steps s WHERE s.trace_id = r.trace_id
                     AND s.kind = 'send' AND (s.combo_path ->> {depth}) = {label})"
                );
                root.push(if depth == 0 {
                    format!("(r.combo = {label} OR {child})")
                } else {
                    child
                });
            }
            NodeKind::Provider | NodeKind::Host | NodeKind::Key => {
                optional_equal(binds, step, "s.gateway", filter.node_gateway.as_deref());
                optional_equal(binds, step, "s.provider", filter.node_provider.as_deref());
                step.push(match kind {
                    NodeKind::Provider => format!("s.host IS NULL AND s.provider = {label}"),
                    NodeKind::Host => format!("s.host = {label}"),
                    _ => format!("s.key_label = {label}"),
                });
                step.push("s.kind <> 'skip'".into());
            }
        }
    }
}

/// The CTE prefix shared by every flow-log query, plus its bound values.
pub(crate) fn log_query(filter: &TraceLogFilter) -> (String, Binds) {
    let mut binds = Binds::default();
    let mut root = Vec::new();
    let mut range = Vec::new();
    for (stamp, op) in [(filter.from, ">="), (filter.to, "<")] {
        if let Some(stamp) = stamp.and_then(|s| chrono::DateTime::from_timestamp(s, 0)) {
            let stamp = binds.time(stamp.to_rfc3339());
            range.push(format!("\"timestamp\" {op} {stamp}"));
            root.push(format!("r.started_at {op} {stamp}"));
        }
    }
    // An empty legacy source keeps graph drilldowns limited to measured traces.
    let legacy_ids = if filter.traced_only.unwrap_or(false) {
        "SELECT NULL::text AS request_id WHERE FALSE".to_owned()
    } else {
        legacy_candidates(&conditions(&range))
    };
    let mut step = Vec::new();
    root_scope(filter, &mut binds, &mut root, &mut step);
    let explicit_step_scope =
        !step.is_empty() || filter.send_status.is_some() || filter.attempt_errors.unwrap_or(false);
    if let Some(status) = filter.send_status {
        step.push(format!(
            "s.kind <> 'skip' AND s.http_status = {}",
            binds.int(i64::from(status))
        ));
    }
    if filter.attempt_errors.unwrap_or(false) {
        step.push(FAILED.into());
    }
    let error_type = filter
        .error_type
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|value| binds.text(value));
    if let Some(error_type) = &error_type {
        step.push(format!("s.error_type = {error_type}"));
    }

    let mut pick = Vec::new();
    if explicit_step_scope || error_type.is_some() {
        let found_step =
            "EXISTS (SELECT 1 FROM matching_steps s WHERE s.id = r.id AND s.kind <> 'skip')";
        let found = if let Some(error_type) = error_type.filter(|_| !explicit_step_scope) {
            format!(
                "({found_step} OR (r.blocked AND {} = {error_type}))",
                http_error_type("r.http_status")
            )
        } else {
            found_step.to_owned()
        };
        pick.push(found);
    }
    if filter.errors_only.unwrap_or(false) {
        pick.push(format!(
            "(COALESCE(r.http_status >= 400, FALSE) OR r.outcome = 'stream_error' OR EXISTS (
                SELECT 1 FROM observed_steps s WHERE s.id = r.id AND {FAILED}
            ))"
        ));
    }
    for (column, value) in [
        ("r.fallback", filter.fallback),
        ("r.blocked", filter.blocked),
    ] {
        if let Some(value) = value {
            pick.push(format!(
                "{column} = {}",
                if value { "TRUE" } else { "FALSE" }
            ));
        }
    }

    let legacy_error = http_error_type("a.status_code");
    let query = format!(
        "WITH legacy_ids AS ({legacy_ids}),
         base AS MATERIALIZED (
             SELECT r.* FROM ({TRACED_ROOT} UNION ALL {LEGACY_ROOT}) r WHERE {root_scope}
         ),
         observed_steps AS MATERIALIZED (
             SELECT r.id, s.seq::integer AS seq, s.parent_span_id, s.request_id AS step_request_id,
                 (CASE WHEN s.kind = 'send' THEN 'send' ELSE 'skip' END)::text AS kind,
                 s.gateway, s.provider, s.key_label, s.host, s.http_status, s.error_type
             FROM base r JOIN logs.request_trace_steps s ON r.trace_id = s.trace_id
             WHERE s.kind IN ('send','quota_skipped','cooldown_skipped')
             UNION ALL
             SELECT r.id, a.ordinal::integer, ''::text, a.request_id,
                 (CASE WHEN a.outcome = 'skipped' THEN 'skip' ELSE 'legacy_attempt' END)::text,
                 COALESCE(a.trace_gateway, r.gateway), a.provider, a.key_label, NULL::text, a.status_code,
                 (CASE WHEN a.outcome IN ('skipped','success','cancelled','client_disconnected') THEN NULL
                      ELSE COALESCE({legacy_error}, NULLIF(a.outcome,'')) END)::text
             FROM base r JOIN logs.llm_provider_attempts a ON r.request_id = a.request_id
             WHERE r.trace_id IS NULL
         ),
         fallback_ids AS (
             SELECT id FROM observed_steps WHERE kind <> 'skip'
             GROUP BY id, parent_span_id, step_request_id
             HAVING MIN(CASE WHEN {FAILED} THEN seq END) < MAX(seq)
         ),
         flags AS MATERIALIZED (
             SELECT b.*,
                 (COALESCE(b.legacy_fallback, 0) > 0 OR b.id IN (SELECT id FROM fallback_ids)) AS fallback,
                 (b.trace_id IS NOT NULL AND COALESCE(b.http_status >= 400, FALSE) AND
                    COALESCE(b.upstream_sends::bigint, (
                        SELECT COUNT(*) FROM observed_steps s WHERE s.id = b.id AND s.kind = 'send'
                    )) = 0) AS blocked
             FROM base b
         ),
         matching_steps AS MATERIALIZED (
             SELECT s.* FROM observed_steps s WHERE {step_scope}
         ),
         matched AS MATERIALIZED (
             SELECT r.* FROM flags r WHERE {pick_scope}
         )",
        root_scope = conditions(&root),
        step_scope = conditions(&step),
        pick_scope = conditions(&pick),
    );
    (query, binds)
}

fn flow_row(row: &PgRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "trace_id": col::<Option<String>>(row, "trace_id")?,
        "request_id": col::<Option<String>>(row, "request_id")?,
        "started_at": col::<Option<String>>(row, "started_at")?,
        "operation": col::<String>(row, "operation")?,
        "gateway": col::<Option<String>>(row, "gateway")?,
        "combo": col::<Option<String>>(row, "combo")?,
        "http_status": col::<Option<i64>>(row, "http_status")?.map(|v| v.clamp(0, 65535)),
        "upstream_error_status": col::<Option<i64>>(row, "upstream_error_status")?.map(|v| v.clamp(0, 65535)),
        "outcome": col::<String>(row, "outcome")?,
        "latency_ms": col::<Option<f64>>(row, "latency_ms")?,
        "fallback": col::<bool>(row, "fallback")?,
        "blocked": col::<bool>(row, "blocked")?,
    }))
}

impl PgLogs {
    /// `GET /api/logs/flow`: one consistent snapshot (repeatable read) of the counts,
    /// status facets, optional per-key facets and the requested page of rows.
    pub(crate) async fn flow_logs(&self, filter: &TraceLogFilter) -> anyhow::Result<Value> {
        let (query, binds) = log_query(filter);
        let offset = i64::from(filter.offset.unwrap_or_default());
        let include_rows = !filter.summary_only.unwrap_or(false);
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;

        let counts_sql = format!(
            "{query} SELECT (SELECT COUNT(*) FROM matched)::bigint,
                COUNT(*) FILTER (WHERE s.kind = 'send')::bigint,
                COUNT(*) FILTER (WHERE s.kind = 'skip')::bigint,
                COUNT(*) FILTER (WHERE s.kind = 'legacy_attempt')::bigint
             FROM matching_steps s JOIN matched r ON s.id = r.id"
        );
        let counts = bound(&counts_sql, &binds.0).fetch_one(&mut *tx).await?;
        let requests: i64 = counts.try_get(0)?;
        let counts_json = json!({
            "requests": requests.max(0),
            "sends": nth::<i64>(&counts, 1)?.max(0),
            "skips": nth::<i64>(&counts, 2)?.max(0),
            "legacy_attempts": nth::<i64>(&counts, 3)?.max(0),
        });

        let statuses_sql = format!(
            "{query} SELECT s.http_status::bigint AS status, COUNT(DISTINCT s.id)::bigint AS requests
             FROM matching_steps s JOIN matched r ON s.id = r.id
             WHERE s.kind <> 'skip' AND s.http_status >= 400
             GROUP BY s.http_status ORDER BY s.http_status"
        );
        let statuses: Vec<Value> = bound(&statuses_sql, &binds.0)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|row| {
                Ok(json!({
                    "status": nth::<i64>(row, 0)?.clamp(0, 65535),
                    "requests": nth::<i64>(row, 1)?.max(0),
                }))
            })
            .collect::<Result<_, sqlx::Error>>()?;

        let by_key: Vec<Value> = if filter.group_by_key.unwrap_or(false) {
            let sql = format!(
                "{query} SELECT s.key_label, COUNT(DISTINCT s.id)::bigint,
                    COUNT(DISTINCT CASE WHEN s.http_status = 429 THEN s.id END)::bigint
                 FROM matching_steps s JOIN matched r ON s.id = r.id
                 WHERE s.key_label IS NOT NULL AND s.kind <> 'skip'
                 GROUP BY s.key_label ORDER BY s.key_label"
            );
            bound(&sql, &binds.0)
                .fetch_all(&mut *tx)
                .await?
                .iter()
                .map(|row| {
                    Ok(json!({
                        "key_label": nth::<String>(row, 0)?,
                        "requests": nth::<i64>(row, 1)?.max(0),
                        "rate_limited_requests": nth::<i64>(row, 2)?.max(0),
                    }))
                })
                .collect::<Result<_, sqlx::Error>>()?
        } else {
            Vec::new()
        };

        let rows: Vec<Value> = if include_rows {
            let sql = format!(
                "{query} SELECT r.trace_id, r.request_id, {started} AS started_at, r.operation, r.gateway,
                    r.combo, r.http_status::bigint AS http_status,
                    (SELECT s.http_status::bigint FROM matching_steps s WHERE s.id = r.id AND {FAILED}
                       ORDER BY s.seq DESC LIMIT 1) AS upstream_error_status,
                    r.outcome, r.latency_ms, r.fallback, r.blocked
                 FROM matched r ORDER BY r.started_at DESC NULLS LAST, r.id LIMIT {PAGE_SIZE} OFFSET {offset}",
                started = ts_out("r.started_at"),
            );
            bound(&sql, &binds.0)
                .fetch_all(&mut *tx)
                .await?
                .iter()
                .map(flow_row)
                .collect::<Result<_, sqlx::Error>>()?
        } else {
            Vec::new()
        };
        tx.rollback().await?;

        let more = include_rows && (offset + rows.len() as i64) < requests;
        Ok(json!({
            "rows": rows,
            "more": more,
            "counts": counts_json,
            "statuses": statuses,
            "by_key": by_key,
        }))
    }

    /// `GET /api/logs/trace/:id`: the trace with its steps, or the legacy per-request view.
    pub async fn trace_timeline(
        &self,
        id: &str,
        by_request_id: bool,
    ) -> anyhow::Result<Option<Value>> {
        let pool = self.pool();
        let identity = if by_request_id {
            "r.trace_id IN (
                SELECT trace_id FROM logs.request_traces WHERE request_id = $1::text
                UNION
                SELECT trace_id FROM logs.request_trace_steps WHERE request_id = $1::text
             )"
        } else {
            "r.trace_id = $1::text"
        };
        let request_sql = format!(
            "SELECT r.trace_id, r.request_id, {started} AS started_at, r.operation, r.gateway, r.combo,
                r.http_status::bigint AS http_status,
                (SELECT s.http_status::bigint FROM logs.request_trace_steps s
                 WHERE s.trace_id = r.trace_id AND s.kind = 'send' AND {FAILED}
                 ORDER BY s.seq DESC LIMIT 1) AS upstream_error_status,
                r.outcome, r.latency_ms,
                EXISTS(SELECT 1 FROM logs.request_trace_steps a JOIN logs.request_trace_steps b
                    ON b.trace_id = a.trace_id AND b.parent_span_id = a.parent_span_id
                    AND b.request_id IS NOT DISTINCT FROM a.request_id AND b.seq > a.seq
                    WHERE a.trace_id = r.trace_id AND a.kind = 'send' AND b.kind = 'send'
                    AND a.error_type NOT IN ('cancelled','client_disconnected')) AS fallback,
                (COALESCE(r.http_status >= 400, FALSE) AND COALESCE(r.upstream_sends::bigint,
                    (SELECT COUNT(*) FROM logs.request_trace_steps s WHERE s.trace_id = r.trace_id AND s.kind = 'send')) = 0) AS blocked
             FROM logs.request_traces r WHERE {identity} ORDER BY r.started_at DESC LIMIT 1",
            started = ts_out("r.started_at"),
        );
        let request = sqlx::query(&request_sql)
            .bind(id)
            .fetch_optional(pool)
            .await?;
        if let Some(request) = request {
            let request_value = flow_row(&request)?;
            let trace_id: Option<String> = request.try_get("trace_id")?;
            let request_id: Option<String> = request.try_get("request_id")?;
            let capture_id = self.capture_for(request_id.as_deref()).await?;
            let steps_sql = format!(
                "SELECT s.seq::bigint AS seq, s.span_id, s.parent_span_id, s.kind, {started} AS started_at,
                    s.request_id, s.gateway, s.combo_path::text AS combo_path, s.provider, s.model,
                    s.key_label, s.host, s.http_status::bigint AS http_status, s.error_type,
                    s.error_message, s.latency_ms,
                    (SELECT c.id FROM logs.captures c WHERE c.request_id = s.request_id
                      ORDER BY c.created_at DESC, c.id LIMIT 1) AS capture_id
                 FROM logs.request_trace_steps s WHERE s.trace_id = $1::text ORDER BY s.seq",
                started = ts_out("s.started_at"),
            );
            let steps: Vec<Value> = sqlx::query(&steps_sql)
                .bind(trace_id.as_deref())
                .fetch_all(pool)
                .await?
                .iter()
                .map(|row| {
                    let path: String = row.try_get("combo_path")?;
                    let combo_path: Vec<String> = serde_json::from_str(&path).unwrap_or_default();
                    Ok(json!({
                        "seq": col::<i64>(row, "seq")?.max(0),
                        "span_id": col::<Option<String>>(row, "span_id")?,
                        "parent_span_id": col::<String>(row, "parent_span_id")?,
                        "kind": col::<String>(row, "kind")?,
                        "started_at": col::<String>(row, "started_at")?,
                        "request_id": col::<Option<String>>(row, "request_id")?,
                        "gateway": col::<Option<String>>(row, "gateway")?,
                        "combo_path": combo_path,
                        "provider": col::<Option<String>>(row, "provider")?,
                        "model": col::<Option<String>>(row, "model")?,
                        "key_label": col::<Option<String>>(row, "key_label")?,
                        "host": col::<Option<String>>(row, "host")?,
                        "http_status": col::<Option<i64>>(row, "http_status")?.map(|v| v.clamp(0, 65535)),
                        "error_type": col::<Option<String>>(row, "error_type")?,
                        "error_message": col::<Option<String>>(row, "error_message")?,
                        "latency_ms": col::<Option<f64>>(row, "latency_ms")?,
                        "capture_id": col::<Option<String>>(row, "capture_id")?,
                    }))
                })
                .collect::<Result<_, sqlx::Error>>()?;
            return Ok(Some(json!({
                "request": request_value,
                "capture_id": capture_id,
                "steps": steps,
                "legacy_attempts": [],
            })));
        }
        if !by_request_id {
            return Ok(None);
        }

        let legacy_sql = format!(
            "WITH legacy_ids AS (
                 SELECT $1::text AS request_id WHERE EXISTS (SELECT 1 FROM logs.llm_usage_logs WHERE request_id = $1::text)
                 OR EXISTS (SELECT 1 FROM logs.llm_provider_attempts WHERE request_id = $1::text)
             )
             SELECT r.trace_id, r.request_id, {started} AS started_at, r.operation, r.gateway, r.combo,
                 r.http_status::bigint AS http_status, NULL::bigint AS upstream_error_status,
                 r.outcome, r.latency_ms, (COALESCE(r.legacy_fallback, 0) > 0) AS fallback, FALSE AS blocked
             FROM ({LEGACY_ROOT}) r",
            started = ts_out("r.started_at"),
        );
        let Some(request) = sqlx::query(&legacy_sql)
            .bind(id)
            .fetch_optional(pool)
            .await?
        else {
            return Ok(None);
        };
        let request_value = flow_row(&request)?;
        let attempts: Vec<Value> = sqlx::query(
            "SELECT request_id, ordinal::bigint AS ordinal, provider, model, key_label, outcome,
                    status_code::bigint AS status_code, latency_ms, trace_history
             FROM logs.llm_provider_attempts WHERE request_id = $1::text ORDER BY ordinal, \"timestamp\"",
        )
        .bind(id)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(json!({
                "request_id": col::<String>(row, "request_id")?,
                "ordinal": col::<i64>(row, "ordinal")?.max(0),
                "provider": col::<String>(row, "provider")?,
                "model": col::<String>(row, "model")?,
                "key_label": col::<Option<String>>(row, "key_label")?,
                "outcome": col::<String>(row, "outcome")?,
                "status_code": col::<Option<i64>>(row, "status_code")?.map(|v| v.clamp(0, 65535)),
                "latency_ms": col::<f64>(row, "latency_ms")?,
                "history": col::<Option<String>>(row, "trace_history")?,
            }))
        })
        .collect::<Result<_, sqlx::Error>>()?;
        let capture_id = self.capture_for(Some(id)).await?;
        Ok(Some(json!({
            "request": request_value,
            "capture_id": capture_id,
            "steps": [],
            "legacy_attempts": attempts,
        })))
    }

    async fn capture_for(&self, request_id: Option<&str>) -> anyhow::Result<Option<String>> {
        let Some(request_id) = request_id else {
            return Ok(None);
        };
        Ok(sqlx::query_scalar(
            "SELECT id FROM logs.captures WHERE request_id = $1 ORDER BY created_at DESC, id LIMIT 1",
        )
        .bind(request_id)
        .fetch_optional(self.pool())
        .await?)
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn log_query_binds_filters_in_order() {
        let (query, binds) = log_query(&TraceLogFilter {
            gateway: Some("gw".into()),
            send_status: Some(429),
            from: Some(1_700_000_000),
            ..Default::default()
        });
        assert_eq!(binds.0.len(), 3);
        assert!(query.contains("\"timestamp\" >= $1::text::timestamptz"));
        assert!(query.contains("r.gateway = $2::text"));
        assert!(query.contains("s.http_status = $3::bigint"));
        assert!(query.contains("WITH legacy_ids AS"));

        let (query, binds) = log_query(&TraceLogFilter {
            traced_only: Some(true),
            ..Default::default()
        });
        assert!(binds.0.is_empty());
        assert!(query.contains("SELECT NULL::text AS request_id WHERE FALSE"));
    }
}
