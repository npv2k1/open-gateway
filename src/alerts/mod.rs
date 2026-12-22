//! Alerts & Notifications manager: dedupe, cooldown, state tracking, push + poll evaluation.

pub mod delivery;
pub mod evaluator;

use crate::config::{AlertChannelConfig, AlertRuleKind, AlertsConfig, GatewayConfig};
use crate::gateways::GatewayRegistry;
use crate::live_logs::now_iso;
use crate::llm::LlmRouter;
use crate::storage::{NewAlertEvent, Storage};
use delivery::{deliver_to_channel, ChannelDeliveryResult, DeliveryPayload};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertStatus {
    Firing,
    Resolved,
}

impl AlertStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Firing => "firing",
            Self::Resolved => "resolved",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AlertEventInput {
    pub kind: AlertRuleKind,
    pub status: AlertStatus,
    pub subject: String,
    pub message: String,
    pub details: Value,
    /// Optional explicit channel list (for rules evaluated per-rule such as quota_threshold).
    pub target_channels: Option<Vec<String>>,
    /// Optional dedupe scope suffix (so independent rules for the same kind/subject track separate cooldowns).
    pub alert_key_scope: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveAlertState {
    pub alert_key: String,
    pub kind: AlertRuleKind,
    pub subject: String,
    pub message: String,
    pub details: Value,
    pub fired_at: String,
    pub last_notified_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertTestResponse {
    pub ok: bool,
    pub results: Vec<ChannelDeliveryResult>,
}

#[derive(Debug)]
struct TrackedAlert {
    kind: AlertRuleKind,
    subject: String,
    message: String,
    details: Value,
    fired_at: String,
    last_notified_at: Option<String>,
    last_notified_instant: Option<Instant>,
}

/// Pure state machine tracking firing alerts, cooldown windows, and recoveries.
#[derive(Debug, Default)]
pub struct AlertDedupeTracker {
    firing: HashMap<String, TrackedAlert>,
}

impl AlertDedupeTracker {
    pub fn evaluate(
        &mut self,
        alert_key: &str,
        kind: AlertRuleKind,
        status: AlertStatus,
        subject: &str,
        message: &str,
        details: &Value,
        now_str: &str,
        now_inst: Instant,
        cooldown: Duration,
    ) -> Option<AlertStatus> {
        match status {
            AlertStatus::Firing => {
                if let Some(existing) = self.firing.get_mut(alert_key) {
                    existing.message = message.to_string();
                    existing.details = details.clone();
                    match existing.last_notified_instant {
                        Some(prev) if now_inst.duration_since(prev) < cooldown => None,
                        _ => Some(AlertStatus::Firing),
                    }
                } else {
                    self.firing.insert(
                        alert_key.to_string(),
                        TrackedAlert {
                            kind,
                            subject: subject.to_string(),
                            message: message.to_string(),
                            details: details.clone(),
                            fired_at: now_str.to_string(),
                            last_notified_at: None,
                            last_notified_instant: None,
                        },
                    );
                    Some(AlertStatus::Firing)
                }
            }
            AlertStatus::Resolved => match self.firing.remove(alert_key) {
                Some(prev) if prev.last_notified_instant.is_some() => Some(AlertStatus::Resolved),
                _ => None,
            },
        }
    }

    /// Mark an active firing alert as successfully delivered so cooldown begins.
    /// Must only be called when at least one target channel succeeded.
    pub fn record_notified(&mut self, alert_key: &str, now_str: &str, now_inst: Instant) {
        if let Some(existing) = self.firing.get_mut(alert_key) {
            existing.last_notified_at = Some(now_str.to_string());
            existing.last_notified_instant = Some(now_inst);
        }
    }

    pub fn firing_list(&self) -> Vec<ActiveAlertState> {
        let mut out: Vec<ActiveAlertState> = self
            .firing
            .iter()
            .map(|(k, v)| ActiveAlertState {
                alert_key: k.clone(),
                kind: v.kind,
                subject: v.subject.clone(),
                message: v.message.clone(),
                details: v.details.clone(),
                fired_at: v.fired_at.clone(),
                last_notified_at: v.last_notified_at.clone().unwrap_or_default(),
            })
            .collect();
        out.sort_by(|a, b| a.alert_key.cmp(&b.alert_key));
        out
    }
}

pub(crate) struct AlertsRuntime {
    pub alerts: AlertsConfig,
    pub public_base_url: Option<String>,
    pub ui_base_path: String,
    pub gateway_config: Option<GatewayConfig>,
    pub gateways: Option<Arc<GatewayRegistry>>,
    pub legacy_llm: Option<Arc<LlmRouter>>,
}

pub struct AlertManager {
    storage: Arc<Storage>,
    http: reqwest::Client,
    runtime: RwLock<AlertsRuntime>,
    tracker: Mutex<AlertDedupeTracker>,
    tx: mpsc::Sender<AlertEventInput>,
    rx: Mutex<Option<mpsc::Receiver<AlertEventInput>>>,
    started: AtomicBool,
}

fn ui_subpath_for_kind(kind: AlertRuleKind) -> &'static str {
    match kind {
        AlertRuleKind::ComboSloBreach => "/observe/slo",
        AlertRuleKind::ProviderKeysExhausted | AlertRuleKind::QuotaThreshold => "/gateways",
        AlertRuleKind::OauthRefreshFailed => "/access/oauth-pools",
        AlertRuleKind::ComputeHost => "/observe/compute-hosts",
        AlertRuleKind::GatewayErrorRate => "/observe/usage",
    }
}

impl AlertManager {
    pub fn new(config: &GatewayConfig, storage: Arc<Storage>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(256);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Arc::new(Self {
            storage,
            http,
            runtime: RwLock::new(AlertsRuntime {
                alerts: config.alerts.clone(),
                public_base_url: config.oauth.public_base_url.clone(),
                ui_base_path: config.ui.base_path(),
                gateway_config: Some(config.clone()),
                gateways: None,
                legacy_llm: None,
            }),
            tracker: Mutex::new(AlertDedupeTracker::default()),
            tx,
            rx: Mutex::new(Some(rx)),
            started: AtomicBool::new(false),
        })
    }

    pub fn update_runtime(
        &self,
        config: &GatewayConfig,
        gateways: Arc<GatewayRegistry>,
        llm: Arc<LlmRouter>,
    ) {
        if let Ok(mut rt) = self.runtime.write() {
            rt.alerts = config.alerts.clone();
            rt.public_base_url = config.oauth.public_base_url.clone();
            rt.ui_base_path = config.ui.base_path();
            rt.gateway_config = Some(config.clone());
            rt.gateways = Some(gateways);
            rt.legacy_llm = Some(llm);
        }
    }

    /// Start background event consumer & periodic evaluator loops (idempotent).
    pub fn start_background_tasks(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(mut rx) = self.rx.lock().ok().and_then(|mut slot| slot.take()) {
            let mgr = self.clone();
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    mgr.process_event(ev).await;
                }
            });
        }

        let eval_mgr = self.clone();
        tokio::spawn(async move {
            loop {
                let interval_secs = eval_mgr
                    .runtime
                    .read()
                    .map(|r| r.alerts.check_interval_secs.max(1))
                    .unwrap_or(60);
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                if !crate::pg::ops_b::is_leader() {
                    continue;
                }
                eval_mgr.evaluate_once().await;
            }
        });
    }

    /// Non-blocking push emit for hot-path callers (OAuth refresh failure/recovery, etc.).
    pub fn emit(&self, event: AlertEventInput) {
        if !self.is_enabled() {
            return;
        }
        if let Err(err) = self.tx.try_send(event) {
            warn!(
                "Dropping alert event because channel is full/closed: {}",
                err
            );
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.runtime
            .read()
            .map(|r| r.alerts.enabled)
            .unwrap_or(false)
    }

    pub fn firing_state(&self) -> Vec<ActiveAlertState> {
        self.tracker
            .lock()
            .map(|t| t.firing_list())
            .unwrap_or_default()
    }

    pub fn firing_subjects_for_kind(&self, kind: AlertRuleKind) -> Vec<String> {
        self.tracker
            .lock()
            .map(|t| {
                t.firing_list()
                    .into_iter()
                    .filter(|s| s.kind == kind)
                    .map(|s| s.subject)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Evaluate dedupe/cooldown for `event` and deliver to matching rule channels.
    /// Returns `true` if a notification was dispatched & persisted.
    pub async fn process_event(&self, event: AlertEventInput) -> bool {
        let (alerts_cfg, public_base_url, ui_base_path) = {
            let Ok(rt) = self.runtime.read() else {
                return false;
            };
            if !rt.alerts.enabled {
                return false;
            }
            (
                rt.alerts.clone(),
                rt.public_base_url.clone(),
                rt.ui_base_path.clone(),
            )
        };

        let matching_channels = match event.target_channels.as_deref() {
            Some(ids) => collect_channels_by_id(&alerts_cfg, ids),
            None => collect_target_channels(&alerts_cfg, event.kind),
        };
        if matching_channels.is_empty() {
            return false;
        }

        let alert_key = match event.alert_key_scope.as_deref() {
            Some(scope) => format!("{}:{}:{}", event.kind.as_str(), scope, event.subject),
            None => format!("{}:{}", event.kind.as_str(), event.subject),
        };
        let now_str = now_iso();
        let cooldown = Duration::from_secs(alerts_cfg.cooldown_secs);

        let notify_status = {
            let Ok(mut tracker) = self.tracker.lock() else {
                return false;
            };
            tracker.evaluate(
                &alert_key,
                event.kind,
                event.status,
                &event.subject,
                &event.message,
                &event.details,
                &now_str,
                Instant::now(),
                cooldown,
            )
        };

        let Some(final_status) = notify_status else {
            return false;
        };

        let payload = DeliveryPayload {
            kind: event.kind.as_str(),
            title: event.kind.label(),
            status: final_status.as_str(),
            subject: &event.subject,
            message: &event.message,
            details: &event.details,
            at: &now_str,
            ui_subpath: ui_subpath_for_kind(event.kind),
        };

        let mut results = Vec::with_capacity(matching_channels.len());
        let mut ch_ids = Vec::with_capacity(matching_channels.len());
        for ch in matching_channels {
            ch_ids.push(ch.id.clone());
            results.push(
                deliver_to_channel(
                    &self.http,
                    &ch,
                    &payload,
                    public_base_url.as_deref(),
                    &ui_base_path,
                )
                .await,
            );
        }

        let any_ok = results.iter().any(|r| r.ok);
        if final_status == AlertStatus::Firing && any_ok {
            if let Ok(mut tracker) = self.tracker.lock() {
                tracker.record_notified(&alert_key, &now_str, Instant::now());
            }
        }

        let delivery_result = serde_json::to_string(&results).unwrap_or_else(|_| "[]".to_string());
        let _ = self.storage.insert_alert_event(&NewAlertEvent {
            at: now_str,
            kind: event.kind.as_str().to_string(),
            subject: event.subject,
            status: final_status.as_str().to_string(),
            message: event.message,
            channels: ch_ids,
            delivery_result,
        });

        any_ok
    }

    pub async fn send_test(
        &self,
        channel_id: &str,
        override_alerts: Option<&AlertsConfig>,
    ) -> Result<AlertTestResponse, (StatusCode, String)> {
        let trimmed = channel_id.trim();
        if trimmed.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "Missing 'channel' id".to_string()));
        }

        let (channel, public_base_url, ui_base_path) = {
            let Ok(rt) = self.runtime.read() else {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Alerts lock poisoned".to_string(),
                ));
            };
            let source = override_alerts.unwrap_or(&rt.alerts);
            let ch = source
                .channels
                .iter()
                .find(|c| c.id == trimmed)
                .cloned()
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Unknown alert channel '{}'", trimmed),
                    )
                })?;
            (ch, rt.public_base_url.clone(), rt.ui_base_path.clone())
        };

        let now_str = now_iso();
        let details = json!({ "channel": channel.id, "kind": channel.kind.as_str() });
        let payload = DeliveryPayload {
            kind: "test",
            title: "Open Gateway Test Alert",
            status: "test",
            subject: &channel.id,
            message: "Test notification from Open Gateway Admin UI.",
            details: &details,
            at: &now_str,
            ui_subpath: "/observe/alerts",
        };
        let res = deliver_to_channel(
            &self.http,
            &channel,
            &payload,
            public_base_url.as_deref(),
            &ui_base_path,
        )
        .await;
        let ok = res.ok;
        let delivery_result =
            serde_json::to_string(&vec![&res]).unwrap_or_else(|_| "[]".to_string());
        let _ = self.storage.insert_alert_event(&NewAlertEvent {
            at: now_str,
            kind: "test".to_string(),
            subject: channel.id.clone(),
            status: "test".to_string(),
            message: "Manual test notification".to_string(),
            channels: vec![channel.id],
            delivery_result,
        });

        Ok(AlertTestResponse {
            ok,
            results: vec![res],
        })
    }
}

fn collect_target_channels(cfg: &AlertsConfig, kind: AlertRuleKind) -> Vec<AlertChannelConfig> {
    let mut wanted = HashSet::new();
    for rule in &cfg.rules {
        if rule.enabled && rule.kind == kind {
            for ch in &rule.channels {
                wanted.insert(ch.as_str());
            }
        }
    }
    cfg.channels
        .iter()
        .filter(|c| c.enabled && wanted.contains(c.id.as_str()))
        .cloned()
        .collect()
}

fn collect_channels_by_id(cfg: &AlertsConfig, ids: &[String]) -> Vec<AlertChannelConfig> {
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    cfg.channels
        .iter()
        .filter(|c| c.enabled && wanted.contains(c.id.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_respects_cooldown_and_recovery_transitions() {
        let mut tracker = AlertDedupeTracker::default();
        let t0 = Instant::now();
        let cd = Duration::from_secs(1800);

        // Not firing + Resolved -> no notification
        assert_eq!(
            tracker.evaluate(
                "combo_slo_breach:smart",
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Resolved,
                "smart",
                "ok",
                &json!({}),
                "2026-12-06T00:00:00Z",
                t0,
                cd,
            ),
            None
        );

        // First breach -> emits Firing
        assert_eq!(
            tracker.evaluate(
                "combo_slo_breach:smart",
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 1",
                &json!({}),
                "2026-12-06T00:01:00Z",
                t0 + Duration::from_secs(60),
                cd,
            ),
            Some(AlertStatus::Firing)
        );
        tracker.record_notified(
            "combo_slo_breach:smart",
            "2026-12-06T00:01:00Z",
            t0 + Duration::from_secs(60),
        );
        assert_eq!(tracker.firing_list().len(), 1);

        // Repeated breach within cooldown -> suppressed
        assert_eq!(
            tracker.evaluate(
                "combo_slo_breach:smart",
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 2",
                &json!({}),
                "2026-12-06T00:10:00Z",
                t0 + Duration::from_secs(600),
                cd,
            ),
            None
        );

        // Breach after cooldown -> re-emits Firing
        assert_eq!(
            tracker.evaluate(
                "combo_slo_breach:smart",
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 3",
                &json!({}),
                "2026-12-06T00:35:00Z",
                t0 + Duration::from_secs(2100),
                cd,
            ),
            Some(AlertStatus::Firing)
        );
        tracker.record_notified(
            "combo_slo_breach:smart",
            "2026-12-06T00:35:00Z",
            t0 + Duration::from_secs(2100),
        );

        // Recovered -> emits Resolved and removes from firing
        assert_eq!(
            tracker.evaluate(
                "combo_slo_breach:smart",
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Resolved,
                "smart",
                "ok",
                &json!({}),
                "2026-12-06T00:36:00Z",
                t0 + Duration::from_secs(2160),
                cd,
            ),
            Some(AlertStatus::Resolved)
        );
        assert!(tracker.firing_list().is_empty());
    }

    #[test]
    fn failed_delivery_does_not_engage_cooldown() {
        let mut tracker = AlertDedupeTracker::default();
        let t0 = Instant::now();
        let cd = Duration::from_secs(1800);
        let key = "combo_slo_breach:smart";

        // Attempt 1 emits Firing, but delivery fails so record_notified is NOT called
        assert_eq!(
            tracker.evaluate(
                key,
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 1",
                &json!({}),
                "2026-12-06T00:01:00Z",
                t0 + Duration::from_secs(60),
                cd,
            ),
            Some(AlertStatus::Firing)
        );
        assert_eq!(tracker.firing_list().len(), 1);
        assert_eq!(tracker.firing_list()[0].last_notified_at, "");

        // 2 minutes later (well inside 1800s cooldown), evaluate still emits Firing to retry
        assert_eq!(
            tracker.evaluate(
                key,
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 2",
                &json!({}),
                "2026-12-06T00:03:00Z",
                t0 + Duration::from_secs(180),
                cd,
            ),
            Some(AlertStatus::Firing)
        );

        // Now one channel succeeds -> record_notified starts cooldown
        tracker.record_notified(key, "2026-12-06T00:03:00Z", t0 + Duration::from_secs(180));
        assert_eq!(
            tracker.firing_list()[0].last_notified_at,
            "2026-12-06T00:03:00Z"
        );

        // Next evaluation within cooldown IS suppressed
        assert_eq!(
            tracker.evaluate(
                key,
                AlertRuleKind::ComboSloBreach,
                AlertStatus::Firing,
                "smart",
                "breach 3",
                &json!({}),
                "2026-12-06T00:05:00Z",
                t0 + Duration::from_secs(300),
                cd,
            ),
            None
        );
    }
}
