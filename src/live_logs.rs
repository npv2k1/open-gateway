//! Realtime broadcast hub for redacted request/attempt/decision lifecycle events.

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub fn mask_key_label(label: Option<&str>) -> Option<String> {
    let raw = label?.trim();
    if raw.is_empty() {
        return None;
    }
    for prefix in ["sk-", "AIza", "gsk_", "xai-", "anthropic-"] {
        if raw.starts_with(prefix) && raw.len() > prefix.len() + 6 {
            return Some(format!(
                "{}…{}",
                &raw[..prefix.len() + 2],
                &raw[raw.len() - 4..]
            ));
        }
    }
    Some(raw.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LiveLogEvent {
    RequestStarted {
        request_id: String,
        timestamp: String,
        gateway: String,
        combo: String,
        client: String,
        ingress: String,
    },
    Attempt {
        request_id: String,
        timestamp: String,
        gateway: String,
        combo: String,
        ordinal: u32,
        provider: String,
        model: String,
        key_label: Option<String>,
        status: Option<u16>,
        latency_ms: f64,
        outcome: String,
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_calls: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    AutoDecision {
        request_id: String,
        timestamp: String,
        gateway: String,
        combo: String,
        decision_gateway: String,
        decision_combo: String,
        mode: String,
        chosen_combo: String,
        confidence: Option<f64>,
        shadow: bool,
        latency_ms: f64,
    },
    RequestFinished {
        request_id: String,
        timestamp: String,
        gateway: String,
        combo: String,
        provider: String,
        model: String,
        status: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        cost_usd: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_cost_usd: Option<f64>,
        latency_ms: f64,
        error: Option<String>,
        #[serde(default)]
        captured: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture_id: Option<String>,
    },
    #[serde(rename = "oauth_refreshed")]
    OAuthRefreshed {
        timestamp: String,
        pool: String,
        connection_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_in: Option<i64>,
    },
    #[serde(rename = "oauth_refresh_failed")]
    OAuthRefreshFailed {
        timestamp: String,
        pool: String,
        connection_id: String,
        error: String,
    },
    #[serde(rename = "oauth_needs_reauth")]
    OAuthNeedsReauth {
        timestamp: String,
        pool: String,
        connection_id: String,
        reason: String,
    },
}

impl LiveLogEvent {
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::RequestStarted { .. } => "request_started",
            Self::Attempt { .. } => "attempt",
            Self::AutoDecision { .. } => "auto_decision",
            Self::RequestFinished { .. } => "request_finished",
            Self::OAuthRefreshed { .. } => "oauth_refreshed",
            Self::OAuthRefreshFailed { .. } => "oauth_refresh_failed",
            Self::OAuthNeedsReauth { .. } => "oauth_needs_reauth",
        }
    }

    pub fn gateway(&self) -> &str {
        match self {
            Self::RequestStarted { gateway, .. }
            | Self::Attempt { gateway, .. }
            | Self::AutoDecision { gateway, .. }
            | Self::RequestFinished { gateway, .. } => gateway,
            Self::OAuthRefreshed { .. }
            | Self::OAuthRefreshFailed { .. }
            | Self::OAuthNeedsReauth { .. } => "oauth",
        }
    }

    pub fn combo(&self) -> &str {
        match self {
            Self::RequestStarted { combo, .. }
            | Self::Attempt { combo, .. }
            | Self::AutoDecision { combo, .. }
            | Self::RequestFinished { combo, .. } => combo,
            Self::OAuthRefreshed { pool, .. }
            | Self::OAuthRefreshFailed { pool, .. }
            | Self::OAuthNeedsReauth { pool, .. } => pool,
        }
    }

    pub fn provider(&self) -> Option<&str> {
        match self {
            Self::Attempt { provider, .. } | Self::RequestFinished { provider, .. } => {
                Some(provider.as_str())
            }
            _ => None,
        }
    }

    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::Attempt { status, .. } => *status,
            Self::RequestFinished { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_error(&self) -> bool {
        match self {
            Self::Attempt {
                status, outcome, ..
            } => status.is_some_and(|s| s >= 400) || (outcome != "success" && outcome != "ok"),
            Self::RequestFinished { status, error, .. } => *status >= 400 || error.is_some(),
            Self::OAuthRefreshFailed { .. } | Self::OAuthNeedsReauth { .. } => true,
            _ => false,
        }
    }
}

#[derive(Clone, Default)]
pub struct LiveLogFilter {
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub provider: Option<String>,
    pub status: Option<String>,
    pub errors_only: bool,
    pub event: Option<String>,
}

impl LiveLogFilter {
    pub fn matches(&self, ev: &LiveLogEvent) -> bool {
        if let Some(ref gw) = self.gateway {
            if ev.gateway() != gw {
                return false;
            }
        }
        if let Some(ref c) = self.combo {
            if ev.combo() != c {
                return false;
            }
        }
        if let Some(ref ev_name) = self.event {
            if ev.event_name() != ev_name {
                return false;
            }
        }
        if let Some(ref p) = self.provider {
            match ev.provider() {
                Some(ep) if ep == p => {}
                _ => return false,
            }
        }
        if self.errors_only && !ev.is_error() {
            return false;
        }
        if let Some(ref st) = self.status {
            let Some(code) = ev.status_code() else {
                return false;
            };
            let ok = match st.as_str() {
                "2xx" => (200..300).contains(&code),
                "4xx" => (400..500).contains(&code),
                "5xx" => code >= 500,
                other => other.parse::<u16>().is_ok_and(|n| n == code),
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

#[derive(Clone)]
pub struct LiveLogHub {
    tx: broadcast::Sender<LiveLogEvent>,
    pub(crate) flow: std::sync::Arc<crate::live_flow::FlowHub>,
}

impl Default for LiveLogHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveLogHub {
    pub fn new() -> Self {
        Self::with_capacity(1024)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self {
            tx,
            flow: Default::default(),
        }
    }

    pub fn emit(&self, event: LiveLogEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveLogEvent> {
        self.tx.subscribe()
    }
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}
