//! Gateway Doctor: one-click static & live diagnostic checkup with concrete fixes.

pub mod live_probes;
pub mod static_checks;

use crate::config::GatewayConfig;
use crate::live_logs::now_iso;
use crate::llm::key_balancer::mask_key;
use crate::llm::resolve_env_value;
use crate::AppState;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::RwLock;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorSeverity {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorFinding {
    pub id: String,
    pub severity: DoctorSeverity,
    pub area: String,
    pub subject: String,
    pub title: String,
    pub detail: String,
    pub fix: String,
    pub ui_path: String,
}

fn cap_unused_provider_findings(
    gateway: &crate::config::GatewayGroupConfig,
    provider: &str,
    findings: &mut [DoctorFinding],
) {
    let used = gateway
        .combos
        .iter()
        .filter(|combo| combo.enabled)
        .flat_map(|combo| &combo.targets)
        .any(|target| target.enabled && target.provider == provider);
    if !used {
        for finding in findings {
            finding.severity = finding.severity.min(DoctorSeverity::Warn);
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorSummary {
    pub ok: usize,
    pub warn: usize,
    pub error: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub started_at: String,
    pub duration_ms: u64,
    pub score: u8,
    pub summary: DoctorSummary,
    pub findings: Vec<DoctorFinding>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct DoctorRunRequest {
    #[serde(default = "default_true")]
    pub live: bool,
    #[serde(default)]
    pub gateway: Option<String>,
}

impl Default for DoctorRunRequest {
    fn default() -> Self {
        Self {
            live: true,
            gateway: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct DoctorService {
    last_report: RwLock<Option<DoctorReport>>,
}

impl DoctorService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_report(&self) -> Option<DoctorReport> {
        self.last_report.read().ok().and_then(|guard| guard.clone())
    }

    pub async fn run(&self, state: &AppState, req: DoctorRunRequest) -> DoctorReport {
        let started_at = now_iso();
        let started = Instant::now();
        let gw_filter = req
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut findings = static_checks::run_static_checks(&state.config, &state.oauth, gw_filter);

        for name in state.config.hosts.keys() {
            if gw_filter.is_some_and(|id| {
                !state.config.gateways.get(id).is_some_and(|g| {
                    g.providers
                        .values()
                        .any(|p| p.host.as_deref() == Some(name))
                })
            }) {
                continue;
            }
            let status = state
                .llm
                .selector()
                .hosts
                .get(name)
                .map_or(crate::hosts::Status::Unpinned, |t| t.status());
            let down = status == crate::hosts::Status::Connected
                && state
                    .llm
                    .selector()
                    .hosts
                    .get(name)
                    .is_some_and(|t| !t.monitor.ollama_up());
            let ready = status == crate::hosts::Status::Connected && !down;
            findings.push(DoctorFinding {
                id: format!("compute_host.{name}"),
                severity: if ready {
                    DoctorSeverity::Ok
                } else {
                    DoctorSeverity::Warn
                },
                area: "compute_hosts".into(),
                subject: name.clone(),
                title: format!("Compute host {name}"),
                detail: if down {
                    "SSH connected. Ollama is unavailable.".into()
                } else {
                    format!("SSH tunnel {status:?}")
                },
                fix: if ready {
                    String::new()
                } else {
                    "Verify the SSH fingerprint, credential and Ollama endpoint in Settings.".into()
                },
                ui_path: "/observe/compute-hosts".into(),
            });
        }
        if req.live {
            let live_findings = live_probes::run_live_probes(state, gw_filter).await;
            findings.extend(live_findings);
        }

        let secrets = collect_known_secrets(&state.config);
        for f in &mut findings {
            f.title = scrub_text(&f.title, &secrets);
            f.detail = scrub_text(&f.detail, &secrets);
            f.fix = scrub_text(&f.fix, &secrets);
            f.subject = scrub_text(&f.subject, &secrets);
        }

        // Sort: errors first, then warns, then ok; stabilize by area + id.
        findings.sort_by(|a, b| {
            severity_rank(b.severity)
                .cmp(&severity_rank(a.severity))
                .then_with(|| a.area.cmp(&b.area))
                .then_with(|| a.subject.cmp(&b.subject))
                .then_with(|| a.id.cmp(&b.id))
        });

        let summary = summarize(&findings);
        let score = compute_health_score(&summary);
        let report = DoctorReport {
            started_at,
            duration_ms: started.elapsed().as_millis() as u64,
            score,
            summary,
            findings,
        };

        if let Ok(mut guard) = self.last_report.write() {
            *guard = Some(report.clone());
        }
        report
    }
}

fn severity_rank(s: DoctorSeverity) -> u8 {
    match s {
        DoctorSeverity::Ok => 0,
        DoctorSeverity::Warn => 1,
        DoctorSeverity::Error => 2,
    }
}

pub fn summarize(findings: &[DoctorFinding]) -> DoctorSummary {
    let mut s = DoctorSummary::default();
    for f in findings {
        match f.severity {
            DoctorSeverity::Ok => s.ok += 1,
            DoctorSeverity::Warn => s.warn += 1,
            DoctorSeverity::Error => s.error += 1,
        }
    }
    s
}

pub fn compute_health_score(summary: &DoctorSummary) -> u8 {
    let penalty = (summary.error as i32 * 20) + (summary.warn as i32 * 7);
    (100 - penalty).clamp(0, 100) as u8
}

/// Gather all resolved configured API keys, pool keys, master tokens, and OAuth client secrets
/// so no finding can ever accidentally leak raw credential values.
pub fn collect_known_secrets(config: &GatewayConfig) -> Vec<String> {
    let mut set = HashSet::new();

    let mut push_raw = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.len() >= 6 && !trimmed.starts_with('$') {
            set.insert(trimmed.to_string());
        }
        if let Some(resolved) = resolve_env_value(trimmed) {
            if resolved.len() >= 6 {
                set.insert(resolved);
            }
        }
    };

    for tok in &config.master_access_token.tokens {
        push_raw(tok);
    }
    for p in config.llm.providers.values() {
        if let Some(ref k) = p.api_key {
            push_raw(k);
        }
        for entry in &p.api_keys {
            push_raw(&entry.key);
        }
    }
    for gw in config.gateways.values() {
        for p in gw.providers.values() {
            if let Some(ref k) = p.api_key {
                push_raw(k);
            }
            for entry in &p.api_keys {
                push_raw(&entry.key);
            }
        }
    }
    for pool in config.api_key_pools.values() {
        for entry in &pool.keys {
            push_raw(&entry.key);
        }
    }
    for pool in config.oauth_pools.values() {
        if let Some(ref cs) = pool.client_secret {
            push_raw(cs);
        }
    }

    let mut list: Vec<String> = set.into_iter().collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.len()));
    list
}

pub fn scrub_text(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for sec in secrets {
        if out.contains(sec.as_str()) {
            out = out.replace(sec.as_str(), &mask_key(sec));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_score_and_scrubs_secrets() {
        assert_eq!(
            compute_health_score(&DoctorSummary {
                ok: 5,
                warn: 0,
                error: 0
            }),
            100
        );
        assert_eq!(
            compute_health_score(&DoctorSummary {
                ok: 3,
                warn: 2,
                error: 1
            }),
            66
        );
        assert_eq!(
            compute_health_score(&DoctorSummary {
                ok: 0,
                warn: 10,
                error: 10
            }),
            0
        );

        let mut cfg = GatewayConfig::default();
        cfg.llm.providers.insert(
            "oa".into(),
            crate::config::LlmProviderConfig {
                host: None,
                format: crate::config::ProviderFormat::Openai,
                base_url: "https://api.openai.com/v1".into(),
                account_id: None,
                api_key: Some("sk-super-secret-value-9988".into()),
                api_key_limits: Default::default(),
                api_keys: vec![],
                key_strategy: Default::default(),
                api_key_pool: None,
                oauth_pool: None,
                auth_header: None,
                auth_prefix: None,
                headers: Default::default(),
                code_assist: false,
                native_tools: Vec::new(),
                api_revision: None,
                poll_interval_ms: None,
                max_poll_timeout_seconds: None,
                timeout_seconds: None,
                description: None,
                enabled: true,
            },
        );
        let secrets = collect_known_secrets(&cfg);
        let cleaned = scrub_text("Failed using sk-super-secret-value-9988 upstream", &secrets);
        assert!(!cleaned.contains("super-secret-value"));
        assert!(cleaned.contains("sk-s…9988"));
    }
}
