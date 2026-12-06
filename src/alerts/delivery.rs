//! Alert delivery (Telegram & generic HTTP webhook) with secret redaction.

use crate::config::{AlertChannelConfig, AlertChannelKind};
use crate::llm::resolve_env_value;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use tracing::warn;

pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelDeliveryResult {
    pub channel_id: String,
    pub kind: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DeliveryPayload<'a> {
    pub kind: &'a str,
    pub title: &'a str,
    pub status: &'a str,
    pub subject: &'a str,
    pub message: &'a str,
    pub details: &'a Value,
    pub at: &'a str,
    pub ui_subpath: &'a str,
}

/// Escape `<`, `>`, `&`, `"` for Telegram HTML parse_mode.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Scrub exact resolved secret strings and Telegram `/bot<token>` URL segments.
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for sec in secrets {
        let s = sec.trim();
        if !s.is_empty() {
            out = out.replace(s, "***REDACTED***");
        }
    }
    // Scrub every `/bot<digits>:<token>/` or `/bot<token>/` URL segment even if error mentions multiple URLs.
    let mut search_from = 0;
    while let Some(rel_pos) = out[search_from..].find("/bot") {
        let start = search_from + rel_pos + 4;
        let rest = &out[start..];
        let seg_len = rest.find(['/', '?', ' ', '"', '\'']).unwrap_or(rest.len());
        if seg_len == 0 {
            search_from = start;
            continue;
        }
        let replacement = "***REDACTED***";
        if rest.starts_with(replacement) {
            search_from = start + replacement.len();
            continue;
        }
        out.replace_range(start..start + seg_len, replacement);
        search_from = start + replacement.len();
    }
    out
}

pub fn build_ui_link(
    public_base_url: Option<&str>,
    ui_base_path: &str,
    subpath: &str,
) -> Option<String> {
    let base = public_base_url?.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let ui_prefix = ui_base_path.trim_end_matches('/');
    let sub = if subpath.starts_with('/') {
        subpath.to_string()
    } else {
        format!("/{}", subpath)
    };
    Some(format!("{}{}{}", base, ui_prefix, sub))
}

/// Build concise HTML body for Telegram `sendMessage`.
pub fn format_telegram_html(payload: &DeliveryPayload<'_>, ui_link: Option<&str>) -> String {
    let emoji = match payload.status {
        "resolved" => "✅",
        "test" => "🔔",
        _ => "🚨",
    };
    let status_tag = payload.status.to_ascii_uppercase();
    let mut text = format!(
        "{} <b>{} [{}]</b>\n<b>Subject:</b> <code>{}</code>\n{}",
        emoji,
        escape_html(payload.title),
        escape_html(&status_tag),
        escape_html(payload.subject),
        escape_html(payload.message)
    );

    if let Some(obj) = payload.details.as_object() {
        let mut metrics = Vec::new();
        for (k, v) in obj.iter().take(6) {
            let formatted = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => continue,
                other => other.to_string(),
            };
            metrics.push(format!(
                "{}: <code>{}</code>",
                escape_html(k),
                escape_html(&formatted)
            ));
        }
        if !metrics.is_empty() {
            text.push('\n');
            text.push_str(&metrics.join(" | "));
        }
    }

    if let Some(link) = ui_link {
        text.push_str(&format!(
            "\n<a href=\"{}\">Open Open Gateway UI</a>",
            escape_html(link)
        ));
    }
    text
}

fn should_retry(status: Option<u16>) -> bool {
    match status {
        None => true,
        Some(sc) => sc == 429 || sc >= 500,
    }
}

pub async fn deliver_to_channel(
    client: &reqwest::Client,
    channel: &AlertChannelConfig,
    payload: &DeliveryPayload<'_>,
    public_base_url: Option<&str>,
    ui_base_path: &str,
) -> ChannelDeliveryResult {
    let ui_link = build_ui_link(public_base_url, ui_base_path, payload.ui_subpath);
    match channel.kind {
        AlertChannelKind::Telegram => {
            let Some(token) = channel.bot_token.as_deref().and_then(resolve_env_value) else {
                return ChannelDeliveryResult {
                    channel_id: channel.id.clone(),
                    kind: "telegram".to_string(),
                    ok: false,
                    status_code: None,
                    error: Some("Telegram bot_token is missing or unresolved".to_string()),
                };
            };
            let Some(chat_id) = channel.chat_id.as_deref().and_then(resolve_env_value) else {
                return ChannelDeliveryResult {
                    channel_id: channel.id.clone(),
                    kind: "telegram".to_string(),
                    ok: false,
                    status_code: None,
                    error: Some("Telegram chat_id is missing or unresolved".to_string()),
                };
            };

            let api_base = channel
                .telegram_api_base
                .as_deref()
                .and_then(resolve_env_value)
                .unwrap_or_else(|| DEFAULT_TELEGRAM_API_BASE.to_string());
            let endpoint = format!(
                "{}/bot{}/sendMessage",
                api_base.trim_end_matches('/'),
                token
            );
            let html = format_telegram_html(payload, ui_link.as_deref());
            let body = json!({
                "chat_id": chat_id,
                "text": html,
                "parse_mode": "HTML",
                "disable_web_page_preview": true,
            });
            send_with_retry(
                client,
                &channel.id,
                "telegram",
                &endpoint,
                &body,
                &[&token, &chat_id],
            )
            .await
        }
        AlertChannelKind::Webhook => {
            let Some(url) = channel.url.as_deref().and_then(resolve_env_value) else {
                return ChannelDeliveryResult {
                    channel_id: channel.id.clone(),
                    kind: "webhook".to_string(),
                    ok: false,
                    status_code: None,
                    error: Some("Webhook url is missing or unresolved".to_string()),
                };
            };
            let mut body = json!({
                "kind": payload.kind,
                "status": payload.status,
                "subject": payload.subject,
                "message": payload.message,
                "details": payload.details,
                "at": payload.at,
            });
            if let Some(link) = ui_link {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("ui_url".to_string(), Value::String(link));
                }
            }
            send_with_retry(client, &channel.id, "webhook", &url, &body, &[&url]).await
        }
    }
}

async fn send_with_retry(
    client: &reqwest::Client,
    channel_id: &str,
    kind: &str,
    url: &str,
    body: &Value,
    secrets: &[&str],
) -> ChannelDeliveryResult {
    let mut last_status = None;
    let mut last_err = String::new();

    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        match client
            .post(url)
            .timeout(Duration::from_secs(10))
            .json(body)
            .send()
            .await
        {
            Ok(resp) => {
                let sc = resp.status().as_u16();
                last_status = Some(sc);
                if resp.status().is_success() {
                    return ChannelDeliveryResult {
                        channel_id: channel_id.to_string(),
                        kind: kind.to_string(),
                        ok: true,
                        status_code: Some(sc),
                        error: None,
                    };
                }
                let txt = resp.text().await.unwrap_or_default();
                let safe_txt = redact_secrets(&txt, secrets);
                let snippet: String = safe_txt.chars().take(240).collect();
                last_err = format!("HTTP {}: {}", sc, snippet);
                if !should_retry(Some(sc)) {
                    break;
                }
            }
            Err(e) => {
                last_status = None;
                last_err = redact_secrets(&e.to_string(), secrets);
            }
        }
    }

    warn!(
        channel_id = %channel_id,
        channel_kind = %kind,
        error = %last_err,
        "Alert delivery failed"
    );

    ChannelDeliveryResult {
        channel_id: channel_id.to_string(),
        kind: kind.to_string(),
        ok: false,
        status_code: last_status,
        error: Some(last_err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bot_tokens_and_urls_and_escapes_html() {
        let secret = "123456:ABC-SecretToken_XYZ";
        let raw = format!(
            "error sending request for url (https://api.telegram.org/bot{}/sendMessage)",
            secret
        );
        let redacted = redact_secrets(&raw, &[secret]);
        assert!(!redacted.contains(secret));
        assert!(!redacted.contains("ABC-SecretToken"));
        assert!(redacted.contains("https://api.telegram.org/bot***REDACTED***/sendMessage"));

        let payload = DeliveryPayload {
            kind: "combo_slo_breach",
            title: "Combo SLO Breach",
            status: "firing",
            subject: "smart<prod>",
            message: "rate 88% < 99% & p95 \"high\"",
            details: &json!({ "success_rate_pct": 88.0, "samples": 40 }),
            at: "2026-12-06T00:00:00Z",
            ui_subpath: "/observe/slo",
        };
        let html = format_telegram_html(
            &payload,
            Some("https://gw.example.com/_gateway/observe/slo?q=\"x\""),
        );
        assert!(html.contains("smart&lt;prod&gt;"));
        assert!(html.contains("rate 88% &lt; 99% &amp; p95 &quot;high&quot;"));
        assert!(html.contains(
            "<a href=\"https://gw.example.com/_gateway/observe/slo?q=&quot;x&quot;\">Open Open Gateway UI</a>"
        ));
    }

    #[test]
    fn redacts_multiple_bot_urls_in_same_error_string() {
        let secret_a = "111111:AAA-FirstToken";
        let secret_b = "222222:BBB-SecondToken";
        let raw = format!(
            "primary https://api.telegram.org/bot{}/sendMessage failed; fallback https://proxy.example.com/bot{}/sendMessage also failed",
            secret_a, secret_b
        );
        // Pass only secret_a in `secrets` so /bot<secret_b> exercises the multi-URL scanner after hitting ***REDACTED***.
        let redacted = redact_secrets(&raw, &[secret_a]);
        assert!(!redacted.contains(secret_a));
        assert!(!redacted.contains(secret_b));
        assert!(redacted.contains("https://api.telegram.org/bot***REDACTED***/sendMessage"));
        assert!(redacted.contains("https://proxy.example.com/bot***REDACTED***/sendMessage"));
    }
}
