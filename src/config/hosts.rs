use super::GatewayConfig;
use anyhow::ensure;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostAuth {
    #[default]
    Key,
    Password,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeHost {
    pub host: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub auth: HostAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub ollama: OllamaEndpoint,
}

fn ssh_port() -> u16 {
    22
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OllamaEndpoint {
    pub host: String,
    pub port: u16,
}

impl Default for OllamaEndpoint {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 11434,
        }
    }
}

impl ComputeHost {
    pub(super) fn validate(&self, name: &str) -> anyhow::Result<()> {
        ensure!(
            !matches!(name, "" | "." | "..")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
            "Invalid compute host name"
        );
        for address in [&self.host, &self.ollama.host] {
            ensure!(
                !address.is_empty()
                    && address
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b)),
                "Invalid address for compute host {name}"
            );
        }
        ensure!(
            !self.user.trim().is_empty() && self.port != 0 && self.ollama.port != 0,
            "Missing user or invalid port for compute host {name}"
        );
        if let Some(pin) = &self.fingerprint {
            use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
            ensure!(
                pin.strip_prefix("SHA256:")
                    .and_then(|s| STANDARD_NO_PAD.decode(s).ok())
                    .is_some_and(|v| v.len() == 32),
                "Expected SHA256 fingerprint for compute host {name}"
            );
        }
        Ok(())
    }
}

impl GatewayConfig {
    pub(super) fn validate_host_ref(&self, name: &str, supported: bool) -> anyhow::Result<()> {
        ensure!(
            self.hosts.contains_key(name),
            "Unknown compute host '{name}'"
        );
        ensure!(
            supported,
            "Compute host '{name}' requires an OpenAI-compatible chat or embedding provider"
        );
        Ok(())
    }
}
