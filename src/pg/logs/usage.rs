//! Usage log reads: list/export, summary, time series, upstream key stats, key pool
//! stats and provider attempts. Mirrors `storage/usage_logs.rs`, `usage_stats.rs` and
//! `key_pool_stats.rs` (SQL translated to PostgreSQL).

use super::*;
use crate::llm::types::PromptCacheAccounting;
use crate::storage::{
    parse_utc_bound, AccountUsageRow, KeyPoolKeyStat, KeyPoolSeriesPoint, KeyPoolStats,
    ModelUsageRow, ProviderUsageRow, TimeSeriesBucket, UpstreamKeyUsageRow, UsageLogFilter,
    UsageLogPage, UsageLogRow, UsageQueryError, UsageSummary, UsageTimeSeries,
    UsageTimeSeriesFilter, USAGE_EXPORT_MAX_ROWS,
};
use sqlx::postgres::PgRow;
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};

const FAILED_OUTCOME: &str = "NOT IN ('success', 'cancelled', 'client_disconnected')";

// The cache breakdown is a complete input count; some providers already include it in
// prompt_tokens, Anthropic's legacy count does not.
fn reported_input() -> String {
    "GREATEST(u.prompt_tokens, COALESCE(
        (u.prompt_cache_json->>'uncached_input_tokens')::numeric +
        (u.prompt_cache_json->>'cache_read_input_tokens')::numeric +
        (u.prompt_cache_json->>'cache_write_input_tokens')::numeric, 0))"
        .to_owned()
}

fn reported_total() -> String {
    format!(
        "(GREATEST(u.total_tokens, u.prompt_tokens + u.completion_tokens) + ({} - u.prompt_tokens))",
        reported_input()
    )
}

const EMBEDDING_COND: &str = "u.ingress_format IN ('openai_embeddings', 'task_embedding')";
const CACHE_READ_SUM: &str = "SUM((u.prompt_cache_json->>'cache_read_input_tokens')::numeric)::bigint";
const CACHE_WRITE_SUM: &str = "SUM((u.prompt_cache_json->>'cache_write_input_tokens')::numeric)::bigint";

fn db_err(error: sqlx::Error) -> UsageQueryError {
    UsageQueryError::Storage(error.into())
}

fn trimmed(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn unsigned(value: i64) -> u64 {
    value.max(0) as u64
}

/// WHERE clause for list/export; placeholders are numbered in `Binds`.
pub(crate) fn usage_where(
    filter: &UsageLogFilter,
) -> Result<(String, Binds), UsageQueryError> {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds = Binds::default();

    if let Some(ingress) = trimmed(&filter.ingress) {
        clauses.push(format!("u.ingress_format = {}", binds.text(ingress)));
    }

    for (parent, prefix, label) in [
        (
            filter.split_parent_id.as_deref(),
            crate::llm::split::CHILD_PREFIX,
            "Split",
        ),
        (
            filter.tool_loop_parent_id.as_deref(),
            crate::llm::mcp_tool_loop::CHILD_PREFIX,
            "MCP tool loop",
        ),
    ] {
        let Some(parent) = parent.map(str::trim) else {
            continue;
        };
        if (!parent.starts_with("req_") && !parent.starts_with("resp_"))
            || parent.len() > 200
            || !parent
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(UsageQueryError::InvalidFilter(format!(
                "Invalid {label} parent request ID"
            )));
        }
        clauses.push(format!(
            "starts_with(u.request_id, {})",
            binds.text(format!("{prefix}{parent}_"))
        ));
    }

    if let Some(gateway) = trimmed(&filter.gateway) {
        clauses.push(format!("u.gateway = {}", binds.text(gateway)));
    }
    if let Some(model) = trimmed(&filter.model) {
        clauses.push(format!("u.requested_model = {}", binds.text(model)));
    }
    if let Some(provider) = trimmed(&filter.provider) {
        clauses.push(format!("u.resolved_provider = {}", binds.text(provider)));
    }
    if let Some(vk) = trimmed(&filter.virtual_key_id) {
        if vk == "__master__" || vk == "none" {
            clauses.push("u.virtual_key_id IS NULL".to_owned());
        } else {
            clauses.push(format!("u.virtual_key_id = {}", binds.text(vk)));
        }
    }
    if let Some(key) = trimmed(&filter.upstream_key) {
        if key == "(untracked)" {
            clauses.push(
                "(u.upstream_key_label IS NULL OR u.upstream_key_label = '' OR EXISTS (SELECT 1 FROM logs.llm_provider_attempts a WHERE a.request_id = u.request_id AND (a.key_label IS NULL OR a.key_label = '')))".to_owned(),
            );
        } else if filter.upstream_key_failed {
            clauses.push(format!(
                "EXISTS (SELECT 1 FROM logs.llm_provider_attempts a WHERE a.request_id = u.request_id AND a.key_label = {} AND a.outcome {FAILED_OUTCOME})",
                binds.text(key)
            ));
        } else {
            let first = binds.text(key);
            let second = binds.text(key);
            clauses.push(format!(
                "(u.upstream_key_label = {first} OR EXISTS (SELECT 1 FROM logs.llm_provider_attempts a WHERE a.request_id = u.request_id AND a.key_label = {second}))"
            ));
        }
    }
    if let Some(class) = filter.status_class.as_deref() {
        match class {
            "2xx" => clauses.push("u.status_code >= 200 AND u.status_code < 300".to_owned()),
            "4xx" => clauses.push("u.status_code >= 400 AND u.status_code < 500".to_owned()),
            "5xx" => clauses.push("u.status_code >= 500".to_owned()),
            "errors" => clauses.push("u.status_code >= 400".to_owned()),
            _ => {}
        }
    }
    if let Some(search) = trimmed(&filter.search) {
        let pattern = format!("%{search}%");
        let a = binds.text(pattern.clone());
        let b = binds.text(pattern.clone());
        let c = binds.text(pattern);
        clauses.push(format!(
            "(u.request_id ILIKE {a} OR u.requested_model ILIKE {b} OR u.resolved_model ILIKE {c})"
        ));
    }
    if let Some(from) = trimmed(&filter.from) {
        let bound = parse_utc_bound(from).map_err(UsageQueryError::InvalidFilter)?;
        clauses.push(format!("u.\"timestamp\" >= {}", binds.time(bound)));
    }
    if let Some(to) = trimmed(&filter.to) {
        let bound = parse_utc_bound(to).map_err(UsageQueryError::InvalidFilter)?;
        clauses.push(format!("u.\"timestamp\" < {}", binds.time(bound)));
    }

    let sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    Ok((sql, binds))
}

fn usage_select() -> String {
    format!(
        "SELECT u.id::bigint AS id, u.request_id, {ts} AS ts, u.virtual_key_id, u.virtual_key_name,
                u.ingress_format, u.requested_model, u.resolved_provider, u.resolved_model,
                u.fallback_count::bigint AS fallback_count, u.stream, u.status_code::bigint AS status_code,
                u.prompt_tokens, u.completion_tokens, u.total_tokens,
                u.cost_usd, u.latency_ms, u.ttft_ms, u.error_message, u.prompt_cache_json::text AS prompt_cache_json,
                ({input})::bigint AS reported_prompt, ({total})::bigint AS reported_total,
                u.upstream_key_label, u.gateway,
                (SELECT c.id FROM logs.captures c WHERE c.request_id = u.request_id ORDER BY c.created_at DESC LIMIT 1) AS capture_id,
                u.saved_cost_usd, u.grounded, u.audio_input_seconds, u.audio_output_seconds,
                u.tool_loop_json::text AS tool_loop_json
         FROM logs.llm_usage_logs u",
        ts = ts_out("u.\"timestamp\""),
        input = reported_input(),
        total = reported_total(),
    )
}

fn usage_row(row: &PgRow) -> Result<UsageLogRow, sqlx::Error> {
    let request_id: String = row.try_get("request_id")?;
    let split_parent_id = crate::llm::split::parent_id(&request_id).map(str::to_owned);
    let tool_loop_parent_id = crate::llm::mcp_tool_loop::parent_id(&request_id).map(str::to_owned);
    let repair_of = crate::llm::json_guard::parent_id(&request_id).map(str::to_owned);
    let tool_loop = row
        .try_get::<Option<String>, _>("tool_loop_json")?
        .and_then(|value| serde_json::from_str(&value).ok());
    let prompt_cache: Option<PromptCacheAccounting> = row
        .try_get::<Option<String>, _>("prompt_cache_json")?
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
    Ok(UsageLogRow {
        id: row.try_get("id")?,
        repair_of,
        request_id,
        split_parent_id,
        tool_loop_parent_id,
        tool_loop,
        gateway: row.try_get("gateway")?,
        timestamp: row.try_get("ts")?,
        virtual_key_id: row.try_get("virtual_key_id")?,
        virtual_key_name: row.try_get("virtual_key_name")?,
        ingress_format: row.try_get("ingress_format")?,
        requested_model: row.try_get("requested_model")?,
        resolved_provider: row.try_get("resolved_provider")?,
        resolved_model: row.try_get("resolved_model")?,
        upstream_key_label: row.try_get("upstream_key_label")?,
        fallback_count: row.try_get::<i64, _>("fallback_count")?.max(0) as u32,
        stream: row.try_get("stream")?,
        status_code: row.try_get::<i64, _>("status_code")?.clamp(0, 999) as u16,
        prompt_tokens: unsigned(row.try_get("prompt_tokens")?),
        completion_tokens: unsigned(row.try_get("completion_tokens")?),
        total_tokens: unsigned(row.try_get("total_tokens")?),
        reported_prompt_tokens: unsigned(row.try_get("reported_prompt")?),
        reported_total_tokens: unsigned(row.try_get("reported_total")?),
        cost_usd: row.try_get("cost_usd")?,
        saved_cost_usd: row.try_get("saved_cost_usd")?,
        grounded: row.try_get("grounded")?,
        audio_input_seconds: row.try_get("audio_input_seconds")?,
        audio_output_seconds: row.try_get("audio_output_seconds")?,
        prompt_cache,
        latency_ms: row.try_get("latency_ms")?,
        ttft_ms: row.try_get("ttft_ms")?,
        error_message: row.try_get("error_message")?,
        capture_id: row.try_get("capture_id")?,
    })
}

fn bucket_from(label: String) -> TimeSeriesBucket {
    TimeSeriesBucket {
        bucket: label,
        requests: 0,
        errors: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        embedding_tokens: 0,
        tokens: 0,
        cost_usd: 0.0,
    }
}

/// Bucket columns shared by the summary and the time series: label, requests, errors,
/// prompt/completion/embedding/total tokens and cost.
fn bucket_columns() -> String {
    format!(
        "COUNT(*)::bigint,
         COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
         COALESCE(SUM({input}), 0)::bigint,
         COALESCE(SUM(u.completion_tokens), 0)::bigint,
         COALESCE(SUM(CASE WHEN {EMBEDDING_COND} THEN {input} ELSE 0 END), 0)::bigint,
         COALESCE(SUM({total}), 0)::bigint,
         COALESCE(SUM(u.cost_usd), 0)::float8",
        input = reported_input(),
        total = reported_total(),
    )
}

fn bucket_row(row: &PgRow) -> Result<TimeSeriesBucket, sqlx::Error> {
    Ok(TimeSeriesBucket {
        bucket: row.try_get(0)?,
        requests: unsigned(row.try_get(1)?),
        errors: unsigned(row.try_get(2)?),
        prompt_tokens: unsigned(row.try_get(3)?),
        completion_tokens: unsigned(row.try_get(4)?),
        embedding_tokens: unsigned(row.try_get(5)?),
        tokens: unsigned(row.try_get(6)?),
        cost_usd: row.try_get(7)?,
    })
}

fn optional_count(row: &PgRow, index: usize) -> Result<Option<u64>, sqlx::Error> {
    Ok(row.try_get::<Option<i64>, _>(index)?.map(unsigned))
}

impl PgLogs {
    // -- provider attempts ---------------------------------------------------

    pub async fn query_provider_attempts(
        &self,
        request_id: &str,
    ) -> anyhow::Result<Vec<crate::storage::NewProviderAttempt>> {
        let rows = sqlx::query(
            "SELECT request_id, ordinal::bigint AS ordinal, provider, model, key_label, outcome,
                    status_code::bigint AS status_code, latency_ms
             FROM logs.llm_provider_attempts WHERE request_id = $1 ORDER BY ordinal, \"timestamp\"",
        )
        .bind(request_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|row| {
                Ok(crate::storage::NewProviderAttempt {
                    request_id: row.try_get("request_id")?,
                    ordinal: row.try_get::<i64, _>("ordinal")?.max(0) as u32,
                    provider: row.try_get("provider")?,
                    model: row.try_get("model")?,
                    key_label: row.try_get("key_label")?,
                    outcome: row.try_get("outcome")?,
                    status_code: row
                        .try_get::<Option<i64>, _>("status_code")?
                        .map(|v| v.clamp(0, 65535) as u16),
                    latency_ms: row.try_get("latency_ms")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Into::into)
    }

    // -- list / export -------------------------------------------------------

    pub async fn query_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<UsageLogPage, UsageQueryError> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500);
        let offset = filter.offset.unwrap_or(0);
        let (where_sql, binds) = usage_where(filter)?;

        let count_sql = format!("SELECT COUNT(*)::bigint FROM logs.llm_usage_logs u {where_sql}");
        let total: i64 = bound(&count_sql, &binds.0)
            .fetch_one(self.pool())
            .await
            .map_err(db_err)?
            .try_get(0)
            .map_err(db_err)?;

        let select_sql = format!(
            "{} {where_sql} ORDER BY u.\"timestamp\" DESC, u.id DESC LIMIT {limit} OFFSET {offset}",
            usage_select()
        );
        let rows = bound(&select_sql, &binds.0)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        let rows = rows
            .iter()
            .map(usage_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_err)?;
        Ok(UsageLogPage {
            total: unsigned(total),
            limit,
            offset,
            rows,
        })
    }

    /// Every usage log matching `filter`, oldest first, for CSV export.
    pub async fn export_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<Vec<UsageLogRow>, UsageQueryError> {
        let (where_sql, binds) = usage_where(filter)?;
        let count_sql = format!("SELECT COUNT(*)::bigint FROM logs.llm_usage_logs u {where_sql}");
        let total: i64 = bound(&count_sql, &binds.0)
            .fetch_one(self.pool())
            .await
            .map_err(db_err)?
            .try_get(0)
            .map_err(db_err)?;
        let total = unsigned(total);
        if total > USAGE_EXPORT_MAX_ROWS {
            return Err(UsageQueryError::TooManyRows(total));
        }
        let select_sql = format!(
            "{} {where_sql} ORDER BY u.\"timestamp\" ASC, u.id ASC",
            usage_select()
        );
        let rows = bound(&select_sql, &binds.0)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        rows.iter()
            .map(usage_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_err)
    }

    // -- summary -------------------------------------------------------------

    pub async fn get_gateway_usage_counts(
        &self,
        hours: u32,
    ) -> anyhow::Result<HashMap<String, (u64, u64)>> {
        let window = hours.clamp(1, 24 * 90);
        let rows = sqlx::query(
            "SELECT u.gateway, COUNT(*)::bigint,
                    COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz AND u.gateway <> ''
             GROUP BY u.gateway",
        )
        .bind(since_rfc3339(window))
        .fetch_all(self.pool())
        .await?;
        let mut out = HashMap::new();
        for row in rows {
            out.insert(
                row.try_get::<String, _>(0)?,
                (unsigned(row.try_get(1)?), unsigned(row.try_get(2)?)),
            );
        }
        Ok(out)
    }

    pub async fn get_usage_summary(&self, hours: u32) -> anyhow::Result<UsageSummary> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since = since_rfc3339(window_hours);
        let pool = self.pool();
        let input = reported_input();
        let total = reported_total();

        let totals = sqlx::query(&format!(
            "SELECT COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN u.fallback_count > 0 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({input}), 0)::bigint,
                COALESCE(SUM(u.completion_tokens), 0)::bigint,
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND} THEN {input} ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND} THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({total}), 0)::bigint,
                COALESCE(SUM(u.cost_usd), 0)::float8,
                COALESCE(AVG(u.latency_ms), 0)::float8,
                AVG(u.ttft_ms)::float8,
                {CACHE_READ_SUM},
                {CACHE_WRITE_SUM}
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz"
        ))
        .bind(&since)
        .fetch_one(pool)
        .await?;

        let by_model = sqlx::query(&format!(
            "SELECT u.requested_model, COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({input}), 0)::bigint,
                COALESCE(SUM(u.completion_tokens), 0)::bigint,
                COALESCE(SUM({total}), 0)::bigint,
                COALESCE(SUM(u.cost_usd), 0)::float8,
                COALESCE(AVG(u.latency_ms), 0)::float8,
                {CACHE_READ_SUM}, {CACHE_WRITE_SUM}
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz
             GROUP BY u.requested_model
             ORDER BY COUNT(*) DESC, SUM({total}) DESC"
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| {
            Ok(ModelUsageRow {
                model: r.try_get(0)?,
                requests: unsigned(r.try_get(1)?),
                errors: unsigned(r.try_get(2)?),
                prompt_tokens: unsigned(r.try_get(3)?),
                completion_tokens: unsigned(r.try_get(4)?),
                total_tokens: unsigned(r.try_get(5)?),
                cost_usd: r.try_get(6)?,
                avg_latency_ms: r.try_get(7)?,
                cache_read_input_tokens: optional_count(r, 8)?,
                cache_write_input_tokens: optional_count(r, 9)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

        let by_provider = sqlx::query(&format!(
            "SELECT u.resolved_provider, COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({total}), 0)::bigint,
                COALESCE(SUM(u.cost_usd), 0)::float8,
                COALESCE(AVG(u.latency_ms), 0)::float8,
                {CACHE_READ_SUM}, {CACHE_WRITE_SUM}
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz
             GROUP BY u.resolved_provider
             ORDER BY COUNT(*) DESC"
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| {
            Ok(ProviderUsageRow {
                provider: r.try_get(0)?,
                requests: unsigned(r.try_get(1)?),
                errors: unsigned(r.try_get(2)?),
                total_tokens: unsigned(r.try_get(3)?),
                cost_usd: r.try_get(4)?,
                avg_latency_ms: r.try_get(5)?,
                cache_read_input_tokens: optional_count(r, 6)?,
                cache_write_input_tokens: optional_count(r, 7)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

        let by_account = sqlx::query(&format!(
            "SELECT u.virtual_key_id, COALESCE(NULLIF(u.virtual_key_name, ''), 'master/anon') AS account_name,
                COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({input}), 0)::bigint,
                COALESCE(SUM(u.completion_tokens), 0)::bigint,
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND} THEN {input} ELSE 0 END), 0)::bigint,
                COALESCE(SUM({total}), 0)::bigint,
                COALESCE(SUM(u.cost_usd), 0)::float8,
                COALESCE(AVG(u.latency_ms), 0)::float8,
                {CACHE_READ_SUM}, {CACHE_WRITE_SUM}
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz
             GROUP BY u.virtual_key_id, account_name
             ORDER BY COUNT(*) DESC, SUM({total}) DESC"
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| {
            let requests = unsigned(r.try_get(2)?);
            let errors = unsigned(r.try_get(3)?);
            Ok(AccountUsageRow {
                account_id: r.try_get(0)?,
                account_name: r.try_get(1)?,
                requests,
                errors,
                error_rate: if requests > 0 {
                    errors as f64 / requests as f64
                } else {
                    0.0
                },
                prompt_tokens: unsigned(r.try_get(4)?),
                completion_tokens: unsigned(r.try_get(5)?),
                embedding_tokens: unsigned(r.try_get(6)?),
                total_tokens: unsigned(r.try_get(7)?),
                cost_usd: r.try_get(8)?,
                avg_latency_ms: r.try_get(9)?,
                cache_read_input_tokens: optional_count(r, 10)?,
                cache_write_input_tokens: optional_count(r, 11)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

        let by_upstream_key = self.query_upstream_key_stats(&since).await?;
        let most_failing_key = by_upstream_key.iter().find(|r| r.is_most_failing).cloned();

        let hourly = window_hours <= 48;
        let bucket = bucket_expr(self.timescale, hourly, "u.\"timestamp\"");
        let timeseries = sqlx::query(&format!(
            "SELECT {bucket} AS bucket, {columns}
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz
             GROUP BY bucket ORDER BY bucket ASC",
            columns = bucket_columns()
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?
        .iter()
        .map(bucket_row)
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

        Ok(UsageSummary {
            window_hours,
            total_requests: unsigned(totals.try_get(0)?),
            error_requests: unsigned(totals.try_get(1)?),
            fallback_requests: unsigned(totals.try_get(2)?),
            prompt_tokens: unsigned(totals.try_get(3)?),
            completion_tokens: unsigned(totals.try_get(4)?),
            embedding_tokens: unsigned(totals.try_get(5)?),
            embedding_requests: unsigned(totals.try_get(6)?),
            total_tokens: unsigned(totals.try_get(7)?),
            total_cost_usd: totals.try_get(8)?,
            avg_latency_ms: totals.try_get(9)?,
            avg_ttft_ms: totals.try_get(10)?,
            cache_read_input_tokens: optional_count(&totals, 11)?,
            cache_write_input_tokens: optional_count(&totals, 12)?,
            by_model,
            by_provider,
            by_account,
            by_upstream_key,
            most_failing_key,
            timeseries,
        })
    }

    // -- upstream key stats --------------------------------------------------

    pub async fn get_upstream_key_failure_stats(
        &self,
        hours: u32,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        let window = hours.clamp(1, 24 * 90);
        self.query_upstream_key_stats(&since_rfc3339(window)).await
    }

    async fn query_upstream_key_stats(
        &self,
        since: &str,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        #[derive(Default)]
        struct Acc {
            attempts: u64,
            attempt_errors: u64,
            rate_limit_errors: u64,
            auth_errors: u64,
            server_errors: u64,
            attempt_latency_sum: f64,
            requests: u64,
            request_errors: u64,
            prompt_tokens: u64,
            completion_tokens: u64,
            embedding_tokens: u64,
            total_tokens: u64,
            cost_usd: f64,
            request_latency_sum: f64,
            last_error_status: Option<u16>,
            last_error_at: Option<String>,
        }
        let mut map: HashMap<(String, String), Acc> = HashMap::new();
        let pool = self.pool();
        let klabel = "COALESCE(NULLIF(a.key_label, ''), '(untracked)')";

        let attempts = sqlx::query(&format!(
            "SELECT a.provider, {klabel} AS klabel, COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.status_code = 429 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.status_code IN (401, 403) THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} AND COALESCE(a.status_code, 0) NOT IN (429, 401, 403) THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(a.latency_ms), 0)::float8,
                {last_err}
             FROM logs.llm_provider_attempts a
             WHERE a.\"timestamp\" >= $1::text::timestamptz
             GROUP BY a.provider, klabel",
            last_err = ts_out(&format!(
                "MAX(CASE WHEN a.outcome {FAILED_OUTCOME} THEN a.\"timestamp\" END)"
            )),
        ))
        .bind(since)
        .fetch_all(pool)
        .await?;
        for row in &attempts {
            let entry = map
                .entry((row.try_get(0)?, row.try_get(1)?))
                .or_default();
            entry.attempts = unsigned(row.try_get(2)?);
            entry.attempt_errors = unsigned(row.try_get(3)?);
            entry.rate_limit_errors = unsigned(row.try_get(4)?);
            entry.auth_errors = unsigned(row.try_get(5)?);
            entry.server_errors = unsigned(row.try_get(6)?);
            entry.attempt_latency_sum = row.try_get(7)?;
            entry.last_error_at = row.try_get(8)?;
        }

        // Latest failing status per (provider, key)
        let statuses = sqlx::query(&format!(
            "SELECT DISTINCT ON (a.provider, {klabel}) a.provider, {klabel} AS klabel, a.status_code::bigint
             FROM logs.llm_provider_attempts a
             WHERE a.\"timestamp\" >= $1::text::timestamptz
               AND a.outcome {FAILED_OUTCOME} AND a.status_code IS NOT NULL
             ORDER BY a.provider, {klabel}, a.\"timestamp\" DESC, a.id DESC"
        ))
        .bind(since)
        .fetch_all(pool)
        .await?;
        for row in &statuses {
            let key = (row.try_get::<String, _>(0)?, row.try_get::<String, _>(1)?);
            if let Some(entry) = map.get_mut(&key) {
                entry.last_error_status = Some(row.try_get::<i64, _>(2)?.clamp(0, 999) as u16);
            }
        }

        let input = reported_input();
        let total = reported_total();
        let requests = sqlx::query(&format!(
            "SELECT u.resolved_provider, COALESCE(NULLIF(u.upstream_key_label, ''), '(untracked)') AS klabel,
                COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN u.status_code >= 400 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM({input}), 0)::bigint,
                COALESCE(SUM(u.completion_tokens), 0)::bigint,
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND} THEN {input} ELSE 0 END), 0)::bigint,
                COALESCE(SUM({total}), 0)::bigint,
                COALESCE(SUM(u.cost_usd), 0)::float8,
                COALESCE(SUM(u.latency_ms), 0)::float8
             FROM logs.llm_usage_logs u
             WHERE u.\"timestamp\" >= $1::text::timestamptz AND u.resolved_provider <> ''
             GROUP BY u.resolved_provider, klabel"
        ))
        .bind(since)
        .fetch_all(pool)
        .await?;
        for row in &requests {
            let entry = map
                .entry((row.try_get(0)?, row.try_get(1)?))
                .or_default();
            entry.requests = unsigned(row.try_get(2)?);
            entry.request_errors = unsigned(row.try_get(3)?);
            entry.prompt_tokens = unsigned(row.try_get(4)?);
            entry.completion_tokens = unsigned(row.try_get(5)?);
            entry.embedding_tokens = unsigned(row.try_get(6)?);
            entry.total_tokens = unsigned(row.try_get(7)?);
            entry.cost_usd = row.try_get(8)?;
            entry.request_latency_sum = row.try_get(9)?;
        }

        let mut rows: Vec<UpstreamKeyUsageRow> = map
            .into_iter()
            .map(|((provider, key_label), acc)| {
                let error_count = acc.attempt_errors.max(acc.request_errors);
                let denominator = if acc.attempts > 0 {
                    acc.attempts
                } else {
                    acc.requests
                };
                let error_rate = if denominator > 0 {
                    error_count as f64 / denominator as f64
                } else {
                    0.0
                };
                let avg_latency_ms = if acc.attempts > 0 {
                    acc.attempt_latency_sum / acc.attempts as f64
                } else if acc.requests > 0 {
                    acc.request_latency_sum / acc.requests as f64
                } else {
                    0.0
                };
                UpstreamKeyUsageRow {
                    provider,
                    key_label,
                    attempts: acc.attempts,
                    attempt_errors: acc.attempt_errors,
                    rate_limit_errors: acc.rate_limit_errors,
                    auth_errors: acc.auth_errors,
                    server_errors: acc.server_errors,
                    requests: acc.requests,
                    request_errors: acc.request_errors,
                    error_count,
                    error_rate,
                    error_rank: None,
                    is_most_failing: false,
                    prompt_tokens: acc.prompt_tokens,
                    completion_tokens: acc.completion_tokens,
                    embedding_tokens: acc.embedding_tokens,
                    total_tokens: acc.total_tokens,
                    cost_usd: acc.cost_usd,
                    avg_latency_ms,
                    last_error_status: acc.last_error_status,
                    last_error_at: acc.last_error_at,
                }
            })
            .collect();

        let denominator = |row: &UpstreamKeyUsageRow| {
            if row.attempts > 0 {
                row.attempts
            } else {
                row.requests
            }
        };
        let mut failing: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.error_count > 0)
            .map(|(index, _)| index)
            .collect();
        failing.sort_by(|&a, &b| {
            let (ra, rb) = (&rows[a], &rows[b]);
            rb.error_count
                .cmp(&ra.error_count)
                .then_with(|| rb.error_rate.total_cmp(&ra.error_rate))
                .then_with(|| denominator(rb).cmp(&denominator(ra)))
                .then_with(|| ra.provider.cmp(&rb.provider))
                .then_with(|| ra.key_label.cmp(&rb.key_label))
        });
        for (rank_index, row_index) in failing.into_iter().enumerate() {
            let rank = (rank_index + 1) as u32;
            rows[row_index].error_rank = Some(rank);
            rows[row_index].is_most_failing = rank == 1;
        }
        rows.sort_by(|a, b| {
            b.error_count
                .cmp(&a.error_count)
                .then_with(|| b.error_rate.total_cmp(&a.error_rate))
                .then_with(|| b.total_tokens.cmp(&a.total_tokens))
                .then_with(|| denominator(b).cmp(&denominator(a)))
                .then_with(|| a.provider.cmp(&b.provider))
                .then_with(|| a.key_label.cmp(&b.key_label))
        });
        Ok(rows)
    }

    // -- time series ---------------------------------------------------------

    pub async fn get_usage_timeseries(
        &self,
        filter: &UsageTimeSeriesFilter,
    ) -> anyhow::Result<UsageTimeSeries> {
        let window_hours = filter.hours.unwrap_or(24).clamp(1, 24 * 90);
        let since = since_rfc3339(window_hours);
        let hourly = window_hours <= 48;
        let pool = self.pool();
        let account = trimmed(&filter.account_id);
        let provider = trimmed(&filter.provider);
        let gateway = trimmed(&filter.gateway);

        if let Some(key_label) = trimmed(&filter.key_label) {
            let mut map: BTreeMap<String, TimeSeriesBucket> = BTreeMap::new();

            // Attempts per bucket, including failed attempts before a fallback.
            let mut binds = Binds::default();
            let mut clauses = vec![format!("a.\"timestamp\" >= {}", binds.time(since.clone()))];
            if key_label == "(untracked)" {
                clauses.push("(a.key_label IS NULL OR a.key_label = '')".to_owned());
            } else {
                clauses.push(format!("a.key_label = {}", binds.text(key_label)));
            }
            if let Some(provider) = provider {
                clauses.push(format!("a.provider = {}", binds.text(provider)));
            }
            if let Some(gateway) = gateway {
                let since_ref = binds.time(since.clone());
                clauses.push(format!(
                    "EXISTS (SELECT 1 FROM logs.llm_usage_logs l WHERE l.request_id = a.request_id
                       AND l.\"timestamp\" >= {since_ref} - INTERVAL '1 day' AND l.gateway = {})",
                    binds.text(gateway)
                ));
            }
            let bucket = bucket_expr(self.timescale, hourly, "a.\"timestamp\"");
            let sql = format!(
                "SELECT {bucket} AS bucket, COUNT(*)::bigint,
                    COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} THEN 1 ELSE 0 END), 0)::bigint
                 FROM logs.llm_provider_attempts a WHERE {}
                 GROUP BY bucket ORDER BY bucket ASC",
                clauses.join(" AND ")
            );
            for row in bound(&sql, &binds.0).fetch_all(pool).await? {
                let label: String = row.try_get(0)?;
                let entry = map
                    .entry(label.clone())
                    .or_insert_with(|| bucket_from(label));
                entry.requests = unsigned(row.try_get(1)?);
                entry.errors = unsigned(row.try_get(2)?);
            }

            // Token, cost and request metrics from the usage log.
            let mut binds = Binds::default();
            let mut clauses = vec![format!("u.\"timestamp\" >= {}", binds.time(since))];
            if key_label == "(untracked)" {
                clauses.push("(u.upstream_key_label IS NULL OR u.upstream_key_label = '')".to_owned());
            } else {
                clauses.push(format!("u.upstream_key_label = {}", binds.text(key_label)));
            }
            if let Some(provider) = provider {
                clauses.push(format!("u.resolved_provider = {}", binds.text(provider)));
            }
            if let Some(gateway) = gateway {
                clauses.push(format!("u.gateway = {}", binds.text(gateway)));
            }
            let bucket = bucket_expr(self.timescale, hourly, "u.\"timestamp\"");
            let sql = format!(
                "SELECT {bucket} AS bucket, {columns}
                 FROM logs.llm_usage_logs u WHERE {}
                 GROUP BY bucket ORDER BY bucket ASC",
                clauses.join(" AND "),
                columns = bucket_columns()
            );
            for row in bound(&sql, &binds.0).fetch_all(pool).await? {
                let parsed = bucket_row(&row)?;
                let entry = map
                    .entry(parsed.bucket.clone())
                    .or_insert_with(|| bucket_from(parsed.bucket.clone()));
                if entry.requests == 0 {
                    entry.requests = parsed.requests;
                }
                if entry.errors == 0 {
                    entry.errors = parsed.errors;
                }
                entry.prompt_tokens = parsed.prompt_tokens;
                entry.completion_tokens = parsed.completion_tokens;
                entry.embedding_tokens = parsed.embedding_tokens;
                entry.tokens = parsed.tokens;
                entry.cost_usd = parsed.cost_usd;
            }
            return Ok(UsageTimeSeries {
                window_hours,
                buckets: map.into_values().collect(),
            });
        }

        let mut binds = Binds::default();
        let mut clauses = vec![format!("u.\"timestamp\" >= {}", binds.time(since))];
        if let Some(account) = account {
            if account == "__master__" || account == "none" {
                clauses.push("u.virtual_key_id IS NULL".to_owned());
            } else {
                clauses.push(format!("u.virtual_key_id = {}", binds.text(account)));
            }
        }
        if let Some(provider) = provider {
            clauses.push(format!("u.resolved_provider = {}", binds.text(provider)));
        }
        if let Some(gateway) = gateway {
            clauses.push(format!("u.gateway = {}", binds.text(gateway)));
        }
        let bucket = bucket_expr(self.timescale, hourly, "u.\"timestamp\"");
        let sql = format!(
            "SELECT {bucket} AS bucket, {columns}
             FROM logs.llm_usage_logs u WHERE {}
             GROUP BY bucket ORDER BY bucket ASC",
            clauses.join(" AND "),
            columns = bucket_columns()
        );
        let buckets = bound(&sql, &binds.0)
            .fetch_all(pool)
            .await?
            .iter()
            .map(bucket_row)
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(UsageTimeSeries {
            window_hours,
            buckets,
        })
    }

    // -- key pool stats ------------------------------------------------------

    pub async fn get_key_pool_stats(&self, hours: u32) -> anyhow::Result<KeyPoolStats> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since = since_rfc3339(window_hours);
        let hourly = window_hours <= 48;
        let bucket_name: &'static str = if hourly { "hour" } else { "day" };
        let bucket = bucket_expr(self.timescale, hourly, "a.\"timestamp\"");
        let pool = self.pool();

        let rows = sqlx::query(&format!(
            "SELECT a.key_label, {bucket} AS bucket,
                COUNT(*)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome = 'success' THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} AND a.status_code = 429 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} AND a.status_code IN (401, 403) THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(CASE WHEN a.outcome {FAILED_OUTCOME} AND a.status_code >= 500 THEN 1 ELSE 0 END), 0)::bigint,
                COALESCE(SUM(a.latency_ms), 0)::float8,
                {last_used}
             FROM logs.llm_provider_attempts a
             WHERE a.key_label LIKE 'pool:%' AND a.\"timestamp\" >= $1::text::timestamptz
             GROUP BY a.key_label, bucket
             ORDER BY bucket",
            last_used = ts_out("MAX(a.\"timestamp\")"),
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?;

        let mut keys: BTreeMap<String, (KeyPoolKeyStat, f64)> = BTreeMap::new();
        let mut series = Vec::new();
        for row in &rows {
            let label: String = row.try_get(0)?;
            let bucket_key: String = row.try_get(1)?;
            let counts: Vec<u64> = (2..=7usize)
                .map(|i| row.try_get::<i64, _>(i).map(unsigned))
                .collect::<Result<_, _>>()?;
            let latency_sum: f64 = row.try_get(8)?;
            let last_ts: Option<String> = row.try_get(9)?;
            let Some((pool_name, key_index)) = parse_pool_key_label(&label) else {
                continue;
            };
            series.push(KeyPoolSeriesPoint {
                bucket: bucket_key,
                pool: pool_name.to_owned(),
                key_index,
                requests: counts[0],
                success: counts[1],
                errors: counts[2],
            });
            let (stat, latency) = keys.entry(label.clone()).or_insert_with(|| {
                (
                    KeyPoolKeyStat {
                        pool: pool_name.to_owned(),
                        key_index,
                        key_label: label.clone(),
                        ..Default::default()
                    },
                    0.0,
                )
            });
            stat.requests += counts[0];
            stat.success += counts[1];
            stat.errors += counts[2];
            stat.rate_limited += counts[3];
            stat.auth_errors += counts[4];
            stat.server_errors += counts[5];
            *latency += latency_sum;
            if last_ts > stat.last_used_at {
                stat.last_used_at = last_ts;
            }
        }

        let last_errors = sqlx::query(&format!(
            "SELECT DISTINCT ON (a.key_label) a.key_label, a.status_code::bigint, {ts}
             FROM logs.llm_provider_attempts a
             WHERE a.key_label LIKE 'pool:%' AND a.\"timestamp\" >= $1::text::timestamptz
               AND a.outcome {FAILED_OUTCOME}
             ORDER BY a.key_label, a.\"timestamp\" DESC, a.id DESC",
            ts = ts_out("a.\"timestamp\""),
        ))
        .bind(&since)
        .fetch_all(pool)
        .await?;
        for row in &last_errors {
            let label: String = row.try_get(0)?;
            if let Some((stat, _)) = keys.get_mut(&label) {
                stat.last_error_status = row
                    .try_get::<Option<i64>, _>(1)?
                    .and_then(|status| u16::try_from(status).ok());
                stat.last_error_at = row.try_get(2)?;
            }
        }

        let mut keys: Vec<KeyPoolKeyStat> = keys
            .into_values()
            .map(|(mut stat, latency)| {
                if stat.requests > 0 {
                    stat.avg_latency_ms = latency / stat.requests as f64;
                }
                stat
            })
            .collect();
        keys.sort_by(|a, b| a.pool.cmp(&b.pool).then(a.key_index.cmp(&b.key_index)));
        Ok(KeyPoolStats {
            window_hours,
            bucket: bucket_name,
            keys,
            series,
        })
    }
}

/// Split `pool:<name>/<n>` into `(name, n - 1)`.
fn parse_pool_key_label(label: &str) -> Option<(&str, usize)> {
    let (name, n) = label.strip_prefix("pool:")?.rsplit_once('/')?;
    let n: usize = n.parse().ok()?;
    (!name.is_empty() && n > 0).then(|| (name, n - 1))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn usage_where_numbers_placeholders_and_validates() {
        let (sql, binds) = usage_where(&UsageLogFilter {
            gateway: Some(" chat ".into()),
            model: Some("m".into()),
            status_class: Some("errors".into()),
            from: Some("2026-01-01".into()),
            ..Default::default()
        })
        .unwrap();
        assert!(sql.starts_with("WHERE u.gateway = $1::text AND u.requested_model = $2::text"));
        assert!(sql.contains("u.status_code >= 400"));
        assert!(sql.contains("u.\"timestamp\" >= $3::text::timestamptz"));
        assert_eq!(binds.0.len(), 3);
        assert_eq!(binds.0[0], Bind::Text("chat".into()));

        let (sql, binds) = usage_where(&UsageLogFilter::default()).unwrap();
        assert!(sql.is_empty() && binds.0.is_empty());

        assert!(matches!(
            usage_where(&UsageLogFilter {
                split_parent_id: Some("bad id".into()),
                ..Default::default()
            }),
            Err(UsageQueryError::InvalidFilter(_))
        ));
        assert!(matches!(
            usage_where(&UsageLogFilter {
                to: Some("not a time".into()),
                ..Default::default()
            }),
            Err(UsageQueryError::InvalidFilter(_))
        ));
    }

    #[test]
    fn bucket_expression_uses_timescale_only_when_available() {
        let hourly = bucket_expr(true, true, "t");
        assert!(hourly.contains("time_bucket(INTERVAL '1 hour'"));
        assert!(hourly.contains("YYYY-MM-DD\"T\"HH24"));
        let daily = bucket_expr(false, false, "t");
        assert!(daily.contains("date_trunc('day'"));
        assert!(!daily.contains("time_bucket"));
    }

    #[test]
    fn parses_pool_labels() {
        assert_eq!(parse_pool_key_label("pool:openai/1"), Some(("openai", 0)));
        assert_eq!(parse_pool_key_label("pool:a/b/3"), Some(("a/b", 2)));
        assert_eq!(parse_pool_key_label("pool:openai/0"), None);
        assert_eq!(parse_pool_key_label("key#1"), None);
    }
}
