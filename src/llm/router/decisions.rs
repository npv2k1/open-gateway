use crate::llm::*;

impl LlmRouter {
    /// Execute a Jev ("System One") structured decision request (`/v1/jev/decide` or `/v1/systemone`).
    /// Routes directly to `ProviderFormat::Jev` upstreams or emulates cleanly on LLM fallback targets.
    /// Execute a unified Decision request (`POST /decisions` and legacy aliases).
    /// Supports `gemini_decision`, `jev`, `openai`, `anthropic`, and `gemini` providers in any combo.
    pub(crate) async fn execute_decision_internal(
        &self,
        client: AuthenticatedClient,
        req_body: Value,
        timeout_override: Option<Duration>,
        request_id_override: Option<String>,
        ingress_headers: Option<&HeaderMap>,
    ) -> Result<Value, (StatusCode, &'static str, String, Option<HeaderMap>)> {
        self.execute_decision_internal_with_path(
            client,
            req_body,
            timeout_override,
            request_id_override,
            ingress_headers,
            None,
        )
        .await
    }

    pub(crate) async fn execute_decision_internal_with_path(
        &self,
        client: AuthenticatedClient,
        req_body: Value,
        timeout_override: Option<Duration>,
        request_id_override: Option<String>,
        ingress_headers: Option<&HeaderMap>,
        ingress_path: Option<&str>,
    ) -> Result<Value, (StatusCode, &'static str, String, Option<HeaderMap>)> {
        let started_at = Instant::now();
        let request_id = request_id_override.unwrap_or_else(crate::arena::request_id);
        crate::request_trace::identify(&self.gateway_id, Some(&request_id), None);

        let canonical = validate_decision_request(&req_body).map_err(|e| {
            let msg = e.to_string();
            let raw_model = req_body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            self.emit_early_rejection(
                &request_id,
                raw_model,
                StatusCode::BAD_REQUEST,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            (StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
        })?;

        let requested_model = canonical
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let route = self
            .resolve_targets_or_empty_gateway_msg(&requested_model)
            .and_then(super::nested::require_flat)
            .map_err(|msg| {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                (StatusCode::NOT_FOUND, "invalid_request_error", msg, None)
            })?;

        crate::request_trace::combo(&route.virtual_model_id);
        if let Err((status, err_type, msg)) =
            self.check_model_acl(&client, &requested_model, &route.virtual_model_id)
        {
            self.emit_early_rejection(
                &request_id,
                &route.virtual_model_id,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return Err((status, err_type, msg, None));
        }

        if route.strategy == crate::config::LlmRoutingStrategy::Auto
            || (self.config.auto_routing.is_some() && route.virtual_model_id == "auto")
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Auto routing is supported only on /chat/completions".to_string(),
                None,
            ));
        }

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: route.virtual_model_id.clone(),
            client: client_display_name(&client),
            ingress: "decision".to_string(),
        });

        let empty_hdrs = HeaderMap::new();
        let hdr_ref = ingress_headers.unwrap_or(&empty_hdrs);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            hdr_ref,
        );
        collector.set_traffic_type("decision");
        if collector.is_active() {
            let body_bytes = serde_json::to_vec(&canonical).unwrap_or_default();
            collector.record_ingress_request(
                "POST",
                ingress_path.unwrap_or("/v1/decisions"),
                hdr_ref,
                &body_bytes,
                "application/json",
            );
        }

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0u32;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No decision targets succeeded");
        let mut attempted_targets = 0;
        // (provider, model, key label) of the last upstream attempt, for the failure log
        let mut last_attempt: Option<(String, String, String)> = None;

        for (attempt_idx, target) in route.targets.iter().enumerate() {
            if attempted_targets >= max_attempts {
                break;
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };

            let is_gem_decision = provider_cfg.format == ProviderFormat::GeminiDecision
                || (provider_cfg.format == ProviderFormat::Gemini
                    && catalog::is_gemini_decision_model(&target.model));

            if provider_cfg.format != ProviderFormat::CloudflareClef
                && canonical
                    .get("images")
                    .and_then(Value::as_array)
                    .is_some_and(|imgs| !imgs.is_empty())
            {
                warn!(
                    provider = %target.provider,
                    format = ?provider_cfg.format,
                    "Decision request includes 'images', which is ignored for non-Clef provider"
                );
            }

            let (endpoint, payload, adapter_kind) = if is_gem_decision {
                let mut p = serde_json::Map::new();
                p.insert(
                    "model".to_string(),
                    json!(target
                        .model
                        .strip_prefix("models/")
                        .unwrap_or(&target.model)),
                );
                p.insert(
                    "input".to_string(),
                    jev::prepare_gemini_decision_input(
                        canonical.get("input").unwrap_or(&Value::Null),
                    ),
                );
                p.insert(
                    "questions".to_string(),
                    jev::prepare_gemini_decision_questions(
                        canonical.get("questions").unwrap_or(&json!({})),
                    ),
                );
                (UpstreamEndpoint::Decisions, Value::Object(p), 0u8)
            } else if provider_cfg.format == ProviderFormat::Jev {
                let mut p = serde_json::Map::new();
                p.insert("model".to_string(), json!(target.model));
                p.insert(
                    "state".to_string(),
                    canonical.get("input").cloned().unwrap_or(Value::Null),
                );
                p.insert(
                    "questions".to_string(),
                    canonical.get("questions").cloned().unwrap_or(json!({})),
                );
                if let Some(meta) = canonical.get("metadata") {
                    p.insert("metadata".to_string(), meta.clone());
                }
                (UpstreamEndpoint::Jev, Value::Object(p), 1u8)
            } else if provider_cfg.format == ProviderFormat::CloudflareClef {
                match clef::prepare_clef_payload(&canonical, &target.model) {
                    Ok(p) => (UpstreamEndpoint::CloudflareClef, p, 3u8),
                    Err(e) => {
                        last_status = StatusCode::BAD_REQUEST;
                        last_error = e.to_string();
                        continue;
                    }
                }
            } else {
                let chat_ir = decision_request_to_llm_chat(&canonical, &target.model);
                match translate_chat_request(
                    IngressFormat::OpenAi,
                    provider_cfg.format,
                    &chat_ir,
                    &target.model,
                ) {
                    Ok(p) => (UpstreamEndpoint::Chat, p, 2u8),
                    Err(e) => {
                        last_error = e.to_string();
                        continue;
                    }
                }
            };

            let candidate_keys = match self
                .resolve_candidate_keys(&target.provider, provider_cfg)
                .await
            {
                Ok(k) => k,
                Err(msg) => {
                    last_status = StatusCode::BAD_GATEWAY;
                    last_error = msg;
                    continue;
                }
            };
            let mut provider_had_retryable_failure = false;
            let mut target_attempted = false;

            for key in &candidate_keys {
                if provider_cfg.format == ProviderFormat::CloudflareClef
                    && key.account_id.is_none()
                    && !provider_cfg.base_url.contains("/accounts/")
                {
                    warn!(
                        provider = %target.provider,
                        key_label = %key.label,
                        "Skipping Cloudflare Clef key without account_id"
                    );
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Cloudflare Clef key '{}' is missing 'account_id'",
                        key.label
                    );
                    continue;
                }
                let quota = match self.admit_upstream(key, target) {
                    Ok(quota) => quota,
                    Err(message) => {
                        crate::request_trace::event(
                            "quota_skipped",
                            crate::request_trace::Target {
                                request_id: Some(&request_id),
                                gateway: Some(&self.gateway_id),
                                combo: Some(&route.virtual_model_id),
                                provider: Some(&target.provider),
                                model: Some(&target.model),
                                key_label: Some(&key.label),
                                host: provider_cfg.host.as_deref(),
                            },
                        );
                        last_status = StatusCode::TOO_MANY_REQUESTS;
                        last_error = message.into();
                        continue;
                    }
                };
                if !target_attempted {
                    target_attempted = true;
                    attempted_targets += 1;
                }
                ordinal += 1;
                last_attempt = Some((
                    target.provider.clone(),
                    target.model.clone(),
                    key.label.clone(),
                ));
                let mut attempt = ProviderAttempt::new(
                    self.storage.clone(),
                    &request_id,
                    ordinal,
                    target,
                    Some(key.label.as_str()),
                )
                .with_live(
                    &self.live_logs,
                    &self.gateway_id,
                    &route.virtual_model_id,
                );

                let payload_bytes = if collector.is_active() {
                    serde_json::to_vec(&payload).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (dec_resp, eff_key) = match self
                    .send_upstream_with_oauth_retry(
                        &mut collector,
                        &mut attempt,
                        &target.provider,
                        provider_cfg,
                        key,
                        endpoint,
                        &target.model,
                        false,
                        timeout_override,
                        None,
                        &payload,
                        &payload_bytes,
                    )
                    .await
                {
                    Ok((resp, k)) => (Ok(resp), k),
                    Err(UpstreamSendErr::Build(e)) => {
                        attempt.finish("build_error");
                        last_error = e.to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            None,
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                    Err(UpstreamSendErr::Transport(e)) => (Err(e), key.clone()),
                };
                let key = &eff_key;
                match dec_resp {
                    Ok(resp) if resp.status().is_success() => {
                        let status_code = resp.status().as_u16();
                        attempt.record.status_code = Some(status_code);
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let raw_text = match resp.text().await {
                            Ok(t) => t,
                            Err(e) => {
                                last_error = format!("Invalid decision response body: {}", e);
                                attempt.trace_error_body(&last_error, key.secret.as_deref());
                                attempt.finish("invalid_json");
                                provider_had_retryable_failure = true;
                                continue;
                            }
                        };
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(status_code),
                                resp_hdrs,
                                raw_text.as_bytes(),
                                "application/json",
                            );
                        }
                        attempt.log_response_body(raw_text.as_bytes(), key.secret.as_deref());
                        let parsed: Value = match serde_json::from_str(&raw_text) {
                            Ok(v) => v,
                            Err(e) => {
                                last_error = format!("Invalid decision JSON response: {}", e);
                                attempt.trace_error_body(&last_error, None);
                                attempt.finish("invalid_json");
                                provider_had_retryable_failure = true;
                                continue;
                            }
                        };

                        let (answers, usage, emulated) = match adapter_kind {
                            0 => (
                                parsed.get("answers").cloned().unwrap_or_else(|| json!({})),
                                translate::gemini_decision_usage(&parsed),
                                false,
                            ),
                            1 => {
                                let (norm, u) = normalize_jev_response(&parsed, &requested_model);
                                (
                                    norm.get("answers").cloned().unwrap_or_else(|| json!({})),
                                    u,
                                    false,
                                )
                            }
                            3 => match clef::parse_clef_response(&parsed, &requested_model) {
                                Ok((ans, u)) => (ans, u, false),
                                Err(err) if err.retryable => {
                                    last_error = err.message.clone();
                                    attempt.trace_error_body(&last_error, key.secret.as_deref());
                                    attempt.finish("retryable_upstream_error");
                                    let sc = if err.code == Some(429) { 429 } else { 503 };
                                    self.key_balancer.record_key_failure(
                                        &target.provider,
                                        key,
                                        Some(sc),
                                        err.message,
                                        route.cooldown_seconds,
                                    );
                                    provider_had_retryable_failure = true;
                                    continue;
                                }
                                Err(err) => {
                                    attempt.trace_error_body(&err.message, key.secret.as_deref());
                                    attempt.finish("upstream_error");
                                    return Err((
                                        StatusCode::BAD_REQUEST,
                                        "upstream_error",
                                        err.to_string(),
                                        None,
                                    ));
                                }
                            },
                            _ => {
                                let (oa_resp, u) = translate_chat_response(
                                    IngressFormat::OpenAi,
                                    provider_cfg.format,
                                    &parsed,
                                    &target.model,
                                );
                                let txt = extract_assistant_text_from_openai_resp(&oa_resp);
                                match llm_chat_text_to_decision_answers(&txt, &canonical) {
                                    Ok(ans) => (ans, u, true),
                                    Err(e) => {
                                        attempt.finish("invalid_json");
                                        last_error = e.to_string();
                                        provider_had_retryable_failure = true;
                                        continue;
                                    }
                                }
                            }
                        };

                        attempt.finish("success");
                        self.selector
                            .record_success(&target.provider, &target.model);
                        self.key_balancer.record_key_success(&target.provider, key);
                        if let Some(ref secret) = key.secret {
                            self.metrics.record_api_key_usage(secret, &target.provider);
                        }

                        let usage = usage.normalize();
                        if let Some(quota) = quota {
                            quota.finish(&self.storage, usage);
                        }
                        let cost_usd = estimate_cost_usd(
                            usage,
                            target.input_cost_per_million,
                            target.output_cost_per_million,
                        );
                        let dec_id = format!(
                            "dec_{}",
                            request_id.strip_prefix("req_").unwrap_or(&request_id)
                        );
                        let out = build_canonical_decision_response(
                            &dec_id,
                            &requested_model,
                            &target.provider,
                            &target.model,
                            answers,
                            usage,
                            emulated,
                        );
                        let mut hdrs = HeaderMap::new();
                        attach_gateway_headers(
                            &mut hdrs,
                            &request_id,
                            &target.provider,
                            &target.model,
                            attempt_idx as u32,
                            key.key_index.map(|_| key.label.as_str()),
                        );
                        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                        let capture_id = if collector.is_active() {
                            let body_bytes = serde_json::to_vec(&out).unwrap_or_default();
                            collector.record_ingress_response(
                                status_code,
                                &hdrs,
                                &body_bytes,
                                "application/json",
                            );
                            collector.finish(
                                &self.capture,
                                status_code,
                                latency_ms,
                                attempt_idx as u32,
                            )
                        } else {
                            None
                        };
                        self.record_completed_usage_with_capture(
                            &client,
                            None,
                            NewUsageLog {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: "decision".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code,
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: usage.completion_tokens,
                                total_tokens: usage.total_tokens,
                                cost_usd,
                                grounded: false,
                                prompt_cache: None,
                                latency_ms,
                                ttft_ms: None,
                                error_message: None,
                            },
                            capture_id,
                        );
                        return Ok(
                            json!({ "body": out, "cost_usd": cost_usd, "headers_provider": target.provider, "headers_model": target.model, "request_id": request_id, "fallbacks": attempt_idx, "key_label": key.key_index.map(|_| key.label.clone()) }),
                        );
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        attempt.record.status_code = Some(sc);
                        last_status = StatusCode::from_u16(sc).unwrap_or(StatusCode::BAD_GATEWAY);
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let err_txt = resp.text().await.unwrap_or_default();
                        attempt.log_response_body(err_txt.as_bytes(), key.secret.as_deref());
                        attempt.trace_error_body(&err_txt, key.secret.as_deref());
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(sc),
                                resp_hdrs,
                                err_txt.as_bytes(),
                                "text/plain",
                            );
                        }
                        last_error = truncate_error(&err_txt);
                        let retryable = is_retryable_status(sc);
                        attempt.finish(if retryable {
                            "retryable_http_error"
                        } else {
                            "http_error"
                        });
                        if retryable {
                            self.key_balancer.record_key_failure(
                                &target.provider,
                                key,
                                Some(sc),
                                last_error.clone(),
                                route.cooldown_seconds,
                            );
                            provider_had_retryable_failure = true;
                            continue;
                        }
                        self.record_decision_failure(
                            &client,
                            &request_id,
                            &requested_model,
                            last_attempt,
                            attempted_targets.saturating_sub(1) as u32,
                            last_status,
                            &last_error,
                            started_at.elapsed().as_secs_f64() * 1000.0,
                        );
                        return Err((last_status, "upstream_error", last_error, None));
                    }
                    Err(e) => {
                        let is_timeout = e.is_timeout();
                        attempt.finish(if is_timeout {
                            "timeout"
                        } else {
                            "transport_error"
                        });
                        last_status = if is_timeout {
                            StatusCode::GATEWAY_TIMEOUT
                        } else {
                            StatusCode::BAD_GATEWAY
                        };
                        last_error = e.without_url().to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            Some(last_status.as_u16()),
                            last_error.clone(),
                            route.cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                    }
                }
            }

            if provider_had_retryable_failure {
                self.selector.record_failure(
                    &target.provider,
                    &target.model,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    route.cooldown_seconds,
                );
            }
        }

        if collector.is_active() {
            let err_json =
                serde_json::to_vec(&json!({"error":{"message": last_error}})).unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                &HeaderMap::new(),
                &err_json,
                "application/json",
            );
            let _ = collector.finish(
                &self.capture,
                last_status.as_u16(),
                started_at.elapsed().as_secs_f64() * 1000.0,
                max_attempts.saturating_sub(1) as u32,
            );
        }
        self.record_decision_failure(
            &client,
            &request_id,
            &requested_model,
            last_attempt,
            attempted_targets.saturating_sub(1) as u32,
            last_status,
            &last_error,
            started_at.elapsed().as_secs_f64() * 1000.0,
        );
        Err((last_status, "upstream_error", last_error, None))
    }

    /// Log a decision request that failed after reaching an upstream, so it shows in the usage
    /// logs (and in per-key drill-downs) like failed chat and embedding requests do.
    #[allow(clippy::too_many_arguments)]
    fn record_decision_failure(
        &self,
        client: &AuthenticatedClient,
        request_id: &str,
        requested_model: &str,
        last_attempt: Option<(String, String, String)>,
        fallback_count: u32,
        status: StatusCode,
        error: &str,
        latency_ms: f64,
    ) {
        let Some((provider, model, key_label)) = last_attempt else {
            return;
        };
        self.record_completed_usage(
            client,
            None,
            NewUsageLog {
                request_id: request_id.to_string(),
                gateway: self.gateway_id.clone(),
                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                ingress_format: "decision".to_string(),
                requested_model: requested_model.to_string(),
                resolved_provider: provider,
                resolved_model: model,
                upstream_key_label: Some(key_label),
                fallback_count,
                stream: false,
                status_code: status.as_u16(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms,
                ttft_ms: None,
                error_message: Some(error.to_string()),
            },
        );
    }

    pub async fn execute_jev(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_jev_with_path(None, headers, master, req_body)
            .await
    }

    pub async fn execute_jev_with_path(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let mut hdrs = headers.clone();
        apply_gemini_client_key(&mut hdrs);
        let req_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let client = match self.authenticate(&hdrs, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
                return openai_error_response(status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
            return openai_error_response(status, err_type, &msg);
        }
        match self
            .execute_decision_internal_with_path(
                client,
                req_body,
                None,
                None,
                Some(&hdrs),
                ingress_path,
            )
            .await
        {
            Ok(res) => {
                let mut http_resp = (StatusCode::OK, Json(res["body"].clone())).into_response();
                let kl = res["key_label"].as_str();
                attach_gateway_headers(
                    http_resp.headers_mut(),
                    res["request_id"].as_str().unwrap_or(""),
                    res["headers_provider"].as_str().unwrap_or(""),
                    res["headers_model"].as_str().unwrap_or(""),
                    res["fallbacks"].as_u64().unwrap_or(0) as u32,
                    kl,
                );
                http_resp
            }
            Err((status, err_type, msg, _)) => openai_error_response(status, err_type, &msg),
        }
    }
}
