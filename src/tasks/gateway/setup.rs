use crate::tasks::*;

impl TaskGateway {
    pub fn new(
        config: TaskGatewayConfig,
        llm_config: LlmConfig,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: std::sync::Arc<Storage>,
        metrics: std::sync::Arc<GatewayMetrics>,
    ) -> Self {
        Self::new_internal(
            "tasks".to_string(),
            config,
            llm_config,
            None,
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            api_key_selectors,
            storage,
            metrics,
        )
    }

    pub fn new_for_gateway(
        gateway_id: String,
        group: &GatewayGroupConfig,
        config: TaskGatewayConfig,
        llm: std::sync::Arc<LlmRouter>,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: std::sync::Arc<Storage>,
        metrics: std::sync::Arc<GatewayMetrics>,
    ) -> Self {
        let mut unit_costs = HashMap::new();
        let mut combo_aliases = HashMap::new();
        for combo in &group.combos {
            for alias in &combo.aliases {
                combo_aliases.insert(alias.clone(), combo.id.clone());
            }
            for (idx, t) in combo.targets.iter().enumerate() {
                if let Some(cost) = t.unit_cost {
                    unit_costs.insert((combo.id.clone(), idx), cost);
                } else if group.kind == GatewayKind::Tts {
                    let per_million = if t.input_cost_per_million > 0.0 {
                        Some(t.input_cost_per_million)
                    } else {
                        let base_url = group
                            .providers
                            .get(&t.provider)
                            .map(|p| p.base_url.as_str())
                            .unwrap_or("");
                        crate::llm::catalog::lookup_model_pricing(&t.provider, base_url, &t.model)
                            .map(|(in_c, _)| in_c)
                            .filter(|c| *c > 0.0)
                    };
                    if let Some(cpm) = per_million {
                        unit_costs.insert((combo.id.clone(), idx), cpm / 1_000_000.0);
                    }
                }
            }
        }
        let mut decision_providers = HashMap::new();
        for (pname, prov) in &group.providers {
            if prov.format == GatewayProviderFormat::Decision {
                decision_providers.insert(
                    pname.clone(),
                    (
                        prov.decision_gateway.clone(),
                        prov.decision_rerank.clone().unwrap_or_default(),
                        prov.timeout_seconds,
                    ),
                );
            }
        }
        let llm_config = llm.config().clone();
        let live_logs = llm.live_logs().clone();
        let capture = llm.capture().clone();
        let oauth = llm.oauth().cloned();
        let mut gw = Self::new_internal(
            gateway_id,
            config,
            llm_config,
            Some(llm),
            unit_costs,
            combo_aliases,
            decision_providers,
            api_key_selectors,
            storage,
            metrics,
        );
        gw.live_logs = live_logs;
        gw.capture = capture;
        gw.oauth = oauth;
        gw
    }

    pub fn with_live_logs(mut self, hub: std::sync::Arc<LiveLogHub>) -> Self {
        self.live_logs = hub;
        self
    }

    pub fn with_capture(mut self, capture: std::sync::Arc<crate::capture::CaptureService>) -> Self {
        self.capture = capture;
        self
    }

    pub fn with_oauth(mut self, oauth: std::sync::Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::tasks) fn new_internal(
        gateway_id: String,
        config: TaskGatewayConfig,
        llm_config: LlmConfig,
        llm: Option<std::sync::Arc<LlmRouter>>,
        unit_costs: HashMap<(String, usize), f64>,
        combo_aliases: HashMap<String, String>,
        decision_providers: HashMap<String, (Option<String>, DecisionRerankConfig, Option<u64>)>,
        api_key_selectors: HashMap<String, SharedApiKeySelector>,
        storage: std::sync::Arc<Storage>,
        metrics: std::sync::Arc<GatewayMetrics>,
    ) -> Self {
        let mut rr_counters = HashMap::new();
        for p in &config.pipelines {
            rr_counters.insert(p.id.clone(), AtomicUsize::new(0));
        }
        let client = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            gateway_id,
            config,
            llm_config,
            llm,
            live_logs: std::sync::Arc::new(LiveLogHub::new()),
            capture: crate::capture::CaptureService::new(
                crate::config::CaptureConfig::default(),
                storage.clone(),
                metrics.clone(),
            ),
            oauth: None,
            unit_costs,
            combo_aliases,
            decision_providers,
            api_key_selectors,
            storage,
            metrics,
            client,
            rr_counters,
            standalone_key_rr: RwLock::new(HashMap::new()),
            target_states: RwLock::new(HashMap::new()),
        }
    }

    pub fn gateway_id(&self) -> &str {
        &self.gateway_id
    }

    pub fn config(&self) -> &TaskGatewayConfig {
        &self.config
    }

    pub(crate) fn effective_llm<'a>(&'a self, fallback: &'a LlmRouter) -> &'a LlmRouter {
        self.llm.as_deref().unwrap_or(fallback)
    }

    pub(crate) fn no_pipeline_message(&self, fallback: &str) -> String {
        if !self.config.pipelines.iter().any(|p| p.enabled) {
            format!("Gateway '{}' has no combos configured", self.gateway_id)
        } else {
            fallback.to_string()
        }
    }

    pub(crate) fn find_pipeline(&self, task_id: &str) -> Option<&TaskPipelineConfig> {
        let canonical = self
            .combo_aliases
            .get(task_id)
            .map(String::as_str)
            .unwrap_or(task_id);
        self.config
            .pipelines
            .iter()
            .find(|p| p.enabled && p.id == canonical)
    }

    pub(crate) fn find_pipeline_for_shorthand(
        &self,
        task_type: TaskType,
        hint: Option<&str>,
    ) -> Option<&str> {
        if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
            let canonical = self.combo_aliases.get(h).map(String::as_str).unwrap_or(h);
            if let Some(found) = self
                .config
                .pipelines
                .iter()
                .find(|p| p.enabled && p.id == canonical)
            {
                return Some(found.id.as_str());
            }
        }
        self.config
            .pipelines
            .iter()
            .find(|p| p.enabled && p.task_type == task_type)
            .map(|p| p.id.as_str())
    }

    pub(crate) fn unit_cost(&self, pipeline_id: &str, target_idx: usize) -> Option<f64> {
        self.unit_costs
            .get(&(pipeline_id.to_string(), target_idx))
            .copied()
    }

    pub fn health_snapshot(&self) -> Vec<TaskTargetHealthSnapshot> {
        let now = Instant::now();
        let states = self.target_states.read().ok();
        let mut out = Vec::new();
        for p in &self.config.pipelines {
            for (idx, t) in p.targets.iter().enumerate() {
                let st = states.as_ref().and_then(|s| s.get(&(p.id.clone(), idx)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);
                out.push(TaskTargetHealthSnapshot {
                    task_id: p.id.clone(),
                    task_type: p.task_type,
                    target_index: idx,
                    adapter: t.adapter,
                    provider_label: t
                        .provider
                        .clone()
                        .or_else(|| t.url.clone())
                        .unwrap_or_default(),
                    model: t.model.clone(),
                    priority: t.priority,
                    healthy: remaining == 0,
                    cooldown_remaining_secs: remaining,
                    consecutive_failures: st.map(|s| s.consecutive_failures).unwrap_or(0),
                    total_requests: st.map(|s| s.total_requests).unwrap_or(0),
                    total_failures: st.map(|s| s.total_failures).unwrap_or(0),
                    last_status: st.and_then(|s| s.last_status),
                    last_error: st.and_then(|s| s.last_error.clone()),
                });
            }
        }
        out
    }

    pub fn reset_cooldown(&self, task_id: Option<&str>) {
        if let Ok(mut guard) = self.target_states.write() {
            for ((tid, _), st) in guard.iter_mut() {
                if task_id.map(|x| x == tid).unwrap_or(true) {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    pub(crate) fn record_target_success(&self, task_id: &str, idx: usize, status: u16) {
        if let Ok(mut guard) = self.target_states.write() {
            let entry = guard.entry((task_id.to_string(), idx)).or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_status = Some(status);
            entry.last_error = None;
            entry.total_requests += 1;
        }
    }

    pub(crate) fn record_target_failure(
        &self,
        task_id: &str,
        idx: usize,
        status: Option<u16>,
        err: String,
        cooldown_secs: u64,
    ) {
        if let Ok(mut guard) = self.target_states.write() {
            let entry = guard.entry((task_id.to_string(), idx)).or_default();
            entry.consecutive_failures += 1;
            entry.total_requests += 1;
            entry.total_failures += 1;
            entry.last_status = status;
            entry.last_error = Some(err);
            if cooldown_secs > 0 {
                entry.cooldown_until = Some(Instant::now() + Duration::from_secs(cooldown_secs));
            }
        }
    }

    pub(crate) fn order_targets<'a>(
        &self,
        pipeline: &'a TaskPipelineConfig,
    ) -> Vec<(usize, &'a TaskTargetConfig)> {
        let now = Instant::now();
        let states = self.target_states.read().ok();

        let mut healthy: Vec<(usize, &'a TaskTargetConfig)> = Vec::new();
        let mut cooled: Vec<(usize, &'a TaskTargetConfig, Instant)> = Vec::new();

        for (idx, t) in pipeline.targets.iter().enumerate() {
            if !t.enabled {
                continue;
            }
            if let Some(ref prov) = t.provider {
                if !self
                    .llm_config
                    .providers
                    .get(prov)
                    .map(|p| p.enabled)
                    .unwrap_or(false)
                {
                    continue;
                }
            }
            let until = states
                .as_ref()
                .and_then(|s| s.get(&(pipeline.id.clone(), idx)))
                .and_then(|st| st.cooldown_until)
                .filter(|u| *u > now);
            if let Some(u) = until {
                cooled.push((idx, t, u));
            } else {
                healthy.push((idx, t));
            }
        }

        match pipeline.strategy {
            LlmRoutingStrategy::Priority | LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split => {
                healthy.sort_by_key(|(_, t)| t.priority)
            }
            LlmRoutingStrategy::RoundRobin => {
                if !healthy.is_empty() {
                    let offset = self
                        .rr_counters
                        .get(&pipeline.id)
                        .map(|c| c.fetch_add(1, Ordering::Relaxed) % healthy.len())
                        .unwrap_or(0);
                    healthy.rotate_left(offset);
                }
            }
            LlmRoutingStrategy::Weighted => {
                healthy = weighted_order_targets(healthy);
            }
            LlmRoutingStrategy::Random => {
                let mut rng = rand::thread_rng();
                for i in (1..healthy.len()).rev() {
                    let j = rng.gen_range(0..=i);
                    healthy.swap(i, j);
                }
            }
        }

        cooled.sort_by_key(|(_, _, u)| *u);
        healthy.extend(cooled.into_iter().map(|(i, t, _)| (i, t)));
        healthy
    }

    pub(crate) fn resolve_target_base_and_keys(
        &self,
        task_id: &str,
        target_idx: usize,
        target: &TaskTargetConfig,
        llm: &LlmRouter,
    ) -> anyhow::Result<ResolvedTargetConn> {
        if let Some(ref prov_name) = target.provider {
            let active_llm = self.effective_llm(llm);
            let prov = active_llm
                .config()
                .providers
                .get(prov_name)
                .or_else(|| self.llm_config.providers.get(prov_name))
                .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", prov_name))?;
            let keys = if !target.api_keys.is_empty()
                || target.api_key.is_some()
                || target.api_key_pool.is_some()
            {
                self.candidate_keys_for_standalone(
                    &format!("task:{}:{}", task_id, target_idx),
                    target.api_key.as_deref(),
                    &target.api_keys,
                    target.key_strategy.clone(),
                    target.api_key_pool.as_deref(),
                )
            } else {
                active_llm.key_balancer().candidate_keys(
                    prov_name,
                    prov,
                    active_llm.api_key_selectors(),
                )
            };
            let base = target.url.clone().unwrap_or_else(|| prov.base_url.clone());
            let mut hdrs = prov.headers.clone();
            hdrs.extend(target.headers.clone());
            return Ok((
                base,
                hdrs,
                keys,
                target.timeout_seconds.or(prov.timeout_seconds),
            ));
        }

        let base = target
            .url
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Task target missing url"))?;
        let keys = self.candidate_keys_for_standalone(
            &format!("task:{}:{}", task_id, target_idx),
            target.api_key.as_deref(),
            &target.api_keys,
            target.key_strategy.clone(),
            target.api_key_pool.as_deref(),
        );
        Ok((base, target.headers.clone(), keys, target.timeout_seconds))
    }
}
