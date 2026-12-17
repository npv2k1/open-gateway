use super::*;

impl Storage {
    pub(in crate::storage) fn query_upstream_key_stats(
        conn: &Connection,
        since: &str,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        use std::collections::HashMap;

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

        // 1. Per-attempt stats (captures every failing key attempt before fallback)
        let mut att_stmt = conn.prepare(
            "SELECT
                a.provider,
                COALESCE(NULLIF(a.key_label, ''), '(untracked)') AS klabel,
                COUNT(*) AS attempts,
                COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN 1 ELSE 0 END), 0) AS att_err,
                COALESCE(SUM(CASE WHEN a.status_code = 429 THEN 1 ELSE 0 END), 0) AS rl_err,
                COALESCE(SUM(CASE WHEN a.status_code IN (401, 403) THEN 1 ELSE 0 END), 0) AS auth_err,
                COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') AND COALESCE(a.status_code, 0) NOT IN (429, 401, 403) THEN 1 ELSE 0 END), 0) AS srv_err,
                COALESCE(SUM(a.latency_ms), 0.0) AS lat_sum,
                MAX(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN COALESCE(a.timestamp, l.timestamp) ELSE NULL END) AS last_err_ts
             FROM llm_provider_attempts a
             LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
             WHERE COALESCE(a.timestamp, l.timestamp) >= ?1
             GROUP BY a.provider, klabel",
        )?;
        let att_rows = att_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.max(0) as u64,
                r.get::<_, i64>(3)?.max(0) as u64,
                r.get::<_, i64>(4)?.max(0) as u64,
                r.get::<_, i64>(5)?.max(0) as u64,
                r.get::<_, i64>(6)?.max(0) as u64,
                r.get::<_, f64>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        for row in att_rows {
            let (
                provider,
                klabel,
                attempts,
                att_err,
                rl_err,
                auth_err,
                srv_err,
                lat_sum,
                last_err_ts,
            ) = row?;
            let entry = map.entry((provider, klabel)).or_default();
            entry.attempts = attempts;
            entry.attempt_errors = att_err;
            entry.rate_limit_errors = rl_err;
            entry.auth_errors = auth_err;
            entry.server_errors = srv_err;
            entry.attempt_latency_sum = lat_sum;
            entry.last_error_at = last_err_ts;
        }

        // Latest error status code per (provider, key_label)
        let mut status_stmt = conn.prepare(
            "SELECT
                a.provider,
                COALESCE(NULLIF(a.key_label, ''), '(untracked)') AS klabel,
                a.status_code,
                COALESCE(a.timestamp, l.timestamp) AS ts
             FROM llm_provider_attempts a
             LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
             WHERE COALESCE(a.timestamp, l.timestamp) >= ?1
               AND a.outcome NOT IN ('success', 'cancelled', 'client_disconnected')
               AND a.status_code IS NOT NULL
             ORDER BY ts DESC, a.rowid DESC",
        )?;
        let status_rows = status_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in status_rows {
            let (provider, klabel, sc) = row?;
            if let Some(entry) = map.get_mut(&(provider, klabel)) {
                if entry.last_error_status.is_none() {
                    entry.last_error_status = Some(sc.clamp(0, 999) as u16);
                }
            }
        }

        // 2. Per-request usage stats (tokens, embedding tokens, cost)
        let reported_total = reported_total_sql();
        let mut log_stmt = conn.prepare(&format!(
            "SELECT
                resolved_provider,
                COALESCE(NULLIF(upstream_key_label, ''), '(untracked)') AS klabel,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(SUM(latency_ms), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1 AND resolved_provider != ''
             GROUP BY resolved_provider, klabel",
        ))?;
        let log_rows = log_stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.max(0) as u64,
                r.get::<_, i64>(3)?.max(0) as u64,
                r.get::<_, i64>(4)?.max(0) as u64,
                r.get::<_, i64>(5)?.max(0) as u64,
                r.get::<_, i64>(6)?.max(0) as u64,
                r.get::<_, i64>(7)?.max(0) as u64,
                r.get::<_, f64>(8)?,
                r.get::<_, f64>(9)?,
            ))
        })?;
        for row in log_rows {
            let (
                provider,
                klabel,
                requests,
                req_err,
                prompt_tokens,
                completion_tokens,
                embedding_tokens,
                total_tokens,
                cost_usd,
                lat_sum,
            ) = row?;
            let entry = map.entry((provider, klabel)).or_default();
            entry.requests = requests;
            entry.request_errors = req_err;
            entry.prompt_tokens = prompt_tokens;
            entry.completion_tokens = completion_tokens;
            entry.embedding_tokens = embedding_tokens;
            entry.total_tokens = total_tokens;
            entry.cost_usd = cost_usd;
            entry.request_latency_sum = lat_sum;
        }

        let mut rows: Vec<UpstreamKeyUsageRow> = map
            .into_iter()
            .map(|((provider, key_label), acc)| {
                let error_count = acc.attempt_errors.max(acc.request_errors);
                let denom = if acc.attempts > 0 {
                    acc.attempts
                } else {
                    acc.requests
                };
                let error_rate = if denom > 0 {
                    error_count as f64 / denom as f64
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

        // Rank keys with errors > 0 by error_count DESC, error_rate DESC, denom DESC
        let mut failing_indices: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.error_count > 0)
            .map(|(i, _)| i)
            .collect();
        failing_indices.sort_by(|&a, &b| {
            let ra = &rows[a];
            let rb = &rows[b];
            rb.error_count
                .cmp(&ra.error_count)
                .then_with(|| rb.error_rate.total_cmp(&ra.error_rate))
                .then_with(|| {
                    let da = if ra.attempts > 0 {
                        ra.attempts
                    } else {
                        ra.requests
                    };
                    let db = if rb.attempts > 0 {
                        rb.attempts
                    } else {
                        rb.requests
                    };
                    db.cmp(&da)
                })
                .then_with(|| ra.provider.cmp(&rb.provider))
                .then_with(|| ra.key_label.cmp(&rb.key_label))
        });
        for (rank_idx, row_idx) in failing_indices.into_iter().enumerate() {
            let rank = (rank_idx + 1) as u32;
            rows[row_idx].error_rank = Some(rank);
            rows[row_idx].is_most_failing = rank == 1;
        }

        rows.sort_by(|a, b| {
            b.error_count
                .cmp(&a.error_count)
                .then_with(|| b.error_rate.total_cmp(&a.error_rate))
                .then_with(|| b.total_tokens.cmp(&a.total_tokens))
                .then_with(|| {
                    let da = if a.attempts > 0 {
                        a.attempts
                    } else {
                        a.requests
                    };
                    let db = if b.attempts > 0 {
                        b.attempts
                    } else {
                        b.requests
                    };
                    db.cmp(&da)
                })
                .then_with(|| a.provider.cmp(&b.provider))
                .then_with(|| a.key_label.cmp(&b.key_label))
        });

        Ok(rows)
    }

    /// Return aggregated upstream key statistics & error ranking for the last `hours` hours
    pub fn get_upstream_key_failure_stats(
        &self,
        hours: u32,
    ) -> anyhow::Result<Vec<UpstreamKeyUsageRow>> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        Self::query_upstream_key_stats(&conn, &since)
    }

    /// Query time-series buckets scoped by account, provider, or upstream key label
    pub fn get_usage_timeseries(
        &self,
        filter: &UsageTimeSeriesFilter,
    ) -> anyhow::Result<UsageTimeSeries> {
        use std::collections::BTreeMap;

        let window_hours = filter.hours.unwrap_or(24).clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let bucket_len = if window_hours <= 48 { 13 } else { 10 };
        let reported_total = reported_total_sql();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let key_filter = filter
            .key_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let provider_filter = filter
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let account_filter = filter
            .account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let gateway_filter = filter
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(klabel) = key_filter {
            let mut map: BTreeMap<String, TimeSeriesBucket> = BTreeMap::new();

            // 1. Attempts per bucket (includes failed attempts before fallback)
            let mut att_clauses = vec!["COALESCE(a.timestamp, l.timestamp) >= ?1".to_string()];
            let mut att_vals: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(since.clone())];
            if klabel == "(untracked)" {
                att_clauses.push("(a.key_label IS NULL OR a.key_label = '')".to_string());
            } else {
                att_vals.push(rusqlite::types::Value::Text(klabel.to_string()));
                att_clauses.push(format!("a.key_label = ?{}", att_vals.len()));
            }
            if let Some(prov) = provider_filter {
                att_vals.push(rusqlite::types::Value::Text(prov.to_string()));
                att_clauses.push(format!("a.provider = ?{}", att_vals.len()));
            }
            if let Some(gw) = gateway_filter {
                att_vals.push(rusqlite::types::Value::Text(gw.to_string()));
                att_clauses.push(format!("l.gateway = ?{}", att_vals.len()));
            }
            let att_sql = format!(
                "SELECT
                    substr(COALESCE(a.timestamp, l.timestamp), 1, {bucket_len}) AS bucket,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN a.outcome NOT IN ('success', 'cancelled', 'client_disconnected') THEN 1 ELSE 0 END), 0)
                 FROM llm_provider_attempts a
                 LEFT JOIN llm_usage_logs l ON l.id = (SELECT id FROM llm_usage_logs WHERE request_id = a.request_id LIMIT 1)
                 WHERE {}
                 GROUP BY bucket
                 ORDER BY bucket ASC",
                att_clauses.join(" AND ")
            );
            let mut att_stmt = conn.prepare(&att_sql)?;
            let att_rows =
                att_stmt.query_map(rusqlite::params_from_iter(att_vals.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                })?;
            for row in att_rows {
                let (bucket, reqs, errs) = row?;
                let entry = map
                    .entry(bucket.clone())
                    .or_insert_with(|| TimeSeriesBucket {
                        bucket,
                        requests: 0,
                        errors: 0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        embedding_tokens: 0,
                        tokens: 0,
                        cost_usd: 0.0,
                    });
                entry.requests = reqs;
                entry.errors = errs;
            }

            // 2. Token / cost / fallback request metrics from llm_usage_logs
            let mut log_clauses = vec!["timestamp >= ?1".to_string()];
            let mut log_vals: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(since)];
            if klabel == "(untracked)" {
                log_clauses
                    .push("(upstream_key_label IS NULL OR upstream_key_label = '')".to_string());
            } else {
                log_vals.push(rusqlite::types::Value::Text(klabel.to_string()));
                log_clauses.push(format!("upstream_key_label = ?{}", log_vals.len()));
            }
            if let Some(prov) = provider_filter {
                log_vals.push(rusqlite::types::Value::Text(prov.to_string()));
                log_clauses.push(format!("resolved_provider = ?{}", log_vals.len()));
            }
            if let Some(gw) = gateway_filter {
                log_vals.push(rusqlite::types::Value::Text(gw.to_string()));
                log_clauses.push(format!("gateway = ?{}", log_vals.len()));
            }
            let log_sql = format!(
                "SELECT
                    substr(timestamp, 1, {bucket_len}) AS bucket,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                    COALESCE(SUM({reported_total}), 0),
                    COALESCE(SUM(cost_usd), 0.0)
                 FROM llm_usage_logs
                 WHERE {}
                 GROUP BY bucket
                 ORDER BY bucket ASC",
                log_clauses.join(" AND ")
            );
            let mut log_stmt = conn.prepare(&log_sql)?;
            let log_rows =
                log_stmt.query_map(rusqlite::params_from_iter(log_vals.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                        r.get::<_, i64>(3)?.max(0) as u64,
                        r.get::<_, i64>(4)?.max(0) as u64,
                        r.get::<_, i64>(5)?.max(0) as u64,
                        r.get::<_, i64>(6)?.max(0) as u64,
                        r.get::<_, f64>(7)?,
                    ))
                })?;
            for row in log_rows {
                let (bucket, reqs, errs, ptok, ctok, etok, ttok, cost) = row?;
                let entry = map
                    .entry(bucket.clone())
                    .or_insert_with(|| TimeSeriesBucket {
                        bucket,
                        requests: 0,
                        errors: 0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        embedding_tokens: 0,
                        tokens: 0,
                        cost_usd: 0.0,
                    });
                if entry.requests == 0 {
                    entry.requests = reqs;
                }
                if entry.errors == 0 {
                    entry.errors = errs;
                }
                entry.prompt_tokens = ptok;
                entry.completion_tokens = ctok;
                entry.embedding_tokens = etok;
                entry.tokens = ttok;
                entry.cost_usd = cost;
            }

            return Ok(UsageTimeSeries {
                window_hours,
                buckets: map.into_values().collect(),
            });
        }

        // Standard llm_usage_logs time-series (all, by account, or by provider)
        let mut clauses = vec!["timestamp >= ?1".to_string()];
        let mut vals: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::Text(since)];
        if let Some(acct) = account_filter {
            if acct == "__master__" || acct == "none" {
                clauses.push("virtual_key_id IS NULL".to_string());
            } else {
                vals.push(rusqlite::types::Value::Text(acct.to_string()));
                clauses.push(format!("virtual_key_id = ?{}", vals.len()));
            }
        }
        if let Some(prov) = provider_filter {
            vals.push(rusqlite::types::Value::Text(prov.to_string()));
            clauses.push(format!("resolved_provider = ?{}", vals.len()));
        }
        if let Some(gw) = gateway_filter {
            vals.push(rusqlite::types::Value::Text(gw.to_string()));
            clauses.push(format!("gateway = ?{}", vals.len()));
        }

        let sql = format!(
            "SELECT
                substr(timestamp, 1, {bucket_len}) as bucket,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0)
             FROM llm_usage_logs
             WHERE {}
             GROUP BY bucket
             ORDER BY bucket ASC",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let buckets = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), |r| {
                Ok(TimeSeriesBucket {
                    bucket: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    cost_usd: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(UsageTimeSeries {
            window_hours,
            buckets,
        })
    }

    /// Per-gateway `(requests, errors)` in the last `hours` hours.
    pub fn get_gateway_usage_counts(
        &self,
        hours: u32,
    ) -> anyhow::Result<std::collections::HashMap<String, (u64, u64)>> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT gateway,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1 AND gateway != ''
             GROUP BY gateway",
        )?;
        let rows = stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (gw, reqs, errs) = row?;
            out.insert(gw, (reqs, errs));
        }
        Ok(out)
    }

    /// Aggregate usage summary over the last `hours` hours
    pub fn get_usage_summary(&self, hours: u32) -> anyhow::Result<UsageSummary> {
        let window_hours = hours.clamp(1, 24 * 90);
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(window_hours as i64)).to_rfc3339();

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let reported_total = reported_total_sql();
        let (
            total_requests,
            error_requests,
            fallback_requests,
            prompt_tokens,
            completion_tokens,
            embedding_tokens,
            embedding_requests,
            total_tokens,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
            cache_read_input_tokens,
            cache_write_input_tokens,
        ) = conn.query_row(
            &format!("SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN fallback_count > 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                AVG(ttft_ms),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1"),
            params![since],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    optional_token_count(r, 11)?,
                    optional_token_count(r, 12)?,
                ))
            },
        )?;

        let mut by_model_stmt = conn.prepare(&format!(
            "SELECT
                requested_model,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY requested_model
             ORDER BY COUNT(*) DESC, SUM({reported_total}) DESC",
        ))?;
        let by_model = by_model_stmt
            .query_map(params![since], |r| {
                Ok(ModelUsageRow {
                    model: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    cost_usd: r.get(6)?,
                    avg_latency_ms: r.get(7)?,
                    cache_read_input_tokens: optional_token_count(r, 8)?,
                    cache_write_input_tokens: optional_token_count(r, 9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut by_provider_stmt = conn.prepare(&format!(
            "SELECT
                resolved_provider,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY resolved_provider
             ORDER BY COUNT(*) DESC",
        ))?;
        let by_provider = by_provider_stmt
            .query_map(params![since], |r| {
                Ok(ProviderUsageRow {
                    provider: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    cost_usd: r.get(4)?,
                    avg_latency_ms: r.get(5)?,
                    cache_read_input_tokens: optional_token_count(r, 6)?,
                    cache_write_input_tokens: optional_token_count(r, 7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut by_account_stmt = conn.prepare(&format!(
            "SELECT
                virtual_key_id,
                COALESCE(NULLIF(virtual_key_name, ''), 'master/anon') AS account_name,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0),
                COALESCE(AVG(latency_ms), 0.0),
                {CACHE_READ_SUM_SQL},
                {CACHE_WRITE_SUM_SQL}
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY virtual_key_id, account_name
             ORDER BY COUNT(*) DESC, SUM({reported_total}) DESC",
        ))?;
        let by_account = by_account_stmt
            .query_map(params![since], |r| {
                let requests = r.get::<_, i64>(2)?.max(0) as u64;
                let errors = r.get::<_, i64>(3)?.max(0) as u64;
                let error_rate = if requests > 0 {
                    errors as f64 / requests as f64
                } else {
                    0.0
                };
                Ok(AccountUsageRow {
                    account_id: r.get(0)?,
                    account_name: r.get(1)?,
                    requests,
                    errors,
                    error_rate,
                    prompt_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    total_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                    cost_usd: r.get(8)?,
                    avg_latency_ms: r.get(9)?,
                    cache_read_input_tokens: optional_token_count(r, 10)?,
                    cache_write_input_tokens: optional_token_count(r, 11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let by_upstream_key = Self::query_upstream_key_stats(&conn, &since)?;
        let most_failing_key = by_upstream_key.iter().find(|r| r.is_most_failing).cloned();

        // Bucket by hour when window <= 48h, otherwise by day
        let bucket_len = if window_hours <= 48 { 13 } else { 10 };
        let bucket_sql = format!(
            "SELECT
                substr(timestamp, 1, {bucket_len}) as bucket,
                COUNT(*),
                COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM({REPORTED_INPUT_SQL}), 0),
                COALESCE(SUM(completion_tokens), 0),
                COALESCE(SUM(CASE WHEN {EMBEDDING_COND_SQL} THEN {REPORTED_INPUT_SQL} ELSE 0 END), 0),
                COALESCE(SUM({reported_total}), 0),
                COALESCE(SUM(cost_usd), 0.0)
             FROM llm_usage_logs
             WHERE timestamp >= ?1
             GROUP BY bucket
             ORDER BY bucket ASC"
        );
        let mut ts_stmt = conn.prepare(&bucket_sql)?;
        let timeseries = ts_stmt
            .query_map(params![since], |r| {
                Ok(TimeSeriesBucket {
                    bucket: r.get(0)?,
                    requests: r.get::<_, i64>(1)?.max(0) as u64,
                    errors: r.get::<_, i64>(2)?.max(0) as u64,
                    prompt_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    completion_tokens: r.get::<_, i64>(4)?.max(0) as u64,
                    embedding_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    tokens: r.get::<_, i64>(6)?.max(0) as u64,
                    cost_usd: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(UsageSummary {
            window_hours,
            total_requests: total_requests.max(0) as u64,
            error_requests: error_requests.max(0) as u64,
            fallback_requests: fallback_requests.max(0) as u64,
            prompt_tokens: prompt_tokens.max(0) as u64,
            completion_tokens: completion_tokens.max(0) as u64,
            embedding_tokens: embedding_tokens.max(0) as u64,
            embedding_requests: embedding_requests.max(0) as u64,
            total_tokens: total_tokens.max(0) as u64,
            total_cost_usd,
            avg_latency_ms,
            avg_ttft_ms,
            cache_read_input_tokens,
            cache_write_input_tokens,
            by_model,
            by_provider,
            by_account,
            by_upstream_key,
            most_failing_key,
            timeseries,
        })
    }
}
