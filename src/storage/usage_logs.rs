use super::*;

impl Storage {
    pub fn insert_provider_attempt(&self, attempt: &NewProviderAttempt) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let timestamp = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO llm_provider_attempts
             (request_id, ordinal, provider, model, key_label, outcome, status_code, latency_ms, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                attempt.request_id,
                attempt.ordinal,
                attempt.provider,
                attempt.model,
                attempt.key_label,
                attempt.outcome,
                attempt.status_code,
                attempt.latency_ms,
                timestamp,
            ],
        )?;
        // SQLite keeps the synchronous billing reads; the logs backend gets a copy.
        if let Some(logs) = crate::pg::logs::global() {
            logs.log_attempt(attempt, &timestamp);
        }
        Ok(())
    }

    pub fn query_provider_attempts(
        &self,
        request_id: &str,
    ) -> anyhow::Result<Vec<NewProviderAttempt>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT request_id, ordinal, provider, model, key_label, outcome, status_code, latency_ms
             FROM llm_provider_attempts WHERE request_id = ?1 ORDER BY ordinal",
        )?;
        let attempts = stmt.query_map([request_id], |row| {
            Ok(NewProviderAttempt {
                request_id: row.get(0)?,
                ordinal: row.get(1)?,
                provider: row.get(2)?,
                model: row.get(3)?,
                key_label: row.get(4)?,
                outcome: row.get(5)?,
                status_code: row.get(6)?,
                latency_ms: row.get(7)?,
            })
        })?;
        Ok(attempts.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Insert a completed or failed LLM request usage log
    pub(crate) fn shop_usage(&self, id: &str) -> anyhow::Result<Option<(i64, i64, bool)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage unavailable"))?;
        Ok(conn.query_row("SELECT prompt_tokens,completion_tokens,(status_code>=400 OR error_message IS NOT NULL) FROM llm_usage_logs WHERE request_id=?1 ORDER BY id DESC LIMIT 1", [id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?)
    }

    pub fn insert_usage_log(&self, entry: &NewUsageLog) -> anyhow::Result<i64> {
        self.insert_usage_log_with_metadata(entry, None, None, None)
    }

    pub(crate) fn insert_usage_log_with_metadata(
        &self,
        entry: &NewUsageLog,
        saved_cost_usd: Option<f64>,
        audio_seconds: Option<(f64, f64)>,
        tool_loop: Option<&serde_json::Value>,
    ) -> anyhow::Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let timestamp = chrono::Utc::now().to_rfc3339();

        conn.execute(
            "INSERT INTO llm_usage_logs (
                request_id, gateway, timestamp, virtual_key_id, virtual_key_name,
                ingress_format, requested_model, resolved_provider, resolved_model,
                upstream_key_label, fallback_count, stream, status_code,
                prompt_tokens, completion_tokens, total_tokens,
                cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json, saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            params![
                entry.request_id,
                entry.gateway,
                timestamp,
                entry.virtual_key_id,
                entry.virtual_key_name,
                entry.ingress_format,
                entry.requested_model,
                entry.resolved_provider,
                entry.resolved_model,
                entry.upstream_key_label,
                entry.fallback_count as i64,
                if entry.stream { 1 } else { 0 },
                entry.status_code as i64,
                entry.prompt_tokens as i64,
                entry.completion_tokens as i64,
                entry.total_tokens as i64,
                entry.cost_usd,
                entry.latency_ms,
                entry.ttft_ms,
                entry.error_message,
                entry.prompt_cache.as_ref().map(serde_json::to_string).transpose()?,
                saved_cost_usd,
                entry.grounded,
                audio_seconds.map(|(input, _)| input),
                audio_seconds.map(|(_, output)| output),
                tool_loop.map(serde_json::to_string).transpose()?,
            ],
        )?;

        if let Some(logs) = crate::pg::logs::global() {
            logs.log_usage(entry, &timestamp, saved_cost_usd, audio_seconds, tool_loop);
        }
        Ok(conn.last_insert_rowid())
    }

    /// Build the WHERE clause and bound values shared by list and export
    pub(crate) fn has_split_usage_log(&self, request_id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {e}"))?;
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM llm_usage_logs WHERE request_id = ?1)",
            [request_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn split_usage(
        &self,
        id: &str,
        include_children: bool,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = if include_children {
            format!("{}{id}_*", crate::llm::split::CHILD_PREFIX)
        } else {
            id.to_string()
        };
        self.usage_totals(&pattern)
    }

    pub(crate) fn usage_totals(
        &self,
        pattern: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        self.linked_usage(pattern, pattern)
    }

    pub(crate) fn json_guard_usage(
        &self,
        parent: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = format!("{}{parent}_*", crate::llm::json_guard::CHILD_PREFIX);
        let split_pattern = format!("{}{pattern}", crate::llm::split::CHILD_PREFIX);
        self.linked_usage(&pattern, &split_pattern)
    }

    pub(crate) fn mcp_loop_usage(
        &self,
        parent: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let pattern = format!("{}{parent}_*", crate::llm::mcp_tool_loop::CHILD_PREFIX);
        let guard_pattern = format!("{}{pattern}", crate::llm::json_guard::CHILD_PREFIX);
        self.linked_usage(&pattern, &guard_pattern)
    }

    fn linked_usage(
        &self,
        pattern: &str,
        nested_pattern: &str,
    ) -> anyhow::Result<(crate::llm::types::UsageInfo, f64, bool)> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {e}"))?;
        let row = conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0), COALESCE(SUM(cost_usd), 0), COALESCE(MAX(grounded), 0)
             FROM llm_usage_logs WHERE request_id GLOB ?1 OR request_id GLOB ?2",
            [pattern, nested_pattern],
            |row| {
                Ok((
                    crate::llm::types::UsageInfo {
                        prompt_tokens: row.get::<_, i64>(0)?.max(0) as u64,
                        completion_tokens: row.get::<_, i64>(1)?.max(0) as u64,
                        total_tokens: row.get::<_, i64>(2)?.max(0) as u64,
                        ..Default::default()
                    },
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        Ok(row)
    }

    pub(in crate::storage) fn usage_where(
        filter: &UsageLogFilter,
    ) -> Result<(String, Vec<rusqlite::types::Value>), UsageQueryError> {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(ingress) = filter
            .ingress
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            values.push(ingress.to_owned().into());
            clauses.push(format!("ingress_format = ?{}", values.len()));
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
            values.push(format!("{prefix}{parent}_*").into());
            clauses.push(format!("request_id GLOB ?{}", values.len()));
        }

        if let Some(gw) = filter
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(gw.to_string()));
            clauses.push(format!("gateway = ?{}", values.len()));
        }

        if let Some(model) = filter
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(model.to_string()));
            clauses.push(format!("requested_model = ?{}", values.len()));
        }
        if let Some(provider) = filter
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.push(rusqlite::types::Value::Text(provider.to_string()));
            clauses.push(format!("resolved_provider = ?{}", values.len()));
        }
        if let Some(vk) = filter
            .virtual_key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if vk == "__master__" || vk == "none" {
                clauses.push("virtual_key_id IS NULL".to_string());
            } else {
                values.push(rusqlite::types::Value::Text(vk.to_string()));
                clauses.push(format!("virtual_key_id = ?{}", values.len()));
            }
        }
        if let Some(uk) = filter
            .upstream_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if uk == "(untracked)" {
                clauses.push(
                    "(upstream_key_label IS NULL OR upstream_key_label = '' OR EXISTS (SELECT 1 FROM llm_provider_attempts a WHERE a.request_id = llm_usage_logs.request_id AND (a.key_label IS NULL OR a.key_label = '')))".to_string(),
                );
            } else if filter.upstream_key_failed {
                values.push(rusqlite::types::Value::Text(uk.to_string()));
                clauses.push(format!(
                    "EXISTS (SELECT 1 FROM llm_provider_attempts a WHERE a.request_id = llm_usage_logs.request_id AND a.key_label = ?{} AND a.outcome NOT IN ('success', 'cancelled', 'client_disconnected'))",
                    values.len()
                ));
            } else {
                values.push(rusqlite::types::Value::Text(uk.to_string()));
                let p1 = values.len();
                values.push(rusqlite::types::Value::Text(uk.to_string()));
                let p2 = values.len();
                clauses.push(format!(
                    "(upstream_key_label = ?{} OR EXISTS (SELECT 1 FROM llm_provider_attempts a WHERE a.request_id = llm_usage_logs.request_id AND a.key_label = ?{}))",
                    p1, p2
                ));
            }
        }
        if let Some(sc) = filter.status_class.as_deref() {
            match sc {
                "2xx" => clauses.push("status_code >= 200 AND status_code < 300".to_string()),
                "4xx" => clauses.push("status_code >= 400 AND status_code < 500".to_string()),
                "5xx" => clauses.push("status_code >= 500".to_string()),
                "errors" => clauses.push("status_code >= 400".to_string()),
                _ => {}
            }
        }
        if let Some(search) = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pattern = format!("%{}%", search);
            values.push(rusqlite::types::Value::Text(pattern.clone()));
            let p1 = values.len();
            values.push(rusqlite::types::Value::Text(pattern.clone()));
            let p2 = values.len();
            values.push(rusqlite::types::Value::Text(pattern));
            let p3 = values.len();
            clauses.push(format!(
                "(request_id LIKE ?{} OR requested_model LIKE ?{} OR resolved_model LIKE ?{})",
                p1, p2, p3
            ));
        }

        if let Some(from) = filter
            .from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bound = parse_utc_bound(from).map_err(UsageQueryError::InvalidFilter)?;
            values.push(rusqlite::types::Value::Text(bound));
            clauses.push(format!("timestamp >= ?{}", values.len()));
        }
        if let Some(to) = filter
            .to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bound = parse_utc_bound(to).map_err(UsageQueryError::InvalidFilter)?;
            values.push(rusqlite::types::Value::Text(bound));
            clauses.push(format!("timestamp < ?{}", values.len()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        Ok((where_sql, values))
    }

    /// Query paginated usage logs with optional filters
    pub fn query_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<UsageLogPage, UsageQueryError> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500);
        let offset = filter.offset.unwrap_or(0);
        let (where_sql, values) = Self::usage_where(filter)?;

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let count_sql = format!("SELECT COUNT(*) FROM llm_usage_logs {}", where_sql);
        let total: i64 =
            conn.query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
                r.get(0)
            })?;

        let mut query_values = values;
        query_values.push(rusqlite::types::Value::Integer(limit as i64));
        let limit_idx = query_values.len();
        query_values.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = query_values.len();

        let select_sql = format!(
            "SELECT id, request_id, timestamp, virtual_key_id, virtual_key_name,
                    ingress_format, requested_model, resolved_provider, resolved_model,
                    fallback_count, stream, status_code,
                    prompt_tokens, completion_tokens, total_tokens,
                    cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json,
                    {REPORTED_INPUT_SQL}, {reported_total}, upstream_key_label, gateway,
                    (SELECT c.id FROM captures c WHERE c.request_id = llm_usage_logs.request_id ORDER BY c.created_at DESC LIMIT 1), saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
             FROM llm_usage_logs {}
             ORDER BY id DESC
             LIMIT ?{} OFFSET ?{}",
            where_sql, limit_idx, offset_idx, reported_total = reported_total_sql()
        );

        let mut stmt = conn.prepare(&select_sql)?;
        let iter = stmt.query_map(
            rusqlite::params_from_iter(query_values.iter()),
            Self::map_usage_row,
        )?;

        let mut rows = Vec::new();
        for r in iter {
            rows.push(r?);
        }

        Ok(UsageLogPage {
            total: total.max(0) as u64,
            limit,
            offset,
            rows,
        })
    }

    /// Every usage log matching `filter` (limit/offset ignored), oldest first, for export.
    pub fn export_usage_logs(
        &self,
        filter: &UsageLogFilter,
    ) -> Result<Vec<UsageLogRow>, UsageQueryError> {
        let (where_sql, values) = Self::usage_where(filter)?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let count_sql = format!("SELECT COUNT(*) FROM llm_usage_logs {}", where_sql);
        let total: i64 =
            conn.query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
                r.get(0)
            })?;
        let total = total.max(0) as u64;
        if total > USAGE_EXPORT_MAX_ROWS {
            return Err(UsageQueryError::TooManyRows(total));
        }

        let select_sql = format!(
            "SELECT id, request_id, timestamp, virtual_key_id, virtual_key_name,
                    ingress_format, requested_model, resolved_provider, resolved_model,
                    fallback_count, stream, status_code,
                    prompt_tokens, completion_tokens, total_tokens,
                    cost_usd, latency_ms, ttft_ms, error_message, prompt_cache_json,
                    {REPORTED_INPUT_SQL}, {reported_total}, upstream_key_label, gateway,
                    (SELECT c.id FROM captures c WHERE c.request_id = llm_usage_logs.request_id ORDER BY c.created_at DESC LIMIT 1), saved_cost_usd, grounded, audio_input_seconds, audio_output_seconds, tool_loop_json
             FROM llm_usage_logs {}
             ORDER BY timestamp ASC, id ASC",
            where_sql, reported_total = reported_total_sql()
        );
        let mut stmt = conn.prepare(&select_sql)?;
        let iter = stmt.query_map(
            rusqlite::params_from_iter(values.iter()),
            Self::map_usage_row,
        )?;
        let mut rows = Vec::with_capacity(total as usize);
        for r in iter {
            rows.push(r?);
        }
        Ok(rows)
    }

    pub(in crate::storage) fn map_usage_row(
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<UsageLogRow> {
        let request_id: String = row.get(1)?;
        let split_parent_id = crate::llm::split::parent_id(&request_id).map(str::to_owned);
        let tool_loop_parent_id =
            crate::llm::mcp_tool_loop::parent_id(&request_id).map(str::to_owned);
        Ok(UsageLogRow {
            id: row.get(0)?,
            repair_of: crate::llm::json_guard::parent_id(&request_id).map(str::to_owned),
            request_id,
            split_parent_id,
            tool_loop_parent_id,
            tool_loop: row
                .get::<_, Option<String>>(29)?
                .and_then(|value| serde_json::from_str(&value).ok()),
            gateway: row.get(23)?,
            timestamp: row.get(2)?,
            virtual_key_id: row.get(3)?,
            virtual_key_name: row.get(4)?,
            ingress_format: row.get(5)?,
            requested_model: row.get(6)?,
            resolved_provider: row.get(7)?,
            resolved_model: row.get(8)?,
            upstream_key_label: row.get(22)?,
            fallback_count: row.get::<_, i64>(9)?.max(0) as u32,
            stream: row.get::<_, i64>(10)? != 0,
            status_code: row.get::<_, i64>(11)?.clamp(0, 999) as u16,
            prompt_tokens: row.get::<_, i64>(12)?.max(0) as u64,
            completion_tokens: row.get::<_, i64>(13)?.max(0) as u64,
            total_tokens: row.get::<_, i64>(14)?.max(0) as u64,
            reported_prompt_tokens: row.get::<_, i64>(20)?.max(0) as u64,
            reported_total_tokens: row.get::<_, i64>(21)?.max(0) as u64,
            cost_usd: row.get(15)?,
            latency_ms: row.get(16)?,
            ttft_ms: row.get(17)?,
            error_message: row.get(18)?,
            capture_id: row.get(24)?,
            saved_cost_usd: row.get(25)?,
            grounded: row.get(26)?,
            audio_input_seconds: row.get(27)?,
            audio_output_seconds: row.get(28)?,
            prompt_cache: row
                .get::<_, Option<String>>(19)?
                .map(|value| serde_json::from_str(&value))
                .transpose()
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        19,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
        })
    }
}
