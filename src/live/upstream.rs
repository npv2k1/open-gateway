//! Upstream Gemini Live WebSocket connector & setup message rewriter.

use crate::config::{GatewayTargetConfig, LiveContextCompression};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig as WsConfig;
use tokio_tungstenite::tungstenite::Message as UpstreamWsMsg;
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};

pub const GEMINI_LIVE_DEFAULT_BASE: &str = "https://generativelanguage.googleapis.com";
pub const GEMINI_LIVE_WS_PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

pub type UpstreamWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Clone)]
pub struct UpstreamSetupError {
    pub close_code: u16,
    pub reason: String,
    pub status_code: Option<u16>,
}

/// Build the Gemini Live `BidiGenerateContent` WebSocket URL.
pub fn build_gemini_live_ws_url(base_url: &str, api_key: &str) -> String {
    let raw = base_url.trim().trim_end_matches('/');
    let trimmed = if raw.is_empty() {
        GEMINI_LIVE_DEFAULT_BASE
    } else {
        raw
    };
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{}", trimmed)
    };

    let endpoint = if ws_base.contains("/ws/") || ws_base.contains("BidiGenerateContent") {
        ws_base
    } else {
        let host_base = ws_base
            .strip_suffix("/v1beta")
            .or_else(|| ws_base.strip_suffix("/v1"))
            .unwrap_or(&ws_base);
        format!("{}{}", host_base, GEMINI_LIVE_WS_PATH)
    };

    if api_key.trim().is_empty() {
        return endpoint;
    }
    let encoded =
        percent_encoding::utf8_percent_encode(api_key.trim(), percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    format!("{}{}key={}", endpoint, sep, encoded)
}

/// Rewrite client `setup` message with target upstream model and optional defaults.
pub fn rewrite_setup_message(
    raw_setup: &Value,
    upstream_model: &str,
    target_cfg: Option<&GatewayTargetConfig>,
    transparent_resume: bool,
) -> Option<Value> {
    let mut out = raw_setup.clone();
    let setup = out.get_mut("setup")?.as_object_mut()?;

    let bare_model = upstream_model
        .trim()
        .strip_prefix("models/")
        .unwrap_or(upstream_model.trim());
    setup.insert(
        "model".to_string(),
        Value::String(format!("models/{}", bare_model)),
    );

    if transparent_resume && !setup.contains_key("sessionResumption") {
        setup.insert("sessionResumption".to_string(), json!({}));
    }

    let compression = target_cfg
        .map(GatewayTargetConfig::effective_context_compression)
        .unwrap_or_default();
    if compression == LiveContextCompression::Auto
        && !setup.contains_key("contextWindowCompression")
    {
        setup.insert(
            "contextWindowCompression".to_string(),
            json!({ "slidingWindow": {} }),
        );
    }

    if let Some(voice) = target_cfg
        .and_then(|t| t.default_voice.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let gen_cfg = setup
            .entry("generationConfig".to_string())
            .or_insert_with(|| json!({}));
        if let Some(gen_obj) = gen_cfg.as_object_mut() {
            if !gen_obj.contains_key("speechConfig") {
                gen_obj.insert(
                    "speechConfig".to_string(),
                    json!({
                        "voiceConfig": {
                            "prebuiltVoiceConfig": {
                                "voiceName": voice
                            }
                        }
                    }),
                );
            }
        }
    }

    Some(out)
}

fn sanitize_close_reason(reason: &str) -> String {
    let mut out = String::new();
    for ch in reason.chars() {
        if out.len() + ch.len_utf8() > 120 {
            break;
        }
        out.push(ch);
    }
    out
}

/// Connect to upstream Gemini Live WS, send `setup`, and await `setupComplete`.
pub async fn connect_and_setup(
    ws_url: &str,
    extra_headers: &HashMap<String, String>,
    setup_text: &str,
    timeout: Duration,
) -> Result<(UpstreamWsStream, UpstreamWsMsg), UpstreamSetupError> {
    let mut ws = connect_ws(ws_url, extra_headers, timeout, None).await?;
    await_gemini_setup(&mut ws, setup_text, timeout)
        .await
        .map(|msg| (ws, msg))
}

pub(super) async fn connect_ws(
    ws_url: &str,
    extra_headers: &HashMap<String, String>,
    timeout: Duration,
    config: Option<WsConfig>,
) -> Result<UpstreamWsStream, UpstreamSetupError> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| UpstreamSetupError {
            close_code: 1011,
            reason: sanitize_close_reason(&format!("Invalid upstream WS URL: {}", e)),
            status_code: Some(502),
        })?;

    for (k, v) in extra_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req.headers_mut().insert(name, val);
        }
    }

    let (ws, _) = tokio::time::timeout(timeout, connect_async_with_config(req, config, false))
        .await
        .map_err(|_| UpstreamSetupError {
            close_code: 1011,
            reason: "Upstream WebSocket connect timeout".to_string(),
            status_code: Some(504),
        })?
        .map_err(|e| {
            let status_code = match &e {
                tokio_tungstenite::tungstenite::Error::Http(resp) => Some(resp.status().as_u16()),
                _ => Some(502),
            };
            UpstreamSetupError {
                close_code: 1011,
                reason: sanitize_close_reason(&format!("Upstream WebSocket connect failed: {}", e)),
                status_code,
            }
        })?;

    Ok(ws)
}

pub(super) async fn await_gemini_setup(
    ws: &mut UpstreamWsStream,
    setup_text: &str,
    timeout: Duration,
) -> Result<UpstreamWsMsg, UpstreamSetupError> {
    ws.send(UpstreamWsMsg::Text(setup_text.to_string()))
        .await
        .map_err(|e| UpstreamSetupError {
            close_code: 1011,
            reason: sanitize_close_reason(&format!("Failed sending upstream setup: {}", e)),
            status_code: Some(502),
        })?;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            let _ = ws.close(None).await;
            return Err(UpstreamSetupError {
                close_code: 1011,
                reason: "Upstream setupComplete timeout".to_string(),
                status_code: Some(504),
            });
        }
        let next = tokio::time::timeout(rem, ws.next())
            .await
            .map_err(|_| UpstreamSetupError {
                close_code: 1011,
                reason: "Upstream setupComplete timeout".to_string(),
                status_code: Some(504),
            })?;

        match next {
            Some(Ok(UpstreamWsMsg::Ping(p))) => {
                let _ = ws.send(UpstreamWsMsg::Pong(p)).await;
            }
            Some(Ok(UpstreamWsMsg::Pong(_))) => {}
            Some(Ok(msg @ UpstreamWsMsg::Text(_))) | Some(Ok(msg @ UpstreamWsMsg::Binary(_))) => {
                let text_opt = match &msg {
                    UpstreamWsMsg::Text(t) => Some(t.as_str()),
                    UpstreamWsMsg::Binary(b) => std::str::from_utf8(b).ok(),
                    _ => None,
                };
                if let Some(txt) = text_opt {
                    if let Ok(parsed) = serde_json::from_str::<Value>(txt) {
                        if parsed.get("setupComplete").is_some() {
                            return Ok(msg);
                        }
                        if let Some(err) = parsed.get("error") {
                            let msg_txt = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("Upstream rejected setup");
                            let _ = ws.close(None).await;
                            return Err(UpstreamSetupError {
                                close_code: 1008,
                                reason: sanitize_close_reason(msg_txt),
                                status_code: Some(400),
                            });
                        }
                    }
                }
                let _ = ws.close(None).await;
                return Err(UpstreamSetupError {
                    close_code: 1002,
                    reason: "Upstream did not acknowledge setupComplete".to_string(),
                    status_code: Some(502),
                });
            }
            Some(Ok(UpstreamWsMsg::Close(frame))) => {
                let (code, reason) = frame
                    .map(|f| (u16::from(f.code), f.reason.to_string()))
                    .unwrap_or((1008, "Upstream closed during setup".to_string()));
                return Err(UpstreamSetupError {
                    close_code: code,
                    reason: sanitize_close_reason(&reason),
                    status_code: Some(502),
                });
            }
            Some(Ok(UpstreamWsMsg::Frame(_))) => {}
            Some(Err(e)) => {
                return Err(UpstreamSetupError {
                    close_code: 1011,
                    reason: sanitize_close_reason(&format!(
                        "Upstream WS error during setup: {}",
                        e
                    )),
                    status_code: Some(502),
                });
            }
            None => {
                return Err(UpstreamSetupError {
                    close_code: 1011,
                    reason: "Upstream closed before setupComplete".to_string(),
                    status_code: Some(502),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_setup_model_and_injects_defaults() {
        let raw = json!({
            "setup": {
                "model": "models/gemini-live",
                "generationConfig": { "responseModalities": ["AUDIO"] }
            }
        });
        let rewritten = rewrite_setup_message(&raw, "gemini-4-live", None, true).unwrap();
        assert_eq!(rewritten["setup"]["model"], "models/gemini-4-live");
        assert!(rewritten["setup"].get("sessionResumption").is_some());
        assert_eq!(
            rewritten["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );
    }

    #[test]
    fn builds_ws_url_stripping_http_api_version_prefix() {
        assert_eq!(
            build_gemini_live_ws_url("https://generativelanguage.googleapis.com/v1beta", "AIza-test"),
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=AIza%2Dtest"
        );
    }
}
