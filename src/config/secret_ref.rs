//! Secret references used when config lives in PostgreSQL.
//!
//! A config field that holds a credential stores `secret://<uuid>` instead of
//! the plaintext. The runtime snapshot is built by resolving every reference
//! through a [`SecretResolver`] (implemented in `crate::pg::secrets`).

use async_trait::async_trait;

pub const SECRET_REF_PREFIX: &str = "secret://";

/// Returns the secret id when `value` is a `secret://<id>` reference.
pub fn parse_secret_ref(value: &str) -> Option<&str> {
    value
        .strip_prefix(SECRET_REF_PREFIX)
        .filter(|id| !id.is_empty())
}

pub fn make_secret_ref(id: &str) -> String {
    format!("{SECRET_REF_PREFIX}{id}")
}

/// Masked view of a secret returned by APIs. Never contains plaintext.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct MaskedSecret {
    pub secret_ref: String,
    pub label: String,
    /// Last 4 hex chars of sha256(plaintext), e.g. "a91f".
    pub fingerprint: String,
}

#[async_trait]
pub trait SecretResolver: Send + Sync {
    /// Resolve a secret id (without the `secret://` prefix) to plaintext.
    async fn resolve(&self, id: &str) -> anyhow::Result<String>;
    /// Store a new secret and return its id.
    async fn put(&self, label: &str, plaintext: &str, actor: &str) -> anyhow::Result<String>;
}
