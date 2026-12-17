//! Alerts & Notifications configuration (`[alerts]`).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertChannelKind {
    Telegram,
    Webhook,
}

impl AlertChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Webhook => "webhook",
        }
    }
}

fn default_enabled() -> bool {
    true
}

fn default_check_interval_secs() -> u64 {
    60
}

fn default_cooldown_secs() -> u64 {
    1800
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AlertChannelConfig {
    pub id: String,
    pub kind: AlertChannelKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_api_base: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertRuleKind {
    ComboSloBreach,
    ProviderKeysExhausted,
    OauthRefreshFailed,
    QuotaThreshold,
    ComputeHost,
    GatewayErrorRate,
}

impl AlertRuleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ComboSloBreach => "combo_slo_breach",
            Self::ProviderKeysExhausted => "provider_keys_exhausted",
            Self::OauthRefreshFailed => "oauth_refresh_failed",
            Self::QuotaThreshold => "quota_threshold",
            Self::ComputeHost => "compute_host",
            Self::GatewayErrorRate => "gateway_error_rate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ComboSloBreach => "Combo SLO Breach",
            Self::ProviderKeysExhausted => "Provider Keys Exhausted",
            Self::OauthRefreshFailed => "OAuth Refresh Failed",
            Self::QuotaThreshold => "Upstream Quota Threshold",
            Self::ComputeHost => "Compute Host",
            Self::GatewayErrorRate => "Gateway Error Rate",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlertRuleConfig {
    pub kind: AlertRuleKind,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlertsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_check_interval_secs")]
    pub check_interval_secs: u64,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub channels: Vec<AlertChannelConfig>,
    #[serde(default)]
    pub rules: Vec<AlertRuleConfig>,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            check_interval_secs: default_check_interval_secs(),
            cooldown_secs: default_cooldown_secs(),
            channels: Vec::new(),
            rules: Vec::new(),
        }
    }
}

impl AlertsConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.check_interval_secs == 0 {
            anyhow::bail!("alerts.check_interval_secs must be >= 1");
        }

        let mut seen_channels = HashSet::new();
        for ch in &self.channels {
            let cid = ch.id.trim();
            if cid.is_empty() {
                anyhow::bail!("Alert channel id cannot be empty");
            }
            if !seen_channels.insert(cid.to_string()) {
                anyhow::bail!("Duplicate alert channel id '{}'", cid);
            }
            match ch.kind {
                AlertChannelKind::Telegram => {
                    if ch
                        .bot_token
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                    {
                        anyhow::bail!("Telegram alert channel '{}' requires 'bot_token'", cid);
                    }
                    if ch
                        .chat_id
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                    {
                        anyhow::bail!("Telegram alert channel '{}' requires 'chat_id'", cid);
                    }
                    if let Some(ref base) = ch.telegram_api_base {
                        let b = base.trim();
                        if !b.is_empty() && !b.starts_with("http://") && !b.starts_with("https://")
                        {
                            anyhow::bail!(
                                "Telegram alert channel '{}' telegram_api_base must start with http:// or https://",
                                cid
                            );
                        }
                    }
                }
                AlertChannelKind::Webhook => {
                    let raw_url = ch.url.as_deref().map(str::trim).unwrap_or("");
                    if raw_url.is_empty() {
                        anyhow::bail!("Webhook alert channel '{}' requires 'url'", cid);
                    }
                    if !raw_url.starts_with('$')
                        && !raw_url.starts_with("http://")
                        && !raw_url.starts_with("https://")
                    {
                        anyhow::bail!(
                            "Webhook alert channel '{}' url must start with http://, https://, or an $ENV reference",
                            cid
                        );
                    }
                }
            }
        }

        for (idx, rule) in self.rules.iter().enumerate() {
            if rule.enabled && rule.channels.is_empty() {
                anyhow::bail!(
                    "alerts.rules[{}] ({}) requires at least one channel id",
                    idx,
                    rule.kind.as_str()
                );
            }
            for ch_ref in &rule.channels {
                let target = ch_ref.trim();
                if !seen_channels.contains(target) {
                    anyhow::bail!(
                        "alerts.rules[{}] ({}) references unknown channel '{}'",
                        idx,
                        rule.kind.as_str(),
                        ch_ref
                    );
                }
            }
            if let Some(pct) = rule.threshold_pct {
                if !pct.is_finite() || pct <= 0.0 || pct > 100.0 {
                    anyhow::bail!(
                        "alerts.rules[{}].threshold_pct must be in (0, 100], got {}",
                        idx,
                        pct
                    );
                }
            }
            if let Some(rate) = rule.error_rate {
                if !rate.is_finite() || rate <= 0.0 || rate > 1.0 {
                    anyhow::bail!(
                        "alerts.rules[{}].error_rate must be in (0.0, 1.0], got {}",
                        idx,
                        rate
                    );
                }
            }
            if rule.min_requests == Some(0) {
                anyhow::bail!("alerts.rules[{}].min_requests must be >= 1", idx);
            }
            if rule.window_secs == Some(0) {
                anyhow::bail!("alerts.rules[{}].window_secs must be >= 1", idx);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn validates_alerts_channels_rules_and_keeps_env_refs() {
        let valid_toml = r#"
[alerts]
enabled = true
check_interval_secs = 30
cooldown_secs = 600

[[alerts.channels]]
id = "tg"
kind = "telegram"
bot_token = "$TELEGRAM_BOT_TOKEN"
chat_id = "$TELEGRAM_CHAT_ID"

[[alerts.channels]]
id = "hook"
kind = "webhook"
url = "https://hooks.example.com/alerts"

[[alerts.rules]]
kind = "quota_threshold"
channels = ["tg", "hook"]
threshold_pct = 85.0
"#;
        let cfg = crate::config::GatewayConfig::parse(valid_toml).expect("valid alerts config");
        assert!(cfg.alerts.enabled);
        assert_eq!(
            cfg.alerts.channels[0].bot_token.as_deref(),
            Some("$TELEGRAM_BOT_TOKEN")
        );
        let serialized = toml::to_string_pretty(&cfg).unwrap();
        assert!(serialized.contains("bot_token = \"$TELEGRAM_BOT_TOKEN\""));

        let unknown_ch = r#"
[alerts]
enabled = true
[[alerts.rules]]
kind = "combo_slo_breach"
channels = ["missing"]
"#;
        let err = crate::config::GatewayConfig::parse(unknown_ch)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown channel 'missing'"));

        let bad_rate = r#"
[alerts]
enabled = true
[[alerts.channels]]
id = "hook"
kind = "webhook"
url = "https://example.com/hook"
[[alerts.rules]]
kind = "gateway_error_rate"
channels = ["hook"]
error_rate = 1.5
"#;
        assert!(crate::config::GatewayConfig::parse(bad_rate).is_err());

        let missing_tg = r#"
[alerts]
enabled = true
[[alerts.channels]]
id = "tg"
kind = "telegram"
bot_token = "$TOKEN"
"#;
        assert!(crate::config::GatewayConfig::parse(missing_tg).is_err());
    }
}
