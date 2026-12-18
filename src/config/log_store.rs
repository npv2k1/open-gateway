use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogStoreConfig {
    pub enabled: bool,
    pub gateways: Vec<String>,
    pub url_env: String,
    pub spool_key_env: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spool_dir: Option<PathBuf>,
    pub max_body_kb: usize,
    pub queue_max_mb: usize,
    pub spool_max_mb: usize,
}

impl Default for LogStoreConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            gateways: Vec::new(),
            url_env: "OG_LOGS_DB_URL".into(),
            spool_key_env: crate::oauth::crypto::SECRET_KEY_ENV.into(),
            spool_dir: None,
            max_body_kb: 256,
            queue_max_mb: 16,
            spool_max_mb: 256,
        }
    }
}

impl LogStoreConfig {
    pub(crate) fn spool_path(&self, sqlite_path: &str) -> PathBuf {
        self.spool_dir.clone().unwrap_or_else(|| {
            Path::new(sqlite_path)
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("log-store-spool")
        })
    }

    pub(crate) fn validate(&self, gateway_exists: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        for name in [&self.url_env, &self.spool_key_env] {
            let mut bytes = name.bytes();
            anyhow::ensure!(
                bytes
                    .next()
                    .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
                    && name.len() <= 128
                    && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric()),
                "log_store credential references must be environment variable names"
            );
        }
        anyhow::ensure!(
            (1..=1024).contains(&self.max_body_kb) && (1..=512).contains(&self.queue_max_mb),
            "log_store max_body_kb must be 1–1024 and queue_max_mb must be 1–512"
        );
        anyhow::ensure!(
            (1..=65_536).contains(&self.spool_max_mb)
                && self
                    .spool_dir
                    .as_ref()
                    .is_none_or(|path| !path.as_os_str().is_empty()),
            "log_store requires a positive spool quota and a nonempty spool directory"
        );
        if self.enabled {
            anyhow::ensure!(
                !self.gateways.is_empty() && self.gateways.iter().all(|id| gateway_exists(id)),
                "log_store.gateways must identify at least one configured gateway"
            );
        }
        Ok(())
    }
}
