use super::*;

pub(super) async fn llm_health_handler(State(state): State<AppState>) -> Response {
    Json(state.llm.health_snapshot()).into_response()
}

pub(super) async fn llm_provider_keys_health_handler(State(state): State<AppState>) -> Response {
    Json(state.llm.provider_key_health_snapshot()).into_response()
}

#[derive(Deserialize)]
pub(super) struct UpstreamQuotaResetPayload {
    quota_id: String,
    counter: crate::storage::UpstreamCounter,
}

pub(super) async fn llm_upstream_quota_reset_handler(
    State(state): State<AppState>,
    Json(payload): Json<UpstreamQuotaResetPayload>,
) -> Response {
    match state
        .llm
        .reset_provider_key_quota(&payload.quota_id, payload.counter)
    {
        Ok(true) => Json(serde_json::json!({"ok": true})).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Upstream key quota not found").into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to reset upstream key quota",
        )
            .into_response(),
    }
}

pub(super) async fn llm_catalog_handler() -> Response {
    Json(crate::llm::catalog::builtin_provider_catalog()).into_response()
}

pub(super) async fn llm_catalog_env_handler() -> Response {
    Json(crate::llm::catalog::detect_configured_env_vars()).into_response()
}

#[derive(Deserialize)]
pub(super) struct CooldownResetPayload {
    provider: Option<String>,
    model: Option<String>,
}

pub(super) async fn llm_cooldown_reset_handler(
    State(state): State<AppState>,
    payload: Option<Json<CooldownResetPayload>>,
) -> Response {
    if let Some(Json(p)) = payload {
        state
            .llm
            .reset_cooldown(p.provider.as_deref(), p.model.as_deref());
    } else {
        state.llm.reset_cooldown(None, None);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

#[derive(Deserialize)]
pub(super) struct ProviderTestPayload {
    provider: String,
    #[serde(default)]
    provider_config: Option<crate::config::gateways::GatewayProviderConfig>,
    #[serde(default)]
    test_model: Option<String>,
}

pub(super) async fn llm_provider_test_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    let res = state.llm.test_provider(&payload.provider).await;
    Json(res).into_response()
}

pub(super) async fn llm_provider_probe_keys_handler(
    State(state): State<AppState>,
    Query(payload): Query<ProviderTestPayload>,
) -> Response {
    match state
        .llm
        .list_provider_probe_keys(&payload.provider, &state.config.api_key_pools)
    {
        Some(keys) => Json(keys).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider is absent from the active configuration",
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct ProviderKeyTestPayload {
    provider: String,
    key_index: Option<usize>,
}

pub(super) async fn llm_provider_test_keys_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderKeyTestPayload>,
) -> Response {
    match state
        .llm
        .test_provider_keys(
            &payload.provider,
            &state.config.api_key_pools,
            payload.key_index,
        )
        .await
    {
        Some(results) => Json(results).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider or key is absent from the active configuration",
        )
            .into_response(),
    }
}

pub(super) async fn llm_provider_discover_handler(
    State(state): State<AppState>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    let res = state.llm.discover_provider_models(&payload.provider).await;
    Json(res).into_response()
}

pub(super) fn gateway_llm_or_404<'a>(
    state: &'a AppState,
    gw: &str,
) -> Result<&'a crate::llm::LlmRouter, Response> {
    state
        .gateways
        .llm_for(gw)
        .map(|arc| arc.as_ref())
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response())
}

pub(super) async fn gw_health_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    Json(llm.health_snapshot()).into_response()
}

pub(super) async fn gw_provider_keys_health_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    Json(llm.provider_key_health_snapshot()).into_response()
}

pub(super) async fn gw_upstream_quota_reset_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<UpstreamQuotaResetPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm.reset_provider_key_quota(&payload.quota_id, payload.counter) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "Upstream key quota not found").into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to reset upstream key quota",
        )
            .into_response(),
    }
}

pub(super) async fn gw_cooldown_reset_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    payload: Option<Json<CooldownResetPayload>>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if let Some(Json(p)) = payload {
        llm.reset_cooldown(p.provider.as_deref(), p.model.as_deref());
    } else {
        llm.reset_cooldown(None, None);
    }
    if let Some(tasks) = state.gateways.tasks_for(&gw) {
        tasks.reset_cooldown(None);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

pub(super) async fn gw_provider_test_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    if let Some(draft_cfg) = payload.provider_config {
        let llm = state.gateways.llm_for(&gw).unwrap_or(&state.llm);
        let res = llm
            .test_provider_config_with_model(
                &payload.provider,
                &draft_cfg.to_llm_provider(),
                payload.test_model.as_deref(),
            )
            .await;
        return Json(res).into_response();
    }
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let res = llm.test_provider(&payload.provider).await;
    Json(res).into_response()
}

pub(super) async fn gw_provider_probe_keys_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Query(payload): Query<ProviderTestPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm.list_provider_probe_keys(&payload.provider, &state.config.api_key_pools) {
        Some(keys) => Json(keys).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider is absent from the active configuration",
        )
            .into_response(),
    }
}

pub(super) async fn gw_provider_test_keys_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderKeyTestPayload>,
) -> Response {
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    match llm
        .test_provider_keys(
            &payload.provider,
            &state.config.api_key_pools,
            payload.key_index,
        )
        .await
    {
        Some(results) => Json(results).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "Provider or key is absent from the active configuration",
        )
            .into_response(),
    }
}

pub(super) async fn gw_provider_discover_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Json(payload): Json<ProviderTestPayload>,
) -> Response {
    if let Some(draft_cfg) = payload.provider_config {
        let llm = state.gateways.llm_for(&gw).unwrap_or(&state.llm);
        let res = llm
            .discover_provider_models_config(&payload.provider, &draft_cfg.to_llm_provider())
            .await;
        return Json(res).into_response();
    }
    let llm = match gateway_llm_or_404(&state, &gw) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let res = llm.discover_provider_models(&payload.provider).await;
    Json(res).into_response()
}

pub(super) fn parse_bool_query<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")))
}

#[derive(Deserialize)]
pub(super) struct ProviderModelsQuery {
    #[serde(default, deserialize_with = "parse_bool_query")]
    refresh: Option<bool>,
}

pub(super) fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

pub(super) fn catalog_meta_for_provider(
    provider: &str,
    base_url: &str,
) -> HashMap<String, ProviderModelMeta> {
    let mut map = HashMap::new();
    for entry in crate::llm::catalog::builtin_provider_catalog() {
        let base_match = !entry.base_url.is_empty()
            && !base_url.is_empty()
            && base_url
                .trim_end_matches('/')
                .eq_ignore_ascii_case(entry.base_url.trim_end_matches('/'));
        if entry.id == provider || base_match {
            for m in entry.models {
                let mut caps = Vec::new();
                if m.supports_tools {
                    caps.push("tools".to_string());
                }
                if m.supports_vision {
                    caps.push("vision".to_string());
                }
                if m.supports_audio {
                    caps.push("audio".to_string());
                }
                map.insert(
                    m.id.to_string(),
                    ProviderModelMeta {
                        context_window: Some(u64::from(m.context_window)),
                        max_output_tokens: None,
                        input_cost_per_million: Some(m.input_cost_per_million),
                        output_cost_per_million: Some(m.output_cost_per_million),
                        capabilities: caps,
                    },
                );
            }
            break;
        }
    }
    map
}

/// `GET {ui.path}/api/gateways/:gw/providers/:provider/models` — SQLite-cached model list with TTL background refresh.
pub(super) async fn gw_provider_models_handler(
    State(state): State<AppState>,
    Path((gw, provider)): Path<(String, String)>,
    Query(q): Query<ProviderModelsQuery>,
) -> Response {
    let Some(llm_arc) = state.gateways.llm_for(&gw).cloned() else {
        return (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response();
    };
    let Some(prov_cfg) = llm_arc.config().providers.get(&provider) else {
        return (
            StatusCode::NOT_FOUND,
            format!("Provider '{}' not found in gateway '{}'", provider, gw),
        )
            .into_response();
    };

    let base_url = prov_cfg.base_url.clone();
    let base_url_hash = sha256_hex(base_url.trim());
    let ttl_secs = (state.config.model_list_ttl_hours.max(1) as i64) * 3600;
    let now = chrono::Utc::now().timestamp();
    let force_refresh = q.refresh.unwrap_or(false);

    let cached = state
        .storage
        .get_provider_models_cache(&gw, &provider)
        .ok()
        .flatten()
        .filter(|c| c.base_url_hash == base_url_hash);

    if let Some(ref entry) = cached {
        let stale = now.saturating_sub(entry.fetched_at) >= ttl_secs;
        if !force_refresh {
            if stale {
                let bg_llm = llm_arc.clone();
                let bg_storage = state.storage.clone();
                let bg_gw = gw.clone();
                let bg_prov = provider.clone();
                let bg_hash = base_url_hash.clone();
                tokio::spawn(async move {
                    let ts = chrono::Utc::now().timestamp();
                    match bg_llm.fetch_provider_models_live(&bg_prov).await {
                        Ok((models, metadata)) => {
                            let _ =
                                bg_storage.upsert_provider_models_cache(&CachedProviderModels {
                                    gateway: bg_gw,
                                    provider: bg_prov,
                                    base_url_hash: bg_hash,
                                    models,
                                    metadata,
                                    source: "live".to_string(),
                                    fetched_at: ts,
                                    error: None,
                                });
                        }
                        Err(err) => {
                            let _ =
                                bg_storage.set_provider_models_error(&bg_gw, &bg_prov, Some(&err));
                        }
                    }
                });
            }
            return Json(serde_json::json!({
                "gateway": entry.gateway,
                "provider": entry.provider,
                "models": entry.models,
                "metadata": entry.metadata,
                "source": entry.source,
                "fetched_at": entry.fetched_at,
                "stale": stale,
                "error": entry.error,
            }))
            .into_response();
        }
    }

    match llm_arc.fetch_provider_models_live(&provider).await {
        Ok((models, metadata)) => {
            let entry = CachedProviderModels {
                gateway: gw.clone(),
                provider: provider.clone(),
                base_url_hash,
                models,
                metadata,
                source: "live".to_string(),
                fetched_at: now,
                error: None,
            };
            let _ = state.storage.upsert_provider_models_cache(&entry);
            Json(serde_json::json!({
                "gateway": entry.gateway,
                "provider": entry.provider,
                "models": entry.models,
                "metadata": entry.metadata,
                "source": entry.source,
                "fetched_at": entry.fetched_at,
                "stale": false,
                "error": entry.error,
            }))
            .into_response()
        }
        Err(err) => {
            if let Some(old) = cached {
                let _ = state
                    .storage
                    .set_provider_models_error(&gw, &provider, Some(&err));
                Json(serde_json::json!({
                    "gateway": old.gateway,
                    "provider": old.provider,
                    "models": old.models,
                    "metadata": old.metadata,
                    "source": old.source,
                    "fetched_at": old.fetched_at,
                    "stale": true,
                    "error": err,
                }))
                .into_response()
            } else {
                let models = crate::llm::catalog::catalog_models_for_provider(&provider, &base_url);
                let metadata = catalog_meta_for_provider(&provider, &base_url);
                Json(serde_json::json!({
                    "gateway": gw,
                    "provider": provider,
                    "models": models,
                    "metadata": metadata,
                    "source": "catalog",
                    "fetched_at": 0,
                    "stale": true,
                    "error": err,
                }))
                .into_response()
            }
        }
    }
}
