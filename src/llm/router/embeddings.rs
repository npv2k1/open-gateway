use crate::llm::*;

impl LlmRouter {
    /// Execute `/v1/embeddings` request with fallback
    pub async fn execute_embeddings(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_embeddings_with_path(None, headers, master, req_body)
            .await
    }

    pub async fn execute_embeddings_with_path(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        crate::request_trace::identify(&self.gateway_id, Some(&request_id), None);
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                self.emit_early_rejection(
                    &request_id,
                    req_body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim(),
                    status,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return openai_error_response(status, err_type, &msg);
            }
        };
        self.execute_embeddings_as(
            ingress_path,
            headers,
            client,
            req_body,
            request_id,
            started_at,
        )
        .await
    }

    pub(in crate::llm) async fn execute_embeddings_as(
        &self,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        client: AuthenticatedClient,
        req_body: Value,
        request_id: String,
        started_at: Instant,
    ) -> Response {
        let requested_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(
                &request_id,
                &requested_model,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return openai_error_response(status, err_type, &msg);
        }

        if requested_model.is_empty() {
            let msg = "Missing required field 'model'";
            self.emit_early_rejection(
                &request_id,
                "",
                StatusCode::BAD_REQUEST,
                msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return openai_error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg);
        }

        let route = match self
            .resolve_targets_or_empty_gateway_msg(&requested_model)
            .and_then(super::nested::require_flat)
        {
            Ok(r) => r,
            Err(msg) => {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &msg);
            }
        };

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
            return openai_error_response(status, err_type, &msg);
        }

        if route.strategy == crate::config::LlmRoutingStrategy::Auto
            || (self.config.auto_routing.is_some() && route.virtual_model_id == "auto")
        {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Auto routing is supported only on /chat/completions",
            );
        }

        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            client.virtual_key().map(|k| k.capture.as_str()),
            headers,
        );
        collector.set_traffic_type("embedding");
        if collector.is_active() {
            let body_bytes = serde_json::to_vec(&req_body).unwrap_or_default();
            collector.record_ingress_request(
                "POST",
                ingress_path.unwrap_or("/v1/embeddings"),
                headers,
                &body_bytes,
                "application/json",
            );
        }

        self.live_logs.emit(LiveLogEvent::RequestStarted {
            request_id: request_id.clone(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: route.virtual_model_id.clone(),
            client: client_display_name(&client),
            ingress: "openai_embeddings".to_string(),
        });

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0u32;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No embedding targets succeeded");
        let mut last_provider = String::new();
        let mut last_model = String::new();
        let mut last_key_label: Option<String> = None;

        let estimated_prompt_tokens = translate::count_embedding_input_tokens(&req_body);
        let encoding_format = req_body
            .get("encoding_format")
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut attempted_targets = 0;
        for (attempt_idx, target) in route.targets.iter().enumerate() {
            if attempted_targets >= max_attempts {
                break;
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };
            if matches!(
                provider_cfg.format,
                ProviderFormat::Anthropic
                    | ProviderFormat::Jev
                    | ProviderFormat::GeminiDecision
                    | ProviderFormat::CloudflareClef
                    | ProviderFormat::GeminiInteractions
            ) {
                continue;
            }

            let mut upstream_endpoint = UpstreamEndpoint::Embeddings;
            let payload = match provider_cfg.format {
                ProviderFormat::Openai => {
                    let mut p = req_body.clone();
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert("model".to_string(), json!(target.model));
                    }
                    p
                }
                ProviderFormat::Gemini => {
                    let model = target
                        .model
                        .strip_prefix("models/")
                        .unwrap_or(&target.model);
                    if model == catalog::RETIRED_GEMINI_EMBEDDING_MODEL
                        && reqwest::Url::parse(&provider_cfg.base_url)
                            .ok()
                            .is_some_and(|url| {
                                url.host_str() == Some("generativelanguage.googleapis.com")
                            })
                    {
                        last_status = StatusCode::NOT_FOUND;
                        last_error = format!(
                            "Google retired {}. Use {} for new embeddings and re-embed any existing index before comparing vectors.",
                            catalog::RETIRED_GEMINI_EMBEDDING_MODEL,
                            catalog::GEMINI_EMBEDDING_MODEL,
                        );
                        continue;
                    }
                    match openai_embedding_to_gemini_payload(&req_body, &target.model) {
                        Ok((p, is_batch)) => {
                            if is_batch {
                                upstream_endpoint = UpstreamEndpoint::EmbeddingsBatch;
                            }
                            p
                        }
                        Err(e) => {
                            return openai_error_response(
                                StatusCode::BAD_REQUEST,
                                "invalid_request_error",
                                &e.to_string(),
                            );
                        }
                    }
                }
                ProviderFormat::Anthropic
                | ProviderFormat::Jev
                | ProviderFormat::GeminiDecision
                | ProviderFormat::CloudflareClef
                | ProviderFormat::GeminiInteractions => continue,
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
                last_provider = target.provider.clone();
                last_model = target.model.clone();
                last_key_label = Some(key.label.clone());
                ordinal += 1;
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
                let (emb_resp, eff_key) = match self
                    .send_upstream_with_oauth_retry(
                        &mut collector,
                        &mut attempt,
                        &target.provider,
                        provider_cfg,
                        key,
                        upstream_endpoint,
                        &target.model,
                        false,
                        None,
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
                last_key_label = Some(key.label.clone());
                match emb_resp {
                    Ok(resp) if resp.status().is_success() => {
                        let status_code = resp.status().as_u16();
                        attempt.record.status_code = Some(status_code);
                        let trace = attempt.trace.take();
                        attempt.finish("success");
                        self.selector
                            .record_success(&target.provider, &target.model);
                        self.key_balancer.record_key_success(&target.provider, key);
                        if let Some(ref secret) = key.secret {
                            self.metrics.record_api_key_usage(secret, &target.provider);
                        }
                        let resp_hdrs = if collector.is_active() {
                            header_map_to_redacted_json(
                                resp.headers(),
                                collector.redact_headers_config(),
                            )
                        } else {
                            "{}".to_string()
                        };
                        let raw_response = resp.text().await;
                        let body_error = raw_response
                            .as_ref()
                            .err()
                            .map(crate::request_trace::transport_error);
                        let raw_resp_txt = raw_response.unwrap_or_default();
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                Some(status_code),
                                resp_hdrs,
                                raw_resp_txt.as_bytes(),
                                "application/json",
                            );
                        }
                        let parsed = serde_json::from_str(&raw_resp_txt);
                        if let Some(mut span) = trace {
                            span.log_body(
                                "upstream_response",
                                raw_resp_txt.as_bytes(),
                                key.secret.as_deref(),
                            );
                            span.finish(
                                body_error.or_else(|| parsed.is_err().then_some("invalid_json")),
                            );
                        }
                        let parsed: Value = parsed.unwrap_or_else(|_| json!({}));
                        let (out, usage): (Value, UsageInfo) = match provider_cfg.format {
                            ProviderFormat::Gemini => gemini_embedding_to_openai(
                                &parsed,
                                &requested_model,
                                encoding_format.as_deref(),
                                estimated_prompt_tokens,
                            ),
                            _ => {
                                let mut p = parsed;
                                if let Some(obj) = p.as_object_mut() {
                                    obj.insert("model".to_string(), json!(requested_model));
                                }
                                maybe_encode_openai_embeddings_base64(
                                    &mut p,
                                    encoding_format.as_deref(),
                                );
                                let mut u = translate::extract_openai_usage(&p);
                                if u.prompt_tokens == 0
                                    && u.total_tokens == 0
                                    && estimated_prompt_tokens > 0
                                {
                                    u.prompt_tokens = estimated_prompt_tokens;
                                    u.total_tokens = estimated_prompt_tokens;
                                    p["usage"] = json!({
                                        "prompt_tokens": estimated_prompt_tokens,
                                        "total_tokens": estimated_prompt_tokens
                                    });
                                } else if u.prompt_tokens == 0 && u.total_tokens > 0 {
                                    u.prompt_tokens = u.total_tokens;
                                }
                                (p, u)
                            }
                        };
                        if let Some(quota) = quota {
                            quota.finish(&self.storage, usage);
                        }
                        let cost_usd = estimate_cost_usd(
                            usage,
                            target.input_cost_per_million,
                            target.output_cost_per_million,
                        );
                        let mut http_resp = (StatusCode::OK, Json(out.clone())).into_response();
                        attach_gateway_headers(
                            http_resp.headers_mut(),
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
                                StatusCode::OK.as_u16(),
                                http_resp.headers(),
                                &body_bytes,
                                "application/json",
                            );
                            collector.finish(
                                &self.capture,
                                StatusCode::OK.as_u16(),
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
                                ingress_format: "openai_embeddings".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code,
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: 0,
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
                        return http_resp;
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        attempt.record.status_code = Some(sc);
                        last_status = StatusCode::from_u16(sc).unwrap_or(StatusCode::BAD_GATEWAY);
                        let mut err_raw = resp.text().await.unwrap_or_default();
                        attempt.log_response_body(err_raw.as_bytes(), key.secret.as_deref());
                        attempt.trace_error_body(&err_raw, key.secret.as_deref());
                        last_error = if provider_cfg.format == ProviderFormat::Gemini {
                            err_raw = redact_known_secret(err_raw, key.secret.as_deref());
                            sanitize_gemini_error_body(sc, &err_raw)
                        } else {
                            truncate_error(&err_raw)
                        };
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
                        self.record_completed_usage(
                            &client,
                            None,
                            NewUsageLog {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: "openai_embeddings".to_string(),
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count: attempt_idx as u32,
                                stream: false,
                                status_code: sc,
                                prompt_tokens: 0,
                                completion_tokens: 0,
                                total_tokens: 0,
                                cost_usd: 0.0,
                                grounded: false,
                                prompt_cache: None,
                                latency_ms: started_at.elapsed().as_secs_f64() * 1000.0,
                                ttft_ms: None,
                                error_message: Some(last_error.clone()),
                            },
                        );
                        if collector.is_active() {
                            let err_body = serde_json::to_vec(&serde_json::json!({
                                "error": { "message": &last_error, "type": "upstream_error" }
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
                                started_at.elapsed().as_secs_f64() * 1000.0,
                                attempt_idx as u32,
                            );
                        }
                        let mut err_resp =
                            openai_error_response(last_status, "upstream_error", &last_error);
                        attach_gateway_headers(
                            err_resp.headers_mut(),
                            &request_id,
                            &target.provider,
                            &target.model,
                            attempt_idx as u32,
                            None,
                        );
                        return err_resp;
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

        let fallback_count = max_attempts.saturating_sub(1) as u32;
        self.record_completed_usage(
            &client,
            None,
            NewUsageLog {
                request_id: request_id.clone(),
                gateway: self.gateway_id.clone(),
                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                ingress_format: "openai_embeddings".to_string(),
                requested_model: requested_model.clone(),
                resolved_provider: last_provider,
                resolved_model: last_model,
                upstream_key_label: last_key_label,
                fallback_count,
                stream: false,
                status_code: last_status.as_u16(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms: started_at.elapsed().as_secs_f64() * 1000.0,
                ttft_ms: None,
                error_message: Some(last_error.clone()),
            },
        );
        if collector.is_active() {
            let err_body = serde_json::to_vec(&serde_json::json!({
                "error": { "message": &last_error, "type": "upstream_error" }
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
                started_at.elapsed().as_secs_f64() * 1000.0,
                fallback_count,
            );
        }
        let mut resp = openai_error_response(last_status, "upstream_error", &last_error);
        if let Ok(v) = HeaderValue::from_str(&request_id) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        resp
    }
}
