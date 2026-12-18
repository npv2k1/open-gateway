//! Zero-network static health checks across active GatewayConfig and OAuth storage.

use super::{DoctorFinding, DoctorSeverity};
use crate::config::{
    GatewayConfig, GatewayKind, GatewayProviderConfig, GatewayProviderFormat, LlmConfig,
};
use crate::llm::resolve_env_value;
use crate::llm::route_preview::config_exclusion;
use crate::oauth::crypto::SECRET_KEY_ENV;
use crate::oauth::OAuthManager;
use std::collections::HashSet;

fn looks_env_ref(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with('$') && t.len() > 1
}

fn check_env_ref(
    findings: &mut Vec<DoctorFinding>,
    area: &str,
    subject: &str,
    raw: &str,
    ui_path: &str,
) {
    let trimmed = raw.trim();
    if looks_env_ref(trimmed) && resolve_env_value(trimmed).is_none() {
        findings.push(DoctorFinding {
            id: format!("env_unset:{}:{}", subject, trimmed),
            severity: DoctorSeverity::Error,
            area: area.to_string(),
            subject: subject.to_string(),
            title: format!("Environment variable {} is unset or empty", trimmed),
            detail: format!(
                "{} references {}, which resolves to empty in the gateway process environment.",
                subject, trimmed
            ),
            fix: format!(
                "Export {} in the gateway service environment and reload, or replace it with a valid reference.",
                trimmed
            ),
            ui_path: ui_path.to_string(),
        });
    }
}

fn check_provider_static(
    findings: &mut Vec<DoctorFinding>,
    gid: &str,
    pname: &str,
    pcfg: &GatewayProviderConfig,
    config: &GatewayConfig,
) {
    if !pcfg.enabled {
        return;
    }
    let subj = format!("{}:{}", gid, pname);
    let prov_path = format!("/gateways/{}/providers", gid);

    // Check $ENV refs in provider fields.
    if let Some(ref key) = pcfg.api_key {
        check_env_ref(findings, "env", &subj, key, &prov_path);
    }
    if let Some(ref acct) = pcfg.account_id {
        check_env_ref(findings, "env", &subj, acct, &prov_path);
    }
    for (idx, k) in pcfg.api_keys.iter().enumerate() {
        let k_subj = format!(
            "{}:{}",
            subj,
            k.label
                .clone()
                .unwrap_or_else(|| format!("key#{}", idx + 1))
        );
        check_env_ref(findings, "env", &k_subj, &k.key, &prov_path);
        if let Some(ref acct) = k.account_id {
            check_env_ref(findings, "env", &k_subj, acct, &prov_path);
        }
    }
    for (hname, hval) in &pcfg.headers {
        check_env_ref(
            findings,
            "env",
            &format!("{}:header:{}", subj, hname),
            hval,
            &prov_path,
        );
    }

    // Check credentials coverage: inline keys vs pool vs oauth_pool.
    let has_single_key = pcfg
        .api_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let enabled_inline_keys = pcfg
        .api_keys
        .iter()
        .filter(|k| k.enabled && !k.key.trim().is_empty())
        .count();

    let mut has_pool_keys = false;
    if let Some(ref pool_id) = pcfg.api_key_pool {
        match config.api_key_pools.get(pool_id) {
            None => {
                findings.push(DoctorFinding {
                    id: format!("missing_pool:{}:{}", subj, pool_id),
                    severity: DoctorSeverity::Error,
                    area: "providers".to_string(),
                    subject: subj.clone(),
                    title: format!("Provider '{}' references missing key pool '{}'", pname, pool_id),
                    detail: format!(
                        "Provider '{}' in gateway '{}' points to api_key_pool '{}', which does not exist.",
                        pname, gid, pool_id
                    ),
                    fix: format!(
                        "Create API key pool '{}' in Key Pools or attach a valid pool to provider '{}'.",
                        pool_id, pname
                    ),
                    ui_path: "/access/key-pools".to_string(),
                });
                return;
            }
            Some(pool) => {
                has_pool_keys = pool
                    .keys
                    .iter()
                    .any(|k| k.enabled && !k.key.trim().is_empty());
            }
        }
    }

    let has_oauth = pcfg
        .oauth_pool
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if let Some(ref op) = pcfg.oauth_pool {
        if !config.oauth_pools.contains_key(op) {
            findings.push(DoctorFinding {
                id: format!("missing_oauth_pool:{}:{}", subj, op),
                severity: DoctorSeverity::Error,
                area: "oauth".to_string(),
                subject: subj.clone(),
                title: format!(
                    "Provider '{}' references missing OAuth pool '{}'",
                    pname, op
                ),
                detail: format!(
                    "Provider '{}' in gateway '{}' uses oauth_pool '{}', which is not configured.",
                    pname, gid, op
                ),
                fix: format!(
                    "Create OAuth pool '{}' in OAuth Pools or update provider '{}'.",
                    op, pname
                ),
                ui_path: "/access/oauth-pools".to_string(),
            });
            return;
        }
    }

    if !has_single_key
        && enabled_inline_keys == 0
        && !has_pool_keys
        && !has_oauth
        && pcfg.format != crate::config::GatewayProviderFormat::EdgeTts
    {
        findings.push(DoctorFinding {
            id: format!("no_keys:{}", subj),
            severity: DoctorSeverity::Error,
            area: "providers".to_string(),
            subject: subj.clone(),
            title: format!("Provider '{}' has zero enabled keys and no OAuth pool", pname),
            detail: format!(
                "Enabled provider '{}' in gateway '{}' has no active inline API keys, no active keys in a key pool, and no oauth_pool.",
                pname, gid
            ),
            fix: if let Some(ref pool_id) = pcfg.api_key_pool {
                format!(
                    "Add or enable at least one key in Key Pool '{}' or switch provider '{}' to an OAuth pool.",
                    pool_id, pname
                )
            } else {
                format!(
                    "Add an API key / API key pool or bind an oauth_pool to provider '{}'.",
                    pname
                )
            },
            ui_path: if pcfg.api_key_pool.is_some() {
                "/access/key-pools".to_string()
            } else {
                prov_path.clone()
            },
        });
    }

    // Rerank Decision-adapter cross-reference check.
    if pcfg.format == GatewayProviderFormat::Decision {
        let dec_gw = pcfg.decision_gateway.as_deref();
        let target_gw = match dec_gw {
            Some(id) => config.gateways.get(id).map(|g| (id, g)),
            None => config.default_gateway_for_kind(GatewayKind::Decision),
        };
        match target_gw {
            None => {
                let name = dec_gw.unwrap_or("<default decision gateway>");
                findings.push(DoctorFinding {
                    id: format!("rerank_missing_decision_gw:{}", subj),
                    severity: DoctorSeverity::Error,
                    area: "routing".to_string(),
                    subject: subj,
                    title: format!("Rerank provider '{}' points to missing decision gateway '{}'", pname, name),
                    detail: format!(
                        "Decision-backed rerank provider '{}' cannot find enabled Decision gateway '{}'.",
                        pname, name
                    ),
                    fix: format!(
                        "Configure or enable Decision gateway '{}' or update decision_gateway on provider '{}'.",
                        name, pname
                    ),
                    ui_path: "/gateways".to_string(),
                });
            }
            Some((target_id, target_cfg))
                if !target_cfg.enabled || target_cfg.kind != GatewayKind::Decision =>
            {
                findings.push(DoctorFinding {
                    id: format!("rerank_bad_decision_gw:{}", subj),
                    severity: DoctorSeverity::Error,
                    area: "routing".to_string(),
                    subject: subj,
                    title: format!(
                        "Rerank provider '{}' points to invalid/disabled decision gateway '{}'",
                        pname, target_id
                    ),
                    detail: format!(
                        "Gateway '{}' has kind '{:?}' (enabled={}), expected enabled 'decision'.",
                        target_id, target_cfg.kind, target_cfg.enabled
                    ),
                    fix: format!(
                        "Point provider '{}' decision_gateway to an enabled Decision group.",
                        pname
                    ),
                    ui_path: format!("/gateways/{}/overview", target_id),
                });
            }
            Some(_) => {}
        }
    }
}

pub fn run_static_checks(
    config: &GatewayConfig,
    oauth: &OAuthManager,
    gateway_filter: Option<&str>,
) -> Vec<DoctorFinding> {
    let mut findings = Vec::new();
    let initial_count_before_ok = |f: &[DoctorFinding], area: &str| {
        f.iter()
            .any(|item| item.area == area && item.severity != DoctorSeverity::Ok)
    };

    // 1. Key pools $ENV checks & empty enabled pool detection (global unless gateway-filtered skips).
    for (pool_id, pool) in &config.api_key_pools {
        for (idx, k) in pool.keys.iter().enumerate() {
            let subj = format!("pool:{}:key#{}", pool_id, idx + 1);
            check_env_ref(&mut findings, "env", &subj, &k.key, "/access/key-pools");
            if let Some(ref acct) = k.account_id {
                check_env_ref(&mut findings, "env", &subj, acct, "/access/key-pools");
            }
        }
    }

    // 2. OAuth secret key & pool health (static storage check, zero network).
    if !config.oauth_pools.is_empty() && oauth.cipher().is_err() {
        findings.push(DoctorFinding {
            id: "oauth_missing_secret_key".to_string(),
            severity: DoctorSeverity::Error,
            area: "oauth".to_string(),
            subject: SECRET_KEY_ENV.to_string(),
            title: format!("{} is missing or invalid while OAuth pools exist", SECRET_KEY_ENV),
            detail: format!(
                "{} OAuth pool(s) are configured, but {} is not set to a valid 32-byte key (base64/hex).",
                config.oauth_pools.len(),
                SECRET_KEY_ENV
            ),
            fix: format!(
                "Generate a 32-byte key (e.g. `openssl rand -base64 32`), export {}=..., and restart the gateway.",
                SECRET_KEY_ENV
            ),
            ui_path: "/access/oauth-pools".to_string(),
        });
    }

    let pool_summaries = oauth.list_pools_summary(config);
    let conns = oauth.list_connections(None).unwrap_or_default();
    for (pool_id, pool_cfg) in &config.oauth_pools {
        let pool_path = format!("/access/oauth-pools/{}", pool_id);
        if let Some(ref cid) = pool_cfg.client_id {
            check_env_ref(
                &mut findings,
                "env",
                &format!("oauth_pool:{}:client_id", pool_id),
                cid,
                &pool_path,
            );
        }
        if let Some(ref csec) = pool_cfg.client_secret {
            check_env_ref(
                &mut findings,
                "env",
                &format!("oauth_pool:{}:client_secret", pool_id),
                csec,
                &pool_path,
            );
        }

        if !pool_cfg.enabled {
            continue;
        }
        if let Some(sum) = pool_summaries.iter().find(|p| &p.id == pool_id) {
            if sum.total_connections == 0 {
                findings.push(DoctorFinding {
                    id: format!("oauth_empty_pool:{}", pool_id),
                    severity: DoctorSeverity::Warn,
                    area: "oauth".to_string(),
                    subject: pool_id.clone(),
                    title: format!("OAuth pool '{}' has no connections", pool_id),
                    detail: format!(
                        "Enabled OAuth pool '{}' ({}) currently has 0 connected accounts.",
                        pool_id,
                        pool_cfg.grant.as_str()
                    ),
                    fix: format!(
                        "Open OAuth pool '{}' and connect or add a credential.",
                        pool_id
                    ),
                    ui_path: pool_path.clone(),
                });
            } else {
                let pool_conns: Vec<_> = conns
                    .iter()
                    .filter(|c| &c.pool_id == pool_id && c.enabled)
                    .collect();
                let needs_reauth = pool_conns
                    .iter()
                    .filter(|c| c.state == "needs_reauth")
                    .collect::<Vec<_>>();
                let error_conns = pool_conns
                    .iter()
                    .filter(|c| c.state == "error")
                    .collect::<Vec<_>>();
                if !pool_conns.is_empty() && needs_reauth.len() == pool_conns.len() {
                    findings.push(DoctorFinding {
                        id: format!("oauth_all_needs_reauth:{}", pool_id),
                        severity: DoctorSeverity::Error,
                        area: "oauth".to_string(),
                        subject: pool_id.clone(),
                        title: format!(
                            "All connections in OAuth pool '{}' need re-authentication",
                            pool_id
                        ),
                        detail: format!(
                            "All {} enabled connection(s) in pool '{}' are in needs_reauth state.",
                            pool_conns.len(),
                            pool_id
                        ),
                        fix: format!(
                            "Click Reconnect on OAuth pool '{}' to re-authorize.",
                            pool_id
                        ),
                        ui_path: pool_path.clone(),
                    });
                } else {
                    for c in needs_reauth {
                        let cname = c.label.as_deref().unwrap_or(&c.id);
                        findings.push(DoctorFinding {
                            id: format!("oauth_conn_needs_reauth:{}:{}", pool_id, c.id),
                            severity: DoctorSeverity::Warn,
                            area: "oauth".to_string(),
                            subject: format!("{}:{}", pool_id, cname),
                            title: format!("OAuth connection '{}' needs re-auth", cname),
                            detail: format!(
                                "Connection '{}' in pool '{}' failed refresh with needs_reauth.",
                                cname, pool_id
                            ),
                            fix: format!(
                                "Click Reconnect on connection '{}' in OAuth Pool '{}'.",
                                cname, pool_id
                            ),
                            ui_path: pool_path.clone(),
                        });
                    }
                    for c in error_conns {
                        let cname = c.label.as_deref().unwrap_or(&c.id);
                        findings.push(DoctorFinding {
                            id: format!("oauth_conn_error:{}:{}", pool_id, c.id),
                            severity: DoctorSeverity::Warn,
                            area: "oauth".to_string(),
                            subject: format!("{}:{}", pool_id, cname),
                            title: format!("OAuth connection '{}' is in error state", cname),
                            detail: c.last_error.clone().unwrap_or_else(|| {
                                "OAuth connection encountered a token error.".to_string()
                            }),
                            fix: format!(
                                "Click Refresh or Reconnect on connection '{}' in OAuth Pool '{}'.",
                                cname, pool_id
                            ),
                            ui_path: pool_path.clone(),
                        });
                    }
                }
            }
        }
    }

    // 3. Per-gateway providers, combos, pricing, fallback, auto-routing, live/stt empty providers.
    let mut active_gateway_ids = Vec::new();
    for (gid, gw) in &config.gateways {
        if let Some(filter) = gateway_filter {
            if gid != filter {
                continue;
            }
        }
        if !gw.enabled || gw.implicit_default {
            continue;
        }
        active_gateway_ids.push(gid.clone());

        let enabled_providers = gw.providers.values().filter(|p| p.enabled).count();
        if matches!(gw.kind, GatewayKind::Live | GatewayKind::Stt) && enabled_providers == 0 {
            findings.push(DoctorFinding {
                id: format!("group_no_providers:{}", gid),
                severity: DoctorSeverity::Warn,
                area: "gateways".to_string(),
                subject: gid.clone(),
                title: format!(
                    "{} gateway '{}' has no enabled providers",
                    gw.kind.as_str().to_uppercase(),
                    gid
                ),
                detail: format!(
                    "Gateway group '{}' (kind '{}') is enabled but has zero enabled providers.",
                    gid,
                    gw.kind.as_str()
                ),
                fix: format!(
                    "Add and enable at least one provider under Gateway '{}'.",
                    gid
                ),
                ui_path: format!("/gateways/{}/providers", gid),
            });
        }

        for (pname, pcfg) in &gw.providers {
            let start = findings.len();
            check_provider_static(&mut findings, gid, pname, pcfg, config);
            super::cap_unused_provider_findings(gw, pname, &mut findings[start..]);
        }

        let llm_view = LlmConfig::from_gateway_group(gid, gw, &config.llm);
        let enabled_combo_ids: HashSet<String> = gw
            .combos
            .iter()
            .filter(|c| c.enabled)
            .flat_map(|c| std::iter::once(c.id.clone()).chain(c.aliases.iter().cloned()))
            .collect();

        for combo in gw.combos.iter().filter(|c| c.enabled) {
            let c_subj = format!("{}:{}", gid, combo.id);
            let combos_path = format!("/gateways/{}/combos", gid);
            let mut valid_enabled_targets = 0usize;

            for target in &combo.targets {
                let llm_target = target.to_llm_target();
                if let Some(excl) = config_exclusion(&llm_view, &llm_target) {
                    if excl.code != "target_disabled" {
                        findings.push(DoctorFinding {
                            id: format!(
                                "combo_bad_provider:{}:{}:{}",
                                gid, combo.id, target.provider
                            ),
                            severity: DoctorSeverity::Error,
                            area: "combos".to_string(),
                            subject: c_subj.clone(),
                            title: format!(
                                "Combo '{}' target '{}' points to missing/disabled provider '{}'",
                                combo.id, target.model, target.provider
                            ),
                            detail: excl.message,
                            fix: format!(
                                "Enable provider '{}' or update combo '{}' targets in Gateway '{}'.",
                                target.provider, combo.id, gid
                            ),
                            ui_path: combos_path.clone(),
                        });
                    }
                    continue;
                }

                valid_enabled_targets += 1;

                // Cost tracking blind spot check for LLM combos.
                if gw.kind == GatewayKind::Llm
                    && target.combo.is_none()
                    && target.input_cost_per_million == 0.0
                    && target.output_cost_per_million == 0.0
                {
                    let cache_key = format!("{}/{}", target.provider, target.model);
                    if !config.llm.prompt_cache_pricing.contains_key(&cache_key) {
                        findings.push(DoctorFinding {
                            id: format!(
                                "missing_pricing:{}:{}:{}:{}",
                                gid, combo.id, target.provider, target.model
                            ),
                            severity: DoctorSeverity::Warn,
                            area: "pricing".to_string(),
                            subject: format!("{}:{}/{}", c_subj, target.provider, target.model),
                            title: format!(
                                "Pricing missing for '{}/{}' in combo '{}'",
                                target.provider, target.model, combo.id
                            ),
                            detail: "input_cost_per_million and output_cost_per_million are both 0.0 (cost tracking blind spot).".to_string(),
                            fix: format!(
                                "Set token pricing on target '{}/{}' in combo '{}' to enable accurate spend & budget tracking.",
                                target.provider, target.model, combo.id
                            ),
                            ui_path: combos_path.clone(),
                        });
                    }
                }
            }

            if valid_enabled_targets == 1 {
                findings.push(DoctorFinding {
                    id: format!("single_target_no_fallback:{}:{}", gid, combo.id),
                    severity: DoctorSeverity::Warn,
                    area: "combos".to_string(),
                    subject: c_subj.clone(),
                    title: format!("Combo '{}' has only 1 target and no fallback", combo.id),
                    detail: format!(
                        "Combo '{}' in gateway '{}' relies on a single upstream target with no backup failover.",
                        combo.id, gid
                    ),
                    fix: format!(
                        "Add a secondary fallback target (priority 2) to combo '{}' for resilience.",
                        combo.id
                    ),
                    ui_path: combos_path.clone(),
                });
            }

            // Modality bridge fallback model checks.
            for (kind_label, fb) in [
                (
                    "vision_fallback_model",
                    combo.vision_fallback_model.as_deref(),
                ),
                (
                    "audio_fallback_model",
                    combo.audio_fallback_model.as_deref(),
                ),
            ] {
                if let Some(model_ref) = fb.map(str::trim).filter(|s| !s.is_empty()) {
                    if !model_ref.contains('/') && !enabled_combo_ids.contains(model_ref) {
                        findings.push(DoctorFinding {
                            id: format!("missing_bridge_combo:{}:{}:{}", gid, combo.id, model_ref),
                            severity: DoctorSeverity::Error,
                            area: "routing".to_string(),
                            subject: c_subj.clone(),
                            title: format!(
                                "Combo '{}' {} '{}' not found",
                                combo.id, kind_label, model_ref
                            ),
                            detail: format!(
                                "{} references combo '{}', which is missing or disabled in gateway '{}'.",
                                kind_label, model_ref, gid
                            ),
                            fix: format!("Create/enable combo '{}' or update {} on combo '{}'.", model_ref, kind_label, combo.id),
                            ui_path: combos_path.clone(),
                        });
                    }
                }
            }

            // Auto-routing cross-references.
            if let Some(ref auto) = combo.auto {
                match config.gateways.get(&auto.decision_gateway) {
                    None => {
                        findings.push(DoctorFinding {
                            id: format!("auto_missing_decision_gw:{}:{}", gid, combo.id),
                            severity: DoctorSeverity::Error,
                            area: "routing".to_string(),
                            subject: c_subj.clone(),
                            title: format!(
                                "Auto-routing on combo '{}' references missing decision gateway '{}'",
                                combo.id, auto.decision_gateway
                            ),
                            detail: format!(
                                "Combo '{}' auto.decision_gateway='{}' does not exist.",
                                combo.id, auto.decision_gateway
                            ),
                            fix: "Create or select a valid Decision gateway in combo auto-routing settings.".to_string(),
                            ui_path: combos_path.clone(),
                        });
                    }
                    Some(dgw) if !dgw.enabled || dgw.kind != GatewayKind::Decision => {
                        findings.push(DoctorFinding {
                            id: format!("auto_bad_decision_gw:{}:{}", gid, combo.id),
                            severity: DoctorSeverity::Error,
                            area: "routing".to_string(),
                            subject: c_subj.clone(),
                            title: format!(
                                "Auto-routing decision_gateway '{}' must be an enabled Decision group",
                                auto.decision_gateway
                            ),
                            detail: format!(
                                "Gateway '{}' has kind '{:?}' (enabled={}).",
                                auto.decision_gateway, dgw.kind, dgw.enabled
                            ),
                            fix: format!("Enable Decision gateway '{}' or update auto.decision_gateway on combo '{}'.", auto.decision_gateway, combo.id),
                            ui_path: format!("/gateways/{}/overview", auto.decision_gateway),
                        });
                    }
                    Some(dgw) => {
                        let dcombos: HashSet<&str> = dgw
                            .combos
                            .iter()
                            .filter(|c| c.enabled)
                            .flat_map(|c| {
                                std::iter::once(c.id.as_str())
                                    .chain(c.aliases.iter().map(String::as_str))
                            })
                            .collect();
                        if !dcombos.contains(auto.decision_combo.as_str()) {
                            findings.push(DoctorFinding {
                                id: format!("auto_missing_decision_combo:{}:{}", gid, combo.id),
                                severity: DoctorSeverity::Error,
                                area: "routing".to_string(),
                                subject: c_subj.clone(),
                                title: format!(
                                    "Auto-routing decision_combo '{}' missing in '{}'",
                                    auto.decision_combo, auto.decision_gateway
                                ),
                                detail: format!(
                                    "Decision gateway '{}' has no enabled combo '{}'.",
                                    auto.decision_gateway, auto.decision_combo
                                ),
                                fix: format!(
                                    "Create/enable combo '{}' in Decision gateway '{}'.",
                                    auto.decision_combo, auto.decision_gateway
                                ),
                                ui_path: format!("/gateways/{}/combos", auto.decision_gateway),
                            });
                        }
                    }
                }

                for (field, opt_combo) in [
                    ("fast_combo", auto.fast_combo.as_deref()),
                    ("strong_combo", auto.strong_combo.as_deref()),
                ] {
                    if let Some(ref_combo) = opt_combo.map(str::trim).filter(|s| !s.is_empty()) {
                        if !enabled_combo_ids.contains(ref_combo) {
                            findings.push(DoctorFinding {
                                id: format!("auto_missing_combo:{}:{}:{}", gid, combo.id, field),
                                severity: DoctorSeverity::Error,
                                area: "routing".to_string(),
                                subject: c_subj.clone(),
                                title: format!("Auto-routing {} '{}' not found in '{}'", field, ref_combo, gid),
                                detail: format!(
                                    "Combo '{}' auto.{} points to missing/disabled combo '{}'.",
                                    combo.id, field, ref_combo
                                ),
                                fix: format!("Create/enable combo '{}' in gateway '{}' or pick an existing combo.", ref_combo, gid),
                                ui_path: combos_path.clone(),
                            });
                        }
                    }
                }
                for (ridx, rule) in auto.rules.iter().enumerate() {
                    if !enabled_combo_ids.contains(rule.combo.as_str()) {
                        findings.push(DoctorFinding {
                            id: format!("auto_missing_rule_combo:{}:{}:{}", gid, combo.id, ridx),
                            severity: DoctorSeverity::Error,
                            area: "routing".to_string(),
                            subject: c_subj.clone(),
                            title: format!("Auto-routing rule target '{}' not found in '{}'", rule.combo, gid),
                            detail: format!(
                                "Auto-routing rule #{} on combo '{}' points to missing/disabled combo '{}'.",
                                ridx + 1, combo.id, rule.combo
                            ),
                            fix: format!("Create/enable combo '{}' or update auto-routing rule #{}.", rule.combo, ridx + 1),
                            ui_path: combos_path.clone(),
                        });
                    }
                }
            }
        }
    }

    // Add positive `ok` summary markers for clean core static areas so the report clearly shows healthy checks.
    for (area, title, ui_path) in [
        (
            "env",
            "All $ENV credential references resolve cleanly",
            "/config/settings",
        ),
        (
            "providers",
            "All enabled providers have credentials configured",
            "/gateways",
        ),
        (
            "oauth",
            "OAuth pools and encryption key checks passed",
            "/access/oauth-pools",
        ),
        (
            "routing",
            "Auto-routing, decision, and bridge references are consistent",
            "/gateways",
        ),
        (
            "pricing",
            "All LLM combo targets have pricing configured",
            "/gateways",
        ),
    ] {
        if !initial_count_before_ok(&findings, area) {
            findings.push(DoctorFinding {
                id: format!("static_ok:{}", area),
                severity: DoctorSeverity::Ok,
                area: area.to_string(),
                subject: gateway_filter.unwrap_or("global").to_string(),
                title: title.to_string(),
                detail:
                    "Static configuration inspection found zero warnings or errors in this area."
                        .to_string(),
                fix: String::new(),
                ui_path: ui_path.to_string(),
            });
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_logs::LiveLogHub;
    use crate::metrics::GatewayMetrics;
    use crate::oauth::crypto::OAuthCipher;
    use crate::storage::{OAuthConnectionRow, Storage, OAUTH_STATE_NEEDS_REAUTH};
    use std::sync::Arc;

    fn test_oauth(cfg: &GatewayConfig, key: Option<[u8; 32]>) -> Arc<OAuthManager> {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let metrics = Arc::new(GatewayMetrics::new());
        let logs = Arc::new(LiveLogHub::new());
        let mgr = OAuthManager::new(cfg, storage, metrics, logs);
        if let Some(k) = key {
            mgr.with_cipher_key(k)
        } else {
            mgr
        }
    }

    #[test]
    fn static_checks_catch_all_config_and_oauth_issues() {
        let raw_toml = r#"
[oauth_pools.g_oauth]
grant = "authorization_code"
client_id = "$OG_DOCTOR_MISSING_CID"
enabled = true

[gateways.llm]
kind = "llm"

[gateways.llm.providers.disabled_prov]
format = "openai"
enabled = false

[gateways.llm.providers.empty_prov]
format = "openai"
api_key = "$OG_DOCTOR_MISSING_API_KEY"
enabled = true

[gateways.llm.providers.ok_prov]
format = "openai"
enabled = true
[[gateways.llm.providers.ok_prov.api_keys]]
label = "k1"
key = "sk-valid-123456"

[[gateways.llm.combos]]
id = "broken_combo"
strategy = "priority"
[[gateways.llm.combos.targets]]
provider = "disabled_prov"
model = "gpt-4o"
priority = 1
[gateways.llm.combos.auto]
decision_gateway = "missing_dec"
decision_combo = "dec"
fast_combo = "no_such_fast"

[[gateways.llm.combos]]
id = "solo_combo"
strategy = "priority"
[[gateways.llm.combos.targets]]
provider = "ok_prov"
model = "gpt-4o-mini"
priority = 1

[gateways.live]
kind = "live"

[gateways.rerank]
kind = "rerank"
[gateways.rerank.providers.dec_rr]
format = "decision"
decision_gateway = "missing_decision"
api_key = "k"
"#;
        let cfg: GatewayConfig =
            toml::from_str(raw_toml).expect("raw TOML parses without validate");
        let oauth = test_oauth(&cfg, None);
        let findings = run_static_checks(&cfg, &oauth, None);
        let ids: HashSet<&str> = findings.iter().map(|f| f.id.as_str()).collect();

        assert!(ids
            .iter()
            .any(|i| i.starts_with("env_unset:llm:empty_prov")));
        assert!(ids
            .iter()
            .any(|i| i.starts_with("env_unset:oauth_pool:g_oauth")));
        assert!(ids.contains("oauth_empty_pool:g_oauth"));
        assert!(ids.contains("combo_bad_provider:llm:broken_combo:disabled_prov"));
        assert!(ids.contains("auto_missing_decision_gw:llm:broken_combo"));
        assert!(ids.contains("auto_missing_combo:llm:broken_combo:fast_combo"));
        assert!(ids.contains("single_target_no_fallback:llm:solo_combo"));
        assert!(ids.contains("missing_pricing:llm:solo_combo:ok_prov:gpt-4o-mini"));
        assert!(ids.contains("group_no_providers:live"));
        assert!(ids.contains("rerank_missing_decision_gw:rerank:dec_rr"));
    }

    #[test]
    fn static_checks_detect_needs_reauth_oauth_connection_and_zero_keys() {
        let raw_toml = r#"
[oauth_pools.g_oauth]
grant = "authorization_code"
enabled = true

[gateways.llm]
kind = "llm"

[gateways.llm.providers.zero]
format = "openai"
enabled = true
"#;
        let cfg: GatewayConfig = toml::from_str(raw_toml).unwrap();

        let key = [0x11u8; 32];
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let cipher = OAuthCipher::from_key_bytes(key).unwrap();
        let ct = cipher.encrypt(b"{}", b"g_oauth:c1").unwrap();
        storage
            .upsert_oauth_connection(&OAuthConnectionRow {
                id: "c1".into(),
                pool_id: "g_oauth".into(),
                owner: None,
                label: Some("acct-1".into()),
                subject: None,
                email: None,
                scopes: vec![],
                state: OAUTH_STATE_NEEDS_REAUTH.into(),
                enabled: true,
                token_preview: "tok…1234".into(),
                secret_ciphertext: ct,
                issued_at: None,
                expires_at: None,
                last_refreshed_at: None,
                last_used_at: None,
                use_count: 0,
                last_error: Some("invalid_grant".into()),
                metadata: serde_json::json!({}),
                created_at: "2026-12-06T00:00:00Z".into(),
                updated_at: "2026-12-06T00:00:00Z".into(),
            })
            .unwrap();

        let metrics = Arc::new(GatewayMetrics::new());
        let logs = Arc::new(LiveLogHub::new());
        let oauth = OAuthManager::new(&cfg, storage, metrics, logs).with_cipher_key(key);

        let findings = run_static_checks(&cfg, &oauth, None);
        assert!(findings.iter().any(|f| f.id == "no_keys:llm:zero"));
        assert!(findings
            .iter()
            .any(|f| f.id == "oauth_all_needs_reauth:g_oauth"));
    }
}
