use super::*;

impl GatewayConfig {
    /// Validate an `oauth_pool` reference for mutual exclusivity and grant compatibility
    pub(in crate::config) fn validate_oauth_pool_ref(
        &self,
        owner: &str,
        oauth_pool: Option<&str>,
        has_api_key: bool,
        has_api_keys: bool,
        has_api_key_pool: bool,
        allow_mcp_discovery: bool,
    ) -> anyhow::Result<()> {
        let Some(pool_id) = oauth_pool.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let Some(pool) = self.oauth_pools.get(pool_id) else {
            anyhow::bail!("{} references unknown OAuth pool '{}'", owner, pool_id);
        };
        if has_api_key || has_api_keys || has_api_key_pool {
            anyhow::bail!(
                "{} cannot combine 'oauth_pool' with api_key, api_keys, or api_key_pool",
                owner
            );
        }
        if !allow_mcp_discovery && pool.grant == OAuthGrantType::McpDiscovery {
            anyhow::bail!(
                "{} cannot use OAuth pool '{}' with grant 'mcp_discovery' (only MCP servers support mcp_discovery)",
                owner,
                pool_id
            );
        }
        Ok(())
    }

    /// Validate the configuration
    pub fn validate(&self) -> anyhow::Result<()> {
        for (name, host) in &self.hosts {
            host.validate(name)?;
        }
        if !(1..=1024).contains(&self.server.max_body_mb) {
            anyhow::bail!("server.max_body_mb must be between 1 and 1024");
        }
        if self.responses.retention_days == 0 {
            anyhow::bail!("responses.retention_days must be greater than zero");
        }
        self.log_store
            .validate(|id| self.gateways.contains_key(id))?;
        if self.tracing.retention_days == 0 {
            anyhow::bail!("tracing.retention_days must be greater than zero");
        }
        // Validate [oauth] and [oauth_pools]
        if let Some(ref base) = self.oauth.public_base_url {
            let trimmed = base.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
            {
                anyhow::bail!(
                    "oauth.public_base_url must start with http:// or https://, got '{}'",
                    base
                );
            }
        }
        for (pool_id, pool) in &self.oauth_pools {
            if pool_id.trim().is_empty() {
                anyhow::bail!("OAuth pool id cannot be empty");
            }
            if pool.inject.header.trim().is_empty() {
                anyhow::bail!("OAuth pool '{}' inject.header cannot be empty", pool_id);
            }
            for (label, maybe_url) in [
                ("authorize_url", &pool.authorize_url),
                ("token_url", &pool.token_url),
                ("revoke_url", &pool.revoke_url),
                ("userinfo_url", &pool.userinfo_url),
                ("resource", &pool.resource),
            ] {
                if let Some(raw) = maybe_url {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with("http://")
                        && !trimmed.starts_with("https://")
                    {
                        anyhow::bail!(
                            "OAuth pool '{}' {} must start with http:// or https://, got '{}'",
                            pool_id,
                            label,
                            raw
                        );
                    }
                }
            }
        }

        // Check that all routes reference valid API key pools / OAuth pools
        for route in &self.routes {
            for plugin in &route.plugins {
                plugin
                    .validate()
                    .map_err(|err| anyhow::anyhow!("Route '{}': {}", route.path, err))?;
            }
            if let Some(pool_name) = &route.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "Route '{}' references unknown API key pool '{}'",
                        route.path,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("Route '{}'", route.path),
                route.oauth_pool.as_deref(),
                false,
                false,
                route
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                false,
            )?;
        }

        // Check that all API key pools have at least one enabled key
        for (name, pool) in &self.api_key_pools {
            let enabled_keys: Vec<_> = pool.keys.iter().filter(|k| k.enabled).collect();
            if enabled_keys.is_empty() {
                anyhow::bail!("API key pool '{}' has no enabled keys", name);
            }
        }

        // Check that server references valid routes
        for route_ref in &self.server.routes {
            let route_exists = self.routes.iter().any(|r| {
                r.name.as_ref().map(|n| n == route_ref).unwrap_or(false) || r.path == *route_ref
            });
            if !route_exists {
                anyhow::bail!(
                    "Server '{}' references unknown route '{}'",
                    self.server
                        .name
                        .as_deref()
                        .unwrap_or(&format!("{}:{}", self.server.host, self.server.port)),
                    route_ref
                );
            }
        }

        // Validate capture configuration
        if self.capture.max_body_kb == 0 {
            anyhow::bail!("capture.max_body_kb must be >= 1");
        }
        if self.capture.queue_size == 0 {
            anyhow::bail!("capture.queue_size must be >= 1");
        }
        for (idx, rule) in self.capture.rules.iter().enumerate() {
            if !rule.sample_rate.is_finite() || !(0.0..=1.0).contains(&rule.sample_rate) {
                anyhow::bail!(
                    "capture.rules[{}].sample_rate must be between 0.0 and 1.0, got {}",
                    idx,
                    rule.sample_rate
                );
            }
        }
        for pat in &self.capture.redact_patterns {
            let trimmed = pat.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !matches!(trimmed, "email" | "phone" | "card") {
                if let Err(e) = regex::Regex::new(trimmed) {
                    anyhow::bail!(
                        "Invalid regex in capture.redact_patterns ('{}'): {}",
                        pat,
                        e
                    );
                }
            }
        }

        self.alerts.validate()?;

        // Validate master access token configuration
        self.budget.validate()?;
        let master = &self.master_access_token;
        if master.enabled && master.tokens.is_empty() && master.password_hash.is_none() {
            anyhow::bail!(
                "Master access token guard is enabled but no tokens or password_hash are configured"
            );
        }
        if let Some(hash) = &master.password_hash {
            if !crate::auth::valid_hash(hash) {
                anyhow::bail!(
                    "master_access_token.password_hash must be an Argon2 PHC string (use `open-gateway hash-password`)"
                );
            }
        }

        // Validate web UI configuration
        if self.ui.enabled {
            let base = self.ui.base_path();
            if !self.ui.path.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "UI path must start with '/' and cannot be the root path, got '{}'",
                    self.ui.path
                );
            }
        }

        // Validate static file configuration
        for static_file in &self.static_files {
            if !static_file.enabled {
                continue;
            }
            if static_file.path.is_empty() || !static_file.path.starts_with('/') {
                anyhow::bail!(
                    "Static file path must start with '/' but got '{}'",
                    static_file.path
                );
            }
            if static_file.assets.trim().is_empty() {
                anyhow::bail!("Static file assets path cannot be empty");
            }
        }

        // Validate LLM router configuration
        if self.llm.enabled {
            let base = self.llm.base_path();
            if !self.llm.path_prefix.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "LLM path_prefix must start with '/' and cannot be the root path, got '{}'",
                    self.llm.path_prefix
                );
            }
        }

        for (name, pool) in &self.api_key_pools {
            if !pool.keys.iter().all(|key| key.limits.validate()) {
                anyhow::bail!("Invalid upstream quota for key pool '{}'", name);
            }
        }

        for (name, provider) in &self.llm.providers {
            if !provider.api_key_limits.validate()
                || !provider.api_keys.iter().all(|key| key.limits.validate())
            {
                anyhow::bail!("Invalid upstream key quota for provider '{}'", name);
            }
            let url = provider.base_url.trim();
            if let Some(host) = &provider.host {
                self.validate_host_ref(
                    host,
                    provider.format == ProviderFormat::Openai && !provider.code_assist,
                )?;
            } else if !url.starts_with("http://") && !url.starts_with("https://") {
                anyhow::bail!(
                    "LLM provider '{}' base_url must start with http:// or https://, got '{}'",
                    name,
                    provider.base_url
                );
            }
            if let Some(pool_name) = &provider.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "LLM provider '{}' references unknown API key pool '{}'",
                        name,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("LLM provider '{}'", name),
                provider.oauth_pool.as_deref(),
                provider
                    .api_key
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                !provider.api_keys.is_empty(),
                provider
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                false,
            )?;
            if !provider.api_keys.is_empty() {
                for (idx, k) in provider.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "LLM provider '{}' api_keys[{}] key cannot be empty",
                            name,
                            idx
                        );
                    }
                }
                if provider.enabled && !provider.api_keys.iter().any(|k| k.enabled) {
                    anyhow::bail!(
                        "LLM provider '{}' has api_keys configured but none are enabled",
                        name
                    );
                }
            }
        }

        for (target, pricing) in &self.llm.prompt_cache_pricing {
            let valid_target = target.split_once('/').is_some_and(|(provider, model)| {
                self.llm.providers.contains_key(provider) && !model.trim().is_empty()
            });
            let valid_prices = [
                Some(pricing.input_per_million),
                Some(pricing.cache_read_per_million),
                pricing.cache_write_per_million,
                pricing.cache_write_long_per_million,
                Some(pricing.output_per_million),
            ]
            .into_iter()
            .flatten()
            .all(|price| price.is_finite() && price >= 0.0);
            if !valid_target || !valid_prices {
                anyhow::bail!("Invalid prompt cache pricing for target '{}'", target);
            }
        }

        let mut seen_models = std::collections::HashSet::new();
        for model in &self.llm.models {
            let id = model.id.trim();
            if id.is_empty() {
                anyhow::bail!("LLM model id cannot be empty");
            }
            if !seen_models.insert(id.to_string()) {
                anyhow::bail!("Duplicate LLM model id '{}'", id);
            }
            for target in &model.targets {
                anyhow::ensure!(
                    target.combo.is_none(),
                    "Nested combo targets require a gateway group"
                );
                if !self.llm.providers.contains_key(&target.provider) {
                    anyhow::bail!(
                        "LLM model '{}' target references unknown provider '{}'",
                        model.id,
                        target.provider
                    );
                }
            }
        }

        if let Some(auto) = &self.llm.auto_routing {
            if !self
                .llm
                .providers
                .get(&auto.decision_provider)
                .is_some_and(|provider| {
                    matches!(
                        provider.format,
                        ProviderFormat::Gemini | ProviderFormat::GeminiDecision
                    )
                })
            {
                anyhow::bail!(
                    "LLM auto_routing.decision_provider must name a configured Gemini provider"
                );
            }
            if !(0.5..=1.0).contains(&auto.fast_threshold)
                || !(1..=10_000).contains(&auto.timeout_ms)
            {
                anyhow::bail!("LLM auto_routing requires fast_threshold in [0.5, 1.0] and timeout_ms in [1, 10000]");
            }
            let model = self
                .llm
                .models
                .iter()
                .find(|model| model.id == "auto")
                .ok_or_else(|| {
                    anyhow::anyhow!("LLM auto_routing requires a virtual model with id 'auto'")
                })?;
            if self.llm.models.iter().any(|other| {
                other.id != "auto" && other.aliases.iter().any(|alias| alias == "auto")
            }) {
                anyhow::bail!("LLM auto_routing reserves the model ID 'auto'");
            }
            if model.targets.iter().any(|target| {
                !matches!(target.priority, 1 | 2)
                    || !self
                        .llm
                        .is_auto_chat_target(&target.provider, &target.model)
            }) {
                anyhow::bail!("LLM auto model inline targets must be chat targets in tier 1 (strong) or tier 2 (fast)");
            }
            for (priority, tier) in [(1, "strong"), (2, "fast")] {
                if let Some(id) = auto.combo_for_tier(priority) {
                    if !self.llm.has_auto_chat_combo(id) {
                        anyhow::bail!("LLM auto_routing.{tier}_combo must name an existing chat combo other than 'auto'");
                    }
                } else if (priority == 1 || auto.strategy == AutoRoutingStrategy::Difficulty)
                    && !model
                        .targets
                        .iter()
                        .any(|target| target.priority == priority)
                {
                    anyhow::bail!("LLM auto model requires an inline chat target or a combo for the {tier} tier");
                }
            }
            if auto.strategy == AutoRoutingStrategy::CustomRules {
                if !(1..=20).contains(&auto.rules.len()) {
                    anyhow::bail!("LLM custom auto routing requires 1 to 20 rules");
                }
                for (index, rule) in auto.rules.iter().enumerate() {
                    if rule.condition.trim().is_empty()
                        || rule.condition.len() > 1024
                        || !self.llm.has_auto_chat_combo(&rule.combo)
                    {
                        anyhow::bail!("LLM auto routing rule {} requires a condition (up to 1024 bytes) and a chat combo other than 'auto'", index + 1);
                    }
                }
            }
        }

        // Validate MCP gateway configuration
        self.mcp.validate_combos_and_workflows()?;
        self.mcp.validate_oauth()?;
        if self.mcp.enabled && self.mcp.oauth.enabled && !self.master_access_token.enabled {
            anyhow::bail!(
                "mcp.oauth requires master_access_token.enabled: the owner approves clients by signing in"
            );
        }
        if self.mcp.enabled {
            let base = self.mcp.base_path();
            if !self.mcp.path.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "MCP path must start with '/' and cannot be root, got '{}'",
                    self.mcp.path
                );
            }
        }

        for (name, server) in &self.mcp.servers {
            let url = server.url.trim();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                anyhow::bail!(
                    "MCP server '{}' url must start with http:// or https://, got '{}'",
                    name,
                    server.url
                );
            }
            if let Some(pool_name) = &server.api_key_pool {
                if !self.api_key_pools.contains_key(pool_name) {
                    anyhow::bail!(
                        "MCP server '{}' references unknown API key pool '{}'",
                        name,
                        pool_name
                    );
                }
            }
            self.validate_oauth_pool_ref(
                &format!("MCP server '{}'", name),
                server.oauth_pool.as_deref(),
                server
                    .api_key
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                !server.api_keys.is_empty(),
                server
                    .api_key_pool
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                true,
            )?;
            if !server.api_keys.is_empty() {
                for (idx, k) in server.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "MCP server '{}' api_keys[{}] key cannot be empty",
                            name,
                            idx
                        );
                    }
                }
                if server.enabled && !server.api_keys.iter().any(|k| k.enabled) {
                    anyhow::bail!(
                        "MCP server '{}' has api_keys configured but none are enabled",
                        name
                    );
                }
            }
        }

        // Validate Task gateway configuration
        if self.tasks.enabled {
            let base = self.tasks.base_path();
            if !self.tasks.path_prefix.starts_with('/') || base.is_empty() {
                anyhow::bail!(
                    "Tasks path_prefix must start with '/' and cannot be root, got '{}'",
                    self.tasks.path_prefix
                );
            }
        }

        let mut seen_tasks = std::collections::HashSet::new();
        for pipeline in &self.tasks.pipelines {
            let id = pipeline.id.trim();
            if id.is_empty() {
                anyhow::bail!("Task pipeline id cannot be empty");
            }
            if !seen_tasks.insert(id.to_string()) {
                anyhow::bail!("Duplicate task pipeline id '{}'", id);
            }
            for (idx, target) in pipeline.targets.iter().enumerate() {
                if !target.api_keys.iter().all(|key| key.limits.validate()) {
                    anyhow::bail!(
                        "Invalid upstream key quota for task '{}' target[{}]",
                        pipeline.id,
                        idx
                    );
                }
                if let Some(ref prov) = target.provider {
                    if !self.llm.providers.contains_key(prov) {
                        anyhow::bail!(
                            "Task '{}' target[{}] references unknown LLM provider '{}'",
                            pipeline.id,
                            idx,
                            prov
                        );
                    }
                } else if let Some(ref url) = target.url {
                    let trimmed = url.trim();
                    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                        anyhow::bail!(
                            "Task '{}' target[{}] url must start with http:// or https://, got '{}'",
                            pipeline.id,
                            idx,
                            url
                        );
                    }
                } else {
                    anyhow::bail!(
                        "Task '{}' target[{}] must specify either 'provider' or 'url'",
                        pipeline.id,
                        idx
                    );
                }

                if let Some(ref pool_name) = target.api_key_pool {
                    if !self.api_key_pools.contains_key(pool_name) {
                        anyhow::bail!(
                            "Task '{}' target[{}] references unknown API key pool '{}'",
                            pipeline.id,
                            idx,
                            pool_name
                        );
                    }
                }
                self.validate_oauth_pool_ref(
                    &format!("Task '{}' target[{}]", pipeline.id, idx),
                    target.oauth_pool.as_deref(),
                    target
                        .api_key
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    !target.api_keys.is_empty(),
                    target
                        .api_key_pool
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    false,
                )?;
                for (k_idx, k) in target.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "Task '{}' target[{}] api_keys[{}] key cannot be empty",
                            pipeline.id,
                            idx,
                            k_idx
                        );
                    }
                }
            }
        }

        self.validate_gateways()?;

        Ok(())
    }

    pub(in crate::config) fn validate_gateways(&self) -> anyhow::Result<()> {
        let mut used_paths: HashMap<String, String> = HashMap::new();
        if self.health.enabled {
            used_paths.insert(
                self.health.path.trim_end_matches('/').to_string(),
                "health".into(),
            );
        }
        if self.metrics.enabled {
            used_paths.insert(
                self.metrics.path.trim_end_matches('/').to_string(),
                "metrics".into(),
            );
        }
        if self.admin.enabled {
            used_paths.insert(
                self.admin.path.trim_end_matches('/').to_string(),
                "admin".into(),
            );
        }
        if self.ui.enabled {
            used_paths.insert(self.ui.base_path(), "ui".into());
        }
        if self.mcp.enabled {
            used_paths.insert(self.mcp.base_path(), "mcp".into());
        }
        for r in &self.routes {
            if r.enabled {
                let p = r
                    .path
                    .trim_end_matches('/')
                    .trim_end_matches("/*")
                    .to_string();
                if !p.is_empty() {
                    used_paths.insert(p, format!("route:{}", r.path));
                }
            }
        }

        for (group_id, group) in &self.gateways {
            let trimmed_id = group_id.trim();
            if trimmed_id.is_empty()
                || !trimmed_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                anyhow::bail!(
                    "Gateway group id '{}' must be non-empty and contain only ASCII letters, digits, '-' or '_'",
                    group_id
                );
            }

            let eff_path = group.effective_path(group_id);
            if !eff_path.starts_with('/') || eff_path == "/" {
                anyhow::bail!(
                    "Gateway '{}' path must start with '/' and cannot be root, got '{}'",
                    group_id,
                    eff_path
                );
            }
            if group.enabled {
                if let Some(conflict) =
                    used_paths.insert(eff_path.clone(), format!("gateway:{}", group_id))
                {
                    anyhow::bail!(
                        "Gateway '{}' path '{}' conflicts with '{}'",
                        group_id,
                        eff_path,
                        conflict
                    );
                }
            }

            if group.kind != GatewayKind::Llm && group.ingress.iter().any(|i| i == "anthropic") {
                anyhow::bail!(
                    "Gateway '{}' (kind '{}') cannot enable 'anthropic' ingress (allowed for 'llm' only)",
                    group_id,
                    group.kind.as_str()
                );
            }

            for (prov_name, prov) in &group.providers {
                if !prov.format.is_valid_for_kind(group.kind) {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' uses format '{}' which is not valid for kind '{}'",
                        group_id,
                        prov_name,
                        prov.format.as_str(),
                        group.kind.as_str()
                    );
                }
                if !prov.api_key_limits.validate()
                    || !prov.api_keys.iter().all(|k| k.limits.validate())
                {
                    anyhow::bail!(
                        "Invalid upstream key quota for gateway '{}' provider '{}'",
                        group_id,
                        prov_name
                    );
                }
                let url = prov.base_url.trim();
                if prov.format == GatewayProviderFormat::GeminiCli && prov.oauth_pool.is_none() {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' with format 'gemini_cli' requires oauth_pool (a Google OAuth pool)",
                        group_id,
                        prov_name
                    );
                }
                let allow_empty_url = (prov.format == GatewayProviderFormat::CloudflareClef
                    || prov.format == GatewayProviderFormat::GeminiCli
                    || prov.format == GatewayProviderFormat::Decision
                    || prov.format == GatewayProviderFormat::EdgeTts
                    || prov.format == GatewayProviderFormat::GoogleTts
                    || prov.format == GatewayProviderFormat::GeminiInteractions
                    || group.kind == GatewayKind::Live)
                    && url.is_empty();
                let valid_scheme = url.starts_with("http://")
                    || url.starts_with("https://")
                    || ((group.kind == GatewayKind::Live
                        || prov.format == GatewayProviderFormat::EdgeTts)
                        && (url.starts_with("ws://") || url.starts_with("wss://")));
                if let Some(host) = &prov.host {
                    self.validate_host_ref(
                        host,
                        matches!(group.kind, GatewayKind::Llm | GatewayKind::Embedding)
                            && matches!(
                                prov.format,
                                GatewayProviderFormat::Openai
                                    | GatewayProviderFormat::OpenaiEmbedding
                            ),
                    )?;
                } else if !allow_empty_url && !valid_scheme {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' base_url must start with http:// or https://, got '{}'",
                        group_id,
                        prov_name,
                        prov.base_url
                    );
                }
                if let Some(pool_name) = &prov.api_key_pool {
                    if !self.api_key_pools.contains_key(pool_name) {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' references unknown API key pool '{}'",
                            group_id,
                            prov_name,
                            pool_name
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::CloudflareClef
                    && url.contains("/accounts/")
                {
                    let has_inline_acct = prov.api_keys.iter().any(|k| {
                        k.enabled
                            && k.account_id
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty())
                    });
                    let has_pool_acct = prov
                        .api_key_pool
                        .as_deref()
                        .and_then(|pool_name| self.api_key_pools.get(pool_name))
                        .is_some_and(|pool| {
                            pool.keys.iter().any(|k| {
                                k.enabled
                                    && k.account_id
                                        .as_deref()
                                        .is_some_and(|s| !s.trim().is_empty())
                            })
                        });
                    if has_inline_acct || has_pool_acct {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' has '/accounts/' in base_url while keys specify 'account_id' — embedding an account in base_url overrides per-key multi-account routing; use base_url = \"https://api.cloudflare.com/client/v4\" (or leave empty) instead",
                            group_id,
                            prov_name
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::CloudflareClef
                    && !url.contains("/accounts/")
                {
                    let provider_acct = prov
                        .account_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if !prov.api_keys.is_empty() {
                        for (k_idx, k) in prov.api_keys.iter().enumerate() {
                            if !k.enabled {
                                continue;
                            }
                            let has_acct = k
                                .account_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .or(provider_acct)
                                .is_some();
                            if !has_acct {
                                let label = k
                                    .label
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("key#{}", k_idx + 1));
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' key '{}' is missing 'account_id' (set on key or provider)",
                                    group_id,
                                    prov_name,
                                    label
                                );
                            }
                        }
                    } else if let Some(pool_name) = &prov.api_key_pool {
                        if let Some(pool) = self.api_key_pools.get(pool_name) {
                            for (k_idx, k) in pool.keys.iter().enumerate() {
                                if !k.enabled {
                                    continue;
                                }
                                let has_acct = k
                                    .account_id
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .or(provider_acct)
                                    .is_some();
                                if !has_acct {
                                    anyhow::bail!(
                                        "Gateway '{}' provider '{}' pool '{}' key #{} is missing 'account_id' (set on pool key or provider)",
                                        group_id,
                                        prov_name,
                                        pool_name,
                                        k_idx + 1
                                    );
                                }
                            }
                        }
                    } else if prov.enabled && provider_acct.is_none() {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' requires 'account_id' (or '/accounts/{{id}}' in base_url)",
                            group_id,
                            prov_name
                        );
                    }
                }
                self.validate_oauth_pool_ref(
                    &format!("Gateway '{}' provider '{}'", group_id, prov_name),
                    prov.oauth_pool.as_deref(),
                    prov.api_key
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    !prov.api_keys.is_empty(),
                    prov.api_key_pool
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    false,
                )?;
                for (k_idx, k) in prov.api_keys.iter().enumerate() {
                    if k.key.trim().is_empty() {
                        anyhow::bail!(
                            "Gateway '{}' provider '{}' api_keys[{}] key cannot be empty",
                            group_id,
                            prov_name,
                            k_idx
                        );
                    }
                }
                if prov.format == GatewayProviderFormat::Decision {
                    // Cycle safety: GatewayKind::Decision only calls upstream LLM/Decision providers
                    // and never routes back to GatewayKind::Rerank, so no loop is possible.
                    let resolved_dec = match prov
                        .decision_gateway
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(dec_id) => {
                            let Some(dec_gw) = self.gateways.get(dec_id) else {
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' references unknown decision_gateway '{}'",
                                    group_id,
                                    prov_name,
                                    dec_id
                                );
                            };
                            if dec_gw.kind != GatewayKind::Decision {
                                anyhow::bail!(
                                    "Gateway '{}' provider '{}' decision_gateway '{}' must have kind 'decision', got '{}'",
                                    group_id,
                                    prov_name,
                                    dec_id,
                                    dec_gw.kind.as_str()
                                );
                            }
                            dec_gw
                        }
                        None => self
                            .default_gateway_for_kind(GatewayKind::Decision)
                            .map(|(_, g)| g)
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Gateway '{}' provider '{}' requires a default 'decision' gateway (or set decision_gateway)",
                                    group_id,
                                    prov_name
                                )
                            })?,
                    };
                    let _ = resolved_dec;

                    if let Some(ref cfg) = prov.decision_rerank {
                        if cfg.concurrency == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.concurrency must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.max_documents == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.max_documents must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.max_doc_chars == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.max_doc_chars must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if !(1..=1000).contains(&cfg.batch_max_questions) {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.batch_max_questions must be in 1..=1000",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.batch_max_chars == 0 {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.batch_max_chars must be >= 1",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.instructions.trim().is_empty() {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.instructions cannot be empty",
                                group_id,
                                prov_name
                            );
                        }
                        if cfg.mode == DecisionRerankMode::Graded
                            && (cfg.levels.len() < 2
                                || cfg.levels.iter().any(|l| l.trim().is_empty()))
                        {
                            anyhow::bail!(
                                "Gateway '{}' provider '{}' decision_rerank.levels must have at least 2 non-empty entries when mode = 'graded'",
                                group_id,
                                prov_name
                            );
                        }
                    }
                }
                if prov.enabled
                    && !prov.api_keys.is_empty()
                    && !prov.api_keys.iter().any(|k| k.enabled)
                {
                    anyhow::bail!(
                        "Gateway '{}' provider '{}' has api_keys configured but none are enabled",
                        group_id,
                        prov_name
                    );
                }
            }

            validate_nested_combos(group_id, group)?;
            let mut seen_names = std::collections::HashSet::new();
            for combo in &group.combos {
                anyhow::ensure!(
                    combo.nested_timeout_seconds.is_none_or(|value| (1..=86_400).contains(&value)),
                    "Gateway '{group_id}' combo '{}' nested_timeout_seconds must be between 1 and 86400",
                    combo.id
                );
                anyhow::ensure!(
                    combo.nested_max_sends.is_none_or(|value| value > 0),
                    "Gateway '{group_id}' combo '{}' nested_max_sends must be positive",
                    combo.id
                );
                if let Some(tools) = &combo.mcp_tools {
                    use gateways::McpToolLoopConfig;
                    if group.kind != GatewayKind::Llm || combo.strategy == LlmRoutingStrategy::Split
                    {
                        anyhow::bail!("Gateway '{}' combo '{}' supports MCP tools only on non-Split LLM combos", group_id, combo.id);
                    }
                    if !(1..=McpToolLoopConfig::MAX_STEPS).contains(&tools.max_steps)
                        || !(1..=McpToolLoopConfig::MAX_STEP_TIMEOUT_SECONDS)
                            .contains(&tools.step_timeout_seconds)
                        || tools.servers.len() > McpToolLoopConfig::MAX_SERVERS
                        || tools
                            .servers
                            .iter()
                            .any(|server| !self.mcp.servers.contains_key(server))
                        || tools.tools.iter().any(|tool| tool.trim().is_empty())
                    {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' has invalid MCP tool loop settings",
                            group_id,
                            combo.id
                        );
                    }
                }

                let cid = combo.id.trim();
                if cid.is_empty() {
                    anyhow::bail!("Gateway '{}' combo id cannot be empty", group_id);
                }
                if !seen_names.insert(cid.to_string()) {
                    anyhow::bail!(
                        "Gateway '{}' has duplicate combo id/alias '{}'",
                        group_id,
                        cid
                    );
                }
                if let Some(cache) = &combo.cache {
                    let invalid = |reason: &str| {
                        anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' cache {reason}")
                    };
                    if group.kind != GatewayKind::Llm {
                        return Err(invalid("is supported only for LLM combos"));
                    }
                    if cache.ttl_secs == 0 || cache.ttl_secs > (i64::MAX as u64 / 1000) {
                        return Err(invalid("ttl_secs is out of range"));
                    }
                    if cache.max_entries == 0 {
                        return Err(invalid("max_entries must be positive"));
                    }
                    if !(0.0..=1.0).contains(&cache.similarity_threshold) {
                        return Err(invalid("similarity_threshold must be between 0 and 1"));
                    }
                    if cache.semantic {
                        let embedding = cache
                            .embedding_gateway
                            .as_deref()
                            .and_then(|id| self.gateways.get(id))
                            .filter(|group| group.kind == GatewayKind::Embedding && group.enabled)
                            .ok_or_else(|| invalid("requires an enabled embedding gateway"))?;
                        if !embedding.combos.iter().any(|combo| {
                            combo.enabled
                                && Some(combo.id.as_str()) == cache.embedding_combo.as_deref()
                        }) {
                            return Err(invalid(
                                "requires an enabled combo in the embedding gateway",
                            ));
                        }
                    }
                }
                for alias in &combo.aliases {
                    let a = alias.trim();
                    if a.is_empty() {
                        anyhow::bail!("Gateway '{}' combo '{}' has empty alias", group_id, cid);
                    }
                    if !seen_names.insert(a.to_string()) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' alias '{}' conflicts with another combo id or alias",
                            group_id,
                            cid,
                            a
                        );
                    }
                }
                for target in &combo.targets {
                    if target.combo.is_some() {
                        continue;
                    }
                    if !group.providers.contains_key(&target.provider) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' target references unknown provider '{}' (must belong to the same group)",
                            group_id,
                            combo.id,
                            target.provider
                        );
                    }
                    if target.max_concurrent_sessions == Some(0) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' target '{}/{}' max_concurrent_sessions must be >= 1",
                            group_id,
                            combo.id,
                            target.provider,
                            target.model
                        );
                    }
                    for cost_opt in [
                        target.audio_input_cost_per_million,
                        target.audio_output_cost_per_million,
                        target.video_input_cost_per_million,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !cost_opt.is_finite() || cost_opt < 0.0 {
                            anyhow::bail!(
                                "Gateway '{}' combo '{}' target '{}/{}' has invalid negative or non-finite modality cost",
                                group_id,
                                combo.id,
                                target.provider,
                                target.model
                            );
                        }
                    }
                    if let Some(prov) = group.providers.get(&target.provider) {
                        if prov.format == GatewayProviderFormat::Decision {
                            let target_model = target.model.trim();
                            let dec_gw = prov
                                .decision_gateway
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .and_then(|id| self.gateways.get(id))
                                .or_else(|| {
                                    self.default_gateway_for_kind(GatewayKind::Decision)
                                        .map(|(_, g)| g)
                                });
                            let found_combo = dec_gw.is_some_and(|dg| {
                                dg.combos.iter().any(|c| {
                                    c.id == target_model
                                        || c.aliases.iter().any(|a| a == target_model)
                                })
                            });
                            if target_model.is_empty() || !found_combo {
                                anyhow::bail!(
                                    "Gateway '{}' combo '{}' target '{}/{}' must match a combo or alias in the target decision gateway",
                                    group_id,
                                    combo.id,
                                    target.provider,
                                    target.model
                                );
                            }
                        }
                    }
                }

                if combo.strategy == LlmRoutingStrategy::Split {
                    anyhow::ensure!(
                        group.kind == GatewayKind::Llm,
                        "Gateway '{group_id}' combo '{cid}' uses split outside an LLM gateway"
                    );
                    let split = combo.split.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{group_id}' combo '{cid}' requires a [split] block"
                        )
                    })?;
                    anyhow::ensure!(
                        (1..=32).contains(&split.max_subtasks)
                            && (1..=32).contains(&split.max_parallel)
                            && (1..=3600).contains(&split.timeout_secs)
                            && split
                                .subtask_max_tokens
                                .is_none_or(|limit| (1..=1_000_000).contains(&limit)),
                        "Gateway '{group_id}' combo '{cid}' has invalid split limits"
                    );
                    let aggregator = match split.merge {
                        crate::config::gateways::SplitMerge::Aggregate => Some(split.aggregator.as_deref().ok_or_else(|| {
                            anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' split aggregate requires an aggregator")
                        })?),
                        crate::config::gateways::SplitMerge::Join => None,
                    };
                    for stage in [
                        Some(split.planner.as_str()),
                        Some(split.worker.as_str()),
                        aggregator,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        let stage_combo = group.combos.iter().find(|candidate| candidate.id == stage && candidate.enabled)
                            .ok_or_else(|| anyhow::anyhow!("Gateway '{group_id}' combo '{cid}' split references unknown or disabled combo '{stage}'"))?;
                        anyhow::ensure!(
                            !matches!(stage_combo.strategy, LlmRoutingStrategy::Split | LlmRoutingStrategy::Auto),
                            "Gateway '{group_id}' combo '{cid}' split cannot reference split or auto combo '{stage}' (cycle prevention)"
                        );
                        anyhow::ensure!(
                            !stage_combo.targets.iter().any(|target| target.combo.is_some()),
                            "Gateway '{group_id}' combo '{cid}' split cannot reference nested combo '{stage}'"
                        );
                        anyhow::ensure!(
                            !stage_combo.targets.iter().any(|target| {
                                target.enabled && group.providers.get(&target.provider).is_some_and(|provider| {
                                    provider.enabled && (provider.format == GatewayProviderFormat::GeminiInteractions
                                        || crate::llm::interactions::is_antigravity_model(&target.model))
                                })
                            }),
                            "Gateway '{group_id}' combo '{cid}' split stage '{stage}' cannot use Antigravity targets"
                        );
                        anyhow::ensure!(
                            stage_combo.targets.iter().any(|target| target.enabled && group.providers.get(&target.provider).is_some_and(|provider| {
                                let format = provider.format.to_provider_format();
                                provider.enabled && matches!(format, ProviderFormat::Openai | ProviderFormat::Anthropic | ProviderFormat::Gemini)
                                    && !crate::llm::catalog::is_gemini_decision_model(&target.model)
                            })),
                            "Gateway '{group_id}' combo '{cid}' split stage '{stage}' requires an enabled chat target"
                        );
                    }
                }

                if combo.strategy == LlmRoutingStrategy::Auto {
                    if group.kind != GatewayKind::Llm {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' uses strategy 'auto', which is only allowed in 'llm' gateways",
                            group_id,
                            combo.id
                        );
                    }
                    let auto = combo.auto.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{}' combo '{}' has strategy 'auto' without an [auto] config block",
                            group_id,
                            combo.id
                        )
                    })?;
                    if !(0.5..=1.0).contains(&auto.fast_threshold)
                        || !(1..=10_000).contains(&auto.timeout_ms)
                    {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto requires fast_threshold in [0.5, 1.0] and timeout_ms in [1, 10000]",
                            group_id,
                            combo.id
                        );
                    }
                    let dec_gw = self.gateways.get(&auto.decision_gateway).ok_or_else(|| {
                        anyhow::anyhow!(
                            "Gateway '{}' combo '{}' auto.decision_gateway '{}' does not exist",
                            group_id,
                            combo.id,
                            auto.decision_gateway
                        )
                    })?;
                    if dec_gw.kind != GatewayKind::Decision {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto.decision_gateway '{}' must have kind 'decision'",
                            group_id,
                            combo.id,
                            auto.decision_gateway
                        );
                    }
                    if !dec_gw.combos.iter().any(|c| c.id == auto.decision_combo) {
                        anyhow::bail!(
                            "Gateway '{}' combo '{}' auto.decision_combo '{}' not found in decision gateway '{}'",
                            group_id,
                            combo.id,
                            auto.decision_combo,
                            auto.decision_gateway
                        );
                    }
                    for ref_combo in [auto.fast_combo.as_deref(), auto.strong_combo.as_deref()]
                        .into_iter()
                        .flatten()
                        .chain(auto.rules.iter().map(|r| r.combo.as_str()))
                    {
                        let target_combo = group.combos.iter().find(|c| c.id == ref_combo).ok_or_else(|| {
                            anyhow::anyhow!(
                                "Gateway '{}' combo '{}' auto references unknown combo '{}' in the same group",
                                group_id,
                                combo.id,
                                ref_combo
                            )
                        })?;
                        if matches!(
                            target_combo.strategy,
                            LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split
                        ) || target_combo
                            .targets
                            .iter()
                            .any(|target| target.combo.is_some())
                        {
                            anyhow::bail!(
                                "Gateway '{}' combo '{}' auto cannot reference auto, split or nested combo '{}' (cycle prevention)",
                                group_id,
                                combo.id,
                                ref_combo
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn validate_nested_combos(group_id: &str, group: &GatewayGroupConfig) -> anyhow::Result<()> {
    let combos: HashMap<_, _> = group
        .combos
        .iter()
        .map(|combo| (combo.id.as_str(), combo))
        .collect();
    for combo in &group.combos {
        if combo.targets.iter().any(|target| target.combo.is_some()) {
            validate_combo_branch(group_id, group, &combos, combo, &mut Vec::new())?;
        }
    }
    Ok(())
}

fn validate_combo_branch<'a>(
    group_id: &str,
    group: &GatewayGroupConfig,
    combos: &HashMap<&str, &'a GatewayComboConfig>,
    combo: &'a GatewayComboConfig,
    path: &mut Vec<&'a str>,
) -> anyhow::Result<()> {
    use GatewayProviderFormat::*;
    let id = combo.id.as_str();
    anyhow::ensure!(
        !path.contains(&id),
        "Gateway '{group_id}' nested combo cycle: {} -> {id}",
        path.join(" -> ")
    );
    anyhow::ensure!(
        path.len() < gateways::MAX_COMBO_DEPTH,
        "Gateway '{group_id}' nested combo '{id}' exceeds maximum depth of {}",
        gateways::MAX_COMBO_DEPTH
    );
    anyhow::ensure!(
        group.kind == GatewayKind::Llm
            && !matches!(
                combo.strategy,
                LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split
            )
            && combo.auto.is_none()
            && combo.split.is_none(),
        "Gateway '{group_id}' combo '{id}' must be an ordinary chat combo to use nested routing"
    );

    path.push(id);
    for target in &combo.targets {
        if let Some(child_id) = target.combo.as_deref() {
            anyhow::ensure!(
                target.provider.is_empty() && target.model.is_empty() && !child_id.trim().is_empty(),
                "Gateway '{group_id}' combo '{id}' target must specify exactly one combo or provider/model"
            );
            let child = combos.get(child_id).filter(|child| child.enabled).ok_or_else(|| {
                anyhow::anyhow!("Gateway '{group_id}' combo '{id}' references unknown or disabled combo '{child_id}' in the same group")
            })?;
            validate_combo_branch(group_id, group, combos, child, path)?;
        } else {
            let model = target
                .model
                .strip_prefix("models/")
                .unwrap_or(&target.model);
            anyhow::ensure!(
                group.providers.get(&target.provider).is_some_and(|provider| match provider.format {
                    Openai | Anthropic => true,
                    Gemini | GeminiCli => !crate::llm::catalog::is_gemini_decision_model(model)
                        && !crate::llm::interactions::is_antigravity_model(model)
                        && !model.starts_with("gemini-embedding")
                        && !model.starts_with("text-embedding"),
                    _ => false,
                }) && !model.trim().is_empty(),
                "Gateway '{group_id}' combo '{id}' requires ordinary chat targets for nested routing"
            );
        }
    }
    path.pop();
    Ok(())
}
