//! HTTP requests always target the local end of this host's pinned tunnel.
use serde_json::Value;
use std::time::Duration;

pub(crate) struct Ollama {
    pub client: reqwest::Client,
    pub base: String,
}

impl Ollama {
    pub async fn get(&self, path: &'static str) -> Option<Value> {
        let request = self
            .client
            .get(format!("{}/api/{path}", self.base))
            .header("Connection", "close")
            .timeout(Duration::from_secs(5));
        Self::json(request).await
    }

    pub async fn json(request: reqwest::RequestBuilder) -> Option<Value> {
        let mut response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes).ok()?;
        (body.is_object() && body.get("error").is_none()).then_some(body)
    }
    pub async fn version(&self) -> Option<String> {
        let data = self.get("version").await?;
        let version = data["version"].as_str()?;
        (!version.is_empty() && version.len() < 64).then(|| version.to_owned())
    }
}
