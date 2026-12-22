use crate::llm::*;

impl LlmRouter {
    /// Construct a new LLM router instance
    pub fn new(
        config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Self {
        Self::new_for_gateway(
            "llm".to_string(),
            config,
            api_key_selectors,
            storage,
            metrics,
        )
    }

    /// Construct an LLM router scoped to a specific Gateway Group ID
    pub fn new_for_gateway(
        gateway_id: String,
        config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Self {
        let key_balancer = Arc::new(ProviderKeyBalancer::new(&config));
        let selector = Arc::new(LlmSelector::new(config.clone()));
        let client = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let probe_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        Self {
            gateway_id,
            shop: shop::Shop::configured(storage.clone()),
            config,
            api_key_selectors,
            selector,
            key_balancer,
            storage: storage.clone(),
            metrics: metrics.clone(),
            live_logs: Arc::new(LiveLogHub::new()),
            capture: CaptureService::new(CaptureConfig::default(), storage, metrics),
            oauth: None,
            gateway_lookup: Arc::new(std::sync::OnceLock::new()),
            response_caches: HashMap::new(),
            mcp: None,
            mcp_combos: HashMap::new(),
            json_guards: HashMap::new(),
            client,
            probe_client,
            rate_limiter: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn with_hosts(mut self, hosts: crate::hosts::Hosts) -> Self {
        Arc::get_mut(&mut self.selector)
            .expect("new router owns its selector")
            .hosts = hosts;
        self
    }

    pub fn with_live_logs(mut self, hub: Arc<LiveLogHub>) -> Self {
        self.live_logs = hub;
        self
    }

    pub fn with_capture(mut self, capture: Arc<CaptureService>) -> Self {
        self.capture = capture;
        self
    }

    pub fn with_oauth(mut self, oauth: Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    pub fn oauth(&self) -> Option<&Arc<crate::oauth::OAuthManager>> {
        self.oauth.as_ref()
    }

    pub(crate) async fn resolve_candidate_keys(
        &self,
        provider_name: &str,
        provider: &LlmProviderConfig,
    ) -> Result<Vec<ResolvedProviderKey>, String> {
        if let Some(ref pool_id) = provider.oauth_pool {
            let Some(ref oauth) = self.oauth else {
                return Err(format!(
                    "OAuth manager is unavailable for pool '{}'",
                    pool_id
                ));
            };
            let tokens = oauth
                .acquire_pool_candidates(pool_id)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(tokens.iter().map(ResolvedProviderKey::from_oauth).collect());
        }
        Ok(self
            .key_balancer
            .candidate_keys(provider_name, provider, &self.api_key_selectors))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_upstream_with_oauth_retry(
        &self,
        collector: &mut CaptureCollector,
        attempt: &mut ProviderAttempt,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
        key: &ResolvedProviderKey,
        endpoint: UpstreamEndpoint,
        upstream_model: &str,
        stream: bool,
        timeout_override: Option<Duration>,
        mut budget: Option<&mut super::nested::SendBudget>,
        payload: &Value,
        payload_bytes: &[u8],
    ) -> Result<(reqwest::Response, ResolvedProviderKey), UpstreamSendErr> {
        if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
            oauth.mark_connection_used(cid);
        }
        let code_assist_chat =
            provider_cfg.code_assist && matches!(endpoint, UpstreamEndpoint::Chat);
        let wrapped;
        let payload = if code_assist_chat {
            let token = key.secret.as_deref().ok_or_else(|| {
                UpstreamSendErr::Build(anyhow::anyhow!(
                    "Gemini CLI provider requires an OAuth pool (oauth_pool)"
                ))
            })?;
            let cache_key = key
                .oauth_connection_id
                .clone()
                .unwrap_or_else(|| format!("{provider_name}:{:?}", key.key_index));
            let project = code_assist::resolve_project(
                &self.client,
                &provider_cfg.base_url,
                &cache_key,
                token,
                provider_cfg.account_id.as_deref(),
            )
            .await
            .map_err(UpstreamSendErr::Build)?;
            wrapped = code_assist::wrap_payload(upstream_model, &project, payload);
            &wrapped
        } else {
            payload
        };
        let mut req_builder = self
            .build_upstream_request(provider_cfg, key, endpoint, upstream_model, stream)
            .map_err(UpstreamSendErr::Build)?
            .json(payload);
        if let Some(t) = timeout_override {
            req_builder = req_builder.timeout(t);
        }
        let resp = self
            .execute_captured_upstream(
                collector,
                attempt,
                provider_cfg.host.as_deref(),
                key,
                req_builder,
                budget.as_deref_mut(),
                payload_bytes,
            )
            .await?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            if let (Some(ref cid), Some(ref oauth)) = (&key.oauth_connection_id, &self.oauth) {
                if let Ok(refreshed) = oauth
                    .force_refresh_connection(cid, Some("runtime_401"), key.secret.as_deref())
                    .await
                {
                    let next_key = ResolvedProviderKey::from_oauth(&refreshed);
                    if let Ok(retry_builder) = self.build_upstream_request(
                        provider_cfg,
                        &next_key,
                        endpoint,
                        upstream_model,
                        stream,
                    ) {
                        let mut retry_req = retry_builder.json(payload);
                        if let Some(t) = timeout_override {
                            retry_req = retry_req.timeout(t);
                        }
                        if let Some(span) = attempt.trace.take() {
                            crate::request_trace::discarded_error(
                                span,
                                resp,
                                key.secret.as_deref(),
                            );
                        }
                        let retry_resp = self
                            .execute_captured_upstream(
                                collector,
                                attempt,
                                provider_cfg.host.as_deref(),
                                &next_key,
                                retry_req,
                                budget,
                                payload_bytes,
                            )
                            .await?;
                        let retry_resp = if code_assist_chat {
                            code_assist::unwrap_upstream_response(retry_resp, stream).await
                        } else {
                            retry_resp
                        };
                        return Ok((retry_resp, next_key));
                    }
                }
            }
        }
        let resp = if code_assist_chat {
            code_assist::unwrap_upstream_response(resp, stream).await
        } else {
            resp
        };
        Ok((resp, key.clone()))
    }

    pub fn capture(&self) -> &Arc<CaptureService> {
        &self.capture
    }

    async fn execute_captured_upstream(
        &self,
        collector: &mut CaptureCollector,
        attempt: &mut ProviderAttempt,
        host: Option<&str>,
        key: &ResolvedProviderKey,
        req_builder: reqwest::RequestBuilder,
        budget: Option<&mut super::nested::SendBudget>,
        payload_bytes: &[u8],
    ) -> Result<reqwest::Response, UpstreamSendErr> {
        let (client, built) = req_builder.build_split();
        let mut built = built.map_err(UpstreamSendErr::Transport)?;
        let client = if let Some(budget) = budget {
            // Keep one budget entry per HTTP inference request, including OAuth
            // replays. Disable implicit redirects for requests under that budget.
            let client = if host.is_some() {
                // Tunnel clients already disable redirects and keep traffic off proxies.
                &client
            } else {
                self.probe_client.as_ref().ok_or_else(|| {
                    UpstreamSendErr::Build(anyhow::anyhow!("Nested combo HTTP client unavailable"))
                })?
            };
            let remaining = budget
                .take_send()
                .map_err(|limit| UpstreamSendErr::Build(limit.into()))?;
            *built.timeout_mut() = Some(
                built
                    .timeout()
                    .map_or(remaining, |timeout| remaining.min(*timeout)),
            );
            client
        } else {
            &client
        };
        if collector.is_active() {
            let hdrs_json =
                header_map_to_redacted_json(built.headers(), collector.redact_headers_config());
            let masked_url = clef::mask_cloudflare_url_account_id(built.url().as_str());
            collector.record_attempt_request(
                attempt.record.ordinal,
                &attempt.record.provider,
                &attempt.record.model,
                &masked_url,
                hdrs_json,
                payload_bytes,
                "application/json",
            );
        }
        attempt.start_trace(&key.label, host);
        if let (Some(span), Some(raw)) = (
            &attempt.trace,
            built.body().and_then(reqwest::Body::as_bytes),
        ) {
            span.log_body("upstream_request", raw, key.secret.as_deref());
        }
        let result = client.execute(built).await;
        if let Some(span) = &mut attempt.trace {
            span.received(&result);
        }
        result.map_err(UpstreamSendErr::Transport)
    }

    /// Replay a previously captured upstream attempt payload directly against `(provider, model)`.
    pub(crate) async fn replay_provider_attempt(
        &self,
        provider_name: &str,
        model: &str,
        endpoint_hint: &str,
        body_bytes: &[u8],
    ) -> Result<(u16, String, f64), (StatusCode, String)> {
        let provider_cfg = self.config.providers.get(provider_name).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("Unknown provider '{}'", provider_name),
            )
        })?;
        let keys = self
            .resolve_candidate_keys(provider_name, provider_cfg)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        let key = keys.first().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("No enabled key available for provider '{}'", provider_name),
            )
        })?;
        let endpoint = if endpoint_hint.contains("/decisions") {
            UpstreamEndpoint::Decisions
        } else if endpoint_hint.contains("/systemone") {
            UpstreamEndpoint::Jev
        } else if endpoint_hint.contains("/embeddings") {
            UpstreamEndpoint::Embeddings
        } else {
            UpstreamEndpoint::Chat
        };
        let req_builder = self
            .build_upstream_request(provider_cfg, key, endpoint, model, false)
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        let payload: Value = serde_json::from_slice(body_bytes).unwrap_or_else(|_| json!({}));
        let started = Instant::now();
        let resp = req_builder
            .json(&payload)
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, text, started.elapsed().as_secs_f64() * 1000.0))
    }

    pub(crate) fn with_mcp(
        mut self,
        mcp: Arc<crate::mcp::McpGateway>,
        group: Option<&crate::config::GatewayGroupConfig>,
    ) -> Self {
        self.mcp = Some(mcp);
        if let Some(group) = group.filter(|group| group.kind == crate::config::GatewayKind::Llm) {
            self.mcp_combos = group
                .combos
                .iter()
                .filter_map(|combo| Some((combo.id.clone(), combo.mcp_tools.clone()?)))
                .collect();
        }
        self
    }

    pub(crate) fn with_combo_policies(mut self, group: &crate::config::GatewayGroupConfig) -> Self {
        if group.kind == crate::config::GatewayKind::Llm {
            self.json_guards = group
                .combos
                .iter()
                .filter(|combo| combo.enabled)
                .filter_map(|combo| Some((combo.id.trim().to_owned(), combo.json_guard?)))
                .collect();
            self.response_caches = group
                .combos
                .iter()
                .filter_map(|combo| {
                    let cache = combo.cache.as_ref().filter(|cache| cache.enabled)?;
                    combo
                        .enabled
                        .then(|| (combo.id.trim().to_owned(), cache.clone()))
                })
                .collect();
        }
        self
    }

    pub(crate) fn set_gateway_registry(
        &self,
        registry: std::sync::Weak<indexmap::IndexMap<String, Arc<crate::gateways::GatewayRuntime>>>,
    ) {
        let _ = self.gateway_lookup.set(registry);
    }

    pub(crate) fn lookup_gateway_llm(&self, gateway_id: &str) -> Option<Arc<LlmRouter>> {
        self.gateway_lookup
            .get()
            .and_then(|weak| weak.upgrade())
            .and_then(|groups| groups.get(gateway_id).map(|rt| rt.llm.clone()))
    }

    pub fn live_logs(&self) -> &Arc<LiveLogHub> {
        &self.live_logs
    }

    pub fn gateway_id(&self) -> &str {
        &self.gateway_id
    }

    pub fn selector(&self) -> &Arc<LlmSelector> {
        &self.selector
    }

    pub(crate) fn resolve_targets_or_empty_gateway_msg(
        &self,
        requested_model: &str,
    ) -> Result<crate::llm::selector::ResolvedRoute, String> {
        self.selector.resolve_targets(requested_model).map_err(|e| {
            if !self.config.models.iter().any(|m| m.enabled) {
                format!("Gateway '{}' has no combos configured", self.gateway_id)
            } else {
                e.to_string()
            }
        })
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    pub fn key_balancer(&self) -> &Arc<ProviderKeyBalancer> {
        &self.key_balancer
    }

    pub fn api_key_selectors(&self) -> &HashMap<String, SharedApiKeySelector> {
        &self.api_key_selectors
    }

    pub fn active_cooldown_count(&self) -> usize {
        self.selector.active_cooldown_count()
    }

    pub(crate) fn flow_node_cooling(&self, node: &crate::live_flow::Node) -> bool {
        let Some(provider) = &node.provider else {
            return false;
        };
        match node.kind {
            crate::live_flow::NodeKind::Key => self.key_balancer.key_cooling(provider, &node.label),
            crate::live_flow::NodeKind::Host => {
                self.selector.health_snapshot().iter().any(|target| {
                    &target.provider == provider && target.cooldown_remaining_secs > 0
                })
            }
            _ => false,
        }
    }

    pub fn health_snapshot(&self) -> Vec<TargetHealthSnapshot> {
        self.selector.health_snapshot()
    }

    pub fn provider_key_health_snapshot(&self) -> Vec<ProviderKeyHealthSnapshot> {
        self.key_balancer
            .health_snapshot(&self.config, &self.api_key_selectors, &self.storage)
    }

    pub fn reset_provider_key_quota(
        &self,
        quota_id: &str,
        counter: UpstreamCounter,
    ) -> anyhow::Result<bool> {
        let exists = self.provider_key_health_snapshot().iter().any(|key| {
            key.quota_id.as_deref() == Some(quota_id)
                && key
                    .quota_counters
                    .iter()
                    .any(|entry| entry.counter == counter)
        });
        if exists {
            crate::pg::ops_a::ops_a(&self.storage).reset_upstream_quota(quota_id, counter)?;
        }
        Ok(exists)
    }

    pub(crate) fn admit_upstream(
        &self,
        key: &ResolvedProviderKey,
        target: &ResolvedTarget,
    ) -> Result<Option<UpstreamQuotaCharge>, &'static str> {
        let Some(quota) = &key.quota else {
            return Ok(None);
        };
        let pricing = self
            .config
            .prompt_cache_pricing
            .get(&format!("{}/{}", target.provider, target.model))
            .copied();
        let (mut input_price, mut output_price) = (
            target.input_cost_per_million,
            target.output_cost_per_million,
        );
        if quota.limits.max_budget_usd.is_some()
            && pricing.is_none()
            && input_price == 0.0
            && output_price == 0.0
        {
            let Some(configured) = self
                .config
                .models
                .iter()
                .flat_map(|model| &model.targets)
                .find(|candidate| {
                    candidate.enabled
                        && candidate.provider == target.provider
                        && candidate.model == target.model
                        && (candidate.input_cost_per_million > 0.0
                            || candidate.output_cost_per_million > 0.0)
                })
            else {
                return Err("Upstream API key has a budget limit but the model has no pricing");
            };
            input_price = configured.input_cost_per_million;
            output_price = configured.output_cost_per_million;
        }
        let ticket = crate::pg::ops_a::ops_a(&self.storage)
            .admit_upstream_key(&quota.id, quota.limits, chrono::Utc::now().timestamp())
            .map_err(|_| "Upstream API key quota could not be checked")?
            .ok_or("Upstream API key quota exhausted")?;
        Ok(Some(UpstreamQuotaCharge {
            ticket,
            pricing,
            input_price,
            output_price,
        }))
    }

    pub fn reset_cooldown(&self, provider: Option<&str>, model: Option<&str>) {
        self.selector.reset_cooldown(provider, model);
        self.key_balancer.reset_cooldown(provider);
    }
}
