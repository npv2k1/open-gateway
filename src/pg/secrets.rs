//! See docs/pg-migration-contract.md for the owner and scope of this module (agent 2).

use crate::config::GatewayConfig;
use crate::config::secret_ref::SecretResolver;

/// Replace every plaintext credential field in `config` with a `secret://<id>` ref,
/// storing the plaintext through `store`. Existing refs are left untouched.
/// Returns how many secrets were created.
pub async fn extract_secrets(
    _config: &mut GatewayConfig,
    _store: &dyn SecretResolver,
    _actor: &str,
) -> anyhow::Result<usize> {
    anyhow::bail!("extract_secrets not implemented yet")
}

/// Replace every `secret://<id>` ref in `config` with its plaintext.
pub async fn resolve_secrets(
    _config: &mut GatewayConfig,
    _store: &dyn SecretResolver,
) -> anyhow::Result<()> {
    anyhow::bail!("resolve_secrets not implemented yet")
}
