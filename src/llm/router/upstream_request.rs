use crate::llm::*;

impl LlmRouter {
    /// Build upstream endpoint URL and apply provider-specific auth + headers for a specific key
    pub(in crate::llm) fn build_upstream_request(
        &self,
        provider: &LlmProviderConfig,
        key: &ResolvedProviderKey,
        endpoint: UpstreamEndpoint,
        upstream_model: &str,
        stream: bool,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let (raw_trimmed, client) = if let Some(name) = &provider.host {
            let tunnel = self
                .selector
                .hosts
                .ready(name)
                .ok_or_else(|| anyhow::anyhow!("Compute host unavailable"))?;
            (tunnel.url.as_str(), &tunnel.client)
        } else {
            (provider.base_url.trim(), &self.client)
        };
        let (raw_base, base_query) = match raw_trimmed.split_once('?') {
            Some((b, q)) => (b, Some(q.trim())),
            None => (raw_trimmed, None),
        };
        let base = raw_base.trim_end_matches('/');
        let api_key = &key.secret;
        let pool_header_name = &key.header_name;
        let pool_query_param = &key.query_param_name;

        let code_assist_chat = provider.code_assist && matches!(endpoint, UpstreamEndpoint::Chat);
        if provider.code_assist && !code_assist_chat {
            anyhow::bail!("Gemini CLI provider only supports chat generation");
        }
        let mut url = match (provider.format, endpoint) {
            _ if code_assist_chat => code_assist::build_url(base, stream),
            (ProviderFormat::Openai, UpstreamEndpoint::Chat) => {
                format!("{}/chat/completions", base)
            }
            (ProviderFormat::Openai, UpstreamEndpoint::Embeddings) => {
                format!("{}/embeddings", base)
            }
            (ProviderFormat::Openai, UpstreamEndpoint::Models) => format!("{}/models", base),
            (ProviderFormat::Anthropic, UpstreamEndpoint::Chat) => {
                if base.ends_with("/v1") {
                    format!("{}/messages", base)
                } else {
                    format!("{}/v1/messages", base)
                }
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::Models) => {
                if base.ends_with("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1/models", base)
                }
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::Embeddings) => {
                anyhow::bail!("Anthropic provider does not support embeddings endpoint");
            }
            (
                ProviderFormat::Gemini | ProviderFormat::GeminiDecision,
                UpstreamEndpoint::Decisions,
            ) => {
                if base.ends_with("/v1beta") {
                    format!("{base}/decisions")
                } else {
                    let base = base.strip_suffix("/v1").unwrap_or(base);
                    format!("{base}/v1beta/decisions")
                }
            }
            (_, UpstreamEndpoint::Decisions) => {
                anyhow::bail!("Gemini Decisions requires a Gemini provider")
            }
            (
                ProviderFormat::GeminiDecision,
                UpstreamEndpoint::Chat
                | UpstreamEndpoint::Embeddings
                | UpstreamEndpoint::EmbeddingsBatch,
            ) => {
                anyhow::bail!("Gemini Decision provider only supports /decisions")
            }
            (ProviderFormat::Gemini, UpstreamEndpoint::Chat) => {
                let action = if stream {
                    "streamGenerateContent?alt=sse"
                } else {
                    "generateContent"
                };
                let model = upstream_model
                    .strip_prefix("models/")
                    .unwrap_or(upstream_model);
                anyhow::ensure!(
                    !model.is_empty()
                        && model
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
                    "Invalid Gemini upstream model ID"
                );
                if base.ends_with("/v1beta") || base.ends_with("/v1") {
                    format!("{}/models/{}:{}", base, model, action)
                } else {
                    format!("{}/v1beta/models/{}:{}", base, model, action)
                }
            }
            (
                ProviderFormat::Gemini,
                UpstreamEndpoint::Embeddings | UpstreamEndpoint::EmbeddingsBatch,
            ) => {
                let model = upstream_model
                    .strip_prefix("models/")
                    .unwrap_or(upstream_model);
                let action = match endpoint {
                    UpstreamEndpoint::EmbeddingsBatch => "batchEmbedContents",
                    _ => "embedContent",
                };
                if base.contains("/v1") {
                    format!("{base}/models/{model}:{action}")
                } else {
                    format!("{base}/v1beta/models/{model}:{action}")
                }
            }
            (ProviderFormat::Openai, UpstreamEndpoint::EmbeddingsBatch) => {
                format!("{}/embeddings", base)
            }
            (ProviderFormat::Anthropic, UpstreamEndpoint::EmbeddingsBatch) => {
                anyhow::bail!("Anthropic provider does not support embeddings endpoint");
            }
            (
                ProviderFormat::Gemini
                | ProviderFormat::GeminiDecision
                | ProviderFormat::GeminiInteractions,
                UpstreamEndpoint::Models,
            ) => {
                if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1beta/models", base)
                }
            }
            (ProviderFormat::GeminiInteractions, _) => {
                format!("{}/interactions", interactions::interactions_base_url(base))
            }
            (ProviderFormat::Jev, UpstreamEndpoint::Jev) => build_jev_upstream_url(base),
            (ProviderFormat::Jev, UpstreamEndpoint::Models) => {
                if base.ends_with("/v1") {
                    format!("{}/models", base)
                } else {
                    format!("{}/v1/models", base)
                }
            }
            (ProviderFormat::Jev, _) => {
                anyhow::bail!("Jev provider only supports /decisions")
            }
            (ProviderFormat::CloudflareClef, UpstreamEndpoint::CloudflareClef) => {
                clef::build_clef_upstream_url(base, key.account_id.as_deref(), upstream_model)?
            }
            (ProviderFormat::CloudflareClef, _) => {
                anyhow::bail!("Cloudflare Clef provider only supports /decisions")
            }
            (_, UpstreamEndpoint::Jev | UpstreamEndpoint::CloudflareClef) => {
                anyhow::bail!("Internal decision endpoint requires chat fallback translation")
            }
        };

        if let Some(q) = base_query.filter(|q| !q.is_empty()) {
            if url.contains('?') {
                url.push_str(&format!("&{q}"));
            } else {
                url.push_str(&format!("?{q}"));
            }
        }

        if let (Some(qp), Some(ref key)) = (&pool_query_param, &api_key) {
            let encoded =
                percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC)
                    .to_string();
            if url.contains('?') {
                url.push_str(&format!("&{}={}", qp, encoded));
            } else {
                url.push_str(&format!("?{}={}", qp, encoded));
            }
        }

        let method = match endpoint {
            UpstreamEndpoint::Models => reqwest::Method::GET,
            _ => reqwest::Method::POST,
        };
        let mut req = client.request(method, &url);

        if pool_query_param.is_none() {
            if let Some(ref key_val) = api_key {
                if key.oauth_connection_id.is_some() {
                    let header_name = pool_header_name.as_deref().unwrap_or("Authorization");
                    let prefix = key.oauth_header_prefix.as_deref().unwrap_or("Bearer ");
                    let val = format!("{}{}", prefix, key_val);
                    req = req.header(header_name, val);
                } else {
                    match provider.format {
                        ProviderFormat::Openai
                        | ProviderFormat::Jev
                        | ProviderFormat::CloudflareClef => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("Authorization");
                            let val = if let Some(ref prefix) = provider.auth_prefix {
                                format!("{prefix}{key_val}")
                            } else if header_name.eq_ignore_ascii_case("authorization")
                                && !key_val.to_ascii_lowercase().starts_with("bearer ")
                            {
                                format!("Bearer {}", key_val)
                            } else {
                                key_val.clone()
                            };
                            req = req.header(header_name, val);
                        }
                        ProviderFormat::Anthropic => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("x-api-key");
                            let val = match provider.auth_prefix {
                                Some(ref prefix) => format!("{prefix}{key_val}"),
                                None => key_val.clone(),
                            };
                            req = req.header(header_name, val);
                        }
                        ProviderFormat::Gemini
                        | ProviderFormat::GeminiDecision
                        | ProviderFormat::GeminiInteractions => {
                            let header_name = pool_header_name
                                .as_deref()
                                .or(provider.auth_header.as_deref())
                                .unwrap_or("x-goog-api-key");
                            let val = match provider.auth_prefix {
                                Some(ref prefix) => format!("{prefix}{key_val}"),
                                None => key_val.clone(),
                            };
                            req = req.header(header_name, val);
                        }
                    }
                }
            }
        }
        for (hk, hv) in &key.oauth_extra_headers {
            req = req.header(hk.as_str(), hv.as_str());
        }

        if provider.format == ProviderFormat::Anthropic
            && !provider
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("anthropic-version"))
        {
            req = req.header("anthropic-version", "2023-06-01");
        }

        if code_assist_chat {
            req = code_assist::apply_headers(req, upstream_model, stream);
        }

        for (k, v) in &provider.headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let timeout_secs = provider
            .timeout_seconds
            .unwrap_or(self.config.default_timeout_seconds);
        req = req.timeout(Duration::from_secs(timeout_secs.max(1)));

        Ok(req)
    }
}
