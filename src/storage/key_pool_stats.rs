//! Per-key traffic statistics for upstream API key pools.
//!
//! Pool keys are logged on `llm_provider_attempts.key_label` as `pool:<name>/<n>` (1-based),
//! so every upstream attempt, including ones that failed over to another key, is counted.

use super::*;

/// Totals for one pool key over the requested window.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct KeyPoolKeyStat {
    pub pool: String,
    /// 0-based index into the pool's `keys`
    pub key_index: usize,
    pub key_label: String,
    pub requests: u64,
    pub success: u64,
    pub errors: u64,
    pub rate_limited: u64,
    pub auth_errors: u64,
    pub server_errors: u64,
    pub avg_latency_ms: f64,
    pub last_used_at: Option<String>,
    pub last_error_status: Option<u16>,
    pub last_error_at: Option<String>,
}

/// Traffic of one pool key inside one time bucket.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeyPoolSeriesPoint {
    /// UTC hour (`YYYY-MM-DDTHH`) or day (`YYYY-MM-DD`)
    pub bucket: String,
    pub pool: String,
    pub key_index: usize,
    pub requests: u64,
    pub success: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct KeyPoolStats {
    pub window_hours: u32,
    /// `hour` or `day`
    pub bucket: &'static str,
    pub keys: Vec<KeyPoolKeyStat>,
    pub series: Vec<KeyPoolSeriesPoint>,
}

/// Split `pool:<name>/<n>` into `(name, n - 1)`.
pub fn parse_pool_key_label(label: &str) -> Option<(&str, usize)> {
    let (name, n) = label.strip_prefix("pool:")?.rsplit_once('/')?;
    let n: usize = n.parse().ok()?;
    (!name.is_empty() && n > 0).then(|| (name, n - 1))
}

const IS_ERROR: &str = "a.outcome NOT IN ('success', 'cancelled', 'client_disconnected')";

impl Storage {
    /// Per-key request/success/error totals and a time series for every pool key seen in the
    /// last `hours` hours (hourly buckets up to 48 h, daily beyond).
    pub fn get_key_pool_stats(&self, hours: u32) -> anyhow::Result<KeyPoolStats> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let (bucket, bucket_len) = if window_hours <= 48 {
            ("hour", 13)
        } else {
            ("day", 10)
        };
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        // Older attempt rows have no timestamp of their own; fall back to the request's.
        let attempts_cte = "WITH a AS (
                SELECT key_label, outcome, status_code, latency_ms,
                       COALESCE(timestamp, (SELECT l.timestamp FROM llm_usage_logs l
                                            WHERE l.request_id = llm_provider_attempts.request_id
                                            LIMIT 1)) AS ts
                FROM llm_provider_attempts
                WHERE key_label LIKE 'pool:%'
            )";

        let mut stmt = conn.prepare(&format!(
            "{attempts_cte}
             SELECT a.key_label, substr(a.ts, 1, ?2) AS bucket,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN a.outcome = 'success' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN {IS_ERROR} THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN {IS_ERROR} AND a.status_code = 429 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN {IS_ERROR} AND a.status_code IN (401, 403) THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN {IS_ERROR} AND a.status_code >= 500 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(a.latency_ms), 0.0),
                    MAX(a.ts)
             FROM a
             WHERE a.ts >= ?1
             GROUP BY a.key_label, bucket
             ORDER BY bucket"
        ))?;
        let rows = stmt.query_map(params![since, bucket_len], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                [2, 3, 4, 5, 6, 7].map(|i| r.get::<_, i64>(i).unwrap_or(0).max(0) as u64),
                r.get::<_, f64>(8)?,
                r.get::<_, Option<String>>(9)?,
            ))
        })?;

        let mut keys: std::collections::BTreeMap<String, (KeyPoolKeyStat, f64)> =
            std::collections::BTreeMap::new();
        let mut series = Vec::new();
        for row in rows {
            let (label, bucket_key, [req, ok, err, rl, auth, srv], lat_sum, last_ts) = row?;
            let Some((pool, key_index)) = parse_pool_key_label(&label) else {
                continue;
            };
            series.push(KeyPoolSeriesPoint {
                bucket: bucket_key,
                pool: pool.to_string(),
                key_index,
                requests: req,
                success: ok,
                errors: err,
            });
            let (stat, latency) = keys.entry(label.clone()).or_insert_with(|| {
                (
                    KeyPoolKeyStat {
                        pool: pool.to_string(),
                        key_index,
                        key_label: label.clone(),
                        ..Default::default()
                    },
                    0.0,
                )
            });
            stat.requests += req;
            stat.success += ok;
            stat.errors += err;
            stat.rate_limited += rl;
            stat.auth_errors += auth;
            stat.server_errors += srv;
            *latency += lat_sum;
            if last_ts > stat.last_used_at {
                stat.last_used_at = last_ts;
            }
        }

        // SQLite returns the other columns of the MAX(ts) row (bare-column aggregate).
        let mut last_err = conn.prepare(&format!(
            "{attempts_cte}
             SELECT a.key_label, a.status_code, MAX(a.ts)
             FROM a
             WHERE a.ts >= ?1 AND {IS_ERROR}
             GROUP BY a.key_label"
        ))?;
        let last_rows = last_err.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        for row in last_rows {
            let (label, status, ts) = row?;
            if let Some((stat, _)) = keys.get_mut(&label) {
                stat.last_error_status = status.and_then(|s| u16::try_from(s).ok());
                stat.last_error_at = ts;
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
            bucket,
            keys,
            series,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(id: &str, label: &str, outcome: &str, status: Option<u16>) -> NewProviderAttempt {
        NewProviderAttempt {
            request_id: id.to_string(),
            ordinal: 0,
            provider: "openai".to_string(),
            model: "gpt".to_string(),
            key_label: Some(label.to_string()),
            outcome: outcome.to_string(),
            status_code: status,
            latency_ms: 100.0,
        }
    }

    #[test]
    fn parses_pool_key_labels() {
        assert_eq!(parse_pool_key_label("pool:openai/1"), Some(("openai", 0)));
        assert_eq!(parse_pool_key_label("pool:a/b/3"), Some(("a/b", 2)));
        assert_eq!(parse_pool_key_label("pool:openai/0"), None);
        assert_eq!(parse_pool_key_label("key#1"), None);
        assert_eq!(parse_pool_key_label("pool:/1"), None);
    }

    #[test]
    fn aggregates_attempts_per_pool_key() {
        let storage = Storage::open_in_memory().unwrap();
        for (i, (label, outcome, status)) in [
            ("pool:main/1", "success", Some(200)),
            ("pool:main/1", "success", Some(200)),
            ("pool:main/1", "upstream_error", Some(429)),
            ("pool:main/2", "upstream_error", Some(401)),
            ("pool:main/2", "upstream_error", Some(503)),
            ("pool:main/2", "cancelled", None),
            ("pool:other/1", "success", Some(200)),
            ("key#1", "success", Some(200)),
        ]
        .into_iter()
        .enumerate()
        {
            storage
                .insert_provider_attempt(&attempt(&format!("r{i}"), label, outcome, status))
                .unwrap();
        }

        let stats = storage.get_key_pool_stats(24).unwrap();
        assert_eq!(stats.bucket, "hour");
        let labels: Vec<_> = stats.keys.iter().map(|k| k.key_label.as_str()).collect();
        assert_eq!(labels, ["pool:main/1", "pool:main/2", "pool:other/1"]);

        let k1 = &stats.keys[0];
        assert_eq!((k1.pool.as_str(), k1.key_index), ("main", 0));
        assert_eq!((k1.requests, k1.success, k1.errors), (3, 2, 1));
        assert_eq!(k1.rate_limited, 1);
        assert_eq!(k1.last_error_status, Some(429));
        assert!((k1.avg_latency_ms - 100.0).abs() < f64::EPSILON);

        let k2 = &stats.keys[1];
        assert_eq!((k2.requests, k2.success, k2.errors), (3, 0, 2));
        assert_eq!((k2.auth_errors, k2.server_errors), (1, 1));

        let requests: u64 = stats
            .series
            .iter()
            .filter(|p| p.pool == "main")
            .map(|p| p.requests)
            .sum();
        assert_eq!(requests, 6);
        assert_eq!(storage.get_key_pool_stats(24 * 7).unwrap().bucket, "day");
    }
}
