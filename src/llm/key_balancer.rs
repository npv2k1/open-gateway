//! Per-provider multi-key load balancing and per-key cooldown/failover

use crate::api_key::SharedApiKeySelector;
use crate::config::{
    ApiKeyPool, ApiKeyStrategy, LlmConfig, LlmProviderConfig, ProviderApiKeyConfig,
    UpstreamKeyLimits,
};
use crate::llm::resolve_env_value;
use crate::storage::{Storage, UpstreamQuotaCounter};
use rand::Rng;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// Resolved credential selected for an upstream attempt
#[derive(Debug, Clone)]
pub struct ResolvedProviderKey {
    /// Index in `provider.api_keys` or `api_key_pools.<name>.keys`
    pub key_index: Option<usize>,
    /// Shared pool name when resolved from `[api_key_pools.<name>]` or `[oauth_pools.<name>]`
    pub pool: Option<String>,
    /// Human-readable label for telemetry / headers
    pub label: String,
    /// Actual secret to inject (resolved from literal, `$ENV_VAR`, or OAuth token)
    pub secret: Option<String>,
    /// Optional resolved account ID (key.account_id -> provider.account_id)
    pub account_id: Option<String>,
    /// Optional header name override from `api_key_pool` or `oauth_pool`
    pub header_name: Option<String>,
    /// Optional query parameter override from `api_key_pool`
    pub query_param_name: Option<String>,
    pub(crate) quota: Option<QuotaKey>,
    /// Connection ID when credential came from an OAuth pool
    pub oauth_connection_id: Option<String>,
    /// Token injection prefix (e.g. `"Bearer "`) for OAuth pool credentials
    pub oauth_header_prefix: Option<String>,
    /// Extra headers attached by the OAuth pool (e.g. `"x-goog-user-project"`)
    pub oauth_extra_headers: HashMap<String, String>,
}

impl ResolvedProviderKey {
    fn health_index(&self) -> Option<usize> {
        // A resolved scalar key occupies the first health slot for its provider.
        self.key_index
            .or_else(|| (self.pool.is_none() && self.secret.is_some()).then_some(0))
    }

    pub fn from_oauth(tok: &crate::oauth::ResolvedOAuthToken) -> Self {
        Self {
            key_index: None,
            pool: Some(tok.pool_id.clone()),
            label: tok.label.clone(),
            secret: Some(tok.access_token.clone()),
            account_id: None,
            header_name: Some(tok.header_name.clone()),
            query_param_name: None,
            quota: None,
            oauth_connection_id: Some(tok.connection_id.clone()),
            oauth_header_prefix: Some(tok.header_prefix.clone()),
            oauth_extra_headers: tok.extra_headers.clone(),
        }
    }
}

/// The same shared-pool credential uses one counter across its LLM consumers.
#[derive(Debug, Clone)]
pub(crate) struct QuotaKey {
    pub id: String,
    pub limits: UpstreamKeyLimits,
}

impl QuotaKey {
    pub(crate) fn configured(scope: &str, secret: &str, limits: UpstreamKeyLimits) -> Option<Self> {
        (!limits.is_empty()).then(|| Self {
            id: Storage::hash_virtual_key(&format!("{scope}\0{secret}")),
            limits,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct KeyRuntimeState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    label: Option<String>,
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
    pub attempts_24h: u64,
    pub failures_24h: u64,
    pub error_rate: f64,
    pub is_most_failing: bool,
    pub last_status: Option<u16>,
    pub pool: Option<String>,
    pub quota_id: Option<String>,
    pub quota_counters: Vec<UpstreamQuotaCounter>,
    pub last_error: Option<String>,
}

/// Manages per-provider API key rotation and per-key cooldowns
pub struct ProviderKeyBalancer {
    rr_counters: HashMap<String, AtomicUsize>,
    provider_pools: HashMap<String, String>,
    states: RwLock<HashMap<(String, usize), KeyRuntimeState>>,
}

impl ProviderKeyBalancer {
    pub fn new(config: &LlmConfig) -> Self {
        let mut rr_counters = HashMap::new();
        let mut provider_pools = HashMap::new();
        for (name, p) in &config.providers {
            rr_counters.insert(name.clone(), AtomicUsize::new(0));
            if let Some(pool) = &p.api_key_pool {
                provider_pools.insert(name.clone(), pool.clone());
            }
        }
        Self {
            rr_counters,
            provider_pools,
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
        let provider_account_id = resolve_account_id(provider.account_id.as_deref(), None);

        // Priority 1: inline `api_keys` on the provider
        if !provider.api_keys.is_empty() {
            let scope = format!("provider:{provider_name}");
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
                    pool: None,
                    label: "unresolved".to_string(),
                    secret: None,
                    account_id: provider_account_id.clone(),
                    header_name: None,
                    query_param_name: None,
                    quota: None,
                    oauth_connection_id: None,
                    oauth_header_prefix: None,
                    oauth_extra_headers: HashMap::new(),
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
                    pool: None,
                    label: key_label(idx, k),
                    quota: QuotaKey::configured(&scope, &secret, k.limits),
                    secret: Some(secret),
                    account_id: resolve_account_id(
                        k.account_id.as_deref(),
                        provider_account_id.as_deref(),
                    ),
                    header_name: None,
                    query_param_name: None,
                    oauth_connection_id: None,
                    oauth_header_prefix: None,
                    oauth_extra_headers: HashMap::new(),
                })
                .collect();

            out.extend(
                cooled
                    .into_iter()
                    .map(|(idx, k, secret, _)| ResolvedProviderKey {
                        key_index: Some(idx),
                        pool: None,
                        label: key_label(idx, k),
                        quota: QuotaKey::configured(&scope, &secret, k.limits),
                        secret: Some(secret),
                        account_id: resolve_account_id(
                            k.account_id.as_deref(),
                            provider_account_id.as_deref(),
                        ),
                        header_name: None,
                        query_param_name: None,
                        oauth_connection_id: None,
                        oauth_header_prefix: None,
                        oauth_extra_headers: HashMap::new(),
                    }),
            );

            return out;
        }

        // Priority 2: shared `api_key_pool`
        if let Some(pool_name) = &provider.api_key_pool {
            if let Some(sel) = pools.get(pool_name) {
                let scope = format!("pool:{pool_name}");
                let now = Instant::now();
                let states = self.states.read().ok();
                let mut healthy: Vec<ResolvedProviderKey> = Vec::new();
                let mut cooled: Vec<(Instant, ResolvedProviderKey)> = Vec::new();
                let mut seen_pairs: Vec<(String, Option<String>)> = Vec::new();

                for (index, entry) in sel.ordered_entries() {
                    if let Some(secret) = resolve_env_value(&entry.key) {
                        let acct = resolve_account_id(
                            entry.account_id.as_deref(),
                            provider_account_id.as_deref(),
                        );
                        if seen_pairs.iter().any(|(s, a)| s == &secret && a == &acct) {
                            continue;
                        }
                        seen_pairs.push((secret.clone(), acct.clone()));
                        let key = ResolvedProviderKey {
                            key_index: Some(index),
                            pool: Some(pool_name.clone()),
                            label: format!("pool:{pool_name}/{}", index + 1),
                            quota: QuotaKey::configured(&scope, &secret, entry.limits),
                            secret: Some(secret),
                            account_id: acct,
                            header_name: Some(sel.header_name.clone()),
                            query_param_name: sel.query_param_name.clone(),
                            oauth_connection_id: None,
                            oauth_header_prefix: None,
                            oauth_extra_headers: HashMap::new(),
                        };
                        let until = states
                            .as_ref()
                            .and_then(|s| s.get(&(scope.clone(), index)))
                            .and_then(|st| st.cooldown_until)
                            .filter(|u| *u > now);
                        if let Some(u) = until {
                            cooled.push((u, key));
                        } else {
                            healthy.push(key);
                        }
                    }
                }
                cooled.sort_by_key(|(u, _)| *u);
                healthy.extend(cooled.into_iter().map(|(_, k)| k));
                if !healthy.is_empty() {
                    return healthy;
                }
            }
        }

        // Priority 3: single `api_key` or keyless
        let secret = provider.api_key.as_deref().and_then(resolve_env_value);
        vec![ResolvedProviderKey {
            quota: secret.as_deref().and_then(|secret| {
                QuotaKey::configured(
                    &format!("provider:{provider_name}"),
                    secret,
                    provider.api_key_limits,
                )
            }),
            key_index: None,
            pool: None,
            label: if secret.is_some() {
                "default".to_string()
            } else {
                "keyless".to_string()
            },
            secret,
            account_id: provider_account_id,
            header_name: None,
            query_param_name: None,
            oauth_connection_id: None,
            oauth_header_prefix: None,
            oauth_extra_headers: HashMap::new(),
        }]
    }

    fn key_scope(provider: &str, key: &ResolvedProviderKey) -> String {
        key.pool
            .as_deref()
            .map(|p| format!("pool:{p}"))
            .unwrap_or_else(|| provider.to_string())
    }

    pub fn record_key_success(&self, provider: &str, key: &ResolvedProviderKey) {
        let scope = Self::key_scope(provider, key);
        self.record_success(&scope, key.health_index());
    }

    pub fn record_key_failure(
        &self,
        provider: &str,
        key: &ResolvedProviderKey,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        let scope = Self::key_scope(provider, key);
        self.record_failure_for(
            &scope,
            key.health_index(),
            Some(&key.label),
            status,
            error,
            cooldown_secs,
        );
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
        self.record_failure_for(provider, key_index, None, status, error, cooldown_secs);
    }

    fn record_failure_for(
        &self,
        provider: &str,
        key_index: Option<usize>,
        label: Option<&str>,
        status: Option<u16>,
        error: String,
        cooldown_secs: u64,
    ) {
        let Some(idx) = key_index else {
            return;
        };
        if let Ok(mut states) = self.states.write() {
            let entry = states.entry((provider.to_string(), idx)).or_default();
            if let Some(label) = label {
                entry.label = Some(label.to_owned());
            }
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

    pub(crate) fn key_cooling(&self, provider: &str, label: &str) -> bool {
        let pool = self
            .provider_pools
            .get(provider)
            .map(|name| format!("pool:{name}"));
        let now = Instant::now();
        self.states.read().is_ok_and(|states| {
            states.iter().any(|((scope, _), state)| {
                (scope == provider || pool.as_deref() == Some(scope.as_str()))
                    && state.label.as_deref() == Some(label)
                    && state.cooldown_until.is_some_and(|until| until > now)
            })
        })
    }

    pub fn reset_cooldown(&self, provider: Option<&str>) {
        let pool_scope = provider
            .and_then(|p| self.provider_pools.get(p))
            .map(|pool| format!("pool:{pool}"));
        if let Ok(mut states) = self.states.write() {
            for ((scope, _), st) in states.iter_mut() {
                let matches = match provider {
                    None => true,
                    Some(p) => scope == p || pool_scope.as_deref() == Some(scope.as_str()),
                };
                if matches {
                    st.cooldown_until = None;
                    st.consecutive_failures = 0;
                }
            }
        }
    }

    pub fn health_snapshot(
        &self,
        config: &LlmConfig,
        pools: &HashMap<String, SharedApiKeySelector>,
        storage: &Storage,
    ) -> Vec<ProviderKeyHealthSnapshot> {
        let now = Instant::now();
        let states = self.states.read().ok();
        let stats_24h = storage
            .get_upstream_key_failure_stats(24)
            .unwrap_or_default();
        let mut out = Vec::new();

        let mut provider_names: Vec<&String> = config.providers.keys().collect();
        provider_names.sort();

        for p_name in provider_names {
            let p_cfg = &config.providers[p_name];
            let inline_keys = p_cfg.api_keys.iter().enumerate().map(|(idx, key)| {
                (
                    idx,
                    key.key.as_str(),
                    key_label(idx, key),
                    key.weight,
                    key.enabled,
                    key.limits,
                )
            });
            let scalar_key = p_cfg
                .api_key
                .as_deref()
                .filter(|_| {
                    p_cfg.api_keys.is_empty()
                        && p_cfg.oauth_pool.is_none()
                        && !p_cfg
                            .api_key_pool
                            .as_ref()
                            .and_then(|name| pools.get(name))
                            .is_some_and(|pool| {
                                pool.entries()
                                    .any(|(_, entry)| resolve_env_value(&entry.key).is_some())
                            })
                })
                .map(|key| {
                    (
                        0,
                        key,
                        "key#1".to_string(),
                        1,
                        resolve_env_value(key).is_some(),
                        p_cfg.api_key_limits,
                    )
                });
            for (idx, key, label, weight, enabled, limits) in inline_keys.chain(scalar_key) {
                let st = states.as_ref().and_then(|s| s.get(&(p_name.clone(), idx)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);

                let quota = quota_snapshot(storage, &format!("provider:{p_name}"), key, limits);
                let exhausted = quota.1.iter().any(|counter| counter.exhausted);
                let total_requests = st.map(|s| s.total_requests).unwrap_or(0);
                let total_failures = st.map(|s| s.total_failures).unwrap_or(0);
                // Scalar quota alerts use the snapshot label, while upstream attempts log "default".
                let attempt_label = if p_cfg.api_keys.is_empty() {
                    "default"
                } else {
                    label.as_str()
                };
                let stat = stats_24h
                    .iter()
                    .find(|row| row.provider == *p_name && row.key_label == attempt_label);
                let attempts_24h = stat.map(|s| s.attempts.max(s.requests)).unwrap_or(0);
                let failures_24h = stat.map(|s| s.error_count).unwrap_or(0);
                let error_rate = if attempts_24h > 0 {
                    failures_24h as f64 / attempts_24h as f64
                } else if total_requests > 0 {
                    total_failures as f64 / total_requests as f64
                } else {
                    0.0
                };

                out.push(ProviderKeyHealthSnapshot {
                    pool: None,
                    quota_id: quota.0,
                    quota_counters: quota.1,
                    provider: p_name.clone(),
                    key_index: idx,
                    label,
                    key_hint: mask_hint(key),
                    weight,
                    enabled,
                    healthy: remaining == 0 && !exhausted,
                    cooldown_remaining_secs: remaining,
                    consecutive_failures: st.map(|s| s.consecutive_failures).unwrap_or(0),
                    total_requests,
                    total_failures,
                    attempts_24h,
                    failures_24h,
                    error_rate,
                    is_most_failing: false,
                    last_status: st.and_then(|s| s.last_status),
                    last_error: st.and_then(|s| s.last_error.clone()),
                });
            }
        }
        let mut pool_names: Vec<&String> = pools.keys().collect();
        pool_names.sort();
        for name in pool_names {
            let pool = &pools[name];
            if !config
                .providers
                .values()
                .any(|provider| provider.api_key_pool.as_ref() == Some(name))
            {
                continue;
            }
            let scope = format!("pool:{name}");
            for (index, key) in pool.entries() {
                let st = states.as_ref().and_then(|s| s.get(&(scope.clone(), index)));
                let remaining = st
                    .and_then(|s| s.cooldown_until)
                    .and_then(|u| u.checked_duration_since(now))
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(0);
                let quota = if !key.limits.is_empty() {
                    quota_snapshot(storage, &scope, &key.key, key.limits)
                } else {
                    (None, Vec::new())
                };
                let exhausted = quota.1.iter().any(|counter| counter.exhausted);
                let label = format!("pool:{name}/{}", index + 1);
                let total_requests = st.map(|s| s.total_requests).unwrap_or(0);
                let total_failures = st.map(|s| s.total_failures).unwrap_or(0);

                let (mut attempts_24h, mut failures_24h) = (0u64, 0u64);
                for stat in &stats_24h {
                    if stat.key_label == label
                        && config
                            .providers
                            .get(&stat.provider)
                            .is_some_and(|p| p.api_key_pool.as_deref() == Some(name.as_str()))
                    {
                        attempts_24h += stat.attempts.max(stat.requests);
                        failures_24h += stat.error_count;
                    }
                }
                let error_rate = if attempts_24h > 0 {
                    failures_24h as f64 / attempts_24h as f64
                } else if total_requests > 0 {
                    total_failures as f64 / total_requests as f64
                } else {
                    0.0
                };

                out.push(ProviderKeyHealthSnapshot {
                    provider: String::new(),
                    key_index: index,
                    pool: Some(name.clone()),
                    label,
                    key_hint: mask_hint(&key.key),
                    weight: key.weight,
                    enabled: key.enabled,
                    healthy: remaining == 0 && !exhausted,
                    quota_id: quota.0,
                    quota_counters: quota.1,
                    cooldown_remaining_secs: remaining,
                    consecutive_failures: st.map(|s| s.consecutive_failures).unwrap_or(0),
                    total_requests,
                    total_failures,
                    attempts_24h,
                    failures_24h,
                    error_rate,
                    is_most_failing: false,
                    last_status: st.and_then(|s| s.last_status),
                    last_error: st.and_then(|s| s.last_error.clone()),
                });
            }
        }

        if let Some((worst_idx, _)) = out
            .iter()
            .enumerate()
            .filter(|(_, s)| s.failures_24h.max(s.total_failures) > 0)
            .max_by(|(_, a), (_, b)| {
                a.failures_24h
                    .max(a.total_failures)
                    .cmp(&b.failures_24h.max(b.total_failures))
                    .then_with(|| a.error_rate.total_cmp(&b.error_rate))
                    .then_with(|| {
                        a.attempts_24h
                            .max(a.total_requests)
                            .cmp(&b.attempts_24h.max(b.total_requests))
                    })
            })
        {
            out[worst_idx].is_most_failing = true;
        }

        out
    }
}

fn quota_snapshot(
    storage: &Storage,
    scope: &str,
    key: &str,
    limits: UpstreamKeyLimits,
) -> (Option<String>, Vec<UpstreamQuotaCounter>) {
    let Some(quota) =
        resolve_env_value(key).and_then(|secret| QuotaKey::configured(scope, &secret, limits))
    else {
        return (None, Vec::new());
    };
    let counters = crate::pg::ops_a::ops_a(storage)
        .upstream_quota_counters(&quota.id, limits)
        .unwrap_or_default();
    (Some(quota.id), counters)
}

pub(super) struct KeyProbeTarget {
    pub metadata: super::types::ProviderProbeKey,
    pub key: ResolvedProviderKey,
    pub missing_credential: bool,
}

/// Enumerate the active saved credential source in configuration order, without rotating it.
pub(super) fn diagnostic_keys(
    provider: &LlmProviderConfig,
    pools: &HashMap<String, ApiKeyPool>,
) -> Vec<KeyProbeTarget> {
    let provider_acct = resolve_account_id(provider.account_id.as_deref(), None);
    let make = |index,
                label: String,
                raw: Option<&str>,
                key_acct: Option<&str>,
                enabled,
                pool: Option<&ApiKeyPool>| {
        let secret = raw.and_then(resolve_env_value);
        let missing_credential = raw.is_some() && secret.is_none();
        KeyProbeTarget {
            metadata: super::types::ProviderProbeKey {
                key_index: index,
                label: label.clone(),
                key_hint: raw.map(mask_key).unwrap_or_default(),
                enabled,
            },
            key: ResolvedProviderKey {
                key_index: None,
                pool: None,
                label,
                secret,
                account_id: resolve_account_id(key_acct, provider_acct.as_deref()),
                header_name: pool.map(|pool| pool.header_name.clone()),
                query_param_name: pool.and_then(|pool| pool.query_param_name.clone()),
                quota: None,
                oauth_connection_id: None,
                oauth_header_prefix: None,
                oauth_extra_headers: HashMap::new(),
            },
            missing_credential,
        }
    };

    if !provider.api_keys.is_empty() {
        return provider
            .api_keys
            .iter()
            .enumerate()
            .map(|(index, key)| {
                make(
                    index,
                    key_label(index, key),
                    Some(&key.key),
                    key.account_id.as_deref(),
                    key.enabled,
                    None,
                )
            })
            .collect();
    }
    if let Some(name) = &provider.api_key_pool {
        return pools
            .get(name)
            .map(|pool| {
                pool.keys
                    .iter()
                    .enumerate()
                    .map(|(index, key)| {
                        make(
                            index,
                            format!("{name} #{}", index + 1),
                            Some(&key.key),
                            key.account_id.as_deref(),
                            key.enabled,
                            Some(pool),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    let label = if provider.api_key.is_some() {
        "Default key"
    } else {
        "Keyless provider"
    };
    vec![make(
        0,
        label.into(),
        provider.api_key.as_deref(),
        None,
        true,
        None,
    )]
}

fn resolve_account_id(key_acct: Option<&str>, fallback: Option<&str>) -> Option<String> {
    key_acct
        .and_then(resolve_env_value)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fallback
                .and_then(resolve_env_value)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn key_label(idx: usize, k: &ProviderApiKeyConfig) -> String {
    k.label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("key#{}", idx + 1))
}

pub(crate) fn mask_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('$') {
        return trimmed.to_string();
    }
    mask_key(trimmed)
}

pub(crate) fn mask_key(raw: &str) -> String {
    let chars: Vec<_> = raw.trim().chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let first: String = chars[..4].iter().collect();
    let last: String = chars[chars.len() - 4..].iter().collect();
    format!("{first}…{last}")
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
                host: None,
                code_assist: false,
                native_tools: Vec::new(),
                format: ProviderFormat::Openai,
                base_url: "https://api.openai.com/v1".to_string(),
                account_id: None,
                api_key: None,
                api_key_limits: Default::default(),
                api_keys: vec![
                    ProviderApiKeyConfig {
                        label: Some("k1".into()),
                        key: "sk-key-one-1111".into(),
                        account_id: None,
                        limits: Default::default(),
                        weight: 1,
                        enabled: true,
                    },
                    ProviderApiKeyConfig {
                        label: Some("k2".into()),
                        key: "sk-key-two-2222".into(),
                        account_id: None,
                        limits: Default::default(),
                        weight: 3,
                        enabled: true,
                    },
                    ProviderApiKeyConfig {
                        label: Some("k3-off".into()),
                        key: "sk-key-three".into(),
                        account_id: None,
                        limits: Default::default(),
                        weight: 1,
                        enabled: false,
                    },
                ],
                key_strategy: strategy,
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

        let snap = balancer.health_snapshot(&cfg, &pools, &Storage::open_in_memory().unwrap());
        assert_eq!(snap.len(), 3);
        assert!(!snap[0].healthy);
        assert!(snap[1].healthy);

        balancer.reset_cooldown(Some("openai"));
        let snap2 = balancer.health_snapshot(&cfg, &pools, &Storage::open_in_memory().unwrap());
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
