//! Per-provider multi-key load balancing and per-key cooldown/failover

use crate::api_key::SharedApiKeySelector;
use crate::config::{ApiKeyStrategy, LlmConfig, LlmProviderConfig, ProviderApiKeyConfig};
use crate::llm::resolve_env_value;
use rand::Rng;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// Resolved credential selected for an upstream attempt
#[derive(Debug, Clone)]
pub struct ResolvedProviderKey {
    /// Index in `provider.api_keys` when inline multi-key mode is used
    pub key_index: Option<usize>,
    /// Human-readable label for telemetry / headers
    pub label: String,
    /// Actual secret to inject (resolved from literal or `$ENV_VAR`)
    pub secret: Option<String>,
    /// Optional header name override from `api_key_pool`
    pub header_name: Option<String>,
    /// Optional query parameter override from `api_key_pool`
    pub query_param_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct KeyRuntimeState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_status: Option<u16>,
    last_error: Option<String>,
    total_requests: u64,
    total_failures: u64,
}

/// Safe, masked per-key health snapshot exposed to the dashboard API
#[derive(Debug, Clone, Serialize)]
pub struct ProviderKeyHealthSnapshot {
    pub provider: String,
    pub key_index: usize,
    pub label: String,
    pub key_hint: String,
    pub weight: u32,
    pub enabled: bool,
    pub healthy: bool,
    pub cooldown_remaining_secs: u64,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
}

/// Manages per-provider API key rotation and per-key cooldowns
pub struct ProviderKeyBalancer {
    rr_counters: HashMap<String, AtomicUsize>,
    states: RwLock<HashMap<(String, usize), KeyRuntimeState>>,
}

impl ProviderKeyBalancer {
    pub fn new(config: &LlmConfig) -> Self {
        let mut rr_counters = HashMap::new();
        for name in config.providers.keys() {
            rr_counters.insert(name.clone(), AtomicUsize::new(0));
        }
        Self {
            rr_counters,
            states: RwLock::new(HashMap::new()),
        }
    }

    /// Return ordered candidate keys to try for `provider_name` on a single request
    pub fn candidate_keys(
        &self,
        provider_name: &str,
        provider: &LlmProviderConfig,
        pools: &HashMap<String, SharedApiKeySelector>,
    ) -> Vec<ResolvedProviderKey> {
        // Priority 1: inline `api_keys` on the provider
        if !provider.api_keys.is_empty() {
            let now = Instant::now();
            let states = self.states.read().ok();
            let mut healthy: Vec<(usize, &ProviderApiKeyConfig, String)> = Vec::new();
            let mut cooled: Vec<(usize, &ProviderApiKeyConfig, String, Instant)> = Vec::new();

            for (idx, k) in provider.api_keys.iter().enumerate() {
                if !k.enabled {
                    continue;
                }
                let Some(secret) = resolve_env_value(&k.key) else {
                    continue;
                };
                let until = states
                    .as_ref()
                    .and_then(|s| s.get(&(provider_name.to_string(), idx)))
                    .and_then(|st| st.cooldown_until)
                    .filter(|u| *u > now);

                if let Some(u) = until {
                    cooled.push((idx, k, secret, u));
                } else {
                    healthy.push((idx, k, secret));
                }
            }

            if healthy.is_empty() && cooled.is_empty() {
                // All keys were disabled or unresolved $ENV_VARs; fall through to fallback/keyless
                return vec![ResolvedProviderKey {
                    key_index: None,
                    label: "unresolved".to_string(),
                    secret: None,
                    header_name: None,
                    query_param_name: None,
                }];
            }

            match provider.key_strategy {
                ApiKeyStrategy::RoundRobin => {
                    if !healthy.is_empty() {
                        let offset = self
                            .rr_counters
                            .get(provider_name)
                            .map(|c| c.fetch_add(1, Ordering::Relaxed) % healthy.len())
                            .unwrap_or(0);
                        healthy.rotate_left(offset);
                    }
                }
                ApiKeyStrategy::Weight => {
                    healthy = weighted_order_keys(healthy);
                }
                ApiKeyStrategy::Random => {
                    let mut rng = rand::thread_rng();
                    for i in (1..healthy.len()).rev() {
                        let j = rng.gen_range(0..=i);
                        healthy.swap(i, j);
                    }
                }
            }

            cooled.sort_by_key(|(_, _, _, u)| *u);

            let mut out: Vec<ResolvedProviderKey> = healthy
                .into_iter()
                .map(|(idx, k, secret)| ResolvedProviderKey {
                    key_index: Some(idx),
                    label: key_label(idx, k),
                    secret: Some(secret),
                    header_name: None,
                    query_param_name: None,
                })
                .collect();

            out.extend(cooled.into_iter().map(|(idx, k, secret, _)| ResolvedProviderKey {
                key_index: Some(idx),
                label: key_label(idx, k),
                secret: Some(secret),
                header_name: None,
                query_param_name: None,
            }));

            return out;
        }

        // Priority 2: shared `api_key_pool`
        if let Some(pool_name) = &provider.api_key_pool {
            if let Some(sel) = pools.get(pool_name) {
                let attempts = sel.len().max(1);
                let mut seen = Vec::with_capacity(attempts);
                for _ in 0..attempts {
                    if let Some(raw) = sel.get_key() {
                        if let Some(secret) = resolve_env_value(raw) {
                            if !seen.iter().any(|s: &ResolvedProviderKey| s.secret.as_deref() == Some(secret.as_str())) {
                                seen.push(ResolvedProviderKey {
                                    key_index: None,
                                    label: format!("pool:{}", pool_name),
                                    secret: Some(secret),
                                    header_name: Some(sel.header_name.clone()),
                                    query_param_name: sel.query_param_name.clone(),
                                });
                            }
                        }
                    }
                }
                if !seen.is_empty() {
                    return seen;
                }
            }
        }

        // Priority 3: single `api_key` or keyless
        let secret = provider.api_key.as_deref().and_then(resolve_env_value);
        vec![ResolvedProviderKey {
            key_index: None,
            label: if secret.is_some() {
                "default".to_string()
            } else {
                "keyless".to_string()
            },
            secret,
            header_name: None,
            query_param_name: None,
        }]
    }

    pub fn record_success(&self, provider: &str, key_index: Option<usize>) {
        let Some(idx) = key_index else {
            return;
        };
        if let Ok(mut states) = self.states.write() {
            let entry = states.entry((provider.to_string(), idx)).or_default();
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.last_status = Some(200);
            entry.last_error = None;
            entry.total_requests += 1;
        }
    }

    pub fn record_failure(
        &self,
        provider: &str,
        key_index: Option<usize>,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        let Some(idx) = key_index else {
            return;
        };
        if let Ok(mut states) = self.states.write() {
            let entry = states.entry((provider.to_string(), idx)).or_default();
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

    pub fn reset_cooldown(&self, provider: Option<&str>) {
        if let Ok(mut states) = self.states.write() {
            for ((p, _), st) in states.iter_mut() {
                if provider.map(|x| x == p).unwrap_or(true) {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    pub fn health_snapshot(&self, config: &LlmConfig) -> Vec<ProviderKeyHealthSnapshot> {
        let now = Instant::now();
        let states = self.states.read().ok();
        let mut out = Vec::new();

        let mut provider_names: Vec<&String> = config.providers.keys().collect();
        provider_names.sort();

        for p_name in provider_names {
            let p_cfg = &config.providers[p_name];
            for (idx, k) in p_cfg.api_keys.iter().enumerate() {
                let st = states.as_ref().and_then(|s| s.get(&(p_name.clone(), idx)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);

                out.push(ProviderKeyHealthSnapshot {
                    provider: p_name.clone(),
                    key_index: idx,
                    label: key_label(idx, k),
                    key_hint: mask_hint(&k.key),
                    weight: k.weight,
                    enabled: k.enabled,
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
}

fn key_label(idx: usize, k: &ProviderApiKeyConfig) -> String {
    k.label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("key#{}", idx + 1))
}

fn mask_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('$') {
        return trimmed.to_string();
    }
    if trimmed.len() <= 8 {
        return "••••".to_string();
    }
    format!("{}…{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
}

fn weighted_order_keys(
    mut items: Vec<(usize, &ProviderApiKeyConfig, String)>,
) -> Vec<(usize, &ProviderApiKeyConfig, String)> {
    let mut rng = rand::thread_rng();
    let mut ordered = Vec::with_capacity(items.len());
    while !items.is_empty() {
        let total_w: u32 = items.iter().map(|(_, k, _)| k.weight.max(1)).sum();
        let pick = rng.gen_range(0..total_w);
        let mut acc = 0u32;
        let mut chosen_idx = 0;
        for (i, (_, k, _)) in items.iter().enumerate() {
            acc += k.weight.max(1);
            if pick < acc {
                chosen_idx = i;
                break;
            }
        }
        ordered.push(items.remove(chosen_idx));
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderFormat;

    fn sample_config(strategy: ApiKeyStrategy) -> LlmConfig {
        let mut providers = HashMap::new();
        providers.insert(
            "openai".to_string(),
            LlmProviderConfig {
                format: ProviderFormat::Openai,
                base_url: "https://api.openai.com/v1".to_string(),
                api_key: None,
                api_keys: vec![
                    ProviderApiKeyConfig {
                        label: Some("k1".into()),
                        key: "sk-key-one-1111".into(),
                        weight: 1,
                        enabled: true,
                    },
                    ProviderApiKeyConfig {
                        label: Some("k2".into()),
                        key: "sk-key-two-2222".into(),
                        weight: 3,
                        enabled: true,
                    },
                    ProviderApiKeyConfig {
                        label: Some("k3-off".into()),
                        key: "sk-key-three".into(),
                        weight: 1,
                        enabled: false,
                    },
                ],
                key_strategy: strategy,
                api_key_pool: None,
                headers: HashMap::new(),
                timeout_seconds: None,
                description: None,
                enabled: true,
            },
        );
        LlmConfig {
            enabled: true,
            providers,
            ..Default::default()
        }
    }

    #[test]
    fn test_round_robin_and_per_key_cooldown() {
        let cfg = sample_config(ApiKeyStrategy::RoundRobin);
        let balancer = ProviderKeyBalancer::new(&cfg);
        let p = &cfg.providers["openai"];
        let pools = HashMap::new();

        let c1 = balancer.candidate_keys("openai", p, &pools);
        assert_eq!(c1.len(), 2);
        assert_eq!(c1[0].label, "k1");

        let c2 = balancer.candidate_keys("openai", p, &pools);
        assert_eq!(c2[0].label, "k2");

        // Cool down k1 -> k2 must stay primary even across rotations
        balancer.record_failure("openai", Some(0), Some(429), "rate limit".into(), 60);
        for _ in 0..3 {
            let c = balancer.candidate_keys("openai", p, &pools);
            assert_eq!(c[0].label, "k2");
            assert_eq!(c[1].label, "k1");
        }

        let snap = balancer.health_snapshot(&cfg);
        assert_eq!(snap.len(), 3);
        assert!(!snap[0].healthy);
        assert!(snap[1].healthy);

        balancer.reset_cooldown(Some("openai"));
        let snap2 = balancer.health_snapshot(&cfg);
        assert!(snap2[0].healthy);
    }

    #[test]
    fn test_weighted_distribution() {
        let cfg = sample_config(ApiKeyStrategy::Weight);
        let balancer = ProviderKeyBalancer::new(&cfg);
        let p = &cfg.providers["openai"];
        let pools = HashMap::new();

        let mut k1_first = 0;
        let mut k2_first = 0;
        for _ in 0..400 {
            let c = balancer.candidate_keys("openai", p, &pools);
            if c[0].label == "k1" {
                k1_first += 1;
            } else {
                k2_first += 1;
            }
        }
        assert!(k2_first > k1_first * 2, "k1={}, k2={}", k1_first, k2_first);
    }
}
