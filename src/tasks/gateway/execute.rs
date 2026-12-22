use crate::tasks::*;

impl TaskGateway {
    /// Execute a configured task pipeline by `task_id` with full fallback + parameter mapping
    pub async fn execute_task(
        &self,
        task_id: &str,
        headers: &HeaderMap,
        state: &AppState,
        input: Value,
        want_raw_binary: bool,
    ) -> Response {
        self.execute_task_with_path(task_id, None, headers, state, input, want_raw_binary)
            .await
    }

    pub async fn execute_task_with_path(
        &self,
        task_id: &str,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        state: &AppState,
        input: Value,
        want_raw_binary: bool,
    ) -> Response {
        let client = match self
            .effective_llm(&state.llm)
            .authenticate(headers, &state.master_access_token)
        {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
                self.emit_early_rejection(&early_id, task_id, status, &msg, 0.0);
                return openai_error_response(status, err_type, &msg);
            }
        };

        let Some(pipeline) = self.find_pipeline(task_id) else {
            let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
            let msg = self
                .no_pipeline_message(&format!("Unknown or disabled task pipeline '{}'", task_id));
            self.emit_early_rejection(&early_id, task_id, StatusCode::NOT_FOUND, &msg, 0.0);
            return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &msg);
        };

        match self
            .execute_task_structured_with_context(
                task_id,
                ingress_path,
                Some(headers),
                &client,
                state,
                input,
            )
            .await
        {
            Ok(ok) => {
                let target_stub = TaskTargetConfig {
                    provider: Some(ok.provider_label.clone()),
                    url: None,
                    api_key: None,
                    api_keys: vec![],
                    key_strategy: ApiKeyStrategy::RoundRobin,
                    api_key_pool: None,
                    oauth_pool: None,
                    auth_header: None,
                    auth_prefix: None,
                    adapter: TaskAdapter::Template,
                    model: ok.model,
                    priority: 1,
                    weight: 1,
                    method: None,
                    endpoint_path: None,
                    headers: HashMap::new(),
                    static_params: HashMap::new(),
                    param_value_map: HashMap::new(),
                    request_template: None,
                    response_map: HashMap::new(),
                    output_mode: TaskOutputMode::Auto,
                    timeout_seconds: None,
                    enabled: true,
                };
                self.build_task_response(
                    pipeline,
                    &target_stub,
                    ok.adapter_res,
                    want_raw_binary,
                    &ok.request_id,
                    &ok.provider_label,
                    ok.fallbacks,
                    ok.key_label.as_deref(),
                    ok.decision_calls,
                )
            }
            Err((status, err_type, msg)) => openai_error_response(status, err_type, &msg),
        }
    }

    pub(crate) async fn execute_task_structured(
        &self,
        task_id: &str,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        self.execute_task_structured_with_headers(task_id, None, client, state, input)
            .await
    }

    pub(crate) async fn execute_task_structured_with_headers(
        &self,
        task_id: &str,
        ingress_headers: Option<&HeaderMap>,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        self.execute_task_structured_with_context(
            task_id,
            None,
            ingress_headers,
            client,
            state,
            input,
        )
        .await
    }

    pub(crate) async fn execute_task_structured_with_context(
        &self,
        task_id: &str,
        ingress_path: Option<&str>,
        ingress_headers: Option<&HeaderMap>,
        client: &AuthenticatedClient,
        state: &AppState,
        input: Value,
    ) -> Result<TaskExecutionSuccess, (StatusCode, &'static str, String)> {
        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        // Claim the trace before decision-rerank sub-calls identify it with their `_dN` ids.
        crate::request_trace::identify(&self.gateway_id, Some(&request_id), None);

        let Some(pipeline) = self.find_pipeline(task_id) else {
            let msg = self
                .no_pipeline_message(&format!("Unknown or disabled task pipeline '{}'", task_id));
            self.emit_early_rejection(
                &request_id,
                task_id,
                StatusCode::NOT_FOUND,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return Err((StatusCode::NOT_FOUND, "invalid_request_error", msg));
        };

        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_gateways.is_empty()
                && !vk
                    .allowed_gateways
                    .iter()
                    .any(|g| g == "*" || g == &self.gateway_id)
            {
                let msg = format!(
                    "Virtual key '{}' is not permitted to access gateway '{}'",
                    vk.name, self.gateway_id
                );
                self.emit_early_rejection(
                    &request_id,
                    &pipeline.id,
                    StatusCode::FORBIDDEN,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return Err((StatusCode::FORBIDDEN, "permission_error", msg));
            }
            if !vk.allowed_models.is_empty()
                && !vk
                    .allowed_models
                    .iter()
                    .any(|m| m == "*" || m == task_id || m == &pipeline.id)
            {
                let msg = format!(
                    "Virtual key '{}' is not permitted for task '{}'",
                    vk.name, task_id
                );
                self.emit_early_rejection(
                    &request_id,
                    &pipeline.id,
                    StatusCode::FORBIDDEN,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return Err((StatusCode::FORBIDDEN, "permission_error", msg));
            }
        }

        let empty_headers = HeaderMap::new();
        let req_headers = ingress_headers.unwrap_or(&empty_headers);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &pipeline.id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            req_headers,
        );
        collector.set_traffic_type(match pipeline.task_type {
            TaskType::TextToAudio => "tts",
            TaskType::AudioToText => "stt",
            TaskType::TextToImage => "image",
            TaskType::ImageToText => "image_to_text",
            TaskType::Embedding => "embedding",
            TaskType::Rerank => "rerank",
            TaskType::JevDecision => "decision",
            TaskType::Custom => "task",
        });
        let input_bytes = if collector.is_active() {
            serde_json::to_vec(&input).unwrap_or_default()
        } else {
            Vec::new()
        };
        if collector.is_active() {
            let fallback_path = format!("/v1/tasks/{}", task_id);
            let path = ingress_path.unwrap_or(&fallback_path);
            collector.record_ingress_request(
                "POST",
                path,
                req_headers,
                &input_bytes,
                "application/json",
            );
        }

        let ordered = self.order_targets(pipeline);
        if ordered.is_empty() {
            return Err((
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                format!(
                    "Task '{}' has no enabled targets with enabled providers",
                    task_id
                ),
            ));
        }

        let cooldown_secs = pipeline
            .cooldown_seconds
            .unwrap_or(self.config.default_cooldown_seconds);
        let max_retries = pipeline
            .max_retries
            .unwrap_or(self.config.default_max_retries) as usize;
        let max_attempts = (1 + max_retries).min(ordered.len());

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: pipeline.id.clone(),
            client: client
                .virtual_key()
                .map(|k| k.name.clone())
                .unwrap_or_else(|| "master".to_string()),
            ingress: format!("{:?}", pipeline.task_type),
        });

        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No task targets succeeded");
        let mut ordinal: u32 = 0;

        for (attempt_idx, (target_idx, target)) in
            ordered.into_iter().take(max_attempts).enumerate()
        {
            if target.adapter == TaskAdapter::DecisionRerank {
                ordinal += 1;
                let attempt_started = Instant::now();
                let provider_label = target
                    .provider
                    .clone()
                    .unwrap_or_else(|| "decision".to_string());
                let (explicit_dec_gw, dec_cfg, prov_timeout) = target
                    .provider
                    .as_deref()
                    .and_then(|p| self.decision_providers.get(p))
                    .cloned()
                    .unwrap_or_else(|| (None, DecisionRerankConfig::default(), None));
                let timeout = Duration::from_secs(
                    target
                        .timeout_seconds
                        .or(prov_timeout)
                        .unwrap_or(self.config.default_timeout_seconds)
                        .max(1),
                );
                if collector.is_active() {
                    let dec_gw = explicit_dec_gw.as_deref().unwrap_or("default");
                    collector.record_attempt_request(
                        ordinal,
                        &provider_label,
                        &target.model,
                        &format!("internal://decision/{dec_gw}"),
                        "{}".to_string(),
                        &input_bytes,
                        "application/json",
                    );
                }
                match decision_rerank::execute_decision_rerank(
                    state,
                    &request_id,
                    &pipeline.id,
                    &target.model,
                    explicit_dec_gw.as_deref(),
                    &dec_cfg,
                    &input,
                    timeout,
                )
                .await
                {
                    Ok(dec_out) => {
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: None,
                            status: Some(200),
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: "success".to_string(),
                            reason: None,
                            decision_calls: Some(dec_out.decision_calls),
                            mode: Some(dec_out.mode.as_str().to_string()),
                        });
                        self.record_target_success(&pipeline.id, target_idx, 200);
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            let raw = serde_json::to_vec(&dec_out.body).unwrap_or_default();
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                Some(200),
                                "{}".to_string(),
                                &raw,
                                "application/json",
                            );
                            collector.record_ingress_response(
                                200,
                                &HeaderMap::new(),
                                &raw,
                                "application/json",
                            );
                            collector.finish(&self.capture, 200, latency_ms, attempt_idx as u32)
                        } else {
                            None
                        };
                        self.record_usage_with_capture(
                            client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            None,
                            attempt_idx as u32,
                            200,
                            dec_out.prompt_tokens,
                            dec_out.completion_tokens,
                            dec_out.total_tokens,
                            dec_out.cost_usd,
                            latency_ms,
                            None,
                            capture_id,
                        );
                        return Ok(TaskExecutionSuccess {
                            adapter_res: AdapterResult::Json(dec_out.body),
                            request_id,
                            provider_label,
                            model: target.model.clone(),
                            key_label: None,
                            fallbacks: attempt_idx as u32,
                            decision_calls: Some(dec_out.decision_calls),
                        });
                    }
                    Err((status_opt, err_msg, failure_kind)) => {
                        last_error = err_msg.clone();
                        last_status = status_opt
                            .and_then(|c| StatusCode::from_u16(c).ok())
                            .unwrap_or(StatusCode::BAD_GATEWAY);
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt.or(Some(last_status.as_u16())),
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: None,
                            status: status_opt,
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: match failure_kind {
                                AdapterFailureKind::ClientInvalid => "client_invalid",
                                _ => "fallback_error",
                            }
                            .to_string(),
                            reason: Some(err_msg),
                            decision_calls: None,
                            mode: Some(dec_cfg.mode.as_str().to_string()),
                        });
                        if matches!(failure_kind, AdapterFailureKind::ClientInvalid) {
                            let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                            let capture_id = if collector.is_active() {
                                let err_body = serde_json::to_vec(&serde_json::json!({
                                    "error": { "message": &last_error, "type": "invalid_request_error" }
                                }))
                                .unwrap_or_default();
                                collector.record_ingress_response(
                                    last_status.as_u16(),
                                    &HeaderMap::new(),
                                    &err_body,
                                    "application/json",
                                );
                                collector.finish(
                                    &self.capture,
                                    last_status.as_u16(),
                                    latency_ms,
                                    attempt_idx as u32,
                                )
                            } else {
                                None
                            };
                            self.record_usage_with_capture(
                                client,
                                &request_id,
                                pipeline,
                                &provider_label,
                                &target.model,
                                None,
                                attempt_idx as u32,
                                last_status.as_u16(),
                                0,
                                0,
                                0,
                                0.0,
                                latency_ms,
                                Some(last_error.clone()),
                                capture_id,
                            );
                            return Err((last_status, "invalid_request_error", last_error));
                        }
                        self.record_target_failure(
                            &pipeline.id,
                            target_idx,
                            status_opt,
                            last_error.clone(),
                            cooldown_secs,
                        );
                        continue;
                    }
                }
            }

            let (base_url, static_headers, keys, timeout_override) = match self
                .resolve_target_conn_async(task_id, target_idx, target, state)
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    last_error = e.to_string();
                    continue;
                }
            };

            let provider_label = target.provider.clone().unwrap_or_else(|| base_url.clone());
            let timeout = Duration::from_secs(
                timeout_override
                    .unwrap_or(self.config.default_timeout_seconds)
                    .max(1),
            );

            let mut target_had_failure = false;

            for key in &keys {
                ordinal += 1;
                let attempt_started = Instant::now();
                let quota_ticket = if let Some(quota) = &key.quota {
                    match crate::pg::ops_a::ops_a(&self.storage).admit_upstream_key(
                        &quota.id,
                        quota.limits,
                        chrono::Utc::now().timestamp(),
                    ) {
                        Ok(Some(ticket)) => Some(ticket),
                        Ok(None) => {
                            last_status = StatusCode::TOO_MANY_REQUESTS;
                            last_error = "Upstream API key quota exhausted".into();
                            continue;
                        }
                        Err(_) => {
                            last_status = StatusCode::TOO_MANY_REQUESTS;
                            last_error = "Upstream API key quota could not be checked".into();
                            continue;
                        }
                    }
                } else {
                    None
                };

                if collector.is_active() {
                    let req_url = format!(
                        "{}{}",
                        base_url.trim_end_matches('/'),
                        target.endpoint_path.as_deref().unwrap_or("")
                    );
                    let hdr_json = serde_json::to_string(&crate::capture::redact::redact_headers(
                        static_headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                        collector.redact_headers_config(),
                    ))
                    .unwrap_or_else(|_| "{}".to_string());
                    collector.record_attempt_request(
                        ordinal,
                        &provider_label,
                        &target.model,
                        &req_url,
                        hdr_json,
                        &input_bytes,
                        "application/json",
                    );
                }

                let oauth_mgr = self
                    .oauth
                    .as_ref()
                    .or_else(|| state.llm.oauth())
                    .unwrap_or(&state.oauth);
                if let Some(ref cid) = key.oauth_connection_id {
                    oauth_mgr.mark_connection_used(cid);
                }

                let mut active_key = key.clone();
                let mut invoke_res = self
                    .invoke_adapter(
                        target,
                        &base_url,
                        &static_headers,
                        &active_key,
                        &input,
                        timeout,
                    )
                    .await;
                if let Err((Some(401), _, _)) = &invoke_res {
                    if let Some(ref cid) = key.oauth_connection_id {
                        if let Ok(refreshed) = oauth_mgr
                            .force_refresh_connection(
                                cid,
                                Some("runtime_401"),
                                key.secret.as_deref(),
                            )
                            .await
                        {
                            active_key = ResolvedProviderKey::from_oauth(&refreshed);
                            invoke_res = self
                                .invoke_adapter(
                                    target,
                                    &base_url,
                                    &static_headers,
                                    &active_key,
                                    &input,
                                    timeout,
                                )
                                .await;
                        }
                    }
                }
                let key = &active_key;

                match invoke_res {
                    Ok((status_code, adapter_res)) => {
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: mask_key_label(Some(&key.label)),
                            status: Some(status_code),
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: "success".to_string(),
                            reason: None,
                            decision_calls: None,
                            mode: None,
                        });
                        self.record_target_success(&pipeline.id, target_idx, status_code);
                        let active_llm = self.effective_llm(&state.llm);
                        if let Some(ref prov) = target.provider {
                            active_llm.key_balancer().record_key_success(prov, key);
                        }

                        let (prompt_tokens, completion_tokens, total_tokens, audio_seconds) =
                            match &adapter_res {
                                AdapterResult::Json(val) => {
                                    let u = extract_openai_usage(val);
                                    let dur = val
                                        .get("duration_seconds")
                                        .and_then(Value::as_f64)
                                        .unwrap_or(0.0);
                                    (u.prompt_tokens, u.completion_tokens, u.total_tokens, dur)
                                }
                                AdapterResult::Binary { .. } => {
                                    if pipeline.task_type == TaskType::TextToAudio {
                                        let chars = input
                                            .get("text")
                                            .or_else(|| input.get("input"))
                                            .or_else(|| input.get("ssml"))
                                            .and_then(Value::as_str)
                                            .map(|s| s.chars().count() as u64)
                                            .unwrap_or(0);
                                        (chars, 0, chars, 0.0)
                                    } else {
                                        (0, 0, 0, 0.0)
                                    }
                                }
                            };
                        if let Some(ticket) = quota_ticket {
                            let _ = crate::pg::ops_a::ops_a(&self.storage)
                                .settle_upstream_key_with_audio(
                                    ticket,
                                    total_tokens,
                                    audio_seconds,
                                    None,
                                );
                        }

                        let cost_usd = compute_task_unit_cost(
                            pipeline.task_type,
                            self.unit_cost(&pipeline.id, target_idx),
                            &input,
                            &adapter_res,
                            None,
                        );
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            match &adapter_res {
                                AdapterResult::Json(val) => {
                                    let raw = serde_json::to_vec(val).unwrap_or_default();
                                    collector.record_attempt_response(
                                        ordinal,
                                        &provider_label,
                                        &target.model,
                                        Some(status_code),
                                        "{}".to_string(),
                                        &raw,
                                        "application/json",
                                    );
                                    collector.record_ingress_response(
                                        status_code,
                                        &HeaderMap::new(),
                                        &raw,
                                        "application/json",
                                    );
                                }
                                AdapterResult::Binary {
                                    bytes,
                                    content_type,
                                    ..
                                } => {
                                    collector.record_attempt_response(
                                        ordinal,
                                        &provider_label,
                                        &target.model,
                                        Some(status_code),
                                        "{}".to_string(),
                                        bytes,
                                        content_type.as_str(),
                                    );
                                    collector.record_ingress_response(
                                        status_code,
                                        &HeaderMap::new(),
                                        bytes,
                                        content_type.as_str(),
                                    );
                                }
                            }
                            collector.finish(
                                &self.capture,
                                status_code,
                                latency_ms,
                                attempt_idx as u32,
                            )
                        } else {
                            None
                        };
                        self.record_usage_with_capture(
                            client,
                            &request_id,
                            pipeline,
                            &provider_label,
                            &target.model,
                            Some(key.label.clone()),
                            attempt_idx as u32,
                            status_code,
                            prompt_tokens,
                            completion_tokens,
                            total_tokens,
                            cost_usd,
                            latency_ms,
                            None,
                            capture_id,
                        );

                        return Ok(TaskExecutionSuccess {
                            adapter_res,
                            request_id,
                            provider_label,
                            model: target.model.clone(),
                            key_label: key.key_index.map(|_| key.label.clone()),
                            fallbacks: attempt_idx as u32,
                            decision_calls: None,
                        });
                    }
                    Err((status_opt, err_msg, failure_kind)) => {
                        last_error = err_msg.clone();
                        last_status = status_opt
                            .and_then(|c| StatusCode::from_u16(c).ok())
                            .unwrap_or(StatusCode::BAD_GATEWAY);
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt.or(Some(last_status.as_u16())),
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &provider_label,
                                &target.model,
                                status_opt,
                                "{}".to_string(),
                                err_msg.as_bytes(),
                                "text/plain",
                            );
                        }
                        self.live_logs.emit(LiveLogEvent::Attempt {
                            request_id: request_id.clone(),
                            timestamp: now_iso(),
                            gateway: self.gateway_id.clone(),
                            combo: pipeline.id.clone(),
                            ordinal,
                            provider: provider_label.clone(),
                            model: target.model.clone(),
                            key_label: mask_key_label(Some(&key.label)),
                            status: status_opt,
                            latency_ms: attempt_started.elapsed().as_secs_f64() * 1000.0,
                            outcome: match failure_kind {
                                AdapterFailureKind::RetryKeyAndTarget => "retry_error",
                                AdapterFailureKind::FallbackNextTarget => "fallback_error",
                                AdapterFailureKind::ClientInvalid => "client_invalid",
                            }
                            .to_string(),
                            reason: Some(err_msg.clone()),
                            decision_calls: None,
                            mode: None,
                        });

                        match failure_kind {
                            AdapterFailureKind::RetryKeyAndTarget => {
                                warn!(
                                    "Task '{}' target[{}] ({}:{}) key={} failed: {}",
                                    task_id,
                                    target_idx,
                                    provider_label,
                                    target.model,
                                    key.label,
                                    err_msg
                                );
                                let active_llm = self.effective_llm(&state.llm);
                                if let Some(ref prov) = target.provider {
                                    active_llm.key_balancer().record_key_failure(
                                        prov,
                                        key,
                                        status_opt,
                                        err_msg.clone(),
                                        cooldown_secs,
                                    );
                                }
                                target_had_failure = true;
                                continue;
                            }
                            AdapterFailureKind::FallbackNextTarget => {
                                warn!(
                                    "Task '{}' target[{}] ({}:{}) failed ({}), falling back to next target: {}",
                                    task_id,
                                    target_idx,
                                    provider_label,
                                    target.model,
                                    last_status.as_u16(),
                                    err_msg
                                );
                                target_had_failure = true;
                                break;
                            }
                            AdapterFailureKind::ClientInvalid => {
                                let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                                let capture_id = if collector.is_active() {
                                    let err_json = serde_json::to_vec(&json!({
                                        "error": {
                                            "type": "invalid_request_error",
                                            "message": &last_error
                                        }
                                    }))
                                    .unwrap_or_default();
                                    collector.record_ingress_response(
                                        last_status.as_u16(),
                                        &HeaderMap::new(),
                                        &err_json,
                                        "application/json",
                                    );
                                    collector.finish(
                                        &self.capture,
                                        last_status.as_u16(),
                                        latency_ms,
                                        attempt_idx as u32,
                                    )
                                } else {
                                    None
                                };
                                self.record_usage_with_capture(
                                    client,
                                    &request_id,
                                    pipeline,
                                    &provider_label,
                                    &target.model,
                                    Some(key.label.clone()),
                                    attempt_idx as u32,
                                    last_status.as_u16(),
                                    0,
                                    0,
                                    0,
                                    0.0,
                                    latency_ms,
                                    Some(last_error.clone()),
                                    capture_id,
                                );
                                return Err((last_status, "invalid_request_error", last_error));
                            }
                        }
                    }
                }
            }

            if target_had_failure {
                self.record_target_failure(
                    &pipeline.id,
                    target_idx,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    cooldown_secs,
                );
            }
        }

        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        let capture_id = if collector.is_active() {
            let err_json = serde_json::to_vec(&json!({
                "error": {
                    "type": "upstream_error",
                    "message": &last_error
                }
            }))
            .unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                &HeaderMap::new(),
                &err_json,
                "application/json",
            );
            collector.finish(
                &self.capture,
                last_status.as_u16(),
                latency_ms,
                max_attempts.saturating_sub(1) as u32,
            )
        } else {
            None
        };
        self.record_usage_with_capture(
            client,
            &request_id,
            pipeline,
            "none",
            "",
            None,
            max_attempts.saturating_sub(1) as u32,
            last_status.as_u16(),
            0,
            0,
            0,
            0.0,
            latency_ms,
            Some(last_error.clone()),
            capture_id,
        );
        Err((last_status, "upstream_error", last_error))
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::tasks) fn build_task_response(
        &self,
        pipeline: &TaskPipelineConfig,
        target: &TaskTargetConfig,
        adapter_res: AdapterResult,
        want_raw_binary: bool,
        request_id: &str,
        provider_label: &str,
        fallbacks: u32,
        key_label: Option<&str>,
        decision_calls: Option<u32>,
    ) -> Response {
        let raw_pref = want_raw_binary || target.output_mode == TaskOutputMode::BinaryRaw;
        let mut resp = match adapter_res {
            AdapterResult::Binary {
                bytes,
                content_type,
                format,
            } => {
                if raw_pref {
                    let mut r = (StatusCode::OK, bytes).into_response();
                    if let Ok(ct) = HeaderValue::from_str(&content_type) {
                        r.headers_mut().insert(axum::http::header::CONTENT_TYPE, ct);
                    }
                    r
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let mut body = json!({
                        "task_id": pipeline.id,
                        "task_type": pipeline.task_type,
                        "provider": provider_label,
                        "model": target.model,
                        "audio_base64": b64,
                        "content_type": content_type,
                        "format": format,
                        "byte_length": bytes.len(),
                    });
                    if content_type.starts_with("image/") {
                        body["images"] = json!([{
                            "b64_json": b64,
                            "mime_type": content_type
                        }]);
                    }
                    (StatusCode::OK, Json(body)).into_response()
                }
            }
            AdapterResult::Json(mut json_val) => {
                if let Some(obj) = json_val.as_object_mut() {
                    obj.entry("task_id".to_string())
                        .or_insert_with(|| json!(pipeline.id));
                    obj.entry("provider".to_string())
                        .or_insert_with(|| json!(provider_label));
                    obj.entry("model".to_string())
                        .or_insert_with(|| json!(target.model));
                }
                (StatusCode::OK, Json(json_val)).into_response()
            }
        };

        let hdrs = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(request_id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&pipeline.id) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-task-id"), v);
        }
        if let Ok(v) = HeaderValue::from_str(provider_label) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-provider"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&target.model) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-model"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&fallbacks.to_string()) {
            hdrs.insert(HeaderName::from_static("x-open-gateway-fallbacks"), v);
        }
        if let Some(kl) = key_label {
            if let Ok(v) = HeaderValue::from_str(kl) {
                hdrs.insert(HeaderName::from_static("x-open-gateway-key-label"), v);
            }
        }
        if let Some(calls) = decision_calls {
            if let Ok(v) = HeaderValue::from_str(&calls.to_string()) {
                hdrs.insert(HeaderName::from_static("x-open-gateway-decision-calls"), v);
            }
        }
        resp
    }

    pub(in crate::tasks) fn emit_early_rejection(
        &self,
        request_id: &str,
        combo: &str,
        status: StatusCode,
        reason: &str,
        latency_ms: f64,
    ) {
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: request_id.to_string(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: combo.to_string(),
            provider: String::new(),
            model: String::new(),
            status: status.as_u16(),
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            saved_cost_usd: None,
            latency_ms,
            error: Some(reason.to_string()),
            captured: false,
            capture_id: None,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_usage(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        pipeline: &TaskPipelineConfig,
        provider: &str,
        model: &str,
        upstream_key_label: Option<String>,
        fallback_count: u32,
        status_code: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        latency_ms: f64,
        error_message: Option<String>,
    ) {
        self.record_usage_with_capture(
            client,
            request_id,
            pipeline,
            provider,
            model,
            upstream_key_label,
            fallback_count,
            status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            latency_ms,
            error_message,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_usage_with_capture(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        pipeline: &TaskPipelineConfig,
        provider: &str,
        model: &str,
        upstream_key_label: Option<String>,
        fallback_count: u32,
        status_code: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        latency_ms: f64,
        error_message: Option<String>,
        capture_id: Option<String>,
    ) {
        let model_label = if self.llm.is_some() {
            pipeline.id.clone()
        } else {
            format!("task:{}", pipeline.id)
        };
        let ingress = format!(
            "task_{}",
            serde_json::to_string(&pipeline.task_type)
                .unwrap_or_else(|_| "\"custom\"".into())
                .trim_matches('"')
        );
        self.metrics.record_llm_usage(
            &model_label,
            provider,
            status_code,
            prompt_tokens,
            completion_tokens,
            fallback_count > 0,
        );
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: request_id.to_string(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: model_label.clone(),
            provider: provider.to_string(),
            model: model.to_string(),
            status: status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            saved_cost_usd: None,
            latency_ms,
            error: error_message.clone(),
            captured: capture_id.is_some(),
            capture_id,
        });
        if let Some(vk) = client.virtual_key() {
            if cost_usd > 0.0 {
                crate::pg::ops_a::ops_a(&self.storage)
                    .record_virtual_key_spend_detached(&vk.id, cost_usd);
            }
        }
        let _ = self.storage.insert_usage_log(&NewUsageLog {
            request_id: request_id.to_string(),
            gateway: self.gateway_id.clone(),
            virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
            virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
            ingress_format: ingress,
            requested_model: model_label,
            resolved_provider: provider.to_string(),
            resolved_model: model.to_string(),
            upstream_key_label,
            fallback_count,
            stream: false,
            status_code,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_usd,
            grounded: false,
            prompt_cache: None,
            latency_ms,
            ttft_ms: None,
            error_message,
        });
    }
}
