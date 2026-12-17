use super::{number, Adapter, Events, Meter};
use crate::config::LlmProviderConfig;
use crate::llm::key_balancer::ResolvedProviderKey;
use serde_json::Value;
use std::collections::HashMap;

pub(super) fn endpoint(
    provider: &LlmProviderConfig,
    key: &ResolvedProviderKey,
    model: &str,
    headers: &mut HashMap<String, String>,
) -> Option<String> {
    let base = provider.base_url.trim();
    let mut url = reqwest::Url::parse(if base.is_empty() {
        "https://api.openai.com/v1"
    } else {
        base
    })
    .ok()?;
    let scheme = match url.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    let azure = url.host_str().is_some_and(|host| {
        host.ends_with(".openai.azure.com") || host.ends_with(".services.ai.azure.com")
    });
    let legacy_azure = url.query_pairs().any(|(name, _)| name == "api-version");
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with("/realtime") {
        path.to_owned()
    } else if azure && path.starts_with("/openai/deployments/") {
        if legacy_azure {
            "/openai/realtime".into()
        } else {
            "/openai/v1/realtime".into()
        }
    } else if path.is_empty() {
        if azure {
            "/openai/v1/realtime".into()
        } else {
            "/v1/realtime".into()
        }
    } else {
        format!("{path}/realtime")
    };
    url.set_path(&path);
    let param = if legacy_azure { "deployment" } else { "model" };
    let query: Vec<_> = url
        .query_pairs()
        .filter(|(name, _)| name != "model" && name != "deployment")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair(param, model);
    if let Some(secret) = &key.secret {
        let header = key.header_name.as_deref().unwrap_or(
            if (azure || legacy_azure) && key.oauth_connection_id.is_none() {
                "api-key"
            } else {
                "authorization"
            },
        );
        let prefix = key.oauth_header_prefix.as_deref().unwrap_or(
            if header.eq_ignore_ascii_case("authorization") {
                "Bearer "
            } else {
                ""
            },
        );
        headers.retain(|name, _| !name.eq_ignore_ascii_case(header));
        headers.insert(header.into(), format!("{prefix}{secret}"));
    }
    Some(url.into())
}

pub(super) struct OpenAi {
    model: String,
    public_model: String,
    input_rate: u32,
    output_rate: u32,
}

impl OpenAi {
    pub(super) fn new(model: &str, public_model: &str) -> Self {
        Self {
            model: model.into(),
            public_model: public_model.into(),
            input_rate: 48_000,
            output_rate: 48_000,
        }
    }
}

fn format_bytes_per_second(format: &Value) -> Option<u32> {
    match format["type"].as_str()? {
        "audio/pcmu" | "audio/pcma" => Some(8_000),
        "audio/pcm" => Some(48_000),
        _ => None,
    }
}

impl Adapter for OpenAi {
    fn client(&mut self, mut value: Value, meter: &mut Meter) -> Result<Events, &'static str> {
        if value["type"] == "session.update" && value["session"].get("model").is_some() {
            value["session"]["model"] = Value::String(self.model.clone());
        }
        if value["type"] == "input_audio_buffer.append" {
            let bytes = super::pcm::decode(&value["audio"])?;
            meter.audio_in += bytes.len() as f64 / f64::from(self.input_rate);
        }
        Ok(Events::upstream(value))
    }

    fn server(&mut self, mut value: Value, meter: &mut Meter) -> Events {
        match value["type"].as_str() {
            Some("session.created" | "session.updated") => {
                let audio = &value["session"]["audio"];
                self.input_rate =
                    format_bytes_per_second(&audio["input"]["format"]).unwrap_or(self.input_rate);
                self.output_rate =
                    format_bytes_per_second(&audio["output"]["format"]).unwrap_or(self.output_rate);
                if value["session"].get("model").is_some() {
                    value["session"]["model"] = Value::String(self.public_model.clone());
                }
            }
            Some("response.output_audio.delta") => {
                if let Ok(bytes) = super::pcm::decode(&value["delta"]) {
                    meter.audio_out += bytes.len() as f64 / f64::from(self.output_rate);
                }
            }
            Some("response.done") => {
                let usage = &value["response"]["usage"];
                let stats = &mut meter.tokens;
                stats.input_tokens += number(usage, "input_tokens");
                stats.output_tokens += number(usage, "output_tokens");
                stats.total_tokens += number(usage, "total_tokens");
                stats.audio_input_tokens += number(&usage["input_token_details"], "audio_tokens");
                stats.audio_output_tokens += number(&usage["output_token_details"], "audio_tokens");
            }
            _ => {}
        }
        Events::client(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn azure_deployment_url_normalizes_to_realtime_endpoint() {
        let mut headers = HashMap::new();
        let legacy: LlmProviderConfig = serde_json::from_value(serde_json::json!({
            "base_url": "https://myres.openai.azure.com/openai/deployments/unused?api-version=2025-04-01-preview"
        }))
        .unwrap();
        let key = ResolvedProviderKey {
            key_index: None,
            pool: None,
            label: "azure-key".into(),
            secret: Some("az-secret".into()),
            account_id: None,
            header_name: None,
            query_param_name: None,
            quota: None,
            oauth_connection_id: None,
            oauth_header_prefix: None,
            oauth_extra_headers: HashMap::new(),
        };
        let url = endpoint(&legacy, &key, "gpt-realtime", &mut headers).unwrap();
        assert_eq!(
            url,
            "wss://myres.openai.azure.com/openai/realtime?api-version=2025-04-01-preview&deployment=gpt-realtime"
        );
        assert_eq!(
            headers.get("api-key").map(String::as_str),
            Some("az-secret")
        );

        let mut nextgen_headers = HashMap::new();
        let nextgen: LlmProviderConfig = serde_json::from_value(serde_json::json!({
            "base_url": "https://myres.openai.azure.com/openai/v1"
        }))
        .unwrap();
        let nextgen_url =
            endpoint(&nextgen, &key, "gpt-realtime-mini", &mut nextgen_headers).unwrap();
        assert_eq!(
            nextgen_url,
            "wss://myres.openai.azure.com/openai/v1/realtime?model=gpt-realtime-mini"
        );
        assert_eq!(
            nextgen_headers.get("api-key").map(String::as_str),
            Some("az-secret")
        );
    }
}
