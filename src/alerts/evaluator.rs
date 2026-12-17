//! Periodic alert evaluator reading existing gateway/storage state.

use super::{AlertEventInput, AlertManager, AlertStatus};
use crate::config::{AlertRuleConfig, AlertRuleKind, GatewayConfig};
use crate::llm::key_balancer::ProviderKeyHealthSnapshot;
use crate::llm::LlmRouter;
use crate::storage::{
    compute_combo_slo, resolve_slo_window, ComboDef, ComboSloQuery, ComboSloThreshold, SloStatus,
    Storage, DEFAULT_THRESHOLD_KEY,
};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

impl AlertManager {
    /// Evaluate all pull-based alert sources once using existing gateway, balancer,
    /// SLO, and quota state.
    pub async fn evaluate_once(&self) {
        let (cfg, gw_cfg, gateways, legacy_llm) = {
            let guard = self.runtime.read().expect("alerts runtime lock poisoned");
            if !guard.alerts.enabled {
                return;
            }
            (
                guard.alerts.clone(),
                guard.gateway_config.clone(),
                guard.gateways.clone(),
                guard.legacy_llm.clone(),
            )
        };

        let Some(ref gw_cfg) = gw_cfg else {
            return;
        };

        let enabled_rules: Vec<AlertRuleConfig> =
            cfg.rules.iter().filter(|r| r.enabled).cloned().collect();
        if enabled_rules.is_empty() {
            return;
        }

        let mut events: Vec<AlertEventInput> = Vec::new();

        if enabled_rules
            .iter()
            .any(|r| r.kind == AlertRuleKind::ComboSloBreach)
        {
            let max_window = enabled_rules
                .iter()
                .filter(|r| r.kind == AlertRuleKind::ComboSloBreach)
                .filter_map(|r| r.window_secs)
                .max()
                .unwrap_or(3600);
            events.extend(evaluate_combo_slo(&self.storage, gw_cfg, max_window));
        }

        let need_keys = enabled_rules
            .iter()
            .any(|r| r.kind == AlertRuleKind::ProviderKeysExhausted);
        let max_quota_rule = enabled_rules
            .iter()
            .filter(|r| r.kind == AlertRuleKind::QuotaThreshold)
            .collect::<Vec<_>>();
        if need_keys || !max_quota_rule.is_empty() {
            let mut routers: Vec<(String, Arc<LlmRouter>)> = Vec::new();
            if let Some(ref reg) = gateways {
                for (gid, rt) in reg.iter() {
                    if rt.config.enabled {
                        routers.push((gid.clone(), rt.llm.clone()));
                    }
                }
            }
            if routers.is_empty() {
                if let Some(ref llm) = legacy_llm {
                    routers.push(("llm".to_string(), llm.clone()));
                }
            }

            if need_keys {
                events.extend(evaluate_provider_keys_exhausted(&routers, &self.storage));
            }
            if !max_quota_rule.is_empty() {
                for (rule_idx, rule) in cfg.rules.iter().enumerate() {
                    if rule.enabled && rule.kind == AlertRuleKind::QuotaThreshold {
                        events.extend(evaluate_quota_threshold(
                            &routers,
                            &self.storage,
                            rule.threshold_pct.unwrap_or(80.0),
                            rule_idx,
                            &rule.channels,
                        ));
                    }
                }
            }
        }

        for rule in enabled_rules
            .iter()
            .filter(|r| r.kind == AlertRuleKind::GatewayErrorRate)
        {
            let window_secs = rule.window_secs.unwrap_or(300);
            let min_requests = rule.min_requests.unwrap_or(20);
            let max_err_rate = rule.error_rate.unwrap_or(0.5);
            let active_subjects = self.firing_subjects_for_kind(AlertRuleKind::GatewayErrorRate);
            events.extend(evaluate_gateway_error_rate(
                &self.storage,
                window_secs,
                min_requests,
                max_err_rate,
                &active_subjects,
            ));
        }

        if enabled_rules
            .iter()
            .any(|r| r.kind == AlertRuleKind::ComputeHost)
        {
            if let Some(llm) = legacy_llm {
                let mut active = self.firing_subjects_for_kind(AlertRuleKind::ComputeHost);
                for (name, config) in &gw_cfg.hosts {
                    if config.fingerprint.is_none() {
                        continue;
                    }
                    let tunnel = llm.selector().hosts.get(name);
                    let status = tunnel.map_or(crate::hosts::Status::Disconnected, |t| t.status());
                    let latest = tunnel.and_then(|t| t.monitor.latest());
                    let sample = latest
                        .as_ref()
                        .map(|s| &s.sample)
                        .filter(|s| chrono::Utc::now().timestamp_millis() - s.at < 60000);
                    let ollama_down = (status == crate::hosts::Status::Connected)
                        .then(|| latest.as_ref().map(|s| !s.ollama_up))
                        .flatten();
                    for (metric, condition) in host_conditions(status, sample)
                        .into_iter()
                        .chain([("Ollama unavailable", ollama_down)])
                    {
                        let subject = format!("{name}/{metric}");
                        let firing = active.contains(&subject);
                        active.retain(|s| s != &subject);
                        if let Some(breach) = condition {
                            if breach || firing {
                                events.push(host_event(subject, breach));
                            }
                        }
                    }
                }
                events.extend(active.into_iter().map(|subject| host_event(subject, false)));
            }
        }

        for ev in events {
            self.process_event(ev).await;
        }
    }
}

fn collect_combo_defs(config: &GatewayConfig) -> Vec<(String, ComboDef)> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for (gid, g) in &config.gateways {
        if !g.enabled {
            continue;
        }
        for combo in &g.combos {
            if combo.enabled && seen_ids.insert((gid.clone(), combo.id.clone())) {
                out.push((
                    gid.clone(),
                    ComboDef {
                        id: combo.id.clone(),
                        aliases: combo.aliases.clone(),
                    },
                ));
            }
        }
    }
    if out.is_empty() {
        for m in &config.llm.models {
            if m.enabled && seen_ids.insert(("llm".to_string(), m.id.clone())) {
                out.push((
                    "llm".to_string(),
                    ComboDef {
                        id: m.id.clone(),
                        aliases: m.aliases.clone(),
                    },
                ));
            }
        }
    }
    out
}

fn evaluate_combo_slo(
    storage: &Arc<Storage>,
    gw_cfg: &GatewayConfig,
    window_secs: u64,
) -> Vec<AlertEventInput> {
    let scoped_combos = collect_combo_defs(gw_cfg);
    if scoped_combos.is_empty() {
        return Vec::new();
    }
    let window_hours = window_secs.div_ceil(3600).max(1) as u32;
    let query = ComboSloQuery {
        hours: Some(window_hours),
        ..Default::default()
    };
    let Ok((from, to)) = resolve_slo_window(&query) else {
        return Vec::new();
    };
    let Ok(thresholds) = storage.list_combo_slo_thresholds() else {
        return Vec::new();
    };
    let _default_check = thresholds.iter().any(|t| t.combo == DEFAULT_THRESHOLD_KEY)
        || ComboSloThreshold::builtin_default().min_samples > 0;

    let mut by_gateway: BTreeMap<String, Vec<ComboDef>> = BTreeMap::new();
    for (gid, cdef) in scoped_combos {
        by_gateway.entry(gid).or_default().push(cdef);
    }

    let mut out = Vec::new();
    for (gid, combos) in by_gateway {
        let models: Vec<String> = combos
            .iter()
            .flat_map(|c| std::iter::once(c.id.clone()).chain(c.aliases.iter().cloned()))
            .collect();
        let gw_filter = if gw_cfg.gateways.is_empty() {
            None
        } else {
            Some(gid.as_str())
        };
        let Ok(samples) = storage.combo_slo_samples(&from, &to, &models, gw_filter) else {
            continue;
        };
        let reports = compute_combo_slo(&samples, &combos, &thresholds);
        for rep in reports {
            let subject = format!("{}:{}", gid, rep.combo);
            match rep.status {
                SloStatus::Breach => {
                    let rate_str = rep
                        .success_rate_pct
                        .map(|r| format!("{:.1}%", r))
                        .unwrap_or_else(|| "n/a".to_string());
                    let p95_str = rep
                        .p95_latency_ms
                        .map(|ms| format!("{:.0}ms", ms))
                        .unwrap_or_else(|| "n/a".to_string());
                    out.push(AlertEventInput {
                        kind: AlertRuleKind::ComboSloBreach,
                        status: AlertStatus::Firing,
                        subject,
                        message: format!(
                            "Combo SLO breached ({}): success rate {} vs {:.1}%, p95 {}",
                            rep.breaches.join(", "),
                            rate_str,
                            rep.threshold.threshold.success_target_pct,
                            p95_str
                        ),
                        details: json!({
                            "gateway": gid,
                            "combo": rep.combo,
                            "samples": rep.samples,
                            "success_rate_pct": rep.success_rate_pct,
                            "p95_latency_ms": rep.p95_latency_ms,
                            "breaches": rep.breaches,
                        }),
                        target_channels: None,
                        alert_key_scope: None,
                    });
                }
                SloStatus::Ok => {
                    out.push(AlertEventInput {
                        kind: AlertRuleKind::ComboSloBreach,
                        status: AlertStatus::Resolved,
                        subject,
                        message: "Combo SLO recovered within threshold".to_string(),
                        details: json!({
                            "gateway": gid,
                            "combo": rep.combo,
                            "samples": rep.samples,
                            "success_rate_pct": rep.success_rate_pct,
                            "p95_latency_ms": rep.p95_latency_ms,
                        }),
                        target_channels: None,
                        alert_key_scope: None,
                    });
                }
                SloStatus::InsufficientData => {}
            }
        }
    }
    out
}

fn map_provider_snapshots<'a>(
    router: &'a LlmRouter,
    snapshots: &'a [ProviderKeyHealthSnapshot],
) -> BTreeMap<String, Vec<&'a ProviderKeyHealthSnapshot>> {
    let mut by_provider: BTreeMap<String, Vec<&'a ProviderKeyHealthSnapshot>> = BTreeMap::new();
    for (pname, pcfg) in &router.config().providers {
        if !pcfg.enabled {
            continue;
        }
        let scalar_key_active = pcfg.api_keys.is_empty()
            && snapshots
                .iter()
                .any(|key| key.enabled && key.provider == *pname);
        let mut keys = Vec::new();
        for snap in snapshots {
            if !snap.enabled {
                continue;
            }
            let belongs = snap.provider == *pname
                || (!scalar_key_active
                    && snap.provider.is_empty()
                    && snap.pool.is_some()
                    && snap.pool.as_deref() == pcfg.api_key_pool.as_deref());
            if belongs {
                keys.push(snap);
            }
        }
        if !keys.is_empty() {
            by_provider.insert(pname.clone(), keys);
        }
    }
    by_provider
}

fn evaluate_provider_keys_exhausted(
    routers: &[(String, Arc<LlmRouter>)],
    storage: &Arc<Storage>,
) -> Vec<AlertEventInput> {
    let mut out = Vec::new();
    for (gid, router) in routers {
        let snapshots = router.key_balancer().health_snapshot(
            router.config(),
            router.api_key_selectors(),
            storage,
        );
        let by_provider = map_provider_snapshots(router, &snapshots);
        for (pname, keys) in by_provider {
            let total_enabled = keys.len();
            let in_cooldown = keys
                .iter()
                .filter(|k| k.cooldown_remaining_secs > 0)
                .count();
            let subject = format!("{}:{}", gid, pname);
            if total_enabled > 0 && in_cooldown == total_enabled {
                let max_rem = keys
                    .iter()
                    .map(|k| k.cooldown_remaining_secs)
                    .max()
                    .unwrap_or(0);
                out.push(AlertEventInput {
                    kind: AlertRuleKind::ProviderKeysExhausted,
                    status: AlertStatus::Firing,
                    subject,
                    message: format!(
                        "All {}/{} enabled keys for provider '{}' are in cooldown (max remaining {}s)",
                        in_cooldown, total_enabled, pname, max_rem
                    ),
                    details: json!({
                        "gateway": gid,
                        "provider": pname,
                        "keys_total": total_enabled,
                        "keys_in_cooldown": in_cooldown,
                        "max_cooldown_remaining_secs": max_rem,
                    }),
                    target_channels: None,
                    alert_key_scope: None,
                });
            } else {
                out.push(AlertEventInput {
                    kind: AlertRuleKind::ProviderKeysExhausted,
                    status: AlertStatus::Resolved,
                    subject,
                    message: format!(
                        "Provider '{}' has healthy key(s) available ({} total, {} cooling)",
                        pname, total_enabled, in_cooldown
                    ),
                    details: json!({
                        "gateway": gid,
                        "provider": pname,
                        "keys_total": total_enabled,
                        "keys_in_cooldown": in_cooldown,
                    }),
                    target_channels: None,
                    alert_key_scope: None,
                });
            }
        }
    }
    out
}

fn evaluate_quota_threshold(
    routers: &[(String, Arc<LlmRouter>)],
    storage: &Arc<Storage>,
    threshold_pct: f64,
    rule_idx: usize,
    rule_channels: &[String],
) -> Vec<AlertEventInput> {
    let mut out = Vec::new();
    let mut seen_subjects = HashSet::new();
    let target_channels = Some(rule_channels.to_vec());
    let alert_key_scope = Some(format!("rule{}", rule_idx));

    for (gid, router) in routers {
        let snapshots = router.key_balancer().health_snapshot(
            router.config(),
            router.api_key_selectors(),
            storage,
        );
        for snap in snapshots {
            let owner = if !snap.provider.is_empty() {
                format!("{}:{}", gid, snap.provider)
            } else if let Some(ref pool) = snap.pool {
                format!("pool:{}", pool)
            } else {
                gid.clone()
            };
            for counter in snap.quota_counters {
                if counter.limit <= 0.0 {
                    continue;
                }
                let pct = (counter.used / counter.limit) * 100.0;
                let counter_name = serde_json::to_value(counter.counter)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| format!("{:?}", counter.counter));
                let subject = format!("{}:{}:{}", owner, snap.label, counter_name);
                if !seen_subjects.insert(subject.clone()) {
                    continue;
                }
                if pct >= threshold_pct {
                    out.push(AlertEventInput {
                        kind: AlertRuleKind::QuotaThreshold,
                        status: AlertStatus::Firing,
                        subject,
                        message: format!(
                            "Upstream quota {} usage at {:.1}% ({:.2}/{:.2}, threshold {:.1}%)",
                            counter_name, pct, counter.used, counter.limit, threshold_pct
                        ),
                        details: json!({
                            "owner": owner,
                            "key_label": snap.label,
                            "counter": counter_name,
                            "used": counter.used,
                            "limit": counter.limit,
                            "usage_pct": pct,
                            "threshold_pct": threshold_pct,
                        }),
                        target_channels: target_channels.clone(),
                        alert_key_scope: alert_key_scope.clone(),
                    });
                } else {
                    out.push(AlertEventInput {
                        kind: AlertRuleKind::QuotaThreshold,
                        status: AlertStatus::Resolved,
                        subject,
                        message: format!(
                            "Upstream quota {} back below {:.1}% ({:.1}%)",
                            counter_name, threshold_pct, pct
                        ),
                        details: json!({
                            "owner": owner,
                            "key_label": snap.label,
                            "counter": counter_name,
                            "used": counter.used,
                            "limit": counter.limit,
                            "usage_pct": pct,
                        }),
                        target_channels: target_channels.clone(),
                        alert_key_scope: alert_key_scope.clone(),
                    });
                }
            }
        }
    }
    out
}

fn evaluate_gateway_error_rate(
    storage: &Arc<Storage>,
    window_secs: u64,
    min_requests: u64,
    max_error_rate: f64,
    active_firing: &[String],
) -> Vec<AlertEventInput> {
    let Ok(stats) = storage.gateway_error_rate_stats(window_secs) else {
        return Vec::new();
    };
    let mut seen_gws = HashSet::new();
    let mut out = Vec::new();
    for st in stats {
        seen_gws.insert(st.gateway.clone());
        if st.total_requests < min_requests {
            continue;
        }
        let rate = st.error_requests as f64 / st.total_requests as f64;
        if rate >= max_error_rate {
            out.push(AlertEventInput {
                kind: AlertRuleKind::GatewayErrorRate,
                status: AlertStatus::Firing,
                subject: st.gateway.clone(),
                message: format!(
                    "Gateway '{}' error rate {:.1}% ({}/{} requests over last {}s >= {:.1}%)",
                    st.gateway,
                    rate * 100.0,
                    st.error_requests,
                    st.total_requests,
                    window_secs,
                    max_error_rate * 100.0
                ),
                details: json!({
                    "gateway": st.gateway,
                    "error_rate": rate,
                    "error_requests": st.error_requests,
                    "total_requests": st.total_requests,
                    "window_secs": window_secs,
                    "threshold": max_error_rate,
                }),
                target_channels: None,
                alert_key_scope: None,
            });
        } else {
            out.push(AlertEventInput {
                kind: AlertRuleKind::GatewayErrorRate,
                status: AlertStatus::Resolved,
                subject: st.gateway,
                message: format!(
                    "Gateway error rate recovered to {:.1}% ({}/{})",
                    rate * 100.0,
                    st.error_requests,
                    st.total_requests
                ),
                details: json!({
                    "error_rate": rate,
                    "error_requests": st.error_requests,
                    "total_requests": st.total_requests,
                    "window_secs": window_secs,
                }),
                target_channels: None,
                alert_key_scope: None,
            });
        }
    }

    for subject in active_firing {
        if !seen_gws.contains(subject) {
            out.push(AlertEventInput {
                kind: AlertRuleKind::GatewayErrorRate,
                status: AlertStatus::Resolved,
                subject: subject.clone(),
                message: "No recent errors in evaluation window".to_string(),
                details: json!({ "window_secs": window_secs }),
                target_channels: None,
                alert_key_scope: None,
            });
        }
    }
    out
}

fn host_conditions(
    status: crate::hosts::Status,
    sample: Option<&crate::hosts::Sample>,
) -> [(&'static str, Option<bool>); 4] {
    use crate::hosts::Status;
    let connected = status == Status::Connected;
    let sample = sample.filter(|_| connected);
    [
        (
            "disconnected",
            match status {
                Status::Connecting | Status::MissingSecret | Status::Unpinned => None,
                _ => Some(!connected),
            },
        ),
        (
            "VRAM > 95%",
            sample.and_then(|s| {
                Some(s.vram_used_mib? as f64 > s.vram_mib.filter(|n| *n > 0)? as f64 * 0.95)
            }),
        ),
        (
            "disk >= 95%",
            sample.and_then(|s| s.disk_pct).map(|v| v >= 95.),
        ),
        (
            "GPU >= 85 C",
            sample.and_then(|s| s.temp_c).map(|v| v >= 85.),
        ),
    ]
}

fn host_event(subject: String, breach: bool) -> AlertEventInput {
    let status = if breach {
        AlertStatus::Firing
    } else {
        AlertStatus::Resolved
    };
    AlertEventInput {
        kind: AlertRuleKind::ComputeHost,
        status,
        message: format!("Compute host {subject} {}", status.as_str()),
        details: json!({"subject":subject}),
        subject,
        target_channels: None,
        alert_key_scope: None,
    }
}

#[test]
fn compute_host_thresholds_and_unknowns() {
    use crate::hosts::{Sample, Status};
    let mut s = Sample {
        vram_mib: Some(100),
        vram_used_mib: Some(95),
        disk_pct: Some(95.),
        temp_c: Some(85.),
        ..Default::default()
    };
    let flags = |status, s| host_conditions(status, s).map(|(_, v)| v);
    assert_eq!(
        flags(Status::Connected, Some(&s)),
        [Some(false), Some(false), Some(true), Some(true)]
    );
    assert_eq!(
        flags(Status::Disconnected, Some(&s)),
        [Some(true), None, None, None]
    );
    s.vram_used_mib = Some(96);
    assert_eq!(
        host_conditions(Status::Connected, Some(&s))[1].1,
        Some(true)
    );
}
