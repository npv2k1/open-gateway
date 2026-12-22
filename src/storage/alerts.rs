//! SQLite persistence and error-rate helpers for alert events.

use super::Storage;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct NewAlertEvent {
    pub at: String,
    pub kind: String,
    pub subject: String,
    pub status: String,
    pub message: String,
    pub channels: Vec<String>,
    pub delivery_result: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertEventRow {
    pub id: i64,
    pub at: String,
    pub kind: String,
    pub subject: String,
    pub status: String,
    pub message: String,
    pub channels: Vec<String>,
    pub delivery_result: String,
}

#[derive(Debug, Clone)]
pub struct GatewayErrorRateStat {
    pub gateway: String,
    pub total_requests: u64,
    pub error_requests: u64,
}

impl Storage {
    pub fn insert_alert_event(&self, event: &NewAlertEvent) -> anyhow::Result<i64> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.insert_alert_event(event));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let channels_json = serde_json::to_string(&event.channels)?;
        conn.execute(
            "INSERT INTO alert_events (at, kind, subject, status, message, channels, delivery_result)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                event.at,
                event.kind,
                event.subject,
                event.status,
                event.message,
                channels_json,
                event.delivery_result,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_alert_events(&self, limit: u32) -> anyhow::Result<Vec<AlertEventRow>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.list_alert_events(limit));
        }
        let capped = limit.clamp(1, 500) as i64;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, at, kind, subject, status, message, channels, delivery_result
             FROM alert_events
             ORDER BY id DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![capped], |row| {
                let channels_raw: String = row.get(6)?;
                let channels: Vec<String> = serde_json::from_str(&channels_raw).unwrap_or_default();
                Ok(AlertEventRow {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    kind: row.get(2)?,
                    subject: row.get(3)?,
                    status: row.get(4)?,
                    message: row.get(5)?,
                    channels,
                    delivery_result: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn gateway_error_rate_stats(
        &self,
        window_secs: u64,
    ) -> anyhow::Result<Vec<GatewayErrorRateStat>> {
        let secs = window_secs.clamp(1, 30 * 86400) as i64;
        let cutoff = (Utc::now() - Duration::seconds(secs)).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT CASE WHEN gateway = '' THEN 'llm' ELSE gateway END AS gw,
                    COUNT(*) AS total_cnt,
                    SUM(CASE WHEN status_code >= 400 OR (error_message IS NOT NULL AND error_message != '') THEN 1 ELSE 0 END) AS err_cnt
             FROM llm_usage_logs
             WHERE timestamp >= ?1 AND request_id NOT GLOB ?2 AND request_id NOT GLOB ?3
               AND (resolved_provider != 'cache' OR saved_cost_usd IS NULL)
             GROUP BY gw",
        )?;
        let stats = stmt
            .query_map(
                params![
                    cutoff,
                    format!("{}*", crate::arena::REQUEST_PREFIX),
                    format!("{}*", crate::llm::split::CHILD_PREFIX)
                ],
                |row| {
                    let total: i64 = row.get(1)?;
                    let errs: i64 = row.get(2)?;
                    Ok(GatewayErrorRateStat {
                        gateway: row.get(0)?,
                        total_requests: total.max(0) as u64,
                        error_requests: errs.max(0) as u64,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(stats)
    }
}
