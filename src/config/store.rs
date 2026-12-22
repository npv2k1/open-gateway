//! Where the gateway configuration comes from.
//!
//! `FileConfigStore` (today's TOML behaviour) and `crate::pg::config_store::PgConfigStore`
//! both implement [`ConfigStore`]. The data plane never reads the store on the
//! hot path: it receives a full [`GatewayConfig`] snapshot and hot-swaps it.

use super::GatewayConfig;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSourceKind {
    #[default]
    File,
    Postgres,
}

/// Status reported by `GET {ui}/api/config/source`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSourceStatus {
    pub source: ConfigSourceKind,
    /// Current revision number (0 for file mode).
    pub revision: u64,
    /// True when the store is reachable. False means running on last-known-good.
    pub healthy: bool,
    /// True when the running config came from the last-known-good file.
    pub from_lkg: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevisionSummary {
    pub rev: u64,
    pub created_at: String,
    pub actor: String,
    pub reason: Option<String>,
    /// [{kind,name,op}] where op is "create" | "update" | "delete".
    pub changes: serde_json::Value,
    pub checksum: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevisionDetail {
    #[serde(flatten)]
    pub summary: RevisionSummary,
    /// Canonical config with secrets as `secret://` refs. Never plaintext.
    pub snapshot: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigStoreError {
    #[error("revision conflict: expected {expected}, current {current}")]
    Conflict { expected: String, current: String },
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("not supported by this config source")]
    Unsupported,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// A config loaded from a store, secrets already resolved to plaintext for the runtime.
pub struct LoadedConfig {
    pub config: GatewayConfig,
    pub revision: u64,
    pub from_lkg: bool,
}

#[async_trait]
pub trait ConfigStore: Send + Sync {
    fn kind(&self) -> ConfigSourceKind;
    /// Load the latest config with secrets resolved.
    async fn load(&self) -> anyhow::Result<LoadedConfig>;
    /// Validate and persist a whole new config (plaintext secrets allowed: the
    /// store extracts them). `if_match` is the revision string the client saw.
    async fn apply(
        &self,
        new_config: GatewayConfig,
        actor: &str,
        reason: Option<&str>,
        if_match: Option<&str>,
    ) -> Result<u64, ConfigStoreError>;
    async fn status(&self) -> ConfigSourceStatus;
    async fn list_revisions(&self, limit: u32) -> Result<Vec<RevisionSummary>, ConfigStoreError>;
    async fn get_revision(&self, rev: u64) -> Result<Option<RevisionDetail>, ConfigStoreError>;
    /// Create a new revision whose content equals `rev`.
    async fn rollback(&self, rev: u64, actor: &str) -> Result<u64, ConfigStoreError>;
    /// Notifies the latest revision number whenever the config changes elsewhere.
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
    /// Latest stored snapshot as raw JSON text (secret refs, key order preserved)
    /// together with its revision. `None` when the source keeps no snapshots.
    async fn latest_snapshot_text(&self) -> anyhow::Result<Option<(u64, String)>> {
        Ok(None)
    }
}

/// Today's behaviour: the config is a TOML file. Persisting still goes through the
/// existing file path in `handlers.rs` (validate, backup, atomic write), so `apply`
/// and `rollback` are unsupported here.
pub struct FileConfigStore {
    path: std::path::PathBuf,
    tx: tokio::sync::watch::Sender<u64>,
}

impl FileConfigStore {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        let (tx, _) = tokio::sync::watch::channel(0);
        Self {
            path: path.into(),
            tx,
        }
    }
}

#[async_trait]
impl ConfigStore for FileConfigStore {
    fn kind(&self) -> ConfigSourceKind {
        ConfigSourceKind::File
    }

    async fn load(&self) -> anyhow::Result<LoadedConfig> {
        let config = GatewayConfig::from_file(&self.path)?;
        Ok(LoadedConfig {
            config,
            revision: 0,
            from_lkg: false,
        })
    }

    async fn apply(
        &self,
        _new_config: GatewayConfig,
        _actor: &str,
        _reason: Option<&str>,
        _if_match: Option<&str>,
    ) -> Result<u64, ConfigStoreError> {
        Err(ConfigStoreError::Unsupported)
    }

    async fn status(&self) -> ConfigSourceStatus {
        ConfigSourceStatus {
            source: ConfigSourceKind::File,
            revision: 0,
            healthy: true,
            from_lkg: false,
            detail: None,
        }
    }

    async fn list_revisions(&self, _limit: u32) -> Result<Vec<RevisionSummary>, ConfigStoreError> {
        Ok(Vec::new())
    }

    async fn get_revision(&self, _rev: u64) -> Result<Option<RevisionDetail>, ConfigStoreError> {
        Ok(None)
    }

    async fn rollback(&self, _rev: u64, _actor: &str) -> Result<u64, ConfigStoreError> {
        Err(ConfigStoreError::Unsupported)
    }

    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tx.subscribe()
    }
}
