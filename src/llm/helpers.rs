use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum UpstreamEndpoint {
    Chat,
    Decisions,
    Embeddings,
    EmbeddingsBatch,
    Jev,
    CloudflareClef,
    Models,
}

pub(super) fn attach_gateway_headers(
    headers: &mut HeaderMap,
    request_id: &str,
    provider: &str,
    model: &str,
    fallbacks: u32,
    key_label: Option<&str>,
) {
    if let Ok(v) = HeaderValue::from_str(request_id) {
        headers.insert(HeaderName::from_static("x-open-gateway-request-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(provider) {
        headers.insert(HeaderName::from_static("x-open-gateway-provider"), v);
    }
    if let Ok(v) = HeaderValue::from_str(model) {
        headers.insert(HeaderName::from_static("x-open-gateway-model"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&fallbacks.to_string()) {
        headers.insert(HeaderName::from_static("x-open-gateway-fallbacks"), v);
    }
    if let Some(label) = key_label {
        if let Ok(v) = HeaderValue::from_str(label) {
            headers.insert(HeaderName::from_static("x-open-gateway-key-label"), v);
        }
    }
}

// Interpret a small structured error, never return provider text to the browser.
pub(super) async fn google_key_rejected(response: &mut reqwest::Response) -> bool {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= 8192 => body.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return false,
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return false;
    };
    value["error"]["details"].as_array().is_some_and(|details| {
        details
            .iter()
            .any(|detail| detail["reason"] == "API_KEY_INVALID")
    })
}

/// Remove the credential actually sent upstream, whatever its format.
pub(super) fn redact_known_secret(body: String, secret: Option<&str>) -> String {
    match secret.map(str::trim).filter(|s| s.len() >= 8) {
        Some(secret) => body.replace(secret, "[REDACTED_API_KEY]"),
        None => body,
    }
}

/// Redact Google API keys, OAuth tokens, and `key=` query parameters from error text.
pub fn redact_gemini_secrets(input: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;

    static AIZA_RE: OnceLock<Regex> = OnceLock::new();
    static YA29_RE: OnceLock<Regex> = OnceLock::new();
    static KEY_PARAM_RE: OnceLock<Regex> = OnceLock::new();

    let aiza = AIZA_RE.get_or_init(|| Regex::new(r"AIza[0-9A-Za-z_-]{30,}").unwrap());
    let ya29 = YA29_RE.get_or_init(|| Regex::new(r"ya29\.[0-9A-Za-z._-]+").unwrap());
    let key_param =
        KEY_PARAM_RE.get_or_init(|| Regex::new(r#"(?i)(^|[?&\s"'])(key=)([^&\s"'<>]+)"#).unwrap());

    let step1 = aiza.replace_all(input, "[REDACTED_API_KEY]");
    let step2 = ya29.replace_all(&step1, "[REDACTED_OAUTH_TOKEN]");
    key_param
        .replace_all(&step2, "${1}${2}[REDACTED]")
        .into_owned()
}

/// Extract diagnostic `error.status`/`error.message` from a Gemini upstream error body and redact secrets.
pub fn sanitize_gemini_error_body(status_code: u16, raw_body: &str) -> String {
    let trimmed = raw_body.trim();
    if trimmed.is_empty() {
        return format!("Gemini upstream returned HTTP {}", status_code);
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let err_obj = val.get("error").or_else(|| {
            val.as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.get("error"))
        });
        if let Some(err) = err_obj {
            let status = err
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(msg) = message {
                let redacted_msg = redact_gemini_secrets(msg);
                let formatted = match status {
                    Some(st) => format!(
                        "Gemini upstream HTTP {} ({}): {}",
                        status_code, st, redacted_msg
                    ),
                    None => format!("Gemini upstream HTTP {}: {}", status_code, redacted_msg),
                };
                return truncate_error(&formatted);
            }
        }
    }

    let redacted_raw = redact_gemini_secrets(trimmed);
    truncate_error(&format!(
        "Gemini upstream HTTP {}: {}",
        status_code,
        redacted_raw.trim()
    ))
}

pub(super) fn truncate_error(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= 500 {
        trimmed.to_string()
    } else {
        let mut idx = 500;
        while idx > 0 && !trimmed.is_char_boundary(idx) {
            idx -= 1;
        }
        format!("{}…", &trimmed[..idx])
    }
}

pub(super) fn client_display_name(client: &AuthenticatedClient) -> String {
    match client {
        AuthenticatedClient::VirtualKey(vk) => vk.name.clone(),
        AuthenticatedClient::Master => "master".to_string(),
        AuthenticatedClient::Retail => "retail".to_string(),
        AuthenticatedClient::Anonymous => "anonymous".to_string(),
    }
}

pub(super) fn parse_per_token_price(v: Option<&Value>) -> Option<f64> {
    let raw = v?;
    let per_tok = if let Some(n) = raw.as_f64() {
        n
    } else {
        raw.as_str()?.parse::<f64>().ok()?
    };
    if per_tok >= 0.0 {
        Some(per_tok * 1_000_000.0)
    } else {
        None
    }
}

pub(super) fn extract_openai_model_meta(item: &Value) -> ProviderModelMeta {
    let context_window = item
        .get("context_length")
        .or_else(|| item.get("context_window"))
        .or_else(|| item.get("max_input_tokens"))
        .and_then(Value::as_u64);
    let max_output_tokens = item
        .get("top_provider")
        .and_then(|tp| tp.get("max_completion_tokens"))
        .or_else(|| item.get("max_output_tokens"))
        .and_then(Value::as_u64);
    let input_cost_per_million = item
        .get("pricing")
        .and_then(|p| parse_per_token_price(p.get("prompt").or_else(|| p.get("input"))));
    let output_cost_per_million = item
        .get("pricing")
        .and_then(|p| parse_per_token_price(p.get("completion").or_else(|| p.get("output"))));
    let mut capabilities = Vec::new();
    if let Some(mods) = item
        .get("architecture")
        .and_then(|a| a.get("input_modalities"))
        .and_then(Value::as_array)
    {
        for m in mods {
            if let Some(s) = m.as_str() {
                capabilities.push(s.to_string());
            }
        }
    }
    ProviderModelMeta {
        context_window,
        max_output_tokens,
        input_cost_per_million,
        output_cost_per_million,
        capabilities,
    }
}

pub(super) fn extract_gemini_model_meta(item: &Value) -> ProviderModelMeta {
    let context_window = item.get("inputTokenLimit").and_then(Value::as_u64);
    let max_output_tokens = item.get("outputTokenLimit").and_then(Value::as_u64);
    let capabilities = item
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ProviderModelMeta {
        context_window,
        max_output_tokens,
        input_cost_per_million: None,
        output_cost_per_million: None,
        capabilities,
    }
}
