use super::nested::{Limit, SendBudget, Walk};
use crate::llm::*;

impl LlmRouter {
    /// Execute chat completion / messages request with fallback across tiers and modality bridging
    pub async fn execute_chat(
        &self,
        ingress: IngressFormat,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        self.execute_chat_with_path(ingress, None, headers, master, req_body)
            .await
    }

    pub async fn execute_chat_with_path(
        &self,
        ingress: IngressFormat,
        ingress_path: Option<&str>,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
        req_body: Value,
    ) -> Response {
        let req_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let early_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        crate::request_trace::identify(&self.gateway_id, None, None);
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                crate::request_trace::identify(&self.gateway_id, Some(&early_id), None);
                self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
                return format_error_response(ingress, status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            self.emit_early_rejection(&early_id, &req_model, status, &msg, 0.0);
            return format_error_response(ingress, status, err_type, &msg);
        }
        let default_path = match ingress {
            IngressFormat::Anthropic => "/v1/messages",
            IngressFormat::Gemini => "/v1beta/generateContent",
            IngressFormat::GeminiDecision => "/v1/decisions",
            IngressFormat::OpenAi => "/v1/chat/completions",
            IngressFormat::Responses => "/v1/responses",
        };
        let path = ingress_path.unwrap_or(default_path);
        self.execute_chat_inner(ingress, headers, path, client, req_body, true, None)
            .await
    }

    pub(crate) async fn execute_arena_chat(
        &self,
        ingress: IngressFormat,
        request: Value,
    ) -> Response {
        self.execute_chat_inner(
            ingress,
            &crate::arena::internal_headers(),
            "/internal/arena",
            AuthenticatedClient::Master,
            request,
            true,
            None,
        )
        .await
    }

    /// Execute an internal non-streaming OpenAI helper chat call (no recursion into modality bridge)
    pub async fn call_helper_chat(
        &self,
        helper_model: &str,
        mut req_body: Value,
    ) -> anyhow::Result<Value> {
        if let Some(obj) = req_body.as_object_mut() {
            obj.insert("model".to_string(), json!(helper_model));
            obj.insert("stream".to_string(), json!(false));
        }
        let empty_hdrs = HeaderMap::new();
        let future = Box::pin(self.execute_chat_inner(
            IngressFormat::OpenAi,
            &empty_hdrs,
            "/internal/helper",
            AuthenticatedClient::Master,
            req_body,
            false,
            None,
        ));
        let resp = future.await;
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
            .await
            .map_err(|e| anyhow::anyhow!("Failed reading helper response body: {}", e))?;
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("Helper model returned invalid JSON: {}", e))?;
        if !status.is_success() {
            let msg = parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Helper model call failed");
            anyhow::bail!("HTTP {}: {}", status.as_u16(), msg);
        }
        Ok(parsed)
    }

    pub(in crate::llm) async fn reserve_chat_budget(
        &self,
        ingress: IngressFormat,
        client: &AuthenticatedClient,
        request_id: &str,
        request: &Value,
        payload: &Value,
        target: &ResolvedTarget,
    ) -> Result<Option<BudgetReservation>, (StatusCode, &'static str, &'static str)> {
        let Some(key) = client
            .virtual_key()
            .filter(|key| key.max_budget_usd.is_some())
        else {
            return Ok(None);
        };
        let (output_cap, choices) = if ingress == IngressFormat::GeminiDecision {
            (Some(0), None)
        } else if ingress == IngressFormat::Gemini {
            let config = payload
                .get("generationConfig")
                .or_else(|| payload.get("generation_config"))
                .unwrap_or(&Value::Null);
            (
                config["maxOutputTokens"]
                    .as_u64()
                    .or_else(|| config["max_output_tokens"].as_u64()),
                config["candidateCount"]
                    .as_u64()
                    .or_else(|| config["candidate_count"].as_u64()),
            )
        } else {
            (
                ["max_tokens", "max_completion_tokens"]
                    .iter()
                    .filter_map(|field| request[*field].as_u64())
                    .max(),
                request["n"].as_u64(),
            )
        };
        let Some(output_cap) = output_cap else {
            return Ok(None);
        };
        if target.input_cost_per_million == 0.0 && target.output_cost_per_million == 0.0 {
            return Ok(None);
        }
        // Serialized bytes approximate prompt tokens conservatively for text-only payloads.
        let prompt = payload.to_string().len() as u64;
        let choices = choices.unwrap_or(1).max(1);
        let estimate = estimate_cost_usd(
            UsageInfo {
                prompt_tokens: prompt,
                completion_tokens: output_cap.saturating_mul(choices),
                total_tokens: 0,
                ..UsageInfo::default()
            },
            target.input_cost_per_million,
            target.output_cost_per_million,
        );
        match crate::pg::ops_a::ops_a(&self.storage)
            .reserve_budget(request_id, &key.id, estimate)
            .await
        {
            Ok(true) => Ok(Some(BudgetReservation {
                storage: self.storage.clone(),
                request_id: request_id.to_owned(),
                actual_cost: 0.0,
            })),
            Ok(false) => Err((
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "Insufficient virtual API key budget for the requested token limit",
            )),
            Err(error) => {
                warn!(%request_id, %error, "Budget reservation failed");
                Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "gateway_error",
                    "Budget reservation failed",
                ))
            }
        }
    }

    pub(in crate::llm) async fn execute_chat_inner(
        &self,
        ingress: IngressFormat,
        ingress_headers: &HeaderMap,
        ingress_path: &str,
        client: AuthenticatedClient,
        mut req_body: Value,
        allow_modality_bridge: bool,
        mut shop_hold: Option<shop::Hold>,
    ) -> Response {
        let started_at = Instant::now();
        let request_id = shop_hold
            .as_ref()
            .map(|h| h.id.clone())
            .or_else(split::child_request_id)
            .or_else(json_guard::child_request_id)
            .or_else(mcp_tool_loop::child_request_id)
            .or_else(|| responses::request_id(ingress))
            .unwrap_or_else(crate::arena::request_id);
        crate::request_trace::identify(
            &self.gateway_id,
            Some(&request_id),
            client.virtual_key().map(|key| key.id.as_str()),
        );
        let guard_disabled = req_body
            .as_object_mut()
            .and_then(|body| body.remove("og_json_guard"))
            .and_then(|value| value.as_bool())
            == Some(false);
        let mcp_override = req_body.as_object_mut().and_then(|body| body.remove("mcp"));

        let requested_model = req_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if requested_model.is_empty() {
            let msg = "Missing required field 'model'";
            self.emit_early_rejection(
                &request_id,
                "",
                StatusCode::BAD_REQUEST,
                msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return format_error_response(
                ingress,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                msg,
            );
        }

        let mut route = match json_guard::take_route(&request_id).map_or_else(
            || self.resolve_targets_or_empty_gateway_msg(&requested_model),
            Ok,
        ) {
            Ok(r) => r,
            Err(msg) => {
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::NOT_FOUND,
                    &msg,
                    started_at.elapsed().as_secs_f64() * 1000.0,
                );
                return format_error_response(
                    ingress,
                    StatusCode::NOT_FOUND,
                    "invalid_request_error",
                    &msg,
                );
            }
        };

        crate::request_trace::combo(&route.virtual_model_id);
        let nested = route.targets.iter().any(|target| target.combo.is_some());
        if nested && (!super::nested::is_chat(ingress) || split::is_child()) {
            let message = "Nested combos are available only for ordinary chat requests";
            self.emit_early_rejection(
                &request_id,
                &requested_model,
                StatusCode::BAD_REQUEST,
                message,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return format_error_response(
                ingress,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                message,
            );
        }

        let model_access = if split::is_child() {
            Ok(())
        } else {
            self.check_model_acl(&client, &requested_model, &route.virtual_model_id)
        };
        if let Err((status, err_type, msg)) = model_access {
            self.emit_early_rejection(
                &request_id,
                &route.virtual_model_id,
                status,
                &msg,
                started_at.elapsed().as_secs_f64() * 1000.0,
            );
            return format_error_response(ingress, status, err_type, &msg);
        }

        if ingress == IngressFormat::Responses
            && route.strategy == crate::config::LlmRoutingStrategy::Split
        {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Responses API does not support Split combos",
            );
        }

        let mcp_loop = match self.mcp_loop_config(
            &route,
            ingress,
            &client,
            mcp_override.clone(),
            allow_modality_bridge
                && !json_guard::is_child()
                && !crate::arena::is_arena_request(&request_id)
                && !ingress_headers
                    .get("x-og-replay")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true")),
        ) {
            Ok(config) => config,
            Err((status, kind, message)) => {
                self.emit_early_rejection(&request_id, &requested_model, status, message, 0.0);
                return format_error_response(ingress, status, kind, message);
            }
        };
        let usage_ingress = mcp_tool_loop::usage_ingress(ingress);
        let policy = self
            .json_guards
            .get(&route.virtual_model_id)
            .copied()
            .unwrap_or_default();
        let guard = if usage_ingress.wire() == IngressFormat::OpenAi
            && allow_modality_bridge
            && !guard_disabled
            && policy.enabled
            && !crate::arena::is_arena_request(&request_id)
            && !json_guard::is_child()
            && !split::is_child()
        {
            let rule = if mcp_tool_loop::is_child() {
                Ok(mcp_tool_loop::guard_rule())
            } else {
                json_guard::Rule::from_request(&req_body).map(|rule| rule.map(Arc::new))
            };
            match rule {
                Ok(rule) => rule,
                Err(message) => {
                    if let Some(hold) = shop_hold.take() {
                        hold.finish(UsageInfo::default(), true).await;
                    }
                    self.emit_early_rejection(
                        &request_id,
                        &requested_model,
                        StatusCode::BAD_REQUEST,
                        &message,
                        started_at.elapsed().as_secs_f64() * 1000.0,
                    );
                    return format_error_response(
                        ingress,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        &message,
                    );
                }
            }
        } else {
            None
        };

        if guard.is_none() || shop_hold.is_none() {
            self.live_logs.emit(LiveLogEvent::RequestStarted {
                request_id: request_id.clone(),
                timestamp: now_iso(),
                gateway: self.gateway_id.clone(),
                combo: route.virtual_model_id.clone(),
                client: client_display_name(&client),
                ingress: usage_ingress.as_str().to_string(),
            });
        }

        let persist = responses::allow_persistence(ingress);
        let mut collector = self.capture.begin_request(
            &request_id,
            &self.gateway_id,
            &route.virtual_model_id,
            client.virtual_key().map(|k| k.id.as_str()),
            if persist {
                client.virtual_key().map(|key| key.capture.as_str())
            } else {
                Some("never")
            },
            ingress_headers,
        );
        collector.set_traffic_type(if usage_ingress == IngressFormat::Responses {
            "responses"
        } else if !split::is_child() && route.strategy == crate::config::LlmRoutingStrategy::Split {
            "split"
        } else {
            "chat"
        });
        if collector.is_active() {
            let body_bytes =
                responses::capture_request(ingress, &request_id).unwrap_or_else(|| {
                    if let Some(ref override_value) = mcp_override {
                        let mut original = req_body.clone();
                        original["mcp"] = override_value.clone();
                        serde_json::to_vec(&original).unwrap_or_default().into()
                    } else {
                        serde_json::to_vec(&req_body).unwrap_or_default().into()
                    }
                });
            collector.record_ingress_request(
                "POST",
                ingress_path,
                ingress_headers,
                &body_bytes,
                "application/json",
            );
        }

        if let Some(config) = mcp_loop {
            return self
                .run_mcp_loop(mcp_tool_loop::LoopInput {
                    ingress,
                    headers: ingress_headers,
                    path: ingress_path,
                    client,
                    request: req_body,
                    id: request_id,
                    model: requested_model,
                    combo: route.virtual_model_id,
                    started: started_at,
                    collector,
                    config,
                    guard,
                })
                .await;
        }

        if let Some(rule) = guard {
            return self
                .run_json_guard(json_guard::Request {
                    ingress,
                    rule,
                    policy,
                    route,
                    request_id,
                    requested_model,
                    started_at,
                    ingress_headers,
                    ingress_path,
                    client,
                    body: req_body,
                    collector,
                    shop_hold,
                })
                .await;
        }

        let stream = req_body
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target_bypasses_response_cache =
            |provider: &str, model: &str, overrides: Option<&[String]>| {
                self.config.providers.get(provider).is_some_and(|provider| {
                    interactions::is_antigravity_target(provider, model)
                        || native_tools::always_searches(provider.format, model)
                        || !native_tools::defaults(&provider.native_tools, overrides).is_empty()
                })
            };
        let auto_route_bypasses_response_cache = (route.strategy
            == crate::config::LlmRoutingStrategy::Auto
            || (route.virtual_model_id == "auto" && self.config.auto_routing.is_some()))
            && self.config.models.iter().any(|combo| {
                combo.targets.iter().any(|target| {
                    target_bypasses_response_cache(
                        &target.provider,
                        &target.model,
                        target.native_tools.as_deref(),
                    )
                })
            });
        let split_route_bypasses_response_cache = route
            .split
            .as_ref()
            .filter(|_| route.strategy == crate::config::LlmRoutingStrategy::Split)
            .is_some_and(|split| {
                let merge_combo = match split.merge {
                    crate::config::gateways::SplitMerge::Join => Some(split.worker.as_str()),
                    crate::config::gateways::SplitMerge::Aggregate => split.aggregator.as_deref(),
                };
                self.config
                    .models
                    .iter()
                    .filter(|combo| {
                        combo.enabled
                            && (merge_combo == Some(combo.id.as_str())
                                || (split.max_subtasks > 1
                                    && (combo.id == split.planner || combo.id == split.worker)))
                    })
                    .any(|combo| {
                        combo
                            .targets
                            .iter()
                            .filter(|target| target.enabled)
                            .any(|target| {
                                target_bypasses_response_cache(
                                    &target.provider,
                                    &target.model,
                                    target.native_tools.as_deref(),
                                )
                            })
                    })
            });
        let bypass_response_cache = native_tools::has_request_tools(&req_body)
            || auto_route_bypasses_response_cache
            || split_route_bypasses_response_cache
            || (nested
                && self
                    .config
                    .any_combo_leaf(&route.virtual_model_id, 0, &|target| {
                        target_bypasses_response_cache(
                            &target.provider,
                            &target.model,
                            target.native_tools.as_deref(),
                        )
                    }))
            || route.targets.iter().any(|target| {
                target_bypasses_response_cache(
                    &target.provider,
                    &target.model,
                    target.native_tools.as_deref(),
                )
            });
        let (mut cache_write, cache_hit) = if persist
            && ingress.wire() == IngressFormat::OpenAi
            && !bypass_response_cache
            && !split::is_child()
            && !mcp_tool_loop::is_child()
            && !json_guard::is_child()
            && allow_modality_bridge
            && shop_hold.is_none()
            && !self.response_caches.is_empty()
        {
            self.lookup_response_cache(
                &route.virtual_model_id,
                ingress,
                &client,
                ingress_headers,
                &req_body,
            )
            .await
        } else {
            (None, None)
        };
        if let Some(mut hit) = cache_hit {
            let mut response = hit.response(
                &requested_model,
                stream,
                response_cache::include_usage(&req_body),
            );
            attach_gateway_headers(
                response.headers_mut(),
                &request_id,
                "cache",
                &route.virtual_model_id,
                0,
                None,
            );
            split::attach_headers(response.headers_mut(), &hit.completion["split"]);
            let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
            let capture_id = if collector.is_active() {
                collector.record_ingress_response(
                    200,
                    response.headers(),
                    hit.completion.to_string().as_bytes(),
                    "application/json",
                );
                collector.finish(&self.capture, 200, latency_ms, 0)
            } else {
                None
            };
            self.record_completion(
                &client,
                None,
                NewUsageLog {
                    request_id,
                    gateway: self.gateway_id.clone(),
                    virtual_key_id: client.virtual_key().map(|key| key.id.clone()),
                    virtual_key_name: client.virtual_key().map(|key| key.name.clone()),
                    ingress_format: usage_ingress.as_str().to_owned(),
                    requested_model: route.virtual_model_id,
                    resolved_provider: "cache".to_owned(),
                    resolved_model: requested_model,
                    upstream_key_label: None,
                    fallback_count: 0,
                    stream,
                    status_code: 200,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    cost_usd: 0.0,
                    grounded: false,
                    prompt_cache: None,
                    latency_ms,
                    ttft_ms: stream.then_some(latency_ms),
                    error_message: None,
                },
                capture_id,
                Some(hit.saved_cost_usd),
                None,
                None,
            );
            return response;
        }
        let cache_missed = cache_write.is_some();
        let with_miss = |mut response: Response| {
            response_cache::flag_miss(&mut response, cache_missed);
            response
        };

        if route.strategy == crate::config::LlmRoutingStrategy::Split {
            if ingress.wire() != IngressFormat::OpenAi
                || !allow_modality_bridge
                || split::is_child()
                || shop_hold.is_some()
            {
                if let Some(hold) = shop_hold.take() {
                    hold.finish(UsageInfo::default(), true).await;
                }
                let message = "Split is available on OpenAI chat completions for gateway callers";
                self.emit_early_rejection(
                    &request_id,
                    &requested_model,
                    StatusCode::BAD_REQUEST,
                    message,
                    0.0,
                );
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    message,
                );
            }
            let Some(config) = route.split else {
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Split combo is missing its configuration",
                );
            };
            if !req_body["messages"].is_array() {
                return format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Split requires a messages array",
                );
            }
            let mut response = self
                .execute_split(
                    split::SplitRequest {
                        config,
                        request: req_body,
                        client,
                        request_id: request_id.clone(),
                        combo: route.virtual_model_id.clone(),
                        model: requested_model,
                        started: started_at,
                        collector,
                        cache: cache_write,
                    },
                    stream,
                )
                .await;
            attach_gateway_headers(
                response.headers_mut(),
                &request_id,
                "split",
                &route.virtual_model_id,
                0,
                None,
            );
            return with_miss(response);
        }

        let is_combo_auto =
            route.strategy == crate::config::LlmRoutingStrategy::Auto && route.auto.is_some();
        let is_legacy_auto = !json_guard::is_repair(&request_id)
            && !is_combo_auto
            && self.config.auto_routing.is_some()
            && route.virtual_model_id == "auto";
        let auto_outcome = if is_combo_auto || is_legacy_auto {
            if ingress.wire() != IngressFormat::OpenAi || !allow_modality_bridge {
                return with_miss(format_error_response(
                    ingress,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Auto routing is supported only on /chat/completions",
                ));
            }
            if !matches!(
                client,
                AuthenticatedClient::Master | AuthenticatedClient::VirtualKey(_)
            ) {
                return with_miss(format_error_response(
                    ingress,
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "Auto routing requires a gateway master token or virtual key",
                ));
            }
            let selection = if let Some(auto_cfg) = route.auto.clone() {
                self.select_combo_auto(&mut route, &auto_cfg, &req_body, &request_id)
                    .await
            } else if let Some(config) = self.config.auto_routing.as_ref() {
                match config.strategy {
                    crate::config::AutoRoutingStrategy::Difficulty => self
                        .select_auto_tier(&mut route, config, &req_body, &request_id)
                        .await
                        .map(str::to_owned),
                    crate::config::AutoRoutingStrategy::CustomRules => {
                        self.select_custom_route(&mut route, config, &req_body, &request_id)
                            .await
                    }
                }
            } else {
                Err("The auto model has no auto configuration")
            };
            match selection {
                Ok(outcome) => Some(outcome),
                Err(error) => {
                    return with_miss(format_error_response(
                        ingress,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "upstream_error",
                        error,
                    ))
                }
            }
        } else {
            None
        };

        let is_decision = ingress == IngressFormat::GeminiDecision;
        let has_tools = if ingress.wire() == IngressFormat::OpenAi {
            native_tools::uses_client_tools(&req_body)
        } else {
            route_preview::request_uses_tools(&req_body)
        };
        let mut exclusions = Vec::new();
        route.targets.retain(|target| {
            if target.combo.is_some() {
                return true;
            }
            match route_preview::request_exclusion(
                &self.config,
                &target.provider,
                &target.model,
                target.supports_tools,
                ingress,
                has_tools,
            ) {
                Some(reason) => {
                    exclusions.push(reason);
                    false
                }
                None => true,
            }
        });
        if route.targets.is_empty() {
            let message = route_preview::no_target_message(ingress, &exclusions);
            return with_miss(format_error_response(
                ingress,
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                message,
            ));
        }

        json_guard::observe_route(&request_id, &route);
        let endpoint = if is_decision {
            UpstreamEndpoint::Decisions
        } else {
            UpstreamEndpoint::Chat
        };
        let modalities = detect_modalities(ingress.wire(), &req_body);

        let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
        let mut ordinal = 0;
        let mut walk = Walk::new(route.clone());
        let mut budget = nested.then(|| {
            SendBudget::new(
                started_at,
                self.config.default_timeout_seconds,
                route.nested_timeout_seconds,
                route.nested_max_sends,
            )
        });
        let deadline = budget.as_ref().map(SendBudget::deadline);
        let mut leaf_index = 0;
        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_error = String::from("No upstream targets succeeded");
        let mut last_provider = String::new();
        let mut last_model = String::new();
        let mut last_key_label: Option<String> = None;
        let mut last_native_tools_skipped = Vec::new();

        // Cache bridged modality descriptions within this request so failovers don't re-call helpers
        let mut cached_vision_text: Option<String> = None;
        let mut cached_audio_text: Option<String> = None;

        'targets: while let Some(target) = walk.next(&self.selector) {
            let target = &target;
            let attempt_idx = leaf_index;
            leaf_index += 1;
            let (combo_id, cooldown_seconds) = walk.current();
            let combo_id = combo_id.to_owned();
            if let Some(Err(limit)) = budget.as_ref().map(SendBudget::check) {
                last_status = limit.status();
                last_error = limit.to_string();
                walk.finish(last_status);
                break;
            }
            if nested {
                let excluded = route_preview::request_exclusion(
                    &self.config,
                    &target.provider,
                    &target.model,
                    target.supports_tools,
                    ingress,
                    has_tools,
                );
                if excluded.is_some()
                    || (modalities.has_image && !target.supports_vision)
                    || (modalities.has_audio && !target.supports_audio)
                {
                    if ordinal == 0 && last_status == StatusCode::BAD_GATEWAY {
                        last_status = StatusCode::BAD_REQUEST;
                        last_error =
                            "No eligible leaf can serve all requested chat capabilities".into();
                    }
                    continue;
                }
            }
            let Some(provider_cfg) = self.config.providers.get(&target.provider) else {
                continue;
            };
            if matches!(
                provider_cfg.format,
                ProviderFormat::Jev | ProviderFormat::CloudflareClef
            ) {
                continue;
            }
            if ingress.wire() == IngressFormat::OpenAi
                && interactions::is_antigravity_target(provider_cfg, &target.model)
            {
                if split::is_child() || mcp_tool_loop::is_child() {
                    last_status = StatusCode::BAD_REQUEST;
                    last_error =
                        "Split and MCP tool stages cannot execute Antigravity targets".into();
                    continue;
                }
                let target_owned = target.clone();
                let provider_owned = provider_cfg.clone();
                collector.set_traffic_type("agent");
                return interactions::execute_chat_wrapper(
                    Arc::new(self.clone()),
                    client,
                    route.clone(),
                    target_owned,
                    provider_owned,
                    requested_model,
                    req_body,
                    ingress_headers,
                    request_id,
                    started_at,
                    collector,
                )
                .await;
            }

            let need_vision_bridge = modalities.has_image && !target.supports_vision;
            let need_audio_bridge = modalities.has_audio && !target.supports_audio;
            let mut bridge_tags: Vec<String> = Vec::new();
            let mut effective_req_body = req_body.clone();

            if (need_vision_bridge || need_audio_bridge) && allow_modality_bridge {
                let vision_helper = route
                    .vision_fallback_model
                    .as_deref()
                    .or(self.config.default_vision_fallback_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let audio_helper = route
                    .audio_fallback_model
                    .as_deref()
                    .or(self.config.default_audio_fallback_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let missing_vision_helper = need_vision_bridge && vision_helper.is_none();
                let missing_audio_helper = need_audio_bridge && audio_helper.is_none();

                if missing_vision_helper || missing_audio_helper {
                    // Check if any remaining target natively supports the missing modality
                    let later_capable = route.targets.iter().skip(attempt_idx + 1).any(|later| {
                        (!modalities.has_image || later.supports_vision || vision_helper.is_some())
                            && (!modalities.has_audio
                                || later.supports_audio
                                || audio_helper.is_some())
                    });
                    if later_capable {
                        continue;
                    }
                    last_status = StatusCode::BAD_REQUEST;
                    last_error = format!(
                        "Model '{}' target '{}:{}' lacks native {} support and no fallback helper model is configured",
                        requested_model,
                        target.provider,
                        target.model,
                        if missing_vision_helper && missing_audio_helper {
                            "vision/audio"
                        } else if missing_vision_helper {
                            "vision"
                        } else {
                            "audio"
                        }
                    );
                    continue;
                }

                if need_vision_bridge {
                    if let Some(ref helper) = vision_helper {
                        if cached_vision_text.is_none() {
                            let helper_req = build_vision_bridge_request(
                                helper,
                                &modalities.images,
                                &modalities.text_summary,
                                route.vision_bridge_prompt.as_deref(),
                            );
                            match self.call_helper_chat(helper, helper_req).await {
                                Ok(resp_json) => {
                                    cached_vision_text =
                                        Some(extract_assistant_text_from_openai_resp(&resp_json));
                                }
                                Err(e) => {
                                    last_status = StatusCode::BAD_GATEWAY;
                                    last_error = format!(
                                        "Vision fallback helper '{}' failed: {}",
                                        helper, e
                                    );
                                    continue;
                                }
                            }
                        }
                        bridge_tags.push(format!("vision={}", helper));
                    }
                }

                if need_audio_bridge {
                    if let Some(ref helper) = audio_helper {
                        if cached_audio_text.is_none() {
                            let helper_req = build_audio_bridge_request(
                                helper,
                                &modalities.audios,
                                &modalities.text_summary,
                                route.audio_bridge_prompt.as_deref(),
                            );
                            match self.call_helper_chat(helper, helper_req).await {
                                Ok(resp_json) => {
                                    cached_audio_text =
                                        Some(extract_assistant_text_from_openai_resp(&resp_json));
                                }
                                Err(e) => {
                                    last_status = StatusCode::BAD_GATEWAY;
                                    last_error =
                                        format!("Audio fallback helper '{}' failed: {}", helper, e);
                                    continue;
                                }
                            }
                        }
                        bridge_tags.push(format!("audio={}", helper));
                    }
                }

                effective_req_body = rewrite_request_with_bridge_context(
                    ingress.wire(),
                    &req_body,
                    need_vision_bridge,
                    if need_vision_bridge {
                        cached_vision_text.as_deref()
                    } else {
                        None
                    },
                    need_audio_bridge,
                    if need_audio_bridge {
                        cached_audio_text.as_deref()
                    } else {
                        None
                    },
                );
            }

            let bridge_header = (!bridge_tags.is_empty()).then(|| bridge_tags.join(","));

            let translated = if ingress.wire() == IngressFormat::OpenAi {
                translate::translate_openai_with_native_tools(
                    &effective_req_body,
                    provider_cfg.format,
                    &target.model,
                    native_tools::defaults(
                        &provider_cfg.native_tools,
                        target.native_tools.as_deref(),
                    ),
                    target.supports_tools,
                    Some(&self.storage),
                )
            } else {
                translate_chat_request_with_storage(
                    ingress,
                    provider_cfg.format,
                    &effective_req_body,
                    &target.model,
                    Some(&self.storage),
                )
                .map(|payload| (payload, Vec::new()))
            };
            let (upstream_payload, native_tools_skipped) = match translated {
                Ok(translated) => translated,
                Err(e) => {
                    return with_miss(format_error_response(
                        ingress,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        &format!("Failed to translate request: {}", e),
                    ));
                }
            };

            let reservation = match self
                .reserve_chat_budget(
                    ingress,
                    &client,
                    &request_id,
                    &req_body,
                    &upstream_payload,
                    target,
                )
                .await
            {
                Ok(hold) => hold,
                Err((status, kind, message)) => {
                    return with_miss(format_error_response(ingress, status, kind, message));
                }
            };

            let resolve_keys = self.resolve_candidate_keys(&target.provider, provider_cfg);
            let candidates = if let Some(deadline) = deadline {
                match tokio::time::timeout_at(deadline, Box::pin(resolve_keys)).await {
                    Ok(keys) => keys,
                    Err(_) => {
                        last_status = Limit::Deadline.status();
                        last_error = Limit::Deadline.to_string();
                        walk.finish(last_status);
                        break;
                    }
                }
            } else {
                resolve_keys.await
            };
            let candidate_keys = match candidates {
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
                if let Some(Err(limit)) = budget.as_ref().map(SendBudget::check) {
                    last_status = limit.status();
                    last_error = limit.to_string();
                    walk.finish(last_status);
                    break 'targets;
                }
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
                        walk.enter(|| {
                            crate::request_trace::event(
                                "quota_skipped",
                                crate::request_trace::Target {
                                    request_id: Some(&request_id),
                                    gateway: Some(&self.gateway_id),
                                    combo: Some(&combo_id),
                                    provider: Some(&target.provider),
                                    model: Some(&target.model),
                                    key_label: Some(&key.label),
                                    host: provider_cfg.host.as_deref(),
                                },
                            )
                        });
                        last_status = StatusCode::TOO_MANY_REQUESTS;
                        last_error = message.into();
                        continue;
                    }
                };
                if !target_attempted {
                    target_attempted = true;
                    walk.admit_leaf();
                }
                last_provider = target.provider.clone();
                last_model = target.model.clone();
                last_key_label = Some(key.label.clone());
                last_native_tools_skipped.clone_from(&native_tools_skipped);
                ordinal += 1;
                let mut attempt = ProviderAttempt::new(
                    self.storage.clone(),
                    &request_id,
                    ordinal,
                    target,
                    Some(key.label.as_str()),
                )
                .with_live(&self.live_logs, &self.gateway_id, &combo_id);

                let upstream_bytes = if collector.is_active() {
                    serde_json::to_vec(&upstream_payload).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let send = self.send_upstream_with_oauth_retry(
                    &mut collector,
                    &mut attempt,
                    &target.provider,
                    provider_cfg,
                    key,
                    endpoint,
                    &target.model,
                    stream,
                    None,
                    budget.as_mut(),
                    &upstream_payload,
                    &upstream_bytes,
                );
                let sent = if let Some(deadline) = deadline {
                    let timed_send = tokio::time::timeout_at(deadline, Box::pin(send));
                    match walk.trace() {
                        Some(trace) => trace.scope(timed_send).await,
                        None => timed_send.await,
                    }
                    .unwrap_or_else(|_| Err(UpstreamSendErr::Build(Limit::Deadline.into())))
                } else {
                    send.await
                };
                let (upstream_resp, key) = match sent {
                    Ok(res) => res,
                    Err(UpstreamSendErr::Build(e)) => {
                        if let Some(limit) = e.downcast_ref::<Limit>() {
                            last_status = limit.status();
                            last_error = limit.to_string();
                            attempt.finish(match limit {
                                Limit::Deadline => "timeout",
                                Limit::Sends => "send_budget_exhausted",
                            });
                            walk.finish(last_status);
                            break 'targets;
                        }
                        last_status = StatusCode::BAD_GATEWAY;
                        attempt.finish("build_error");
                        last_error = e.to_string();
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            None,
                            last_error.clone(),
                            cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                    Err(UpstreamSendErr::Transport(e)) => {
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
                        if collector.is_active() {
                            collector.record_attempt_response(
                                ordinal,
                                &target.provider,
                                &target.model,
                                None,
                                "{}".to_string(),
                                last_error.as_bytes(),
                                "text/plain",
                            );
                        }
                        warn!(
                            "LLM target {}:{} (key={}) failed (attempt {}): {}",
                            target.provider,
                            target.model,
                            key.label,
                            attempt_idx + 1,
                            last_error
                        );
                        self.key_balancer.record_key_failure(
                            &target.provider,
                            key,
                            Some(last_status.as_u16()),
                            last_error.clone(),
                            cooldown_seconds,
                        );
                        provider_had_retryable_failure = true;
                        continue;
                    }
                };
                let key = &key;
                last_key_label = Some(key.label.clone());

                let status = upstream_resp.status();
                let status_code = status.as_u16();
                attempt.record.status_code = Some(status_code);
                let fallback_count = if nested {
                    walk.admitted_leaves.saturating_sub(1)
                } else {
                    attempt_idx as u32
                };

                if status.is_success() {
                    let pricing = self
                        .config
                        .prompt_cache_pricing
                        .get(&format!("{}/{}", target.provider, target.model))
                        .copied();
                    self.selector.record_combo_success(
                        Some(&combo_id),
                        &target.provider,
                        &target.model,
                    );
                    self.key_balancer.record_key_success(&target.provider, key);
                    if let Some(ref secret) = key.secret {
                        self.metrics.record_api_key_usage(secret, &target.provider);
                    }
                    let key_label_opt = key.key_index.map(|_| key.label.as_str());

                    if stream {
                        walk.finish(status);
                        let trace_secret = attempt.trace.as_ref().and(key.secret.as_ref()).cloned();
                        let body = spawn_sse_stream(
                            upstream_resp,
                            provider_cfg.format,
                            attempt,
                            reservation,
                            shop_hold.take(),
                            trace_secret,
                            StreamLogContext {
                                request_id: request_id.clone(),
                                gateway: self.gateway_id.clone(),
                                combo: route.virtual_model_id.clone(),
                                virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                                virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                                ingress_format: usage_ingress,
                                requested_model: requested_model.clone(),
                                resolved_provider: target.provider.clone(),
                                resolved_model: target.model.clone(),
                                upstream_key_label: Some(key.label.clone()),
                                fallback_count,
                                status_code,
                                input_cost_per_million: target.input_cost_per_million,
                                output_cost_per_million: target.output_cost_per_million,
                                prompt_cache_pricing: pricing,
                                upstream_quota: quota,
                                started_at,
                                storage: self.storage.clone(),
                                metrics: self.metrics.clone(),
                                live_logs: self.live_logs.clone(),
                                rate_limiter: self.rate_limiter.clone(),
                                response_cache: cache_write.take(),
                                persist_provider_state: persist,
                                expected_choices: req_body
                                    .get("n")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1),
                                capture: if collector.is_active() {
                                    Some((self.capture.clone(), collector.clone(), ordinal))
                                } else {
                                    None
                                },
                            },
                        );
                        let mut resp = Response::new(body);
                        *resp.status_mut() = StatusCode::OK;
                        let hdrs = resp.headers_mut();
                        hdrs.insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/event-stream; charset=utf-8"),
                        );
                        hdrs.insert(
                            axum::http::header::CACHE_CONTROL,
                            HeaderValue::from_static("no-cache"),
                        );
                        attach_gateway_headers(
                            hdrs,
                            &request_id,
                            &target.provider,
                            &target.model,
                            fallback_count,
                            key_label_opt,
                        );
                        auto_routing::attach_header(hdrs, auto_outcome.as_deref());
                        native_tools::attach_skipped(hdrs, &native_tools_skipped);
                        if let Some(ref b) = bridge_header {
                            if let Ok(v) = HeaderValue::from_str(b) {
                                hdrs.insert(
                                    HeaderName::from_static("x-open-gateway-modality-bridge"),
                                    v,
                                );
                            }
                        }
                        return with_miss(resp);
                    }

                    // Non-streaming JSON response
                    let upstream_resp_hdrs = if collector.is_active() {
                        header_map_to_redacted_json(
                            upstream_resp.headers(),
                            collector.redact_headers_config(),
                        )
                    } else {
                        "{}".to_string()
                    };
                    let upstream_resp_mime = upstream_resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json")
                        .to_string();
                    let raw_text = match upstream_resp.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            let timed_out = nested && e.is_timeout();
                            last_status = if timed_out {
                                StatusCode::GATEWAY_TIMEOUT
                            } else {
                                StatusCode::BAD_GATEWAY
                            };
                            last_error =
                                format!("Failed reading upstream body: {}", e.without_url());
                            attempt.trace_error_body(&last_error, key.secret.as_deref());
                            attempt.finish(if timed_out { "timeout" } else { "body_error" });
                            if collector.is_active() {
                                collector.record_attempt_response(
                                    ordinal,
                                    &target.provider,
                                    &target.model,
                                    Some(status_code),
                                    upstream_resp_hdrs,
                                    last_error.as_bytes(),
                                    "text/plain",
                                );
                            }
                            provider_had_retryable_failure = true;
                            continue;
                        }
                    };
                    attempt.log_response_body(raw_text.as_bytes(), key.secret.as_deref());
                    if collector.is_active() {
                        collector.record_attempt_response(
                            ordinal,
                            &target.provider,
                            &target.model,
                            Some(status_code),
                            upstream_resp_hdrs,
                            raw_text.as_bytes(),
                            &upstream_resp_mime,
                        );
                    }
                    let parsed: Value = match serde_json::from_str(&raw_text) {
                        Ok(v) => v,
                        Err(e) => {
                            last_status = StatusCode::BAD_GATEWAY;
                            last_error = format!("Upstream returned invalid JSON: {}", e);
                            attempt.trace_error_body(&last_error, None);
                            attempt.finish("invalid_json");
                            provider_had_retryable_failure = true;
                            continue;
                        }
                    };

                    let (translated, usage) = translate_chat_response_with_storage(
                        ingress,
                        provider_cfg.format,
                        &parsed,
                        &requested_model,
                        persist.then_some(self.storage.as_ref()),
                    );
                    attempt.finish("success");
                    walk.finish(status);
                    let usage = usage.normalize();
                    if let Some(quota) = quota {
                        quota.finish(&self.storage, usage);
                    }
                    let cost_usd = estimate_cost_usd(
                        usage,
                        target.input_cost_per_million,
                        target.output_cost_per_million,
                    );

                    if let Some(h) = &shop_hold {
                        h.finish(usage, false).await;
                    }
                    let grounded = native_tools::response_grounded(&parsed);
                    if let Some(cache) = cache_write.as_ref().filter(|_| !grounded) {
                        let saved_cost = usage
                            .cache_accounting(pricing)
                            .and_then(|usage| usage.upstream_cost_estimate_usd)
                            .unwrap_or(cost_usd);
                        if parsed.get("error").is_none_or(Value::is_null) {
                            cache.store(&self.storage, &translated, usage, saved_cost);
                        }
                    }
                    let capture_body_bytes = if collector.is_active() {
                        serde_json::to_vec(&translated).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let mut resp = (StatusCode::OK, Json(translated)).into_response();
                    attach_gateway_headers(
                        resp.headers_mut(),
                        &request_id,
                        &target.provider,
                        &target.model,
                        fallback_count,
                        key_label_opt,
                    );
                    auto_routing::attach_header(resp.headers_mut(), auto_outcome.as_deref());
                    native_tools::attach_skipped(resp.headers_mut(), &native_tools_skipped);
                    if let Some(ref b) = bridge_header {
                        if let Ok(v) = HeaderValue::from_str(b) {
                            resp.headers_mut().insert(
                                HeaderName::from_static("x-open-gateway-modality-bridge"),
                                v,
                            );
                        }
                    }
                    let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                    let capture_id = if collector.is_active() {
                        collector.record_ingress_response(
                            StatusCode::OK.as_u16(),
                            resp.headers(),
                            &capture_body_bytes,
                            "application/json",
                        );
                        collector.finish(
                            &self.capture,
                            StatusCode::OK.as_u16(),
                            latency_ms,
                            fallback_count,
                        )
                    } else {
                        None
                    };
                    self.record_completed_usage_with_capture(
                        &client,
                        reservation,
                        NewUsageLog {
                            request_id: request_id.clone(),
                            gateway: self.gateway_id.clone(),
                            virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                            virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                            ingress_format: usage_ingress.as_str().to_string(),
                            requested_model: requested_model.clone(),
                            resolved_provider: target.provider.clone(),
                            resolved_model: target.model.clone(),
                            upstream_key_label: Some(key.label.clone()),
                            fallback_count,
                            stream: false,
                            status_code,
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                            total_tokens: usage.total_tokens,
                            cost_usd,
                            grounded,
                            prompt_cache: usage.cache_accounting(pricing),
                            latency_ms,
                            ttft_ms: None,
                            error_message: None,
                        },
                        capture_id,
                    );
                    return with_miss(resp);
                }

                last_status = status;
                let err_resp_hdrs = if collector.is_active() {
                    header_map_to_redacted_json(
                        upstream_resp.headers(),
                        collector.redact_headers_config(),
                    )
                } else {
                    "{}".to_string()
                };
                let mut err_body_raw = upstream_resp.text().await.unwrap_or_default();
                attempt.log_response_body(err_body_raw.as_bytes(), key.secret.as_deref());
                attempt.trace_error_body(&err_body_raw, key.secret.as_deref());
                if provider_cfg.format == ProviderFormat::Gemini {
                    err_body_raw = redact_known_secret(err_body_raw, key.secret.as_deref());
                }
                last_error = if provider_cfg.format == ProviderFormat::Gemini {
                    sanitize_gemini_error_body(status_code, &err_body_raw)
                } else {
                    truncate_error(&err_body_raw)
                };
                if collector.is_active() {
                    let stored_err = if provider_cfg.format == ProviderFormat::Gemini {
                        let redacted = redact_gemini_secrets(&err_body_raw);
                        if redacted.trim().is_empty() {
                            last_error.clone()
                        } else {
                            redacted
                        }
                    } else {
                        err_body_raw.clone()
                    };
                    let mime = if serde_json::from_str::<Value>(&stored_err).is_ok() {
                        "application/json"
                    } else {
                        "text/plain"
                    };
                    collector.record_attempt_response(
                        ordinal,
                        &target.provider,
                        &target.model,
                        Some(status_code),
                        err_resp_hdrs,
                        stored_err.as_bytes(),
                        mime,
                    );
                }

                let retryable = is_retryable_status(status_code);
                attempt.finish(if retryable {
                    "retryable_http_error"
                } else {
                    "http_error"
                });
                if retryable {
                    warn!(
                        "LLM target {}:{} (key={}) returned retryable HTTP {} (attempt {}): {}",
                        target.provider,
                        target.model,
                        key.label,
                        status_code,
                        attempt_idx + 1,
                        last_error
                    );
                    self.key_balancer.record_key_failure(
                        &target.provider,
                        key,
                        Some(status_code),
                        last_error.clone(),
                        cooldown_seconds,
                    );
                    provider_had_retryable_failure = true;
                    continue;
                }

                walk.finish(status);
                // Non-retryable 4xx error — log & propagate immediately
                if let Some(h) = &shop_hold {
                    h.finish(UsageInfo::default(), true).await;
                }
                let mut response =
                    format_error_response(ingress, last_status, "upstream_error", &last_error);
                attach_gateway_headers(
                    response.headers_mut(),
                    &request_id,
                    &target.provider,
                    &target.model,
                    fallback_count,
                    None,
                );
                native_tools::attach_skipped(response.headers_mut(), &native_tools_skipped);
                let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                let capture_id = if collector.is_active() {
                    let err_json = serde_json::to_vec(&json!({"error":{"message": last_error}}))
                        .unwrap_or_default();
                    collector.record_ingress_response(
                        last_status.as_u16(),
                        response.headers(),
                        &err_json,
                        "application/json",
                    );
                    collector.finish(
                        &self.capture,
                        last_status.as_u16(),
                        latency_ms,
                        fallback_count,
                    )
                } else {
                    None
                };
                self.record_completed_usage_with_capture(
                    &client,
                    reservation,
                    NewUsageLog {
                        request_id: request_id.clone(),
                        gateway: self.gateway_id.clone(),
                        virtual_key_id: client.virtual_key().map(|k| k.id.clone()),
                        virtual_key_name: client.virtual_key().map(|k| k.name.clone()),
                        ingress_format: usage_ingress.as_str().to_string(),
                        requested_model: requested_model.clone(),
                        resolved_provider: target.provider.clone(),
                        resolved_model: target.model.clone(),
                        upstream_key_label: Some(key.label.clone()),
                        fallback_count,
                        stream,
                        status_code,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        total_tokens: 0,
                        cost_usd: 0.0,
                        grounded: false,
                        prompt_cache: None,
                        latency_ms,
                        ttft_ms: None,
                        error_message: Some(if shop_hold.is_some() {
                            format!("Provider HTTP {}", last_status.as_u16())
                        } else {
                            last_error.clone()
                        }),
                    },
                    capture_id,
                );
                return response;
            }

            walk.status(last_status);
            if provider_had_retryable_failure {
                self.selector.record_combo_failure(
                    Some(&combo_id),
                    &target.provider,
                    &target.model,
                    Some(last_status.as_u16()),
                    last_error.clone(),
                    cooldown_seconds,
                );
            }
        }

        // All attempts exhausted
        if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            last_status = Limit::Deadline.status();
            last_error = Limit::Deadline.to_string();
        }
        let fallback_count = if nested {
            walk.admitted_leaves.saturating_sub(1)
        } else {
            max_attempts.saturating_sub(1) as u32
        };
        if let Some(h) = &shop_hold {
            h.finish(UsageInfo::default(), true).await;
        }
        let mut resp = format_error_response(ingress, last_status, "upstream_error", &last_error);
        if let Ok(v) = HeaderValue::from_str(&request_id) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-open-gateway-request-id"), v);
        }
        auto_routing::attach_header(resp.headers_mut(), auto_outcome.as_deref());
        let latency_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        let capture_id = if collector.is_active() {
            let err_json =
                serde_json::to_vec(&json!({"error":{"message": last_error}})).unwrap_or_default();
            collector.record_ingress_response(
                last_status.as_u16(),
                resp.headers(),
                &err_json,
                "application/json",
            );
            collector.finish(
                &self.capture,
                last_status.as_u16(),
                latency_ms,
                fallback_count,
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
                ingress_format: usage_ingress.as_str().to_string(),
                requested_model: requested_model.clone(),
                resolved_provider: last_provider,
                resolved_model: last_model,
                upstream_key_label: last_key_label,
                fallback_count,
                stream,
                status_code: last_status.as_u16(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.0,
                grounded: false,
                prompt_cache: None,
                latency_ms,
                ttft_ms: None,
                error_message: Some(if shop_hold.is_some() {
                    format!("Provider HTTP {}", last_status.as_u16())
                } else {
                    last_error.clone()
                }),
            },
            capture_id,
        );
        native_tools::attach_skipped(resp.headers_mut(), &last_native_tools_skipped);
        with_miss(resp)
    }
}
