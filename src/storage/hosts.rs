use super::*;
use crate::{config::ComputeHost, hosts::HostSecret, oauth::OAuthCipher};

// A name reused for a different SSH identity must not inherit its credentials.
fn aad(name: &str, host: &ComputeHost) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(
        "compute-host/v1",
        name,
        &host.host,
        host.port,
        &host.user,
        host.auth,
        &host.fingerprint,
    ))?)
}

impl Storage {
    pub(crate) fn put_host_secret(
        &self,
        name: &str,
        host: &ComputeHost,
        secret: &HostSecret,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            host.fingerprint.is_some() && secret.matches(host.auth),
            "Invalid host credentials"
        );
        let blob =
            OAuthCipher::from_env()?.encrypt(&serde_json::to_vec(secret)?, &aad(name, host)?)?;
        self.conn.lock().unwrap().execute(
            "INSERT INTO host_secrets(name, ciphertext) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET ciphertext=excluded.ciphertext",
            params![name, blob],
        )?;
        Ok(())
    }

    pub(crate) fn host_secret(
        &self,
        name: &str,
        host: &ComputeHost,
    ) -> anyhow::Result<Option<HostSecret>> {
        let blob: Option<Vec<u8>> = self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT ciphertext FROM host_secrets WHERE name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        let Some(blob) = blob else { return Ok(None) };
        let plaintext = OAuthCipher::from_env()?.decrypt(&blob, &aad(name, host)?)?;
        Ok(Some(serde_json::from_slice(&plaintext)?))
    }

    pub(crate) fn delete_host_secret(&self, name: &str) -> anyhow::Result<()> {
        self.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM host_secrets WHERE name=?1", [name])?;
        Ok(())
    }
}
