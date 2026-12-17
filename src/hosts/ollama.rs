//! HTTP requests always target the local end of this host's pinned tunnel.
use reqwest::StatusCode;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(crate) type Pull = watch::Receiver<(Instant, Value)>;

fn upstream_error() -> (StatusCode, String) {
    (
        StatusCode::BAD_GATEWAY,
        "Ollama did not return a valid response.".into(),
    )
}

pub(crate) struct Ollama {
    pub client: reqwest::Client,
    pub base: String,
    pub pulls: Mutex<HashMap<String, Pull>>,
}

impl Ollama {
    pub async fn get(&self, path: &'static str) -> Option<Value> {
        let request = self
            .client
            .get(format!("{}/api/{path}", self.base))
            .header("Connection", "close")
            .timeout(Duration::from_secs(5));
        Self::json(request).await.ok()
    }

    pub fn error_message(body: &Value) -> Option<String> {
        body.get("error")?
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.chars().take(300).collect())
    }

    pub async fn send(
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, (StatusCode, String)> {
        let response = request.send().await.map_err(|_| upstream_error())?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let message = Self::body(response, 65536)
            .await
            .and_then(|v| Self::error_message(&v))
            .unwrap_or_else(|| format!("Ollama returned HTTP {status}"));
        Err((
            if status == StatusCode::NOT_FOUND {
                status
            } else {
                StatusCode::BAD_GATEWAY
            },
            message,
        ))
    }

    async fn body(mut response: reqwest::Response, limit: usize) -> Option<Value> {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > limit {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).ok()
    }

    pub async fn json(request: reqwest::RequestBuilder) -> Result<Value, (StatusCode, String)> {
        let body = Self::body(Self::send(request).await?, 4 * 1024 * 1024)
            .await
            .ok_or_else(upstream_error)?;
        if let Some(message) = Self::error_message(&body) {
            return Err((StatusCode::BAD_GATEWAY, message));
        }
        (body.is_object() && body.get("error").is_none())
            .then_some(body)
            .ok_or_else(upstream_error)
    }

    // Each tunnel owns its registry. A newer POST can start a fresh pull after completion.
    pub fn pull_jobs(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pull>> {
        let mut jobs = self.pulls.lock().unwrap();
        jobs.retain(|_, rx| {
            rx.has_changed().is_ok() || rx.borrow().0.elapsed() < Duration::from_secs(300)
        });
        jobs
    }

    pub async fn version(&self) -> Option<String> {
        let data = self.get("version").await?;
        let version = data["version"].as_str()?;
        (!version.is_empty() && version.len() < 64).then(|| version.to_owned())
    }
}
