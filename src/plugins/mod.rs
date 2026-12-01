//! Built-in access-phase plugins for reverse proxy routes.
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use std::{num::NonZeroU32, sync::Arc};

mod key_auth;
mod rate_limiting;
mod request_termination;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "name", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PluginConfig {
    KeyAuth {
        key_hashes: Vec<String>,
    },
    RateLimiting {
        requests: NonZeroU32,
        window_seconds: NonZeroU32,
    },
    RequestTermination {
        message: String,
    },
}

pub type Rejection = (StatusCode, String);

/// Runs in declaration order. Returning an error stops the chain and forwarding.
pub trait AccessPlugin: Send + Sync {
    fn access(&self, headers: &mut HeaderMap) -> Result<(), Rejection>;
}

impl PluginConfig {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        if let Self::KeyAuth { key_hashes } = self {
            anyhow::ensure!(
                !key_hashes.is_empty()
                    && key_hashes.iter().all(|hash| hash.len() == 64
                        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())),
                "key-auth requires one or more SHA-256 hexadecimal key_hashes"
            );
        }
        Ok(())
    }

    pub(crate) fn build(&self) -> Arc<dyn AccessPlugin> {
        match self {
            Self::KeyAuth { key_hashes } => Arc::new(key_auth::KeyAuth::new(key_hashes)),
            Self::RateLimiting {
                requests,
                window_seconds,
            } => Arc::new(rate_limiting::RateLimiting::new(
                requests.get(),
                window_seconds.get(),
            )),
            Self::RequestTermination { message } => {
                Arc::new(request_termination::RequestTermination(message.clone()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::GatewayMetrics, proxy::ProxyService, GatewayConfig};
    use axum::{body::Body, http::Request};
    use sha2::{Digest, Sha256};
    use std::time::Duration;

    const ROUTE: &str = "[[routes]]\npath = '/api'\ntarget = 'http://localhost'\n";

    #[test]
    fn invalid_plugin_configuration_is_rejected() {
        for plugin in [
            "name = 'key-auth'\nkey_hashes = ['plaintext']",
            "name = 'key-auth'\nkey_hashes = []",
            "name = 'rate-limiting'\nrequests = 0\nwindow_seconds = 1",
            "name = 'request-termination'\nmessage = 'paused'\nunknown = true",
            "name = 'unknown'",
        ] {
            assert!(GatewayConfig::parse(&format!("{ROUTE}[[routes.plugins]]\n{plugin}")).is_err());
        }
    }

    #[test]
    fn key_auth_strips_credentials_and_rejects_ambiguous_keys() {
        let auth = key_auth::KeyAuth::new(&[format!("{:X}", Sha256::digest(b"valid"))]);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "valid".parse().unwrap());
        headers.append("x-api-key", "other".parse().unwrap());
        assert_eq!(
            auth.access(&mut headers).unwrap_err().0,
            StatusCode::UNAUTHORIZED
        );
        headers.insert("x-api-key", "valid".parse().unwrap());
        auth.access(&mut headers).unwrap();
        assert!(!headers.contains_key("x-api-key"));
    }

    #[tokio::test]
    async fn proxy_rejections_follow_route_order_and_share_quota() {
        let digest = format!("{:x}", Sha256::digest(b"valid"));
        let config = GatewayConfig::parse(&format!(
            "{ROUTE}
            [[routes.plugins]]
            name = 'key-auth'
            key_hashes = ['{digest}']
            [[routes.plugins]]
            name = 'rate-limiting'
            requests = 1
            window_seconds = 60
            [[routes.plugins]]
            name = 'request-termination'
            message = 'Maintenance'
        "
        ))
        .unwrap();
        let metrics = Arc::new(GatewayMetrics::new());
        let proxy = ProxyService::new(
            ProxyService::routes_from_config(&config.routes, &Default::default()),
            metrics.clone(),
            Duration::from_secs(1),
        );
        for (key, expected) in [
            ("wrong", StatusCode::UNAUTHORIZED),
            ("valid", StatusCode::SERVICE_UNAVAILABLE),
            ("valid", StatusCode::TOO_MANY_REQUESTS),
        ] {
            let req = Request::builder()
                .uri("/api")
                .header("x-api-key", key)
                .body(Body::empty())
                .unwrap();
            let (status, message) = proxy.clone().forward(req).await.unwrap_err();
            assert_eq!(status, expected);
            if status == StatusCode::SERVICE_UNAVAILABLE {
                assert_eq!(message, "Maintenance");
            }
        }
        assert_eq!(metrics.detailed().total_requests, 3);
    }
}
