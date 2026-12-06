//! Gemini CLI (Google Code Assist) transport for Gemini-format providers.
//!
//! Gemini CLI talks to `cloudcode-pa.googleapis.com/v1internal` with a Google OAuth user
//! token instead of the public Generative Language API. The request body is the normal
//! Gemini `generateContent` payload wrapped as `{model, project, request}`, and every response
//! (non-streaming body or SSE event) is wrapped as `{"response": <GenerateContentResponse>}`.
//! The project comes from the provider's `account_id`, otherwise from `loadCodeAssist`
//! (onboarding the free tier when the account has no project yet), cached per credential.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};

pub const DEFAULT_BASE_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal";
const CLI_VERSION: &str = "0.34.0";
const API_CLIENT: &str = "google-genai-sdk/1.41.0 gl-node/v22.19.0";

/// `{base}:generateContent` or `{base}:streamGenerateContent?alt=sse`.
pub fn build_url(base: &str, stream: bool) -> String {
    let base = base.trim_end_matches('/');
    let base = if base.is_empty() {
        DEFAULT_BASE_URL
    } else {
        base
    };
    if stream {
        format!("{base}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}:generateContent")
    }
}

pub fn user_agent(model: &str) -> String {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("GeminiCLI/{CLI_VERSION}/{model} ({platform}; {arch}; terminal)")
}

pub fn apply_headers(
    req: reqwest::RequestBuilder,
    model: &str,
    stream: bool,
) -> reqwest::RequestBuilder {
    let req = req
        .header(reqwest::header::USER_AGENT, user_agent(model))
        .header("X-Goog-Api-Client", API_CLIENT);
    if stream {
        req.header(reqwest::header::ACCEPT, "text/event-stream")
    } else {
        req
    }
}

pub fn wrap_payload(model: &str, project: &str, payload: &Value) -> Value {
    let model = model.strip_prefix("models/").unwrap_or(model);
    json!({
        "model": model,
        "project": project,
        "user_prompt_id": uuid::Uuid::new_v4().to_string(),
        "request": payload,
    })
}

/// `{"response": X, ...}` -> `X`; anything else is returned unchanged (e.g. error bodies).
pub fn unwrap_response(value: Value) -> Value {
    match value {
        Value::Object(mut map) if map.get("response").is_some_and(Value::is_object) => {
            map.remove("response").unwrap_or(Value::Null)
        }
        other => other,
    }
}

/// Rewrites SSE `data:` lines from `{"response": X}` to `X`, buffering partial lines.
#[derive(Default)]
pub struct SseUnwrapper {
    buf: Vec<u8>,
}

impl SseUnwrapper {
    pub fn push(&mut self, chunk: &[u8]) -> Bytes {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            out.extend_from_slice(&Self::rewrite_line(&line));
        }
        Bytes::from(out)
    }

    pub fn finish(&mut self) -> Bytes {
        let rest = std::mem::take(&mut self.buf);
        Bytes::from(Self::rewrite_line(&rest))
    }

    fn rewrite_line(line: &[u8]) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(line) else {
            return line.to_vec();
        };
        let body = text.trim_end_matches(['\r', '\n']);
        let Some(data) = body.strip_prefix("data:") else {
            return line.to_vec();
        };
        match serde_json::from_str::<Value>(data.trim_start()) {
            Ok(v) => {
                let ending = &text[body.len()..];
                format!("data: {}{}", unwrap_response(v), ending).into_bytes()
            }
            Err(_) => line.to_vec(),
        }
    }
}

/// Re-wraps an upstream response so downstream Gemini parsing sees plain Gemini payloads.
pub async fn unwrap_upstream_response(resp: reqwest::Response, stream: bool) -> reqwest::Response {
    if !resp.status().is_success() {
        return resp;
    }
    let status = resp.status();
    let headers = resp.headers().clone();
    let mut builder = axum::http::Response::builder().status(status);
    for (k, v) in headers.iter() {
        if k == reqwest::header::CONTENT_LENGTH {
            continue;
        }
        builder = builder.header(k, v);
    }
    let body = if stream {
        let upstream = resp.bytes_stream().boxed();
        let s = futures::stream::unfold(
            (upstream, SseUnwrapper::default(), false),
            |(mut upstream, mut unwrapper, done)| async move {
                if done {
                    return None;
                }
                match upstream.next().await {
                    Some(Ok(b)) => Some((Ok(unwrapper.push(&b)), (upstream, unwrapper, false))),
                    Some(Err(e)) => Some((Err(e), (upstream, unwrapper, true))),
                    None => {
                        let rest = unwrapper.finish();
                        Some((Ok(rest), (upstream, unwrapper, true)))
                    }
                }
            },
        );
        reqwest::Body::wrap_stream(s)
    } else {
        match resp.bytes().await {
            Ok(b) => match serde_json::from_slice::<Value>(&b) {
                Ok(v) => reqwest::Body::from(unwrap_response(v).to_string()),
                Err(_) => reqwest::Body::from(b),
            },
            Err(e) => reqwest::Body::from(format!(
                "{{\"error\":{{\"message\":\"Failed reading Code Assist response: {}\"}}}}",
                e.to_string().replace('"', "'")
            )),
        }
    };
    let built = builder
        .body(body)
        .unwrap_or_else(|_| axum::http::Response::new(reqwest::Body::from("")));
    reqwest::Response::from(built)
}

fn project_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn project_from(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(o) => o
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// Project for a credential: explicit override, cached value, or `loadCodeAssist`/`onboardUser`.
pub async fn resolve_project(
    client: &reqwest::Client,
    base: &str,
    cache_key: &str,
    token: &str,
    explicit: Option<&str>,
) -> anyhow::Result<String> {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(p.to_string());
    }
    if let Some(p) = project_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(cache_key)
        .cloned()
    {
        return Ok(p);
    }
    let project = discover_project(client, base, token).await?;
    project_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cache_key.to_string(), project.clone());
    Ok(project)
}

async fn call(
    client: &reqwest::Client,
    base: &str,
    method: &str,
    token: &str,
    body: &Value,
) -> anyhow::Result<Value> {
    let base = base.trim_end_matches('/');
    let base = if base.is_empty() {
        DEFAULT_BASE_URL
    } else {
        base
    };
    let resp = client
        .post(format!("{base}:{method}"))
        .bearer_auth(token)
        .header(reqwest::header::USER_AGENT, user_agent("gemini-cli"))
        .header("X-Goog-Api-Client", API_CLIENT)
        .json(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(
            "Code Assist {method} failed ({status}): {}",
            text.chars().take(300).collect::<String>()
        );
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn discover_project(
    client: &reqwest::Client,
    base: &str,
    token: &str,
) -> anyhow::Result<String> {
    let metadata = json!({
        "ideType": "IDE_UNSPECIFIED",
        "platform": "PLATFORM_UNSPECIFIED",
        "pluginType": "GEMINI",
    });
    let loaded = call(
        client,
        base,
        "loadCodeAssist",
        token,
        &json!({ "metadata": metadata }),
    )
    .await?;
    if let Some(p) = loaded.get("cloudaicompanionProject").and_then(project_from) {
        return Ok(p);
    }

    // No project yet: onboard the default tier (free tier for personal accounts).
    let tier = loaded
        .get("allowedTiers")
        .and_then(Value::as_array)
        .and_then(|tiers| {
            tiers
                .iter()
                .find(|t| t.get("isDefault").and_then(Value::as_bool) == Some(true))
                .or_else(|| tiers.first())
        })
        .and_then(|t| t.get("id").and_then(Value::as_str))
        .unwrap_or("free-tier")
        .to_string();
    let body = json!({ "tierId": tier, "metadata": metadata });
    for _ in 0..10 {
        let op = call(client, base, "onboardUser", token, &body).await?;
        if op.get("done").and_then(Value::as_bool) == Some(true) {
            if let Some(p) = op
                .pointer("/response/cloudaicompanionProject")
                .and_then(project_from)
            {
                return Ok(p);
            }
            break;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    anyhow::bail!(
        "Could not determine a Code Assist project for this Google account; set the provider's account_id to a GCP project ID"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_urls_and_wraps_payload() {
        assert_eq!(
            build_url("", true),
            "https://cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            build_url("https://x/v1internal/", false),
            "https://x/v1internal:generateContent"
        );
        let w = wrap_payload("models/gemini-2.5-pro", "proj-1", &json!({"contents": []}));
        assert_eq!(w["model"], "gemini-2.5-pro");
        assert_eq!(w["project"], "proj-1");
        assert_eq!(w["request"], json!({"contents": []}));
        assert!(user_agent("m").starts_with("GeminiCLI/0.34.0/m ("));
    }

    #[test]
    fn unwraps_body_and_sse_across_chunks() {
        assert_eq!(
            unwrap_response(json!({"response": {"a": 1}, "traceId": "t"})),
            json!({"a": 1})
        );
        assert_eq!(
            unwrap_response(json!({"error": {"code": 429}})),
            json!({"error": {"code": 429}})
        );
        let mut u = SseUnwrapper::default();
        let mut out = Vec::new();
        out.extend_from_slice(&u.push(b"data: {\"response\":{\"x\""));
        out.extend_from_slice(&u.push(b":1}}\r\n\r\ndata: {\"response\":{\"y\":2}}\n"));
        out.extend_from_slice(&u.finish());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "data: {\"x\":1}\r\n\r\ndata: {\"y\":2}\n"
        );
    }

    #[test]
    fn reads_project_variants() {
        assert_eq!(project_from(&json!("p1")), Some("p1".into()));
        assert_eq!(project_from(&json!({"id": "p2"})), Some("p2".into()));
        assert_eq!(project_from(&json!("")), None);
    }
}
