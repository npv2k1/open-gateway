//! Bounded-concurrency live diagnostic probes reusing existing router/OAuth clients.

use super::{DoctorFinding, DoctorSeverity};
use crate::config::{GatewayKind, MasterAccessTokenConfig};
use crate::gateways::GatewayRuntime;
use crate::llm::handle_chat_completions_with_path;
use crate::llm::route_preview::{preview, SampleRequest};
use crate::llm::types::ProviderProbeOutcome;
use crate::llm::LlmRouter;
use crate::AppState;
use axum::http::HeaderMap;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const PROBE_CONCURRENCY: usize = 4;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Map upstream HTTP / transport failure signatures to concrete user-facing fix instructions.
pub fn map_failure_to_fix(
    status_code: Option<u16>,
    outcome: Option<ProviderProbeOutcome>,
    error_msg: &str,
    is_pool_key: bool,
    discovered_models: Option<&[String]>,
) -> (DoctorSeverity, String, String) {
    let lower = error_msg.to_ascii_lowercase();

    if lower.contains("invalid_grant")
        || lower.contains("needs_reauth")
        || lower.contains("re-auth")
    {
        return (
            DoctorSeverity::Error,
            "OAuth credential expired or revoked (invalid_grant)".to_string(),
            "Open OAuth Pools and click Reconnect to re-authorize this connection.".to_string(),
        );
    }

    if matches!(status_code, Some(401 | 403))
        || matches!(outcome, Some(ProviderProbeOutcome::Rejected))
    {
        let location = if is_pool_key {
            "Key Pools"
        } else {
            "the provider's API keys"
        };
        return (
            DoctorSeverity::Error,
            format!(
                "Authentication rejected upstream (HTTP {})",
                status_code.unwrap_or(401)
            ),
            format!(
                "Key appears invalid or revoked — replace or disable it in {}.",
                location
            ),
        );
    }

    if status_code == Some(404)
        || (lower.contains("model")
            && (lower.contains("not found") || lower.contains("does not exist")))
    {
        let suggestion_suffix = match discovered_models {
            Some(models) if !models.is_empty() => {
                let sample: Vec<&str> = models.iter().take(5).map(String::as_str).collect();
                format!(" Pick one of: {}", sample.join(", "))
            }
            _ => String::new(),
        };
        return (
            DoctorSeverity::Error,
            "Upstream model not found (HTTP 404)".to_string(),
            format!(
                "Update the combo target model to an available upstream model id.{}",
                suggestion_suffix
            ),
        );
    }

    if status_code == Some(429)
        || matches!(outcome, Some(ProviderProbeOutcome::RateLimited))
        || lower.contains("rate limit")
        || lower.contains("quota")
    {
        return (
            DoctorSeverity::Warn,
            "Upstream rate-limited or quota reached (HTTP 429)".to_string(),
            "Add more API keys to rotate load or configure a fallback target on your combos."
                .to_string(),
        );
    }

    if matches!(
        outcome,
        Some(ProviderProbeOutcome::Timeout | ProviderProbeOutcome::NetworkError)
    ) || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connect")
        || lower.contains("dns")
    {
        return (
            DoctorSeverity::Error,
            "Upstream connection or timeout error".to_string(),
            "Verify the provider's base_url, upstream service health, and outbound network connectivity."
                .to_string(),
        );
    }

    if matches!(outcome, Some(ProviderProbeOutcome::MissingCredential)) {
        return (
            DoctorSeverity::Error,
            "Credential missing or $ENV variable unset".to_string(),
            "Export the referenced $ENV variable or configure a valid API key.".to_string(),
        );
    }

    (
        DoctorSeverity::Error,
        format!(
            "Upstream check failed{}",
            status_code
                .map(|c| format!(" (HTTP {})", c))
                .unwrap_or_default()
        ),
        format!(
            "Inspect provider configuration and error details: {}",
            error_msg
        ),
    )
}

#[derive(Clone)]
struct DiscoveredModelsCache {
    entries: Arc<Mutex<HashMap<(String, String), Vec<String>>>>,
}

impl DiscoveredModelsCache {
    fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn get_models(
        &self,
        gid: &str,
        router: &LlmRouter,
        provider: &str,
    ) -> Option<Vec<String>> {
        let key = (gid.to_string(), provider.to_string());
        if let Some(cached) = self.entries.lock().await.get(&key).cloned() {
            return Some(cached);
        }
        let max_attempts = router
            .config()
            .providers
            .get(provider)
            .map(|p| p.api_keys.len().clamp(1, 4))
            .unwrap_or(1);
        let mut best_models = Vec::new();
        for _ in 0..max_attempts {
            let Ok(res) =
                tokio::time::timeout(PROBE_TIMEOUT, router.discover_provider_models(provider))
                    .await
            else {
                break;
            };
            if !res.models.is_empty() {
                best_models = res.models.clone();
            }
            if res.error.is_none() {
                break;
            }
        }
        self.entries.lock().await.insert(key, best_models.clone());
        Some(best_models)
    }
}

enum ProbeJob {
    Provider {
        gid: String,
        rt: Arc<GatewayRuntime>,
        provider: String,
    },
    OAuthPool {
        pool_id: String,
    },
    Combo {
        gid: String,
        rt: Arc<GatewayRuntime>,
        combo_id: String,
    },
}

pub async fn run_live_probes(state: &AppState, gateway_filter: Option<&str>) -> Vec<DoctorFinding> {
    let mut jobs: Vec<ProbeJob> = Vec::new();

    for (gid, rt) in state.gateways.iter() {
        if let Some(filter) = gateway_filter {
            if gid != filter {
                continue;
            }
        }
        if !rt.config.enabled || rt.config.implicit_default {
            continue;
        }

        for (pname, pcfg) in &rt.config.providers {
            if !pcfg.enabled {
                continue;
            }
            let has_key = pcfg
                .api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || pcfg.api_keys.iter().any(|k| k.enabled)
                || pcfg.api_key_pool.is_some();
            if has_key {
                jobs.push(ProbeJob::Provider {
                    gid: gid.clone(),
                    rt: rt.clone(),
                    provider: pname.clone(),
                });
            }
        }

        if rt.config.kind == GatewayKind::Llm {
            for combo in rt.config.combos.iter().filter(|c| c.enabled) {
                jobs.push(ProbeJob::Combo {
                    gid: gid.clone(),
                    rt: rt.clone(),
                    combo_id: combo.id.clone(),
                });
            }
        }
    }

    for (pool_id, pool_cfg) in &state.config.oauth_pools {
        if pool_cfg.enabled {
            jobs.push(ProbeJob::OAuthPool {
                pool_id: pool_id.clone(),
            });
        }
    }

    let pools_cfg = &state.config.api_key_pools;
    let oauth_mgr = &state.oauth;
    let model_cache = DiscoveredModelsCache::new();

    let per_job_results: Vec<Vec<DoctorFinding>> = stream::iter(jobs)
        .map(|job| {
            let model_cache = model_cache.clone();
            async move {
                match job {
                    ProbeJob::Provider { gid, rt, provider } => {
                        let mut findings = probe_provider(&gid, &rt, &provider, pools_cfg).await;
                        super::cap_unused_provider_findings(&rt.config, &provider, &mut findings);
                        findings
                    }
                    ProbeJob::OAuthPool { pool_id } => probe_oauth_pool(oauth_mgr, &pool_id).await,
                    ProbeJob::Combo { gid, rt, combo_id } => {
                        probe_chat_combo(&gid, &rt, &combo_id, &model_cache).await
                    }
                }
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .collect()
        .await;

    per_job_results.into_iter().flatten().collect()
}

async fn with_timeout<F, T>(fut: F) -> Result<T, ()>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| ())
}

async fn probe_provider(
    gid: &str,
    rt: &Arc<GatewayRuntime>,
    provider: &str,
    pools: &HashMap<String, crate::config::ApiKeyPool>,
) -> Vec<DoctorFinding> {
    let prov_ui_path = if rt
        .config
        .providers
        .get(provider)
        .and_then(|p| p.api_key_pool.as_ref())
        .is_some()
    {
        "/access/key-pools".to_string()
    } else {
        format!("/gateways/{}/providers", gid)
    };
    let is_pool = prov_ui_path == "/access/key-pools";

    let Ok(Some(results)) = with_timeout(rt.llm.test_provider_keys(provider, pools, None)).await
    else {
        return vec![DoctorFinding {
            id: format!("probe_timeout:{}:{}", gid, provider),
            severity: DoctorSeverity::Error,
            area: "providers".to_string(),
            subject: format!("{}:{}", gid, provider),
            title: format!("Provider '{}' probe timed out (>15s)", provider),
            detail: "Upstream key health check exceeded the 15s probe timeout.".to_string(),
            fix: "Check base_url and network connectivity for this provider.".to_string(),
            ui_path: prov_ui_path,
        }];
    };

    let mut out = Vec::new();
    for entry in results {
        let key_desc = format!(
            "Key #{} ({}, {}) of provider '{}'",
            entry.key.key_index + 1,
            entry.key.label,
            entry.key.key_hint,
            provider
        );
        if entry.result.ok {
            out.push(DoctorFinding {
                id: format!("probe_key_ok:{}:{}:{}", gid, provider, entry.key.key_index),
                severity: DoctorSeverity::Ok,
                area: "providers".to_string(),
                subject: format!("{}:{}:{}", gid, provider, entry.key.key_hint),
                title: format!("{} is healthy ({:.0}ms)", key_desc, entry.result.latency_ms),
                detail: entry.result.message,
                fix: String::new(),
                ui_path: prov_ui_path.clone(),
            });
        } else {
            let (sev, short_title, fix) = map_failure_to_fix(
                entry.result.status_code,
                Some(entry.outcome),
                &entry.result.message,
                is_pool,
                None,
            );
            out.push(DoctorFinding {
                id: format!(
                    "probe_key_fail:{}:{}:{}",
                    gid, provider, entry.key.key_index
                ),
                severity: sev,
                area: "providers".to_string(),
                subject: format!("{}:{}:{}", gid, provider, entry.key.key_hint),
                title: format!("{}: {}", key_desc, short_title),
                detail: entry.result.message,
                fix,
                ui_path: prov_ui_path.clone(),
            });
        }
    }
    out
}

async fn probe_oauth_pool(oauth: &crate::oauth::OAuthManager, pool_id: &str) -> Vec<DoctorFinding> {
    let pool_path = format!("/access/oauth-pools/{}", pool_id);
    match with_timeout(oauth.test_pool(pool_id)).await {
        Err(_) => vec![DoctorFinding {
            id: format!("probe_oauth_timeout:{}", pool_id),
            severity: DoctorSeverity::Error,
            area: "oauth".to_string(),
            subject: pool_id.to_string(),
            title: format!("OAuth pool '{}' probe timed out (>15s)", pool_id),
            detail: "OAuth token acquisition/userinfo check exceeded 15s.".to_string(),
            fix: "Check token_url / network connectivity for this OAuth pool.".to_string(),
            ui_path: pool_path,
        }],
        Ok(Ok(res)) if res.ok => vec![DoctorFinding {
            id: format!("probe_oauth_ok:{}", pool_id),
            severity: DoctorSeverity::Ok,
            area: "oauth".to_string(),
            subject: pool_id.to_string(),
            title: format!("OAuth pool '{}' connected", pool_id),
            detail: res.message,
            fix: String::new(),
            ui_path: pool_path,
        }],
        Ok(Ok(res)) => {
            let (sev, short_title, fix) =
                map_failure_to_fix(res.status, None, &res.message, false, None);
            vec![DoctorFinding {
                id: format!("probe_oauth_fail:{}", pool_id),
                severity: sev,
                area: "oauth".to_string(),
                subject: pool_id.to_string(),
                title: format!("OAuth pool '{}': {}", pool_id, short_title),
                detail: res.message,
                fix,
                ui_path: pool_path,
            }]
        }
        Ok(Err(e)) => {
            let msg = e.to_string();
            let (sev, short_title, fix) = map_failure_to_fix(None, None, &msg, false, None);
            vec![DoctorFinding {
                id: format!("probe_oauth_err:{}", pool_id),
                severity: sev,
                area: "oauth".to_string(),
                subject: pool_id.to_string(),
                title: format!("OAuth pool '{}': {}", pool_id, short_title),
                detail: msg,
                fix,
                ui_path: pool_path,
            }]
        }
    }
}

async fn probe_chat_combo(
    gid: &str,
    rt: &Arc<GatewayRuntime>,
    combo_id: &str,
    model_cache: &DiscoveredModelsCache,
) -> Vec<DoctorFinding> {
    let combo_ui = format!("/gateways/{}/combos", gid);
    let subj = format!("{}:{}", gid, combo_id);

    let health_before = rt.llm.health_snapshot();
    let cooling: HashSet<(String, String)> = health_before
        .iter()
        .filter(|h| h.cooldown_remaining_secs > 0)
        .map(|h| (h.provider.clone(), h.target_model.clone()))
        .collect();

    let rp = preview(
        rt.llm.config(),
        "doctor",
        &SampleRequest {
            gateway: Some(gid.to_string()),
            model: combo_id.to_string(),
            ingress: "openai".to_string(),
            tools: false,
            image: false,
            audio: false,
        },
        &|p, m| cooling.contains(&(p.to_string(), m.to_string())),
    );
    let Ok(rp) = rp else {
        return Vec::new();
    };
    if let Some(err) = rp.error {
        return vec![DoctorFinding {
            id: format!("combo_preview_err:{}:{}", gid, combo_id),
            severity: DoctorSeverity::Error,
            area: "combos".to_string(),
            subject: subj,
            title: format!("Combo '{}' has no routable targets", combo_id),
            detail: err,
            fix: format!(
                "Check targets and providers configured for combo '{}'.",
                combo_id
            ),
            ui_path: combo_ui,
        }];
    }
    let eligible_targets: Vec<(String, String)> = rp
        .targets
        .iter()
        .filter(|t| t.eligible)
        .map(|t| (t.provider.clone(), t.model.clone()))
        .collect();
    if eligible_targets.is_empty() {
        return Vec::new();
    }

    let before_map: HashMap<(String, String), u64> = health_before
        .iter()
        .filter(|h| h.model_id == combo_id)
        .map(|h| {
            (
                (h.provider.clone(), h.target_model.clone()),
                h.total_failures,
            )
        })
        .collect();

    let body = serde_json::to_vec(&json!({
        "model": combo_id,
        "messages": [{ "role": "user", "content": "Reply OK" }],
        "max_tokens": 1,
        "stream": false
    }))
    .unwrap_or_default();

    let open_master = MasterAccessTokenConfig {
        enabled: false,
        tokens: Vec::new(),
        ..Default::default()
    };
    let mut headers = HeaderMap::new();
    headers.insert("x-og-cache", axum::http::HeaderValue::from_static("bypass"));
    let started = Instant::now();
    let resp = match with_timeout(handle_chat_completions_with_path(
        &rt.llm,
        &open_master,
        Some("/v1/chat/completions"),
        headers,
        axum::body::Bytes::from(body),
    ))
    .await
    {
        Ok(r) => r,
        Err(_) => {
            return vec![DoctorFinding {
                id: format!("combo_timeout:{}:{}", gid, combo_id),
                severity: DoctorSeverity::Error,
                area: "combos".to_string(),
                subject: subj,
                title: format!("Combo '{}' checkup request timed out (>15s)", combo_id),
                detail: "Tiny chat probe (max_tokens=1) exceeded 15s.".to_string(),
                fix: "Inspect upstream target latency or timeout_seconds settings.".to_string(),
                ui_path: combo_ui,
            }];
        }
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = resp.status();
    let hdr_provider = resp
        .headers()
        .get("x-open-gateway-provider")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let hdr_model = resp
        .headers()
        .get("x-open-gateway-model")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let fallbacks: u32 = resp
        .headers()
        .get("x-open-gateway-fallbacks")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let health_after = rt.llm.health_snapshot();
    let mut out = Vec::new();

    if status.is_success() {
        let served = match (&hdr_provider, &hdr_model) {
            (Some(p), Some(m)) => format!("{}/{}", p, m),
            _ => "upstream".to_string(),
        };

        // Report any target that failed during failover (e.g. a 404 model before failing over).
        if fallbacks > 0 {
            for snap in health_after.iter().filter(|h| h.model_id == combo_id) {
                let prev_fail = before_map
                    .get(&(snap.provider.clone(), snap.target_model.clone()))
                    .copied()
                    .unwrap_or(0);
                if snap.total_failures > prev_fail {
                    let err_txt = snap.last_error.as_deref().unwrap_or("");
                    let discovered = if snap.last_status == Some(404)
                        || err_txt.to_ascii_lowercase().contains("not found")
                    {
                        model_cache.get_models(gid, &rt.llm, &snap.provider).await
                    } else {
                        None
                    };
                    let (sev, short_title, fix) = map_failure_to_fix(
                        snap.last_status,
                        None,
                        err_txt,
                        false,
                        discovered.as_deref(),
                    );
                    out.push(DoctorFinding {
                        id: format!(
                            "combo_failover_target:{}:{}:{}:{}",
                            gid, combo_id, snap.provider, snap.target_model
                        ),
                        severity: if sev == DoctorSeverity::Error {
                            DoctorSeverity::Warn
                        } else {
                            sev
                        },
                        area: "combos".to_string(),
                        subject: format!("{}:{}/{}", subj, snap.provider, snap.target_model),
                        title: format!(
                            "Combo '{}' primary target '{}/{}' failed during probe: {}",
                            combo_id, snap.provider, snap.target_model, short_title
                        ),
                        detail: format!(
                            "Failover recovered via '{}' ({} fallback(s)), error: {}",
                            served, fallbacks, err_txt
                        ),
                        fix,
                        ui_path: combo_ui.clone(),
                    });
                }
            }
        }

        out.push(DoctorFinding {
            id: format!("combo_ok:{}:{}", gid, combo_id),
            severity: DoctorSeverity::Ok,
            area: "combos".to_string(),
            subject: subj,
            title: if fallbacks > 0 {
                format!(
                    "Combo '{}' succeeded via failover to {} ({}ms)",
                    combo_id, served, latency_ms
                )
            } else {
                format!(
                    "Combo '{}' served by {} ({}ms)",
                    combo_id, served, latency_ms
                )
            },
            detail: format!(
                "served_target={}, fallbacks={}, latency_ms={}",
                served, fallbacks, latency_ms
            ),
            fix: String::new(),
            ui_path: combo_ui,
        });
        return out;
    }

    // Request failed overall: inspect body & new failure snapshots for targeted suggestions.
    let body_bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
        .await
        .unwrap_or_default();
    let err_json: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
    let body_msg = err_json
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(&body_bytes).into_owned());

    let mut reported_specific = false;
    for snap in health_after.iter().filter(|h| h.model_id == combo_id) {
        let prev_fail = before_map
            .get(&(snap.provider.clone(), snap.target_model.clone()))
            .copied()
            .unwrap_or(0);
        if snap.total_failures > prev_fail {
            reported_specific = true;
            let err_txt = snap.last_error.as_deref().unwrap_or(&body_msg);
            let discovered = if snap.last_status == Some(404)
                || err_txt.to_ascii_lowercase().contains("not found")
            {
                model_cache.get_models(gid, &rt.llm, &snap.provider).await
            } else {
                None
            };
            let (sev, short_title, fix) = map_failure_to_fix(
                snap.last_status.or(Some(status.as_u16())),
                None,
                err_txt,
                false,
                discovered.as_deref(),
            );
            out.push(DoctorFinding {
                id: format!(
                    "combo_target_fail:{}:{}:{}:{}",
                    gid, combo_id, snap.provider, snap.target_model
                ),
                severity: sev,
                area: "combos".to_string(),
                subject: format!("{}:{}/{}", subj, snap.provider, snap.target_model),
                title: format!(
                    "Combo '{}' target '{}/{}': {}",
                    combo_id, snap.provider, snap.target_model, short_title
                ),
                detail: err_txt.to_string(),
                fix,
                ui_path: combo_ui.clone(),
            });
        }
    }

    if !reported_specific {
        let mut discovered = None;
        if status.as_u16() == 404 || body_msg.to_ascii_lowercase().contains("not found") {
            if let Some((p, _)) = eligible_targets.first() {
                discovered = model_cache.get_models(gid, &rt.llm, p).await;
            }
        }
        let (sev, short_title, fix) = map_failure_to_fix(
            Some(status.as_u16()),
            None,
            &body_msg,
            false,
            discovered.as_deref(),
        );
        out.push(DoctorFinding {
            id: format!("combo_fail:{}:{}", gid, combo_id),
            severity: sev,
            area: "combos".to_string(),
            subject: subj,
            title: format!("Combo '{}': {}", combo_id, short_title),
            detail: body_msg,
            fix,
            ui_path: combo_ui,
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_failure_signatures_to_actionable_fixes() {
        let (s401, t401, f401) = map_failure_to_fix(
            Some(401),
            Some(ProviderProbeOutcome::Rejected),
            "Unauthorized",
            true,
            None,
        );
        assert_eq!(s401, DoctorSeverity::Error);
        assert!(t401.contains("401"));
        assert!(f401.contains("Key Pools"));

        let suggested = vec!["gpt-4o-mini".to_string(), "gpt-4.1".to_string()];
        let (s404, t404, f404) = map_failure_to_fix(
            Some(404),
            None,
            "model gpt-x not found",
            false,
            Some(&suggested),
        );
        assert_eq!(s404, DoctorSeverity::Error);
        assert!(t404.contains("404"));
        assert!(f404.contains("gpt-4o-mini"));
        assert!(f404.contains("gpt-4.1"));

        let (s429, _, f429) = map_failure_to_fix(
            Some(429),
            Some(ProviderProbeOutcome::RateLimited),
            "Too many requests",
            false,
            None,
        );
        assert_eq!(s429, DoctorSeverity::Warn);
        assert!(f429.contains("more API keys"));

        let (sto, _, fto) = map_failure_to_fix(
            None,
            Some(ProviderProbeOutcome::Timeout),
            "operation timed out",
            false,
            None,
        );
        assert_eq!(sto, DoctorSeverity::Error);
        assert!(fto.contains("base_url"));

        let (sig, _, fig) =
            map_failure_to_fix(Some(400), None, "error: invalid_grant", false, None);
        assert_eq!(sig, DoctorSeverity::Error);
        assert!(fig.contains("Reconnect"));
    }
}
