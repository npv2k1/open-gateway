//! Per-combo SLO: success rate, p95 latency and sample count from LLM usage logs,
//! checked against thresholds saved in SQLite.
//!
//! Measurement rules (published to the dashboard through [`SloMethod`]):
//! - One sample per request: the final usage log row of each `request_id` in the window.
//!   Prompt Arena runs and response-cache hits are excluded from upstream health samples.
//!   Failed provider attempts that were followed by a fallback live in
//!   `llm_provider_attempts`, never in this count, so a fallback is not a user-facing error.
//! - A sample succeeds when its final HTTP status is 2xx and no error was recorded
//!   (a stream that broke after the 200 header counts as a failure).
//! - A request belongs to a combo when its `requested_model` equals the combo id or one of
//!   its aliases (case-sensitive, as routing matches them).
//! - p95 uses the nearest-rank method over the end-to-end latency of every sample
//!   (successes and failures): sort ascending, take the value at rank ceil(0.95 × n).

use super::{parse_utc_bound, Storage, UsageQueryError};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Threshold key that applies to every combo without its own row.
pub const DEFAULT_THRESHOLD_KEY: &str = "*";

/// Built-in default used until a default threshold is saved.
pub const BUILTIN_SUCCESS_TARGET_PCT: f64 = 99.0;
pub const BUILTIN_MIN_SAMPLES: u32 = 20;

/// Longest window the SLO report accepts.
pub const SLO_MAX_WINDOW_HOURS: i64 = 24 * 90;

/// Saved SLO threshold for one combo, or for all combos when `combo == "*"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComboSloThreshold {
    pub combo: String,
    /// Minimum success rate in percent (0–100).
    pub success_target_pct: f64,
    /// Maximum p95 latency in milliseconds; `None` means latency is not checked.
    pub p95_target_ms: Option<f64>,
    /// Fewer samples than this reports `insufficient_data` instead of a verdict.
    pub min_samples: u32,
    pub updated_at: Option<String>,
}

impl ComboSloThreshold {
    pub fn builtin_default() -> Self {
        Self {
            combo: DEFAULT_THRESHOLD_KEY.to_string(),
            success_target_pct: BUILTIN_SUCCESS_TARGET_PCT,
            p95_target_ms: None,
            min_samples: BUILTIN_MIN_SAMPLES,
            updated_at: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let combo = self.combo.trim();
        if combo.is_empty() || combo.len() > 256 {
            return Err("combo must be 1-256 characters".into());
        }
        if !self.success_target_pct.is_finite() || !(0.0..=100.0).contains(&self.success_target_pct)
        {
            return Err("success_target_pct must be between 0 and 100".into());
        }
        if let Some(ms) = self.p95_target_ms {
            if !ms.is_finite() || ms <= 0.0 {
                return Err("p95_target_ms must be a positive number of milliseconds".into());
            }
        }
        if self.min_samples == 0 || self.min_samples > 1_000_000 {
            return Err("min_samples must be between 1 and 1000000".into());
        }
        Ok(())
    }
}

/// Body accepted by `PUT /api/llm/slo/thresholds/:combo`.
#[derive(Debug, Clone, Deserialize)]
pub struct ComboSloThresholdInput {
    pub success_target_pct: f64,
    #[serde(default)]
    pub p95_target_ms: Option<f64>,
    pub min_samples: u32,
}

/// One request's final outcome, as read from the usage logs.
#[derive(Debug, Clone, PartialEq)]
pub struct SloSample {
    pub requested_model: String,
    pub success: bool,
    pub latency_ms: f64,
    pub fallback_count: u32,
}

/// A configured combo and the model names that route to it.
#[derive(Debug, Clone)]
pub struct ComboDef {
    pub id: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SloStatus {
    Ok,
    Breach,
    InsufficientData,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppliedThreshold {
    #[serde(flatten)]
    pub threshold: ComboSloThreshold,
    /// `combo` when the combo has its own row, otherwise `default`.
    pub source: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComboSloReport {
    pub combo: String,
    pub samples: u64,
    pub successes: u64,
    pub failures: u64,
    /// Successful requests that needed at least one fallback.
    pub fallback_successes: u64,
    /// Percent, `None` without samples.
    pub success_rate_pct: Option<f64>,
    pub p95_latency_ms: Option<f64>,
    pub threshold: AppliedThreshold,
    pub status: SloStatus,
    /// Which targets were missed when `status == breach`: `success_rate`, `p95_latency`.
    pub breaches: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SloMethod {
    pub sample: &'static str,
    pub success: &'static str,
    pub combo: &'static str,
    pub p95: &'static str,
    pub window: &'static str,
}

pub const SLO_METHOD: SloMethod = SloMethod {
    sample: "One sample per upstream-backed request: its final usage log row. Arena runs, response-cache hits, and individual fallback attempts are excluded.",
    success: "Final HTTP status 2xx with no recorded error (a stream that fails after the 200 header is a failure).",
    combo: "requested_model equals the combo id or one of its aliases.",
    p95: "Nearest-rank over end-to-end latency of all samples: sorted ascending, value at rank ceil(0.95 × n).",
    window: "Requests logged at or after `from` and before `to` (UTC).",
};

#[derive(Debug, Clone, Serialize)]
pub struct ComboSloResponse {
    pub from: String,
    pub to: String,
    pub method: SloMethod,
    pub default_threshold: ComboSloThreshold,
    pub combos: Vec<ComboSloReport>,
}

/// Query string of `GET /api/llm/slo`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ComboSloQuery {
    /// Window length ending now, used when `from` is absent. Default 24.
    pub hours: Option<u32>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Limit the report to one gateway group id.
    pub gateway: Option<String>,
    /// Limit the report to one combo id.
    pub combo: Option<String>,
}

/// Nearest-rank percentile (`pct` in 0–100) of `values`. `None` when empty.
pub fn nearest_rank_percentile(values: &mut [f64], pct: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let rank = ((pct / 100.0) * values.len() as f64).ceil() as usize;
    Some(values[rank.clamp(1, values.len()) - 1])
}

/// Aggregate samples per combo and judge each against its threshold.
pub fn compute_combo_slo(
    samples: &[SloSample],
    combos: &[ComboDef],
    thresholds: &[ComboSloThreshold],
) -> Vec<ComboSloReport> {
    let default = thresholds
        .iter()
        .find(|t| t.combo == DEFAULT_THRESHOLD_KEY)
        .cloned()
        .unwrap_or_else(ComboSloThreshold::builtin_default);
    let by_combo: HashMap<&str, &ComboSloThreshold> =
        thresholds.iter().map(|t| (t.combo.as_str(), t)).collect();

    let mut name_to_combo: HashMap<&str, usize> = HashMap::new();
    for (index, combo) in combos.iter().enumerate() {
        name_to_combo.entry(combo.id.as_str()).or_insert(index);
    }
    for (index, combo) in combos.iter().enumerate() {
        for alias in &combo.aliases {
            name_to_combo.entry(alias.as_str()).or_insert(index);
        }
    }

    let mut latencies: Vec<Vec<f64>> = vec![Vec::new(); combos.len()];
    let mut successes = vec![0u64; combos.len()];
    let mut fallback_successes = vec![0u64; combos.len()];
    for sample in samples {
        let Some(&index) = name_to_combo.get(sample.requested_model.as_str()) else {
            continue;
        };
        latencies[index].push(sample.latency_ms);
        if sample.success {
            successes[index] += 1;
            if sample.fallback_count > 0 {
                fallback_successes[index] += 1;
            }
        }
    }

    combos
        .iter()
        .enumerate()
        .map(|(index, combo)| {
            let threshold = match by_combo.get(combo.id.as_str()) {
                Some(t) => AppliedThreshold {
                    threshold: (*t).clone(),
                    source: "combo",
                },
                None => AppliedThreshold {
                    threshold: ComboSloThreshold {
                        combo: combo.id.clone(),
                        ..default.clone()
                    },
                    source: "default",
                },
            };
            let n = latencies[index].len() as u64;
            let success_rate_pct = (n > 0).then(|| successes[index] as f64 * 100.0 / n as f64);
            let p95_latency_ms = nearest_rank_percentile(&mut latencies[index], 95.0);

            let mut breaches = Vec::new();
            let status = if n < threshold.threshold.min_samples as u64 {
                SloStatus::InsufficientData
            } else {
                if success_rate_pct.unwrap_or(0.0) < threshold.threshold.success_target_pct {
                    breaches.push("success_rate");
                }
                if let (Some(limit), Some(p95)) =
                    (threshold.threshold.p95_target_ms, p95_latency_ms)
                {
                    if p95 > limit {
                        breaches.push("p95_latency");
                    }
                }
                if breaches.is_empty() {
                    SloStatus::Ok
                } else {
                    SloStatus::Breach
                }
            };

            ComboSloReport {
                combo: combo.id.clone(),
                samples: n,
                successes: successes[index],
                failures: n - successes[index],
                fallback_successes: fallback_successes[index],
                success_rate_pct,
                p95_latency_ms,
                threshold,
                status,
                breaches,
            }
        })
        .collect()
}

/// Resolve `from`/`to`/`hours` into RFC 3339 UTC bounds in the stored timestamp format.
pub fn resolve_slo_window(query: &ComboSloQuery) -> Result<(String, String), UsageQueryError> {
    let now = chrono::Utc::now();
    let to = match query.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_utc_bound(raw).map_err(UsageQueryError::InvalidFilter)?,
        None => parse_utc_bound(&now.to_rfc3339()).map_err(UsageQueryError::InvalidFilter)?,
    };
    let from = match query
        .from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => parse_utc_bound(raw).map_err(UsageQueryError::InvalidFilter)?,
        None => {
            let hours = query
                .hours
                .unwrap_or(24)
                .clamp(1, SLO_MAX_WINDOW_HOURS as u32);
            let to_dt = chrono::DateTime::parse_from_rfc3339(&to)
                .map_err(|e| UsageQueryError::InvalidFilter(e.to_string()))?;
            parse_utc_bound(&(to_dt - chrono::Duration::hours(hours as i64)).to_rfc3339())
                .map_err(UsageQueryError::InvalidFilter)?
        }
    };
    let span = chrono::DateTime::parse_from_rfc3339(&to)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(&from).map(|f| t - f))
        .map_err(|e| UsageQueryError::InvalidFilter(e.to_string()))?;
    if span <= chrono::Duration::zero() {
        return Err(UsageQueryError::InvalidFilter(
            "`from` must be earlier than `to`".into(),
        ));
    }
    if span > chrono::Duration::hours(SLO_MAX_WINDOW_HOURS) {
        return Err(UsageQueryError::InvalidFilter(format!(
            "the window may span at most {} days",
            SLO_MAX_WINDOW_HOURS / 24
        )));
    }
    Ok((from, to))
}

impl Storage {
    /// Final outcome of every request in `[from, to)` whose requested model is in `models`.
    pub fn combo_slo_samples(
        &self,
        from: &str,
        to: &str,
        models: &[String],
        gateway: Option<&str>,
    ) -> Result<Vec<SloSample>, UsageQueryError> {
        if models.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut values: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Text(from.to_string()),
            rusqlite::types::Value::Text(to.to_string()),
        ];
        let placeholders: Vec<String> = models
            .iter()
            .map(|m| {
                values.push(rusqlite::types::Value::Text(m.clone()));
                format!("?{}", values.len())
            })
            .collect();
        let gw_clause = if let Some(gw) = gateway.map(str::trim).filter(|s| !s.is_empty()) {
            values.push(rusqlite::types::Value::Text(gw.to_string()));
            format!(" AND l.gateway = ?{}", values.len())
        } else {
            String::new()
        };
        // Keep only the latest row per request_id so a request is never sampled twice.
        let sql = format!(
            "SELECT l.requested_model, l.status_code, l.error_message, l.latency_ms, l.fallback_count
             FROM llm_usage_logs l
             WHERE l.timestamp >= ?1 AND l.timestamp < ?2
               AND l.request_id NOT GLOB '{arena_prefix}*'
               AND l.request_id NOT GLOB '{split_prefix}*'
               AND (l.resolved_provider != 'cache' OR l.saved_cost_usd IS NULL)
               AND l.requested_model IN ({}){}
               AND l.id = (SELECT MAX(d.id) FROM llm_usage_logs d WHERE d.request_id = l.request_id)",
            placeholders.join(", "),
            gw_clause,
            arena_prefix = crate::arena::REQUEST_PREFIX,
            split_prefix = crate::llm::split::CHILD_PREFIX,
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            let status: i64 = row.get(1)?;
            let error: Option<String> = row.get(2)?;
            Ok(SloSample {
                requested_model: row.get(0)?,
                success: (200..300).contains(&status) && error.is_none(),
                latency_ms: row.get(3)?,
                fallback_count: row.get::<_, i64>(4)?.max(0) as u32,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn list_combo_slo_thresholds(&self) -> anyhow::Result<Vec<ComboSloThreshold>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.list_combo_slo_thresholds());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT combo, success_target_pct, p95_target_ms, min_samples, updated_at
             FROM llm_combo_slo_thresholds ORDER BY combo",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ComboSloThreshold {
                combo: row.get(0)?,
                success_target_pct: row.get(1)?,
                p95_target_ms: row.get(2)?,
                min_samples: row.get::<_, i64>(3)?.max(1) as u32,
                updated_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Insert or replace one threshold row; returns the stored row.
    pub fn upsert_combo_slo_threshold(
        &self,
        threshold: &ComboSloThreshold,
    ) -> anyhow::Result<ComboSloThreshold> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.upsert_combo_slo_threshold(threshold));
        }
        let stored = ComboSloThreshold {
            combo: threshold.combo.trim().to_string(),
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
            ..threshold.clone()
        };
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        conn.execute(
            "INSERT INTO llm_combo_slo_thresholds
                (combo, success_target_pct, p95_target_ms, min_samples, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(combo) DO UPDATE SET
                success_target_pct = excluded.success_target_pct,
                p95_target_ms = excluded.p95_target_ms,
                min_samples = excluded.min_samples,
                updated_at = excluded.updated_at",
            params![
                stored.combo,
                stored.success_target_pct,
                stored.p95_target_ms,
                stored.min_samples as i64,
                stored.updated_at
            ],
        )?;
        Ok(stored)
    }

    /// Remove a threshold row so the combo falls back to the default. Returns whether it existed.
    pub fn delete_combo_slo_threshold(&self, combo: &str) -> anyhow::Result<bool> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.delete_combo_slo_threshold(combo));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        Ok(conn.execute(
            "DELETE FROM llm_combo_slo_thresholds WHERE combo = ?1",
            params![combo],
        )? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(model: &str, success: bool, latency_ms: f64, fallback_count: u32) -> SloSample {
        SloSample {
            requested_model: model.into(),
            success,
            latency_ms,
            fallback_count,
        }
    }

    fn combo(id: &str, aliases: &[&str]) -> ComboDef {
        ComboDef {
            id: id.into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
        }
    }

    fn threshold(combo: &str, pct: f64, p95: Option<f64>, min: u32) -> ComboSloThreshold {
        ComboSloThreshold {
            combo: combo.into(),
            success_target_pct: pct,
            p95_target_ms: p95,
            min_samples: min,
            updated_at: None,
        }
    }

    #[test]
    fn nearest_rank_matches_published_rule() {
        let mut v: Vec<f64> = (1..=100).map(|i| i as f64 * 10.0).rev().collect();
        assert_eq!(nearest_rank_percentile(&mut v, 95.0), Some(950.0));
        let mut v: Vec<f64> = (1..=20).map(|i| i as f64).collect();
        assert_eq!(nearest_rank_percentile(&mut v, 95.0), Some(19.0));
        let mut v = vec![42.0];
        assert_eq!(nearest_rank_percentile(&mut v, 95.0), Some(42.0));
        assert_eq!(nearest_rank_percentile(&mut [], 95.0), None);
    }

    #[test]
    fn aliases_count_toward_their_combo_and_unknown_models_are_ignored() {
        let samples = vec![
            sample("smart", true, 100.0, 0),
            sample("gpt-4o", false, 300.0, 1),
            sample("other", true, 1.0, 0),
        ];
        let report = compute_combo_slo(&samples, &[combo("smart", &["gpt-4o"])], &[]);
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].samples, 2);
        assert_eq!(report[0].successes, 1);
        assert_eq!(report[0].success_rate_pct, Some(50.0));
        assert_eq!(report[0].threshold.source, "default");
        assert_eq!(
            report[0].threshold.threshold.success_target_pct,
            BUILTIN_SUCCESS_TARGET_PCT
        );
    }

    #[test]
    fn status_distinguishes_ok_breach_and_insufficient_data() {
        let mut samples: Vec<SloSample> = (0..10)
            .map(|i| sample("a", true, 100.0 + i as f64, 0))
            .collect();
        samples.extend((0..10).map(|_| sample("b", true, 900.0, 0)));
        samples.extend((0..3).map(|_| sample("c", false, 10.0, 0)));
        let thresholds = vec![
            threshold("*", 90.0, Some(500.0), 5),
            threshold("b", 90.0, Some(800.0), 5),
        ];
        let report = compute_combo_slo(
            &samples,
            &[
                combo("a", &[]),
                combo("b", &[]),
                combo("c", &[]),
                combo("d", &[]),
            ],
            &thresholds,
        );
        assert_eq!(report[0].status, SloStatus::Ok);
        assert_eq!(report[0].threshold.source, "default");
        assert_eq!(report[1].status, SloStatus::Breach);
        assert_eq!(report[1].breaches, vec!["p95_latency"]);
        assert_eq!(report[1].threshold.source, "combo");
        assert_eq!(report[2].status, SloStatus::InsufficientData);
        assert!(report[2].breaches.is_empty());
        assert_eq!(report[3].status, SloStatus::InsufficientData);
        assert_eq!(report[3].samples, 0);
        assert_eq!(report[3].success_rate_pct, None);
        assert_eq!(report[3].p95_latency_ms, None);
    }

    #[test]
    fn threshold_validation() {
        assert!(threshold("a", 99.5, Some(1500.0), 20).validate().is_ok());
        assert!(threshold("a", 101.0, None, 20).validate().is_err());
        assert!(threshold("a", 99.0, Some(0.0), 20).validate().is_err());
        assert!(threshold("a", 99.0, None, 0).validate().is_err());
        assert!(threshold(" ", 99.0, None, 1).validate().is_err());
    }

    fn log(
        storage: &Storage,
        request_id: &str,
        model: &str,
        status: u16,
        latency_ms: f64,
        error: Option<&str>,
    ) {
        storage
            .insert_usage_log(&crate::storage::NewUsageLog {
                request_id: request_id.into(),
                gateway: "llm".into(),
                virtual_key_id: None,
                virtual_key_name: None,
                ingress_format: "openai".into(),
                requested_model: model.into(),
                resolved_provider: "p".into(),
                resolved_model: "m".into(),
                upstream_key_label: None,
                fallback_count: 0,
                stream: false,
                status_code: status,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms,
                ttft_ms: None,
                error_message: error.map(str::to_string),
            })
            .unwrap();
    }

    fn set_timestamp(storage: &Storage, request_id: &str, ts: &str) {
        storage
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE llm_usage_logs SET timestamp = ?1 WHERE request_id = ?2",
                params![ts, request_id],
            )
            .unwrap();
    }

    fn report_for(
        storage: &Storage,
        from: &str,
        to: &str,
        combos: &[ComboDef],
    ) -> Vec<ComboSloReport> {
        let (from, to) = resolve_slo_window(&ComboSloQuery {
            from: Some(from.into()),
            to: Some(to.into()),
            ..Default::default()
        })
        .unwrap();
        let models: Vec<String> = combos
            .iter()
            .flat_map(|c| std::iter::once(c.id.clone()).chain(c.aliases.iter().cloned()))
            .collect();
        let samples = storage
            .combo_slo_samples(&from, &to, &models, None)
            .unwrap();
        compute_combo_slo(
            &samples,
            combos,
            &storage.list_combo_slo_thresholds().unwrap(),
        )
    }

    #[test]
    fn known_latencies_give_published_p95_and_counts_per_window_and_combo() {
        let storage = Storage::open_in_memory().unwrap();
        // Combo "alpha": day 1 has latencies 10..=200 step 10 (20 samples), day 2 has 1000..=1900 step 100 (10 samples).
        for i in 1..=20 {
            let id = format!("a1-{i}");
            log(&storage, &id, "alpha", 200, i as f64 * 10.0, None);
            set_timestamp(
                &storage,
                &id,
                &format!("2026-11-01T{:02}:00:00+00:00", i % 24),
            );
        }
        for i in 0..10 {
            let id = format!("a2-{i}");
            log(
                &storage,
                &id,
                if i % 2 == 0 { "alpha" } else { "alpha-alias" },
                if i < 2 { 502 } else { 200 },
                1000.0 + i as f64 * 100.0,
                None,
            );
            set_timestamp(&storage, &id, &format!("2026-11-02T{:02}:30:00+00:00", i));
        }
        // Combo "beta": 5 samples on day 1.
        for (i, ms) in [50.0, 10.0, 40.0, 20.0, 30.0].iter().enumerate() {
            let id = format!("b1-{i}");
            log(&storage, &id, "beta", 200, *ms, None);
            set_timestamp(&storage, &id, &format!("2026-11-01T0{i}:15:00+00:00"));
        }
        let combos = vec![combo("alpha", &["alpha-alias"]), combo("beta", &[])];

        // Day 1 only: alpha = 20 samples, p95 = rank ceil(19) = 190 ms.
        let day1 = report_for(&storage, "2026-11-01", "2026-11-02", &combos);
        assert_eq!(
            (
                day1[0].samples,
                day1[0].p95_latency_ms,
                day1[0].success_rate_pct
            ),
            (20, Some(190.0), Some(100.0))
        );
        // beta: 5 samples, p95 = rank ceil(4.75) = 5 → 50 ms.
        assert_eq!((day1[1].samples, day1[1].p95_latency_ms), (5, Some(50.0)));

        // Day 2 only: alpha = 10 samples (id + alias), 2 failures, p95 = rank 10 → 1900 ms.
        let day2 = report_for(&storage, "2026-11-02", "2026-11-03", &combos);
        assert_eq!(
            (day2[0].samples, day2[0].failures, day2[0].p95_latency_ms),
            (10, 2, Some(1900.0))
        );
        assert_eq!(day2[0].success_rate_pct, Some(80.0));
        assert_eq!(day2[1].samples, 0);

        // Both days: alpha = 30 samples, p95 = rank ceil(28.5) = 29 → second-largest = 1800 ms.
        let both = report_for(&storage, "2026-11-01", "2026-11-03", &combos);
        assert_eq!(
            (both[0].samples, both[0].p95_latency_ms),
            (30, Some(1800.0))
        );

        // `to` is exclusive: a request exactly at the bound is excluded.
        let edge = report_for(&storage, "2026-11-02T00:00", "2026-11-02T00:30", &combos);
        assert_eq!(edge[0].samples, 0);
        let edge = report_for(&storage, "2026-11-02T00:30", "2026-11-02T00:31", &combos);
        assert_eq!(edge[0].samples, 1);
    }

    #[test]
    fn each_request_is_one_sample_from_its_final_row() {
        let storage = Storage::open_in_memory().unwrap();
        // Duplicate rows for one request: only the latest (success) counts.
        log(&storage, "dup", "alpha", 503, 100.0, Some("first"));
        log(&storage, "dup", "alpha", 200, 300.0, None);
        // A streamed 200 that broke mid-stream is a failure.
        log(
            &storage,
            "broken-stream",
            "alpha",
            200,
            50.0,
            Some("Provider stream error"),
        );
        // Auto-routing decision rows and other models never count.
        log(&storage, "decision", "auto/decision", 200, 5.0, None);
        let combos = vec![combo("alpha", &[])];
        let now = chrono::Utc::now();
        let report = report_for(
            &storage,
            &(now - chrono::Duration::hours(1)).to_rfc3339(),
            &(now + chrono::Duration::hours(1)).to_rfc3339(),
            &combos,
        );
        assert_eq!(report[0].samples, 2);
        assert_eq!(report[0].successes, 1);
        assert_eq!(report[0].failures, 1);
        assert_eq!(report[0].p95_latency_ms, Some(300.0));
    }

    #[test]
    fn window_validation() {
        let bad = |from: &str, to: &str| {
            resolve_slo_window(&ComboSloQuery {
                from: Some(from.into()),
                to: Some(to.into()),
                ..Default::default()
            })
            .is_err()
        };
        assert!(bad("2026-11-02", "2026-11-01"));
        assert!(bad("2026-01-01", "2026-12-01"));
        assert!(bad("yesterday", "2026-12-01"));
        let (from, to) = resolve_slo_window(&ComboSloQuery {
            hours: Some(6),
            ..Default::default()
        })
        .unwrap();
        let span = chrono::DateTime::parse_from_rfc3339(&to).unwrap()
            - chrono::DateTime::parse_from_rfc3339(&from).unwrap();
        assert_eq!(span, chrono::Duration::hours(6));
    }

    #[test]
    fn saved_thresholds_survive_reopening_the_database() {
        let dir = std::env::temp_dir().join(format!("og-slo-{}", uuid::Uuid::new_v4()));
        let path = dir.join("gw.db");
        {
            let storage = Storage::open(path.to_str().unwrap()).unwrap();
            storage
                .upsert_combo_slo_threshold(&threshold("*", 98.0, None, 10))
                .unwrap();
            storage
                .upsert_combo_slo_threshold(&threshold("alpha", 99.5, Some(1200.0), 50))
                .unwrap();
            storage
                .upsert_combo_slo_threshold(&threshold("alpha", 99.9, Some(800.0), 30))
                .unwrap();
        }
        let storage = Storage::open(path.to_str().unwrap()).unwrap();
        let rows = storage.list_combo_slo_thresholds().unwrap();
        assert_eq!(rows.len(), 2);
        let alpha = rows.iter().find(|t| t.combo == "alpha").unwrap();
        assert_eq!(
            (
                alpha.success_target_pct,
                alpha.p95_target_ms,
                alpha.min_samples
            ),
            (99.9, Some(800.0), 30)
        );
        let report = compute_combo_slo(&[], &[combo("alpha", &[]), combo("beta", &[])], &rows);
        assert_eq!(report[0].threshold.source, "combo");
        assert_eq!(report[1].threshold.source, "default");
        assert_eq!(report[1].threshold.threshold.success_target_pct, 98.0);
        assert!(storage.delete_combo_slo_threshold("alpha").unwrap());
        assert!(!storage.delete_combo_slo_threshold("alpha").unwrap());
        drop(storage);
        let _ = std::fs::remove_dir_all(dir);
    }
}
