//! Capture reads and maintenance (`captures` + `capture_parts`). Port of
//! `storage/captures.rs`. Part bodies are stored zstd-compressed, like SQLite.

use super::*;
use crate::storage::captures::{
    decompress_body, CaptureDetail, CaptureFilter, CaptureListPage, CapturePartDetail,
    CapturePartRecord, CaptureSummary,
};
use crate::storage::parse_utc_bound;
use sqlx::postgres::PgRow;
use sqlx::Row;

fn summary_select() -> String {
    format!(
        "SELECT c.id, c.request_id, {created} AS created_at, c.gateway, c.combo, c.virtual_key_id,
                c.status::bigint AS status, c.latency_ms, c.fallback_count::bigint AS fallback_count,
                c.size_bytes, c.truncated, c.session_id,
                (SELECT COUNT(*) FROM logs.capture_parts p WHERE p.capture_id = c.id
                   AND p.created_at = c.created_at AND p.kind = 'attempt_request')::bigint AS attempt_count,
                c.traffic_type, c.split_parent_id
         FROM logs.captures c",
        created = ts_out("c.created_at"),
    )
}

fn summary_row(row: &PgRow) -> Result<CaptureSummary, sqlx::Error> {
    Ok(CaptureSummary {
        id: row.try_get("id")?,
        request_id: row.try_get("request_id")?,
        created_at: row.try_get("created_at")?,
        gateway: row.try_get("gateway")?,
        combo: row.try_get("combo")?,
        virtual_key_id: row.try_get("virtual_key_id")?,
        status: row.try_get::<i64, _>("status")?.clamp(0, 999) as u16,
        latency_ms: row.try_get("latency_ms")?,
        fallback_count: row.try_get::<i64, _>("fallback_count")?.max(0) as u32,
        size_bytes: row.try_get::<i64, _>("size_bytes")?.max(0) as u64,
        truncated: row.try_get("truncated")?,
        session_id: row.try_get("session_id")?,
        attempt_count: row.try_get::<i64, _>("attempt_count")?.max(0) as u32,
        traffic_type: row
            .try_get::<Option<String>, _>("traffic_type")?
            .unwrap_or_default(),
        split_parent_id: row.try_get("split_parent_id")?,
    })
}

fn part_detail(record: CapturePartRecord) -> CapturePartDetail {
    let headers =
        serde_json::from_str(&record.headers_json).unwrap_or_else(|_| serde_json::json!({}));
    let body = record.body_text();
    let body_json = if record.body_mime.contains("json") && !body.trim().is_empty() {
        serde_json::from_str(&body).ok()
    } else {
        None
    };
    CapturePartDetail {
        seq: record.seq,
        kind: record.kind,
        attempt_no: record.attempt_no,
        provider: record.provider,
        model: record.model,
        status: record.status,
        headers,
        body,
        body_json,
        body_mime: record.body_mime,
        truncated: record.truncated,
    }
}

/// Conditions (without `WHERE`) over alias `c`; `None` when the filter is empty.
pub(crate) fn capture_where(
    filter: &CaptureFilter,
    include_cursor: bool,
) -> (Option<String>, Binds) {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds = Binds::default();
    let trimmed = |value: &Option<String>| -> Option<String> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    if let Some(session) = filter.session_id.as_deref() {
        clauses.push(format!("c.session_id = {}", binds.text(session)));
    }
    if let Some(gateway) = trimmed(&filter.gateway) {
        clauses.push(format!("c.gateway = {}", binds.text(gateway)));
    }
    if let Some(combo) = trimmed(&filter.combo) {
        clauses.push(format!("c.combo = {}", binds.text(combo)));
    }
    if let Some(vk) = trimmed(&filter.vk) {
        clauses.push(format!("c.virtual_key_id = {}", binds.text(vk)));
    }
    if let Some(status) = trimmed(&filter.status) {
        match status.as_str() {
            "2xx" => clauses.push("c.status >= 200 AND c.status < 300".to_owned()),
            "4xx" => clauses.push("c.status >= 400 AND c.status < 500".to_owned()),
            "5xx" => clauses.push("c.status >= 500".to_owned()),
            "errors" => clauses.push("c.status >= 400".to_owned()),
            other => {
                if let Ok(code) = other.parse::<i64>() {
                    clauses.push(format!("c.status = {}", binds.int(code)));
                }
            }
        }
    }
    if let Some(kind) = trimmed(&filter.traffic_type) {
        clauses.push(format!(
            "LOWER(c.traffic_type) = {}",
            binds.text(kind.to_ascii_lowercase())
        ));
    }
    if let Some(parent) = trimmed(&filter.split_parent_id) {
        let first = binds.text(parent.clone());
        let second = binds.text(parent);
        clauses.push(format!(
            "(c.split_parent_id = {first} OR c.request_id = {second})"
        ));
    }
    if let Some(from) = trimmed(&filter.from).and_then(|v| parse_utc_bound(&v).ok()) {
        clauses.push(format!("c.created_at >= {}", binds.time(from)));
    }
    if let Some(to) = trimmed(&filter.to).and_then(|v| parse_utc_bound(&v).ok()) {
        clauses.push(format!("c.created_at <= {}", binds.time(to)));
    }
    if include_cursor {
        if let Some((ts, id)) = trimmed(&filter.cursor)
            .as_deref()
            .and_then(|cursor| cursor.split_once('|'))
            .filter(|(ts, _)| chrono::DateTime::parse_from_rfc3339(ts).is_ok())
        {
            let ts_a = binds.time(ts);
            let ts_b = binds.time(ts);
            let id = binds.text(id);
            clauses.push(format!(
                "(c.created_at < {ts_a} OR (c.created_at = {ts_b} AND c.id < {id}))"
            ));
        }
    }
    if clauses.is_empty() {
        (None, binds)
    } else {
        (Some(clauses.join(" AND ")), binds)
    }
}

impl PgLogs {
    pub(crate) async fn capture_bytes_query(&self) -> anyhow::Result<u64> {
        Ok(self.capture_storage_stats().await?.1)
    }

    pub async fn capture_storage_stats(&self) -> anyhow::Result<(u64, u64)> {
        let row = sqlx::query(
            "SELECT COUNT(*)::bigint, COALESCE(SUM(size_bytes), 0)::bigint FROM logs.captures",
        )
        .fetch_one(self.pool())
        .await?;
        Ok((
            row.try_get::<i64, _>(0)?.max(0) as u64,
            row.try_get::<i64, _>(1)?.max(0) as u64,
        ))
    }

    pub async fn capture_storage_bytes(&self) -> anyhow::Result<u64> {
        self.capture_bytes_query().await
    }

    pub async fn list_captures(&self, filter: &CaptureFilter) -> anyhow::Result<CaptureListPage> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 200) as usize;
        let needle = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let (conditions, binds) = capture_where(filter, true);
        let where_sql = conditions.map(|c| format!("WHERE {c}")).unwrap_or_default();
        let fetch_limit = if needle.is_some() { 500 } else { limit + 1 };
        let sql = format!(
            "{} {where_sql} ORDER BY c.created_at DESC, c.id DESC LIMIT {fetch_limit}",
            summary_select()
        );
        let rows = bound(&sql, &binds.0).fetch_all(self.pool()).await?;

        let mut items = Vec::new();
        for row in &rows {
            let summary = summary_row(row)?;
            if let Some(needle) = &needle {
                let meta_match = summary.request_id.to_lowercase().contains(needle)
                    || summary.combo.to_lowercase().contains(needle)
                    || summary.gateway.to_lowercase().contains(needle)
                    || summary.traffic_type.to_lowercase().contains(needle)
                    || summary
                        .split_parent_id
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(needle)
                    || summary
                        .virtual_key_id
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(needle);
                let body_match = if meta_match {
                    false
                } else {
                    self.capture_parts_match(&summary, needle).await?
                };
                if !meta_match && !body_match {
                    continue;
                }
            }
            items.push(summary);
            if items.len() > limit {
                break;
            }
        }
        let has_more = items.len() > limit;
        if has_more {
            items.truncate(limit);
        }
        let next_cursor = if has_more {
            items.last().map(|s| format!("{}|{}", s.created_at, s.id))
        } else {
            None
        };
        let (total_count, storage_bytes) = self.capture_storage_stats().await?;
        Ok(CaptureListPage {
            items,
            next_cursor,
            storage_bytes,
            total_count,
        })
    }

    async fn capture_parts_match(
        &self,
        summary: &CaptureSummary,
        needle: &str,
    ) -> anyhow::Result<bool> {
        let rows = sqlx::query(
            "SELECT headers_json, body, COALESCE(provider, '') AS provider, COALESCE(model, '') AS model
             FROM logs.capture_parts
             WHERE capture_id = $1 AND created_at = $2::text::timestamptz",
        )
        .bind(&summary.id)
        .bind(&summary.created_at)
        .fetch_all(self.pool())
        .await?;
        for row in &rows {
            let headers: String = row.try_get("headers_json")?;
            let body: Vec<u8> = row.try_get("body")?;
            let provider: String = row.try_get("provider")?;
            let model: String = row.try_get("model")?;
            if headers.to_lowercase().contains(needle)
                || provider.to_lowercase().contains(needle)
                || model.to_lowercase().contains(needle)
            {
                return Ok(true);
            }
            if let Ok(raw) = decompress_body(&body) {
                if String::from_utf8_lossy(&raw)
                    .to_lowercase()
                    .contains(needle)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub async fn get_capture(&self, id: &str) -> anyhow::Result<Option<CaptureDetail>> {
        let sql = format!(
            "{} WHERE c.id = $1 ORDER BY c.created_at DESC LIMIT 1",
            summary_select()
        );
        let Some(row) = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(self.pool())
            .await?
        else {
            return Ok(None);
        };
        let summary = summary_row(&row)?;
        let parts = sqlx::query(
            "SELECT seq::bigint AS seq, kind, attempt_no::bigint AS attempt_no, provider, model,
                    status::bigint AS status, headers_json, body, body_mime, truncated
             FROM logs.capture_parts
             WHERE capture_id = $1 AND created_at = $2::text::timestamptz
             ORDER BY seq ASC",
        )
        .bind(&summary.id)
        .bind(&summary.created_at)
        .fetch_all(self.pool())
        .await?;
        let mut details = Vec::with_capacity(parts.len());
        for row in &parts {
            let blob: Vec<u8> = row.try_get("body")?;
            details.push(part_detail(CapturePartRecord {
                seq: row.try_get("seq")?,
                kind: row.try_get("kind")?,
                attempt_no: row.try_get::<i64, _>("attempt_no")?.max(0) as u32,
                provider: row.try_get("provider")?,
                model: row.try_get("model")?,
                status: row
                    .try_get::<Option<i64>, _>("status")?
                    .map(|v| v.clamp(0, 999) as u16),
                headers_json: row.try_get("headers_json")?,
                body_bytes: decompress_body(&blob).unwrap_or_default(),
                body_mime: row.try_get("body_mime")?,
                truncated: row.try_get("truncated")?,
            }));
        }
        Ok(Some(CaptureDetail {
            summary,
            parts: details,
        }))
    }

    pub async fn delete_capture(&self, id: &str) -> anyhow::Result<bool> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("DELETE FROM logs.capture_parts WHERE capture_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let deleted = sqlx::query("DELETE FROM logs.captures WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(deleted > 0)
    }

    pub async fn delete_captures_filtered(&self, filter: &CaptureFilter) -> anyhow::Result<usize> {
        let (conditions, binds) = capture_where(filter, false);
        let conditions = conditions.unwrap_or_else(|| "TRUE".to_owned());
        let mut tx = self.pool().begin().await?;
        let parts_sql = format!(
            "DELETE FROM logs.capture_parts p USING logs.captures c
             WHERE p.capture_id = c.id AND p.created_at = c.created_at AND ({conditions})"
        );
        bound(&parts_sql, &binds.0).execute(&mut *tx).await?;
        let captures_sql = format!("DELETE FROM logs.captures c WHERE {conditions}");
        let deleted = bound(&captures_sql, &binds.0)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(deleted as usize)
    }

    /// Delete captures older than `retention_days`, then the oldest ones while the stored
    /// size exceeds `max_storage_mb`. Returns `(deleted, remaining_bytes)`.
    pub async fn cleanup_captures(
        &self,
        retention_days: u32,
        max_storage_mb: u64,
    ) -> anyhow::Result<(usize, u64)> {
        let days = i32::try_from(retention_days.max(1)).unwrap_or(i32::MAX);
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "DELETE FROM logs.capture_parts WHERE created_at < now() - make_interval(days => $1)",
        )
        .bind(days)
        .execute(&mut *tx)
        .await?;
        let mut deleted = sqlx::query(
            "DELETE FROM logs.captures WHERE created_at < now() - make_interval(days => $1)",
        )
        .bind(days)
        .execute(&mut *tx)
        .await?
        .rows_affected() as usize;

        let max_bytes = max_storage_mb.saturating_mul(1024 * 1024) as i64;
        let mut total: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM logs.captures")
                .fetch_one(&mut *tx)
                .await?;
        while max_bytes > 0 && total > max_bytes {
            let oldest = sqlx::query(&format!(
                "SELECT id, size_bytes, {created} AS created_at FROM logs.captures
                 ORDER BY created_at ASC, id ASC LIMIT 500",
                created = ts_out("created_at"),
            ))
            .fetch_all(&mut *tx)
            .await?;
            if oldest.is_empty() {
                break;
            }
            for row in &oldest {
                if total <= max_bytes {
                    break;
                }
                let id: String = row.try_get("id")?;
                let size: i64 = row.try_get("size_bytes")?;
                let created_at: String = row.try_get("created_at")?;
                sqlx::query(
                    "DELETE FROM logs.capture_parts WHERE capture_id = $1 AND created_at = $2::text::timestamptz",
                )
                .bind(&id)
                .bind(&created_at)
                .execute(&mut *tx)
                .await?;
                deleted += sqlx::query(
                    "DELETE FROM logs.captures WHERE id = $1 AND created_at = $2::text::timestamptz",
                )
                .bind(&id)
                .bind(&created_at)
                .execute(&mut *tx)
                .await?
                .rows_affected() as usize;
                total = (total - size).max(0);
            }
        }
        tx.commit().await?;
        self.capture_bytes
            .store(total.max(0) as u64, Ordering::Relaxed);
        Ok((deleted, total.max(0) as u64))
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn capture_where_binds_filters_and_cursor() {
        let (sql, binds) = capture_where(
            &CaptureFilter {
                gateway: Some("gw".into()),
                status: Some("429".into()),
                traffic_type: Some("Chat".into()),
                cursor: Some("2026-12-22T10:00:00.000000+00:00|cap_1".into()),
                ..Default::default()
            },
            true,
        );
        let sql = sql.unwrap();
        assert!(sql.starts_with("c.gateway = $1::text AND c.status = $2::bigint"));
        assert!(sql.contains("LOWER(c.traffic_type) = $3::text"));
        assert!(sql.contains("c.created_at < $4::text::timestamptz"));
        assert_eq!(binds.0.len(), 6);
        assert_eq!(binds.0[2], Bind::Text("chat".into()));

        let (sql, _) = capture_where(&CaptureFilter::default(), true);
        assert!(sql.is_none());
        let (sql, _) = capture_where(
            &CaptureFilter {
                cursor: Some("not-a-time|x".into()),
                ..Default::default()
            },
            true,
        );
        assert!(sql.is_none());
    }
}
