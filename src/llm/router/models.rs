use crate::llm::*;

impl LlmRouter {
    /// Return OpenAI-compatible `/v1/models` list
    pub fn list_models_response(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Response {
        let client = match self.authenticate(headers, master) {
            Ok(c) => c,
            Err((status, err_type, msg)) => {
                return openai_error_response(status, err_type, &msg);
            }
        };
        if let Err((status, err_type, msg)) = self.check_gateway_acl(&client) {
            return openai_error_response(status, err_type, &msg);
        }

        let mut data: Vec<Value> = Vec::new();
        for m in self.config.models.iter().filter(|m| m.enabled) {
            if let Some(vk) = client.virtual_key() {
                if !vk.allowed_models.is_empty()
                    && !vk.allowed_models.iter().any(|a| a == "*" || a == &m.id)
                {
                    continue;
                }
            }
            let owners: Vec<&str> = m
                .targets
                .iter()
                .filter(|t| t.enabled && t.combo.is_none())
                .map(|t| t.provider.as_str())
                .collect();
            data.push(json!({
                "id": m.id,
                "object": "model",
                "created": 0,
                "owned_by": owners.first().copied().unwrap_or("open-gateway"),
                "aliases": m.aliases,
                "providers": owners,
            }));
        }

        Json(json!({
            "object": "list",
            "data": data
        }))
        .into_response()
    }

    /// Fetch available models + optional metadata live from the upstream provider.
    pub async fn fetch_provider_models_live(
        &self,
        provider_name: &str,
    ) -> Result<(Vec<String>, HashMap<String, ProviderModelMeta>), String> {
        let Some(provider_cfg) = self.config.providers.get(provider_name) else {
            return Err(format!(
                "Provider '{}' not found in active saved config",
                provider_name
            ));
        };
        self.fetch_provider_models_live_config(provider_name, provider_cfg)
            .await
    }

    /// Fetch available models + optional metadata live using an explicit (e.g. unsaved draft) provider config.
    pub async fn fetch_provider_models_live_config(
        &self,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
    ) -> Result<(Vec<String>, HashMap<String, ProviderModelMeta>), String> {
        let keys = self
            .resolve_candidate_keys(provider_name, provider_cfg)
            .await?;
        let Some(first_key) = keys.first() else {
            return Err(format!(
                "No usable credential configured for provider '{}'",
                provider_name
            ));
        };

        let req = self
            .build_upstream_request(
                provider_cfg,
                first_key,
                UpstreamEndpoint::Models,
                "list",
                false,
            )
            .map_err(|e| e.to_string())?
            .timeout(Duration::from_secs(10));

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let parsed: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let mut models: Vec<String> = Vec::new();
                let mut metadata: HashMap<String, ProviderModelMeta> = HashMap::new();
                if let Some(arr) = parsed.get("data").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(id) = item.get("id").and_then(Value::as_str) {
                            models.push(id.to_string());
                            let meta = extract_openai_model_meta(item);
                            if meta.context_window.is_some()
                                || meta.input_cost_per_million.is_some()
                                || !meta.capabilities.is_empty()
                            {
                                metadata.insert(id.to_string(), meta);
                            }
                        }
                    }
                } else if let Some(arr) = parsed.get("models").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            let bare = name.strip_prefix("models/").unwrap_or(name).to_string();
                            models.push(bare.clone());
                            let meta = extract_gemini_model_meta(item);
                            if meta.context_window.is_some()
                                || meta.max_output_tokens.is_some()
                                || !meta.capabilities.is_empty()
                            {
                                metadata.insert(bare, meta);
                            }
                        }
                    }
                }

                if models.is_empty() {
                    Err("Upstream returned empty model list".to_string())
                } else {
                    models.sort();
                    models.dedup();
                    Ok((models, metadata))
                }
            }
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body = truncate_error(&resp.text().await.unwrap_or_default());
                Err(format!("HTTP {}: {}", code, body))
            }
            Err(e) => Err(format!("Connection failed: {}", e)),
        }
    }

    /// Discover available model IDs from a configured provider (live `/models` with catalog fallback)
    pub async fn discover_provider_models(&self, provider_name: &str) -> DiscoverModelsResult {
        if let Some(cfg) = self.config.providers.get(provider_name) {
            return self
                .discover_provider_models_config(provider_name, cfg)
                .await;
        }
        let catalog_models = catalog::catalog_models_for_provider(provider_name, "");
        DiscoverModelsResult {
            provider: provider_name.to_string(),
            source: "catalog".to_string(),
            models: catalog_models,
            error: Some(format!(
                "Provider '{}' not found in active saved config",
                provider_name
            )),
        }
    }

    /// Discover available model IDs using an explicit (e.g. unsaved draft) provider config.
    pub async fn discover_provider_models_config(
        &self,
        provider_name: &str,
        provider_cfg: &LlmProviderConfig,
    ) -> DiscoverModelsResult {
        if provider_cfg.format == ProviderFormat::CloudflareClef {
            return DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "catalog".to_string(),
                models: clef::CLEF_STATIC_MODELS
                    .iter()
                    .map(|m| (*m).to_string())
                    .collect(),
                error: None,
            };
        }
        let catalog_models =
            catalog::catalog_models_for_provider(provider_name, &provider_cfg.base_url);

        match self
            .fetch_provider_models_live_config(provider_name, provider_cfg)
            .await
        {
            Ok((models, _)) => DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "live".to_string(),
                models,
                error: None,
            },
            Err(err) => DiscoverModelsResult {
                provider: provider_name.to_string(),
                source: "catalog".to_string(),
                models: catalog_models,
                error: Some(err),
            },
        }
    }

    pub fn list_provider_probe_keys(
        &self,
        provider: &str,
        pools: &HashMap<String, ApiKeyPool>,
    ) -> Option<Vec<ProviderProbeKey>> {
        let config = self.config.providers.get(provider)?;
        Some(
            key_balancer::diagnostic_keys(config, pools)
                .into_iter()
                .map(|key| key.metadata)
                .collect(),
        )
    }

    /// Test the saved credential at a particular index, or all saved credentials.
    /// Tests are independent of routing cooldowns, quota and rotation.
    pub async fn test_provider_keys(
        &self,
        provider: &str,
        pools: &HashMap<String, ApiKeyPool>,
        index: Option<usize>,
    ) -> Option<Vec<ProviderKeyProbeResult>> {
        use futures::{stream, StreamExt};

        let config = self.config.providers.get(provider)?;
        let mut targets = key_balancer::diagnostic_keys(config, pools);
        if let Some(index) = index {
            targets.retain(|target| target.metadata.key_index == index);
            if targets.is_empty() {
                return None;
            }
        }
        Some(
            stream::iter(targets.into_iter().map(|target| async move {
                let (outcome, result) = if target.missing_credential {
                    (
                        ProviderProbeOutcome::MissingCredential,
                        ProviderTestResult {
                            provider: provider.to_string(),
                            ok: false,
                            status_code: None,
                            latency_ms: 0.0,
                            message: "The saved key is empty or its secret variable is unavailable"
                                .into(),
                        },
                    )
                } else {
                    self.probe_provider_key(provider, config, &target.key).await
                };
                ProviderKeyProbeResult {
                    key: target.metadata,
                    result,
                    outcome,
                }
            }))
            .buffered(4)
            .collect()
            .await,
        )
    }

    /// Probe the selected routing key for existing clients of the provider test API.
    pub async fn test_provider(&self, provider_name: &str) -> ProviderTestResult {
        let Some(config) = self.config.providers.get(provider_name) else {
            return ProviderTestResult {
                provider: provider_name.to_string(),
                ok: false,
                status_code: None,
                latency_ms: 0.0,
                message: "Provider is absent from the active configuration".into(),
            };
        };
        self.test_provider_config(provider_name, config).await
    }

    /// Probe connectivity using an explicit (e.g. unsaved draft) provider configuration.
    pub async fn test_provider_config(
        &self,
        provider_name: &str,
        config: &LlmProviderConfig,
    ) -> ProviderTestResult {
        let keys = match self.resolve_candidate_keys(provider_name, config).await {
            Ok(keys) if !keys.is_empty() => keys,
            Ok(_) => {
                return ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok: false,
                    status_code: None,
                    latency_ms: 0.0,
                    message: "No credential configured for this provider".into(),
                };
            }
            Err(err) => {
                return ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok: false,
                    status_code: None,
                    latency_ms: 0.0,
                    message: err,
                };
            }
        };
        self.probe_provider_key(provider_name, config, &keys[0])
            .await
            .1
    }

    fn provider_probe_client(&self, config: &LlmProviderConfig) -> Option<&reqwest::Client> {
        match &config.host {
            Some(name) => self.selector.hosts.get(name).map(|t| &t.client),
            None => self.probe_client.as_ref(),
        }
    }

    /// Probe connectivity with optional tiny-chat fallback when OpenAI-compatible providers return 404/405 on `GET /models`.
    pub async fn test_provider_config_with_model(
        &self,
        provider_name: &str,
        config: &LlmProviderConfig,
        test_model: Option<&str>,
    ) -> ProviderTestResult {
        let res = self.test_provider_config(provider_name, config).await;
        if res.ok
            || !matches!(res.status_code, Some(404 | 405))
            || config.format != ProviderFormat::Openai
        {
            return res;
        }
        let Some(model) = test_model.map(str::trim).filter(|m| !m.is_empty()) else {
            return res;
        };
        let Ok(keys) = self.resolve_candidate_keys(provider_name, config).await else {
            return res;
        };
        let Some(key) = keys.first() else {
            return res;
        };
        let Some(client) = self.provider_probe_client(config) else {
            return res;
        };
        let started = Instant::now();
        let req_res = self
            .build_upstream_request(config, key, UpstreamEndpoint::Chat, model, false)
            .and_then(|rb| {
                let body = serde_json::json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "hi"}],
                    "max_tokens": 1
                });
                Ok(rb.json(&body).timeout(Duration::from_secs(10)).build()?)
            });
        let Ok(request) = req_res else {
            return res;
        };
        match client.execute(request).await {
            Ok(resp) => {
                let status = resp.status();
                let ok = status.is_success();
                let message = if ok {
                    "Upstream chat endpoint responded".to_string()
                } else {
                    format!("Upstream chat endpoint returned HTTP {}", status.as_u16())
                };
                ProviderTestResult {
                    provider: provider_name.to_string(),
                    ok,
                    status_code: Some(status.as_u16()),
                    latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                    message,
                }
            }
            Err(_) => res,
        }
    }

    pub(in crate::llm) async fn probe_provider_key(
        &self,
        provider: &str,
        config: &LlmProviderConfig,
        key: &ResolvedProviderKey,
    ) -> (ProviderProbeOutcome, ProviderTestResult) {
        use ProviderProbeOutcome::*;

        if config.format == ProviderFormat::CloudflareClef {
            let has_acct = key.account_id.is_some() || config.base_url.contains("/accounts/");
            let has_key = key.secret.is_some();
            let (outcome, message) = if !has_key {
                (
                    MissingCredential,
                    "Cloudflare API token is missing or unresolved",
                )
            } else if !has_acct {
                (
                    RequestError,
                    "Cloudflare account_id is missing for this key",
                )
            } else {
                (
                    Connected,
                    "Cloudflare Clef account_id and API token configured (models endpoint skipped)",
                )
            };
            return (
                outcome,
                ProviderTestResult {
                    provider: provider.to_string(),
                    ok: matches!(outcome, Connected),
                    status_code: None,
                    latency_ms: 0.0,
                    message: message.into(),
                },
            );
        }

        let started = Instant::now();
        let result = self
            .build_upstream_request(config, key, UpstreamEndpoint::Models, "test", false)
            .and_then(|request| Ok(request.timeout(Duration::from_secs(10)).build()?));
        let (outcome, status, message) = match (self.provider_probe_client(config), result) {
            (Some(client), Ok(request)) => match client.execute(request).await {
                Ok(mut response) => {
                    let status = response.status();
                    let rejected_google_key = status == StatusCode::BAD_REQUEST
                        && config.format == ProviderFormat::Gemini
                        && google_key_rejected(&mut response).await;
                    let (outcome, message) = match status {
                        code if code.is_success() => {
                            (Connected, "Upstream models endpoint responded")
                        }
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                            (Rejected, "Credential or access rejected by upstream")
                        }
                        _ if rejected_google_key => (Rejected, "Google rejected the API key"),
                        StatusCode::TOO_MANY_REQUESTS => {
                            (RateLimited, "Rate limited or quota reached")
                        }
                        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                            (Unavailable, "Upstream models endpoint is unavailable")
                        }
                        code if code.is_redirection() => {
                            (RequestError, "Upstream models endpoint redirected")
                        }
                        code if code.is_server_error() => (Unavailable, "Upstream service error"),
                        _ => (RequestError, "Upstream rejected the models request"),
                    };
                    (outcome, Some(status.as_u16()), message)
                }
                Err(error) if error.is_timeout() => (Timeout, None, "Upstream request timed out"),
                Err(_) => (
                    NetworkError,
                    None,
                    "Could not connect to the upstream provider",
                ),
            },
            _ => (
                RequestError,
                None,
                "Could not build the provider probe request",
            ),
        };
        (
            outcome,
            ProviderTestResult {
                provider: provider.to_string(),
                ok: matches!(outcome, Connected),
                status_code: status,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                message: message.into(),
            },
        )
    }
}
