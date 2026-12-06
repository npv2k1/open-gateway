//! Efficient daily SQL aggregates over `llm_usage_logs` for cost forecasting.

use super::Storage;
use rusqlite::params;

#[derive(Debug, Clone)]
pub struct DailyCostRow {
    pub day: String,
    pub cost_usd: f64,
    pub saved_cost_usd: f64,
    pub requests: u64,
}

#[derive(Debug, Clone)]
pub struct DimensionDailyCostRow {
    pub id: String,
    pub label: String,
    pub day: String,
    pub cost_usd: f64,
    pub saved_cost_usd: f64,
    pub requests: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForecastDimension {
    Gateway,
    Combo,
    Provider,
    VirtualKey,
}

// Storage adds saved_cost_usd to existing databases before serving forecast queries.
const SAVINGS_SQL: &str = "COALESCE(saved_cost_usd, 0.0) + COALESCE(CAST(json_extract(prompt_cache_json, '$.cache_savings_estimate_usd') AS REAL), 0.0)";

impl Storage {
    /// Aggregate daily totals in UTC (`YYYY-MM-DD`) across `[from_day, to_day]` inclusive.
    pub fn daily_cost_totals(
        &self,
        from_day: &str,
        to_day: &str,
    ) -> anyhow::Result<Vec<DailyCostRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let sql = format!(
            "SELECT substr(timestamp, 1, 10) AS day,
                    COALESCE(SUM(cost_usd), 0.0) AS cost_usd,
                    COALESCE(SUM({SAVINGS_SQL}), 0.0) AS saved_cost_usd,
                    COUNT(*) AS requests
             FROM llm_usage_logs
             WHERE substr(timestamp, 1, 10) >= ?1 AND substr(timestamp, 1, 10) <= ?2
               AND request_id NOT GLOB ?3 AND request_id NOT GLOB ?4
             GROUP BY day
             ORDER BY day ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(
                params![
                    from_day,
                    to_day,
                    format!("{}*", crate::arena::REQUEST_PREFIX),
                    format!(
                        "{}{}*",
                        crate::llm::split::CHILD_PREFIX,
                        crate::arena::REQUEST_PREFIX
                    )
                ],
                |row| {
                    Ok(DailyCostRow {
                        day: row.get(0)?,
                        cost_usd: row.get(1)?,
                        saved_cost_usd: row.get(2)?,
                        requests: row.get::<_, i64>(3)? as u64,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Aggregate daily spend in UTC by a single breakdown dimension (`gateway`, `combo`,
    /// `provider`, `virtual_key`) across `[from_day, to_day]` inclusive.
    pub fn daily_cost_by_dimension(
        &self,
        dimension: ForecastDimension,
        from_day: &str,
        to_day: &str,
    ) -> anyhow::Result<Vec<DimensionDailyCostRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;

        let (id_expr, label_expr, extra_where) = match dimension {
            ForecastDimension::Gateway => (
                "CASE WHEN gateway = '' THEN 'llm' ELSE gateway END",
                "CASE WHEN gateway = '' THEN 'llm' ELSE gateway END",
                "",
            ),
            ForecastDimension::Combo => ("requested_model", "requested_model", ""),
            ForecastDimension::Provider => (
                "CASE WHEN resolved_provider = '' THEN '(none)' ELSE resolved_provider END",
                "CASE WHEN resolved_provider = '' THEN '(none)' ELSE resolved_provider END",
                "",
            ),
            ForecastDimension::VirtualKey => (
                "COALESCE(NULLIF(virtual_key_id, ''), '')",
                "COALESCE(NULLIF(virtual_key_name, ''), NULLIF(virtual_key_id, ''), 'master / anonymous')",
                "AND virtual_key_id IS NOT NULL AND virtual_key_id != ''",
            ),
        };

        let sql = format!(
            "SELECT {id_expr} AS dim_id,
                    {label_expr} AS dim_label,
                    substr(timestamp, 1, 10) AS day,
                    COALESCE(SUM(cost_usd), 0.0) AS cost_usd,
                    COALESCE(SUM({SAVINGS_SQL}), 0.0) AS saved_cost_usd,
                    COUNT(*) AS requests
             FROM llm_usage_logs
             WHERE substr(timestamp, 1, 10) >= ?1
               AND substr(timestamp, 1, 10) <= ?2
               AND request_id NOT GLOB ?3 AND request_id NOT GLOB ?4
               {extra_where}
             GROUP BY dim_id, dim_label, day
             ORDER BY day ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(
                params![
                    from_day,
                    to_day,
                    format!("{}*", crate::arena::REQUEST_PREFIX),
                    format!(
                        "{}{}*",
                        crate::llm::split::CHILD_PREFIX,
                        crate::arena::REQUEST_PREFIX
                    )
                ],
                |row| {
                    Ok(DimensionDailyCostRow {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        day: row.get(2)?,
                        cost_usd: row.get(3)?,
                        saved_cost_usd: row.get(4)?,
                        requests: row.get::<_, i64>(5)? as u64,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
