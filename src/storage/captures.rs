//! SQLite storage for full request/response & attempt captures (`captures` + `capture_parts`).

use super::Storage;
use anyhow::Context;
use base64::Engine;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturePartRecord {
    pub seq: i64,
    pub kind: String,
    pub attempt_no: u32,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub status: Option<u16>,
    pub headers_json: String,
    /// Raw uncompressed UTF-8 or base64-encoded binary view for API/JSON responses
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub body_bytes: Vec<u8>,
    pub body_mime: String,
    pub truncated: bool,
}

impl CapturePartRecord {
    pub fn body_text(&self) -> String {
        if self.body_bytes.is_empty() {
            return String::new();
        }
        let mime = self.body_mime.to_ascii_lowercase();
        if mime.starts_with("audio/")
            || mime.starts_with("image/")
            || mime.starts_with("video/")
            || mime == "application/octet-stream"
        {
            return base64::engine::general_purpose::STANDARD.encode(&self.body_bytes);
        }
        String::from_utf8_lossy(&self.body_bytes).into_owned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSummary {
    pub id: String,
    pub request_id: String,
    pub created_at: String,
    pub gateway: String,
    pub combo: String,
    pub virtual_key_id: Option<String>,
    pub status: u16,
    pub latency_ms: f64,
    pub fallback_count: u32,
    pub size_bytes: u64,
    pub truncated: bool,
    pub session_id: Option<String>,
    #[serde(default)]
    pub attempt_count: u32,
    #[serde(default)]
    pub traffic_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_parent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureDetail {
    #[serde(flatten)]
    pub summary: CaptureSummary,
    pub parts: Vec<CapturePartDetail>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturePartDetail {
    pub seq: i64,
    pub kind: String,
    pub attempt_no: u32,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub status: Option<u16>,
    pub headers: serde_json::Value,
    pub body: String,
    pub body_json: Option<serde_json::Value>,
    pub body_mime: String,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct CaptureRecordInput {
    pub summary: CaptureSummary,
    pub parts: Vec<CapturePartRecord>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CaptureFilter {
    pub session_id: Option<String>,
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub vk: Option<String>,
    pub status: Option<String>,
    #[serde(default, alias = "type")]
    pub traffic_type: Option<String>,
    #[serde(default)]
    pub split_parent_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub q: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureListPage {
    pub items: Vec<CaptureSummary>,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub storage_bytes: u64,
    #[serde(default)]
    pub total_count: u64,
}

pub fn compress_body(raw: &[u8]) -> anyhow::Result<Vec<u8>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    zstd::bulk::compress(raw, 3).context("zstd compress failed")
}

pub fn decompress_body(compressed: &[u8]) -> anyhow::Result<Vec<u8>> {
    if compressed.is_empty() {
        return Ok(Vec::new());
    }
    zstd::bulk::decompress(compressed, 64 * 1024 * 1024).context("zstd decompress failed")
}

fn part_record_to_detail(p: CapturePartRecord) -> CapturePartDetail {
    let headers = serde_json::from_str(&p.headers_json).unwrap_or_else(|_| serde_json::json!({}));
    let body = p.body_text();
    let body_json = if p.body_mime.contains("json") && !body.trim().is_empty() {
        serde_json::from_str(&body).ok()
    } else {
        None
    };
    CapturePartDetail {
        seq: p.seq,
        kind: p.kind,
        attempt_no: p.attempt_no,
        provider: p.provider,
        model: p.model,
        status: p.status,
        headers,
        body,
        body_json,
        body_mime: p.body_mime,
        truncated: p.truncated,
    }
}

impl Storage {
    pub fn insert_capture_batch(&self, items: &[CaptureRecordInput]) -> anyhow::Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut prepared = Vec::with_capacity(items.len());
        for item in items {
            let mut total_compressed_bytes = 0u64;
            let mut compressed_parts = Vec::with_capacity(item.parts.len());
            for p in &item.parts {
                let compressed = compress_body(&p.body_bytes)?;
                total_compressed_bytes += compressed.len() as u64;
                compressed_parts.push((p, compressed));
            }
            prepared.push((item, total_compressed_bytes, compressed_parts));
        }

        // Timescale logs backend: captures are written there only (batched, async).
        if let Some(logs) = crate::pg::logs::global() {
            for (item, compressed_bytes, parts) in prepared {
                logs.log_capture(&item.summary, compressed_bytes, parts);
            }
            return Ok(logs.capture_bytes_hint());
        }

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction()?;
        for (item, comp_bytes, parts) in &prepared {
            let s = &item.summary;
            tx.execute(
                "INSERT OR REPLACE INTO captures (
                    id, request_id, created_at, gateway, combo, virtual_key_id,
                    status, latency_ms, fallback_count, size_bytes, truncated, session_id,
                    traffic_type, split_parent_id
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    s.id,
                    s.request_id,
                    s.created_at,
                    s.gateway,
                    s.combo,
                    s.virtual_key_id,
                    s.status as i64,
                    s.latency_ms,
                    s.fallback_count as i64,
                    *comp_bytes as i64,
                    if s.truncated { 1 } else { 0 },
                    s.session_id,
                    s.traffic_type,
                    s.split_parent_id,
                ],
            )?;
            for (p, compressed) in parts {
                tx.execute(
                    "INSERT INTO capture_parts (
                        capture_id, seq, kind, attempt_no, provider, model, status,
                        headers_json, body, body_mime, truncated
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        s.id,
                        p.seq,
                        p.kind,
                        p.attempt_no as i64,
                        p.provider,
                        p.model,
                        p.status.map(|v| v as i64),
                        p.headers_json,
                        compressed,
                        p.body_mime,
                        if p.truncated { 1 } else { 0 },
                    ],
                )?;
            }
        }
        tx.commit()?;

        let total_bytes: i64 = conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM captures",
            [],
            |r| r.get(0),
        )?;
        Ok(total_bytes.max(0) as u64)
    }

    fn build_capture_where(
        filter: &CaptureFilter,
        include_cursor: bool,
    ) -> (String, Vec<rusqlite::types::Value>) {
        let mut clauses = Vec::new();
        let mut values = Vec::new();
        let mut push_param = |v: rusqlite::types::Value| {
            values.push(v);
            format!("?{}", values.len())
        };

        if let Some(session_id) = filter.session_id.as_deref() {
            let p = push_param(rusqlite::types::Value::Text(session_id.to_owned()));
            clauses.push(format!("c.session_id = {p}"));
        }
        if let Some(gw) = filter
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(gw.to_string()));
            clauses.push(format!("c.gateway = {p}"));
        }
        if let Some(combo) = filter
            .combo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(combo.to_string()));
            clauses.push(format!("c.combo = {p}"));
        }
        if let Some(vk) = filter
            .vk
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(vk.to_string()));
            clauses.push(format!("c.virtual_key_id = {p}"));
        }
        if let Some(st) = filter
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match st {
                "2xx" => clauses.push("c.status >= 200 AND c.status < 300".to_string()),
                "4xx" => clauses.push("c.status >= 400 AND c.status < 500".to_string()),
                "5xx" => clauses.push("c.status >= 500".to_string()),
                "errors" => clauses.push("c.status >= 400".to_string()),
                other => {
                    if let Ok(code) = other.parse::<i64>() {
                        let p = push_param(rusqlite::types::Value::Integer(code));
                        clauses.push(format!("c.status = {p}"));
                    }
                }
            }
        }
        if let Some(t) = filter
            .traffic_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(t.to_ascii_lowercase()));
            clauses.push(format!("LOWER(c.traffic_type) = {p}"));
        }
        if let Some(parent_id) = filter
            .split_parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(parent_id.to_string()));
            clauses.push(format!("(c.split_parent_id = {p} OR c.request_id = {p})"));
        }
        if let Some(from) = filter
            .from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(from.to_string()));
            clauses.push(format!("c.created_at >= {p}"));
        }
        if let Some(to) = filter
            .to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = push_param(rusqlite::types::Value::Text(to.to_string()));
            clauses.push(format!("c.created_at <= {p}"));
        }
        if include_cursor {
            if let Some(cursor) = filter
                .cursor
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some((ts, id)) = cursor.split_once('|') {
                    let p_ts = push_param(rusqlite::types::Value::Text(ts.to_string()));
                    let p_id = push_param(rusqlite::types::Value::Text(id.to_string()));
                    clauses.push(format!(
                        "(c.created_at < {p_ts} OR (c.created_at = {p_ts} AND c.id < {p_id}))"
                    ));
                }
            }
        }

        let sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        (sql, values)
    }

    pub fn list_captures(&self, filter: &CaptureFilter) -> anyhow::Result<CaptureListPage> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 200) as usize;
        let q_needle = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase());

        let (where_sql, mut values) = Self::build_capture_where(filter, true);
        let fetch_limit = if q_needle.is_some() { 500 } else { limit + 1 };
        values.push(rusqlite::types::Value::Integer(fetch_limit as i64));
        let limit_idx = values.len();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let sql = format!(
            "SELECT c.id, c.request_id, c.created_at, c.gateway, c.combo, c.virtual_key_id,
                    c.status, c.latency_ms, c.fallback_count, c.size_bytes, c.truncated, c.session_id,
                    (SELECT COUNT(*) FROM capture_parts p WHERE p.capture_id = c.id AND p.kind = 'attempt_request'),
                    c.traffic_type, c.split_parent_id
             FROM captures c
             {where_sql}
             ORDER BY c.created_at DESC, c.id DESC
             LIMIT ?{limit_idx}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
            Ok(CaptureSummary {
                id: r.get(0)?,
                request_id: r.get(1)?,
                created_at: r.get(2)?,
                gateway: r.get(3)?,
                combo: r.get(4)?,
                virtual_key_id: r.get(5)?,
                status: r.get::<_, i64>(6)?.clamp(0, 999) as u16,
                latency_ms: r.get(7)?,
                fallback_count: r.get::<_, i64>(8)?.max(0) as u32,
                size_bytes: r.get::<_, i64>(9)?.max(0) as u64,
                truncated: r.get::<_, i64>(10)? != 0,
                session_id: r.get(11)?,
                attempt_count: r.get::<_, i64>(12)?.max(0) as u32,
                traffic_type: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
                split_parent_id: r.get(14)?,
            })
        })?;

        let mut items = Vec::new();
        for row in rows {
            let summary = row?;
            if let Some(ref needle) = q_needle {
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
                let mut body_match = false;
                if !meta_match {
                    let mut p_stmt = conn.prepare(
                        "SELECT headers_json, body, COALESCE(provider, ''), COALESCE(model, '')
                         FROM capture_parts WHERE capture_id = ?1",
                    )?;
                    let p_iter = p_stmt.query_map(params![summary.id], |pr| {
                        Ok((
                            pr.get::<_, String>(0)?,
                            pr.get::<_, Vec<u8>>(1)?,
                            pr.get::<_, String>(2)?,
                            pr.get::<_, String>(3)?,
                        ))
                    })?;
                    for pr in p_iter {
                        let (hdrs, blob, prov, mdl) = pr?;
                        if hdrs.to_lowercase().contains(needle)
                            || prov.to_lowercase().contains(needle)
                            || mdl.to_lowercase().contains(needle)
                        {
                            body_match = true;
                            break;
                        }
                        if let Ok(raw) = decompress_body(&blob) {
                            if String::from_utf8_lossy(&raw)
                                .to_lowercase()
                                .contains(needle)
                            {
                                body_match = true;
                                break;
                            }
                        }
                    }
                }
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

        let (total_count, storage_bytes): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM captures",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        Ok(CaptureListPage {
            items,
            next_cursor,
            storage_bytes: storage_bytes.max(0) as u64,
            total_count: total_count.max(0) as u64,
        })
    }

    pub fn get_capture(&self, id: &str) -> anyhow::Result<Option<CaptureDetail>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let summary = conn
            .query_row(
                "SELECT c.id, c.request_id, c.created_at, c.gateway, c.combo, c.virtual_key_id,
                        c.status, c.latency_ms, c.fallback_count, c.size_bytes, c.truncated, c.session_id,
                        (SELECT COUNT(*) FROM capture_parts p WHERE p.capture_id = c.id AND p.kind = 'attempt_request'),
                        c.traffic_type, c.split_parent_id
                 FROM captures c WHERE c.id = ?1",
                params![id],
                |r| {
                    Ok(CaptureSummary {
                        id: r.get(0)?,
                        request_id: r.get(1)?,
                        created_at: r.get(2)?,
                        gateway: r.get(3)?,
                        combo: r.get(4)?,
                        virtual_key_id: r.get(5)?,
                        status: r.get::<_, i64>(6)?.clamp(0, 999) as u16,
                        latency_ms: r.get(7)?,
                        fallback_count: r.get::<_, i64>(8)?.max(0) as u32,
                        size_bytes: r.get::<_, i64>(9)?.max(0) as u64,
                        truncated: r.get::<_, i64>(10)? != 0,
                        session_id: r.get(11)?,
                        attempt_count: r.get::<_, i64>(12)?.max(0) as u32,
                        traffic_type: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
                        split_parent_id: r.get(14)?,
                    })
                },
            )
            .optional()?;

        let Some(summary) = summary else {
            return Ok(None);
        };

        let mut p_stmt = conn.prepare(
            "SELECT seq, kind, attempt_no, provider, model, status, headers_json, body, body_mime, truncated
             FROM capture_parts
             WHERE capture_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = p_stmt.query_map(params![id], |r| {
            let blob: Vec<u8> = r.get(7)?;
            Ok((
                CapturePartRecord {
                    seq: r.get(0)?,
                    kind: r.get(1)?,
                    attempt_no: r.get::<_, i64>(2)?.max(0) as u32,
                    provider: r.get(3)?,
                    model: r.get(4)?,
                    status: r.get::<_, Option<i64>>(5)?.map(|v| v.clamp(0, 999) as u16),
                    headers_json: r.get(6)?,
                    body_bytes: Vec::new(),
                    body_mime: r.get(8)?,
                    truncated: r.get::<_, i64>(9)? != 0,
                },
                blob,
            ))
        })?;

        let mut parts = Vec::new();
        for item in rows {
            let (mut rec, blob) = item?;
            rec.body_bytes = decompress_body(&blob).unwrap_or_default();
            parts.push(part_record_to_detail(rec));
        }

        Ok(Some(CaptureDetail { summary, parts }))
    }

    pub fn delete_capture(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        conn.execute(
            "DELETE FROM capture_parts WHERE capture_id = ?1",
            params![id],
        )?;
        let deleted = conn.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }

    pub fn delete_captures_filtered(&self, filter: &CaptureFilter) -> anyhow::Result<usize> {
        let (where_sql, values) = Self::build_capture_where(filter, false);
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction()?;
        let sql_select = format!("SELECT c.id FROM captures c {where_sql}");
        let mut ids = Vec::new();
        {
            let mut stmt = tx.prepare(&sql_select)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
                r.get::<_, String>(0)
            })?;
            for r in rows {
                ids.push(r?);
            }
        }
        let mut deleted = 0usize;
        for id in &ids {
            tx.execute(
                "DELETE FROM capture_parts WHERE capture_id = ?1",
                params![id],
            )?;
            deleted += tx.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn cleanup_captures(
        &self,
        retention_days: u32,
        max_storage_mb: u64,
    ) -> anyhow::Result<(usize, u64)> {
        if let Some(logs) = crate::pg::logs::global() {
            // The logs backend prunes in its background task; report the last known size.
            logs.request_capture_cleanup(retention_days, max_storage_mb);
            return Ok((0, logs.capture_bytes_hint()));
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction()?;
        let mut deleted = 0usize;

        let cutoff =
            (chrono::Utc::now() - chrono::Duration::days(retention_days as i64)).to_rfc3339();
        let mut expired_ids = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id FROM captures WHERE created_at < ?1")?;
            let rows = stmt.query_map(params![cutoff], |r| r.get::<_, String>(0))?;
            for r in rows {
                expired_ids.push(r?);
            }
        }
        for id in &expired_ids {
            tx.execute(
                "DELETE FROM capture_parts WHERE capture_id = ?1",
                params![id],
            )?;
            deleted += tx.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
        }

        let max_bytes = max_storage_mb.saturating_mul(1024 * 1024) as i64;
        let mut total_bytes: i64 = tx.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM captures",
            [],
            |r| r.get(0),
        )?;

        if max_bytes > 0 && total_bytes > max_bytes {
            let mut oldest_stmt =
                tx.prepare("SELECT id, size_bytes FROM captures ORDER BY created_at ASC, id ASC")?;
            let oldest_rows = oldest_stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(oldest_stmt);
            for (id, sz) in oldest_rows {
                if total_bytes <= max_bytes {
                    break;
                }
                tx.execute(
                    "DELETE FROM capture_parts WHERE capture_id = ?1",
                    params![id],
                )?;
                deleted += tx.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
                total_bytes = (total_bytes - sz).max(0);
            }
        }

        tx.commit()?;
        Ok((deleted, total_bytes.max(0) as u64))
    }

    pub fn capture_storage_bytes(&self) -> anyhow::Result<u64> {
        Ok(self.capture_storage_stats()?.1)
    }

    pub fn capture_storage_stats(&self) -> anyhow::Result<(u64, u64)> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let (count, total): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM captures",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((count.max(0) as u64, total.max(0) as u64))
    }
}
