use super::*;

#[derive(Deserialize)]
pub(super) struct SummaryQuery {
    hours: Option<u32>,
}

pub(super) async fn llm_usage_summary_handler(
    State(state): State<AppState>,
    Query(q): Query<SummaryQuery>,
) -> Response {
    if let Some(logs) = &state.pg_logs {
        return match logs.get_usage_summary(q.hours.unwrap_or(24)).await {
            Ok(summary) => Json(summary).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    match state.storage.get_usage_summary(q.hours.unwrap_or(24)) {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn key_pool_stats_handler(
    State(state): State<AppState>,
    Query(q): Query<SummaryQuery>,
) -> Response {
    if let Some(logs) = &state.pg_logs {
        return match logs.get_key_pool_stats(q.hours.unwrap_or(24)).await {
            Ok(stats) => Json(stats).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    match state.storage.get_key_pool_stats(q.hours.unwrap_or(24)) {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn llm_usage_timeseries_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageTimeSeriesFilter>,
) -> Response {
    if let Some(logs) = &state.pg_logs {
        return match logs.get_usage_timeseries(&filter).await {
            Ok(series) => Json(series).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    match state.storage.get_usage_timeseries(&filter) {
        Ok(series) => Json(series).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn llm_logs_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageLogFilter>,
) -> Response {
    if let Some(logs) = &state.pg_logs {
        return match logs.query_usage_logs(&filter).await {
            Ok(page) => Json(page).into_response(),
            Err(e) => usage_query_error_response(e),
        };
    }
    match state.storage.query_usage_logs(&filter) {
        Ok(page) => Json(page).into_response(),
        Err(e) => usage_query_error_response(e),
    }
}

pub(super) fn combo_defs(config: &GatewayConfig, gateway: Option<&str>) -> Vec<ComboDef> {
    if !config.gateways.is_empty() {
        return config
            .gateways
            .iter()
            .filter(|(id, _)| gateway.is_none_or(|g| g == id.as_str()))
            .flat_map(|(_, group)| {
                group.combos.iter().map(|c| ComboDef {
                    id: c.id.clone(),
                    aliases: c.aliases.clone(),
                })
            })
            .collect();
    }
    config
        .llm
        .models
        .iter()
        .map(|m| ComboDef {
            id: m.id.clone(),
            aliases: m.aliases.clone(),
        })
        .collect()
}

/// `GET {ui.path}/api/llm/slo` — success rate, p95 latency and sample count per combo,
/// judged against the saved thresholds. See `storage::combo_slo` for the measurement rules.
pub(super) async fn llm_slo_handler(
    State(state): State<AppState>,
    Query(q): Query<ComboSloQuery>,
) -> Response {
    let (from, to) = match resolve_slo_window(&q) {
        Ok(window) => window,
        Err(e) => return usage_query_error_response(e),
    };
    let gw_filter = q
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut combos = combo_defs(&state.config, gw_filter.as_deref());
    if let Some(only) = q.combo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        combos.retain(|c| c.id == only);
        if combos.is_empty() {
            return (StatusCode::NOT_FOUND, format!("Unknown combo '{}'", only)).into_response();
        }
    }
    let models: Vec<String> = combos
        .iter()
        .flat_map(|c| std::iter::once(c.id.clone()).chain(c.aliases.iter().cloned()))
        .collect();
    let storage = state.storage.clone();
    let (window_from, window_to) = (from.clone(), to.clone());
    let loaded = tokio::task::spawn_blocking(move || {
        let samples =
            storage.combo_slo_samples(&window_from, &window_to, &models, gw_filter.as_deref())?;
        let thresholds = storage.list_combo_slo_thresholds()?;
        Ok::<_, UsageQueryError>((samples, thresholds))
    })
    .await;
    let (samples, thresholds) = match loaded {
        Ok(Ok(data)) => data,
        Ok(Err(e)) => return usage_query_error_response(e),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let default_threshold = thresholds
        .iter()
        .find(|t| t.combo == DEFAULT_THRESHOLD_KEY)
        .cloned()
        .unwrap_or_else(ComboSloThreshold::builtin_default);
    Json(ComboSloResponse {
        from,
        to,
        method: SLO_METHOD,
        default_threshold,
        combos: compute_combo_slo(&samples, &combos, &thresholds),
    })
    .into_response()
}

/// `GET {ui.path}/api/llm/slo/thresholds` — the default (`*`) and per-combo thresholds.
pub(super) async fn llm_slo_thresholds_handler(State(state): State<AppState>) -> Response {
    match state.storage.list_combo_slo_thresholds() {
        Ok(rows) => {
            let default = rows
                .iter()
                .find(|t| t.combo == DEFAULT_THRESHOLD_KEY)
                .cloned()
                .unwrap_or_else(ComboSloThreshold::builtin_default);
            let combos: Vec<_> = rows
                .into_iter()
                .filter(|t| t.combo != DEFAULT_THRESHOLD_KEY)
                .collect();
            Json(serde_json::json!({ "default": default, "combos": combos })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `PUT {ui.path}/api/llm/slo/thresholds/:combo` — save a threshold; `*` is the default.
pub(super) async fn llm_slo_threshold_put_handler(
    State(state): State<AppState>,
    Path(combo): Path<String>,
    Json(input): Json<ComboSloThresholdInput>,
) -> Response {
    let threshold = ComboSloThreshold {
        combo: combo.trim().to_string(),
        success_target_pct: input.success_target_pct,
        p95_target_ms: input.p95_target_ms,
        min_samples: input.min_samples,
        updated_at: None,
    };
    if let Err(message) = threshold.validate() {
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    match state.storage.upsert_combo_slo_threshold(&threshold) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `DELETE {ui.path}/api/llm/slo/thresholds/:combo` — drop an override (or reset the default).
pub(super) async fn llm_slo_threshold_delete_handler(
    State(state): State<AppState>,
    Path(combo): Path<String>,
) -> Response {
    match state.storage.delete_combo_slo_threshold(combo.trim()) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "No saved threshold for this combo").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) fn usage_query_error_response(e: UsageQueryError) -> Response {
    let status = match e {
        UsageQueryError::InvalidFilter(_) => StatusCode::BAD_REQUEST,
        UsageQueryError::TooManyRows(_) => StatusCode::PAYLOAD_TOO_LARGE,
        UsageQueryError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, e.to_string()).into_response()
}

/// `GET {ui.path}/api/llm/logs/export.csv` — every usage log matching the same
/// filters as `/api/llm/logs` (plus `from`/`to` UTC bounds), ignoring pagination.
pub(super) async fn llm_logs_export_handler(
    State(state): State<AppState>,
    Query(filter): Query<UsageLogFilter>,
) -> Response {
    let rows = if let Some(logs) = &state.pg_logs {
        match logs.export_usage_logs(&filter).await {
            Ok(rows) => rows,
            Err(e) => return usage_query_error_response(e),
        }
    } else {
        let storage = state.storage.clone();
        match tokio::task::spawn_blocking(move || storage.export_usage_logs(&filter)).await {
            Ok(Ok(rows)) => rows,
            Ok(Err(e)) => return usage_query_error_response(e),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    };
    // UTF-8 BOM so spreadsheet apps detect the encoding of non-ASCII model names.
    let body = format!("\u{feff}{}", usage_logs_to_csv(&rows));
    let filename = format!(
        "llm-usage-{}.csv",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", filename),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

pub(super) async fn llm_attempts_handler(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Response {
    if let Some(logs) = &state.pg_logs {
        return match logs.query_provider_attempts(&request_id).await {
            Ok(attempts) => Json(serde_json::json!({ "attempts": attempts })).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    match state.storage.query_provider_attempts(&request_id) {
        Ok(attempts) => Json(serde_json::json!({ "attempts": attempts })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn list_virtual_keys_handler(State(state): State<AppState>) -> Response {
    match crate::pg::ops_a::ops_a(&state.storage)
        .list_virtual_keys()
        .await
    {
        Ok(mut keys) => {
            if !state.master_access_token.enabled {
                keys.retain(|key| !crate::rooms::is_policy(&key.id));
            }
            Json(keys).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn create_virtual_key_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateVirtualKeyRequest>,
) -> Response {
    match crate::pg::ops_a::ops_a(&state.storage)
        .create_virtual_key(req)
        .await
    {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

pub(super) async fn update_virtual_key_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateVirtualKeyRequest>,
) -> Response {
    let room = crate::rooms::is_policy(&id);
    let revoking = req.enabled == Some(false);
    if room {
        if !state.master_access_token.enabled {
            return StatusCode::FORBIDDEN.into_response();
        }
        // Only live limits, model, agent servers and irreversible revocation
        // are editable. Room identity and capture policy are immutable.
        if req.enabled == Some(true) || req.name.is_some() || req.metadata.is_some()
            || req.capture.is_some() || req.allowed_gateways.is_some() || req.expires_at.is_some()
            || req.allowed_models.as_deref().is_some_and(|models| {
                !matches!(models, [m] if !m.trim().is_empty() && m == m.trim() && !m.contains('*'))
            })
            || req.allowed_mcp_servers.as_ref().is_some_and(|servers| {
                servers.iter().any(|id| !state.config.mcp.servers.contains_key(id))
            })
            || req.max_budget_usd.is_some_and(|v| !v.is_some_and(|v| v.is_finite() && v > 0.0))
            || req.rpm_limit.is_some_and(|v| !v.is_some_and(|v| v > 0))
            || req.tpm_limit.is_some_and(|v| !v.is_some_and(|v| v > 0 && v <= i64::MAX as u64))
        {
            return (StatusCode::BAD_REQUEST, "Invalid room policy settings").into_response();
        }
    }
    match crate::pg::ops_a::ops_a(&state.storage)
        .update_virtual_key(&id, req)
        .await
    {
        Ok(Some(updated)) if room && !revoking && !updated.enabled => {
            (StatusCode::GONE, "Room policy revoked").into_response()
        }
        Ok(Some(updated)) => Json(updated).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

pub(super) async fn reset_virtual_key_spend_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if crate::rooms::is_policy(&id) {
        return (StatusCode::CONFLICT, "Room policy history must be retained").into_response();
    }
    match crate::pg::ops_a::ops_a(&state.storage)
        .reset_virtual_key_spend(&id)
        .await
    {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn delete_virtual_key_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if crate::rooms::is_policy(&id) {
        return (StatusCode::CONFLICT, "Room policy history must be retained").into_response();
    }
    match crate::pg::ops_a::ops_a(&state.storage)
        .delete_virtual_key(&id)
        .await
    {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Virtual key not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
