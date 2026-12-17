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
    pub(crate) fn save_host_changes(
        &self,
        changed: &[String],
        save: impl FnOnce() -> std::io::Result<()>,
    ) -> anyhow::Result<()> {
        if changed.is_empty() {
            return Ok(save()?);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for name in changed {
            tx.execute("DELETE FROM host_secrets WHERE name=?1", [name])?;
        }
        save()?;
        tx.commit()?;
        Ok(())
    }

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

#[test]
fn rejected_config_write_keeps_credentials() {
    let db = Storage::open_in_memory().unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute("INSERT INTO host_secrets VALUES ('gpu', x'01')", [])
        .unwrap();
    assert!(db
        .save_host_changes(&["gpu".into()], || Err(std::io::Error::other(
            "write failed"
        )))
        .is_err());
    let count: i64 = db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM host_secrets WHERE name='gpu'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}
