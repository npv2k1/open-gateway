//! Model target selection, fallback chain ordering, and circuit-breaker cooldowns

use crate::config::{LlmConfig, LlmModelConfig, LlmModelTarget, LlmRoutingStrategy};
use rand::Rng;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// Resolved target deployment selected for an attempt
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub combo: Option<String>,
    pub provider: String,
    pub model: String,
    pub priority: u32,
    pub weight: u32,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub supports_vision: bool,
    pub supports_audio: bool,
    pub supports_tools: bool,
    pub native_tools: Option<Vec<String>>,
}

/// Ordered candidate targets and fallback settings for a single request
#[derive(Debug, Clone)]
pub struct ResolvedRoute {
    pub virtual_model_id: String,
    pub strategy: LlmRoutingStrategy,
    pub auto: Option<crate::config::gateways::ComboAutoConfig>,
    pub split: Option<crate::config::gateways::ComboSplitConfig>,
    pub targets: Vec<ResolvedTarget>,
    pub vision_fallback_model: Option<String>,
    pub audio_fallback_model: Option<String>,
    pub vision_bridge_prompt: Option<String>,
    pub audio_bridge_prompt: Option<String>,
    pub cooldown_seconds: u64,
    pub max_retries: u32,
    pub nested_timeout_seconds: Option<u64>,
    pub nested_max_sends: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct TargetRuntimeState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_error: Option<String>,
    last_status: Option<u16>,
    total_requests: u64,
    total_failures: u64,
}

/// Serializable target health snapshot for the dashboard API
#[derive(Debug, Clone, Serialize)]
pub struct TargetHealthSnapshot {
    pub model_id: String,
    pub provider: String,
    pub target_model: String,
    pub priority: u32,
    pub healthy: bool,
    pub cooldown_remaining_secs: u64,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
}

type CooldownKey = (Option<String>, String, String);

/// Selector managing virtual model resolution, strategies, and per-target cooldowns
pub struct LlmSelector {
    pub(crate) hosts: crate::hosts::Hosts,
    config: LlmConfig,
    rr_counters: HashMap<String, AtomicUsize>,
    states: RwLock<HashMap<CooldownKey, TargetRuntimeState>>,
    nested_combos: HashSet<String>,
}

impl LlmSelector {
    /// Create a new selector from `LlmConfig`
    pub fn new(config: LlmConfig) -> Self {
        let mut rr_counters = HashMap::new();
        let mut nested_combos = HashSet::new();
        for m in &config.models {
            for child in m.targets.iter().filter_map(|target| target.combo.as_ref()) {
                nested_combos.insert(m.id.clone());
                nested_combos.insert(child.clone());
            }
            rr_counters.insert(m.id.clone(), AtomicUsize::new(0));
        }
        Self {
            hosts: Default::default(),
            config,
            rr_counters,
            nested_combos,
            states: RwLock::new(HashMap::new()),
        }
    }

    fn tunnel_available(&self, provider: &str) -> bool {
        self.config
            .providers
            .get(provider)
            .and_then(|p| p.host.as_deref())
            .is_none_or(|name| {
                self.hosts
                    .ready(name)
                    .is_some_and(|t| t.monitor.ollama_up())
            })
    }

    /// Resolve a requested model string (ID, alias, or `provider/model`) into ordered candidate targets
    pub fn resolve_targets(&self, requested_model: &str) -> anyhow::Result<ResolvedRoute> {
        let req = requested_model.trim();
        if req.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }

        if let Some(model_cfg) = self.find_model_config(req) {
            return self.resolve_configured_model(model_cfg);
        }

        // Direct `provider/model` passthrough syntax (LiteLLM / 9Router style)
        if let Some((provider_name, upstream_model)) = req.split_once('/') {
            if let Some(provider) = self.config.providers.get(provider_name) {
                anyhow::ensure!(
                    self.tunnel_available(provider_name),
                    "Compute host unavailable"
                );
                if !provider.enabled {
                    anyhow::bail!("Provider '{}' is disabled", provider_name);
                }
                if upstream_model.trim().is_empty() {
                    anyhow::bail!("Upstream model missing in '{}'", req);
                }
                return Ok(ResolvedRoute {
                    virtual_model_id: req.to_string(),
                    strategy: LlmRoutingStrategy::Priority,
                    auto: None,
                    split: None,
                    targets: vec![ResolvedTarget {
                        combo: None,
                        provider: provider_name.to_string(),
                        model: upstream_model.to_string(),
                        priority: 1,
                        weight: 1,
                        input_cost_per_million: 0.0,
                        output_cost_per_million: 0.0,
                        supports_vision: true,
                        supports_audio: provider.format == crate::config::ProviderFormat::Gemini,
                        supports_tools: true,
                        native_tools: None,
                    }],
                    vision_fallback_model: None,
                    audio_fallback_model: None,
                    vision_bridge_prompt: None,
                    audio_bridge_prompt: None,
                    cooldown_seconds: self.config.default_cooldown_seconds,
                    max_retries: 0,
                    nested_timeout_seconds: None,
                    nested_max_sends: None,
                });
            }
        }

        anyhow::bail!("Unknown model '{}'", requested_model)
    }

    pub(super) fn resolve_combo(&self, id: &str) -> anyhow::Result<ResolvedRoute> {
        let model = self
            .config
            .models
            .iter()
            .find(|model| {
                model.enabled
                    && model.id == id
                    && !matches!(
                        model.strategy,
                        LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split
                    )
                    && !(self.config.auto_routing.is_some() && id == "auto")
            })
            .ok_or_else(|| anyhow::anyhow!("No enabled chat combo '{id}'"))?;
        let mut route = self.resolve_configured_model(model)?;
        route.targets.retain(|target| {
            self.config
                .is_auto_chat_target(&target.provider, &target.model)
        });
        anyhow::ensure!(
            !route.targets.is_empty(),
            "No enabled chat targets in combo '{id}'"
        );
        Ok(route)
    }

    pub(super) fn resolve_child_combo(&self, id: &str) -> anyhow::Result<ResolvedRoute> {
        let model = self
            .config
            .models
            .iter()
            .find(|model| model.id == id && model.enabled)
            .ok_or_else(|| anyhow::anyhow!("No enabled chat combo '{id}'"))?;
        self.resolve_configured_model(model)
    }

    fn resolve_configured_model(
        &self,
        model_cfg: &LlmModelConfig,
    ) -> anyhow::Result<ResolvedRoute> {
        let candidates: Vec<LlmModelTarget> = model_cfg
            .targets
            .iter()
            .filter(|t| t.combo.is_some() || self.tunnel_available(&t.provider))
            .filter(|t| super::route_preview::config_exclusion(&self.config, t).is_none())
            .cloned()
            .collect();

        let allow_empty_auto = (model_cfg.strategy == LlmRoutingStrategy::Auto
            && model_cfg.auto.as_ref().is_some_and(|auto| {
                auto.fast_combo.is_some() || auto.strong_combo.is_some() || !auto.rules.is_empty()
            }))
            || (model_cfg.id == "auto"
                && self
                    .config
                    .auto_routing
                    .as_ref()
                    .is_some_and(|auto| auto.fast_combo.is_some() || auto.strong_combo.is_some()));

        if candidates.is_empty()
            && !allow_empty_auto
            && model_cfg.strategy != LlmRoutingStrategy::Split
        {
            let mut disabled_providers: Vec<String> = model_cfg
                .targets
                .iter()
                .filter(|t| t.enabled)
                .filter_map(|t| {
                    let p = self.config.providers.get(&t.provider)?;
                    (!p.enabled).then(|| t.provider.clone())
                })
                .collect();
            disabled_providers.sort();
            disabled_providers.dedup();

            if !disabled_providers.is_empty() {
                anyhow::bail!(
                    "Model '{}' has no active targets: provider(s) [{}] are disabled — enable the provider first",
                    model_cfg.id,
                    disabled_providers.join(", ")
                );
            }
            anyhow::bail!("Model '{}' has no enabled targets", model_cfg.id);
        }

        let ordered = self.order_candidates(model_cfg, candidates);
        let targets = ordered
            .into_iter()
            .map(|t| ResolvedTarget {
                combo: t.combo,
                provider: t.provider,
                model: t.model,
                priority: t.priority,
                weight: t.weight,
                input_cost_per_million: t.input_cost_per_million,
                output_cost_per_million: t.output_cost_per_million,
                supports_vision: t.supports_vision,
                supports_audio: t.supports_audio,
                supports_tools: t.supports_tools,
                native_tools: t.native_tools,
            })
            .collect();

        Ok(ResolvedRoute {
            virtual_model_id: model_cfg.id.clone(),
            strategy: model_cfg.strategy,
            auto: model_cfg.auto.clone(),
            split: model_cfg.split.clone(),
            targets,
            vision_fallback_model: model_cfg.vision_fallback_model.clone(),
            audio_fallback_model: model_cfg.audio_fallback_model.clone(),
            vision_bridge_prompt: model_cfg.vision_bridge_prompt.clone(),
            audio_bridge_prompt: model_cfg.audio_bridge_prompt.clone(),
            cooldown_seconds: model_cfg
                .cooldown_seconds
                .unwrap_or(self.config.default_cooldown_seconds),
            nested_timeout_seconds: model_cfg.nested_timeout_seconds,
            nested_max_sends: model_cfg.nested_max_sends,
            max_retries: model_cfg
                .max_retries
                .unwrap_or(self.config.default_max_retries),
        })
    }

    fn find_model_config(&self, requested: &str) -> Option<&LlmModelConfig> {
        self.config.models.iter().find(|m| {
            m.enabled && (m.id == requested || m.aliases.iter().any(|alias| alias == requested))
        })
    }

    pub(super) fn is_auto_model(&self, requested: &str) -> bool {
        self.find_model_config(requested.trim())
            .is_some_and(|model| {
                model.strategy == LlmRoutingStrategy::Auto
                    || (self.config.auto_routing.is_some() && model.id == "auto")
            })
    }

    pub(super) fn is_cooling_down(&self, target: &ResolvedTarget) -> bool {
        self.is_target_cooling_down(&target.provider, &target.model)
    }

    /// Read-only cooldown check for `(provider, model)`
    pub fn is_target_cooling_down(&self, provider: &str, model: &str) -> bool {
        self.is_combo_target_cooling_down(None, provider, model)
    }

    pub(crate) fn is_combo_target_cooling_down(
        &self,
        combo: Option<&str>,
        provider: &str,
        model: &str,
    ) -> bool {
        self.states
            .read()
            .ok()
            .and_then(|states| {
                states
                    .get(&self.cooldown_key(combo, provider, model))
                    .and_then(|state| state.cooldown_until)
            })
            .is_some_and(|until| until > Instant::now())
    }

    fn cooldown_key(&self, combo: Option<&str>, provider: &str, model: &str) -> CooldownKey {
        (
            combo
                .filter(|name| self.nested_combos.contains(*name))
                .map(str::to_owned),
            provider.to_owned(),
            model.to_owned(),
        )
    }

    fn order_candidates(
        &self,
        model_cfg: &LlmModelConfig,
        mut candidates: Vec<LlmModelTarget>,
    ) -> Vec<LlmModelTarget> {
        let now = Instant::now();
        let states = self.states.read().ok();

        let cooldown_at = |provider: &str, model: &str| -> Option<Instant> {
            states
                .as_ref()
                .and_then(|s| s.get(&self.cooldown_key(Some(&model_cfg.id), provider, model)))
                .and_then(|st| st.cooldown_until)
                .filter(|until| *until > now)
        };

        let mut healthy: Vec<LlmModelTarget> = Vec::new();
        let mut cooled: Vec<(LlmModelTarget, Instant)> = Vec::new();

        for c in candidates.drain(..) {
            if let Some(until) = c
                .combo
                .is_none()
                .then(|| cooldown_at(&c.provider, &c.model))
                .flatten()
            {
                crate::request_trace::event(
                    "cooldown_deferred",
                    crate::request_trace::Target {
                        combo: Some(&model_cfg.id),
                        provider: Some(&c.provider),
                        model: Some(&c.model),
                        ..Default::default()
                    },
                );
                cooled.push((c, until));
            } else {
                healthy.push(c);
            }
        }

        match model_cfg.strategy {
            LlmRoutingStrategy::Priority | LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split => {
                healthy.sort_by_key(|t| t.priority);
            }
            LlmRoutingStrategy::RoundRobin => {
                if !healthy.is_empty() {
                    let idx = self
                        .rr_counters
                        .get(&model_cfg.id)
                        .map(|c| c.fetch_add(1, Ordering::Relaxed) % healthy.len())
                        .unwrap_or(0);
                    healthy.rotate_left(idx);
                }
            }
            LlmRoutingStrategy::Weighted => {
                healthy = weighted_order(healthy);
            }
            LlmRoutingStrategy::Random => {
                let mut rng = rand::thread_rng();
                for i in (1..healthy.len()).rev() {
                    let j = rng.gen_range(0..=i);
                    healthy.swap(i, j);
                }
            }
        }

        // Graceful fallback: if all targets are in cooldown, try earliest-expiring cooled targets last
        cooled.sort_by_key(|(_, until)| *until);
        healthy.extend(cooled.into_iter().map(|(t, _)| t));
        healthy
    }

    /// Record a successful upstream call for `(provider, model)`
    pub fn record_success(&self, provider: &str, model: &str) {
        self.record_combo_success(None, provider, model);
    }

    pub(super) fn record_combo_success(&self, combo: Option<&str>, provider: &str, model: &str) {
        if let Ok(mut states) = self.states.write() {
            let entry = states
                .entry(self.cooldown_key(combo, provider, model))
                .or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_error = None;
            entry.last_status = Some(200);
            entry.total_requests += 1;
        }
    }

    /// Record a failed upstream call and put `(provider, model)` into cooldown
    pub fn record_failure(
        &self,
        provider: &str,
        model: &str,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        self.record_combo_failure(None, provider, model, status, error, cooldown_secs);
    }

    pub(super) fn record_combo_failure(
        &self,
        combo: Option<&str>,
        provider: &str,
        model: &str,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        if let Ok(mut states) = self.states.write() {
            let entry = states
                .entry(self.cooldown_key(combo, provider, model))
                .or_default();
            entry.consecutive_failures += 1;
            entry.total_requests += 1;
            entry.total_failures += 1;
            entry.last_status = status;
            entry.last_error = Some(error);
            if cooldown_secs > 0 {
                entry.cooldown_until = Some(Instant::now() + Duration::from_secs(cooldown_secs));
            }
        }
    }

    /// Clear cooldown state for a specific `(provider, model)` or all targets
    pub fn reset_cooldown(&self, provider: Option<&str>, model: Option<&str>) {
        if let Ok(mut states) = self.states.write() {
            for ((_, p, m), st) in states.iter_mut() {
                let match_p = provider.map(|x| x == p).unwrap_or(true);
                let match_m = model.map(|x| x == m).unwrap_or(true);
                if match_p && match_m {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    /// Count how many configured targets are currently in cooldown
    pub fn active_cooldown_count(&self) -> usize {
        let now = Instant::now();
        self.states
            .read()
            .map(|states| {
                states
                    .values()
                    .filter(|st| st.cooldown_until.map(|u| u > now).unwrap_or(false))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Return health snapshot for all configured model targets
    pub fn health_snapshot(&self) -> Vec<TargetHealthSnapshot> {
        let now = Instant::now();
        let states = self.states.read().ok();
        let mut out = Vec::new();

        for m in &self.config.models {
            for t in m.targets.iter().filter(|target| target.combo.is_none()) {
                let st = states
                    .as_ref()
                    .and_then(|s| s.get(&self.cooldown_key(Some(&m.id), &t.provider, &t.model)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);

                out.push(TargetHealthSnapshot {
                    model_id: m.id.clone(),
                    provider: t.provider.clone(),
                    target_model: t.model.clone(),
                    priority: t.priority,
                    healthy: remaining == 0 && self.tunnel_available(&t.provider),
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
}

fn weighted_order(mut candidates: Vec<LlmModelTarget>) -> Vec<LlmModelTarget> {
    let mut rng = rand::thread_rng();
    let mut ordered = Vec::with_capacity(candidates.len());
    while !candidates.is_empty() {
        let total_w: u32 = candidates.iter().map(|c| c.weight.max(1)).sum();
        let pick = rng.gen_range(0..total_w);
        let mut acc = 0u32;
        let mut chosen_idx = 0;
        for (i, c) in candidates.iter().enumerate() {
            acc += c.weight.max(1);
            if pick < acc {
                chosen_idx = i;
                break;
            }
        }
        ordered.push(candidates.remove(chosen_idx));
    }
    ordered
}

/// Whether an upstream HTTP status should trigger fallback to the next target
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LlmProviderConfig, ProviderFormat};

    fn test_llm_config(strategy: LlmRoutingStrategy) -> LlmConfig {
        let mut providers = HashMap::new();
        providers.insert(
            "p1".to_string(),
            LlmProviderConfig {
                host: None,
                code_assist: false,
                native_tools: Vec::new(),
                format: ProviderFormat::Openai,
                base_url: "https://p1.example.com/v1".to_string(),
                account_id: None,
                api_key: Some("k1".to_string()),
                api_key_limits: Default::default(),
                api_keys: vec![],
                key_strategy: Default::default(),
                api_key_pool: None,
                oauth_pool: None,
                auth_header: None,
                auth_prefix: None,
                headers: HashMap::new(),
                api_revision: None,
                poll_interval_ms: None,
                max_poll_timeout_seconds: None,
                timeout_seconds: None,
                description: None,
                enabled: true,
            },
        );
        providers.insert(
            "p2".to_string(),
            LlmProviderConfig {
                host: None,
                code_assist: false,
                native_tools: Vec::new(),
                format: ProviderFormat::Anthropic,
                base_url: "https://p2.example.com".to_string(),
                account_id: None,
                api_key: Some("k2".to_string()),
                api_key_limits: Default::default(),
                api_keys: vec![],
                key_strategy: Default::default(),
                api_key_pool: None,
                oauth_pool: None,
                auth_header: None,
                auth_prefix: None,
                headers: HashMap::new(),
                api_revision: None,
                poll_interval_ms: None,
                max_poll_timeout_seconds: None,
                timeout_seconds: None,
                description: None,
                enabled: true,
            },
        );

        LlmConfig {
            enabled: true,
            providers,
            models: vec![LlmModelConfig {
                id: "combo".to_string(),
                aliases: vec!["gpt-alias".to_string()],
                strategy,
                targets: vec![
                    LlmModelTarget {
                        combo: None,
                        provider: "p2".to_string(),
                        model: "claude-sonnet".to_string(),
                        priority: 2,
                        weight: 1,
                        input_cost_per_million: 3.0,
                        output_cost_per_million: 15.0,
                        supports_vision: true,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    },
                    LlmModelTarget {
                        combo: None,
                        provider: "p1".to_string(),
                        model: "gpt-4o".to_string(),
                        priority: 1,
                        weight: 2,
                        input_cost_per_million: 2.5,
                        output_cost_per_million: 10.0,
                        supports_vision: true,
                        supports_audio: false,
                        supports_tools: true,
                        native_tools: None,
                        enabled: true,
                    },
                ],
                vision_fallback_model: None,
                audio_fallback_model: None,
                vision_bridge_prompt: None,
                audio_bridge_prompt: None,
                cooldown_seconds: Some(30),
                max_retries: Some(2),
                nested_timeout_seconds: None,
                nested_max_sends: None,
                auto: None,
                split: None,
                description: None,
                enabled: true,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn test_priority_and_cooldown_fallback() {
        let selector = LlmSelector::new(test_llm_config(LlmRoutingStrategy::Priority));
        let route = selector.resolve_targets("gpt-alias").unwrap();
        assert_eq!(route.virtual_model_id, "combo");
        assert_eq!(route.targets[0].provider, "p1");
        assert_eq!(route.targets[1].provider, "p2");

        // Cool down p1/gpt-4o -> p2 should move to first place
        selector.record_failure("p1", "gpt-4o", Some(429), "rate limit".into(), 30);
        let route2 = selector.resolve_targets("combo").unwrap();
        assert_eq!(route2.targets[0].provider, "p2");
        assert_eq!(route2.targets[1].provider, "p1");
        assert_eq!(selector.active_cooldown_count(), 1);

        // Reset cooldown -> p1 back first
        selector.reset_cooldown(Some("p1"), None);
        let route3 = selector.resolve_targets("combo").unwrap();
        assert_eq!(route3.targets[0].provider, "p1");
        assert_eq!(selector.active_cooldown_count(), 0);
    }

    #[test]
    fn test_round_robin_and_provider_slash_model() {
        let selector = LlmSelector::new(test_llm_config(LlmRoutingStrategy::RoundRobin));
        let r1 = selector.resolve_targets("combo").unwrap();
        let r2 = selector.resolve_targets("combo").unwrap();
        assert_ne!(r1.targets[0].provider, r2.targets[0].provider);

        let direct = selector.resolve_targets("p1/gpt-4o-mini").unwrap();
        assert_eq!(direct.targets.len(), 1);
        assert_eq!(direct.targets[0].provider, "p1");
        assert_eq!(direct.targets[0].model, "gpt-4o-mini");
    }

    #[test]
    fn test_disabled_provider_diagnostic_message() {
        let mut cfg = test_llm_config(LlmRoutingStrategy::Priority);
        cfg.providers.get_mut("p1").unwrap().enabled = false;
        cfg.providers.get_mut("p2").unwrap().enabled = false;
        let selector = LlmSelector::new(cfg);

        let err = selector.resolve_targets("combo").unwrap_err().to_string();
        assert!(err.contains("p1") && err.contains("p2"), "err={}", err);
        assert!(err.contains("disabled"));
    }
    #[test]
    fn nested_combo_keeps_its_own_round_robin_and_provider_cooldown() {
        let mut config = test_llm_config(LlmRoutingStrategy::RoundRobin);
        let mut root = config.models[0].clone();
        root.id = "root".into();
        root.strategy = LlmRoutingStrategy::Priority;
        root.targets = vec![
            serde_json::from_value(serde_json::json!({"combo":"combo","provider":"","model":""}))
                .unwrap(),
            root.targets[0].clone(),
        ];
        config.models.push(root);
        let selector = LlmSelector::new(config);

        for expected in ["p2", "p1"] {
            assert_eq!(
                selector.resolve_targets("root").unwrap().targets[0]
                    .combo
                    .as_deref(),
                Some("combo")
            );
            assert_eq!(
                selector.resolve_child_combo("combo").unwrap().targets[0].provider,
                expected
            );
        }
        selector.record_combo_failure(
            Some("combo"),
            "p2",
            "claude-sonnet",
            Some(429),
            "rate limit".into(),
            30,
        );
        assert_eq!(
            selector.resolve_child_combo("combo").unwrap().targets[0].provider,
            "p1"
        );
        let health = selector.health_snapshot();
        assert!(health
            .iter()
            .any(|h| h.model_id == "combo" && h.provider == "p2" && !h.healthy));
        assert!(health
            .iter()
            .any(|h| h.model_id == "root" && h.provider == "p2" && h.healthy));
    }
}
