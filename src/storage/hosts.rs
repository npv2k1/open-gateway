use super::*;
use crate::{
    config::ComputeHost,
    hosts::{HostSecret, Sample},
    oauth::OAuthCipher,
};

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
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.save_host_changes(changed, save));
        }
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
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.put_host_secret_blob(name, &blob));
        }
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
        let blob: Option<Vec<u8>> = match crate::pg::ops_b::global() {
            // TODO(pg-sync)
            Some(pg) => crate::pg::ops_b::block_on(pg.host_secret_blob(name))?,
            None => self
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT ciphertext FROM host_secrets WHERE name=?1",
                    [name],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let Some(blob) = blob else { return Ok(None) };
        let plaintext = OAuthCipher::from_env()?.decrypt(&blob, &aad(name, host)?)?;
        Ok(Some(serde_json::from_slice(&plaintext)?))
    }

    pub(crate) fn delete_host_secret(&self, name: &str) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.delete_host_secret(name));
        }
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

impl Storage {
    pub(crate) fn record_host_sample(
        &self,
        name: &str,
        host: &ComputeHost,
        sample: &Sample,
    ) -> anyhow::Result<()> {
        let key = aad(name, host)?;
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.record_host_sample(
                &key,
                sample.at,
                &serde_json::to_string(sample)?,
            ));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO host_metrics(identity,at,sample) VALUES (?1,?2,?3)",
            params![key, sample.at, serde_json::to_string(sample)?],
        )?;
        tx.execute(
            "DELETE FROM host_metrics WHERE at < ?1",
            [sample.at - 3_600_000],
        )?;
        tx.execute(
            "DELETE FROM host_metrics WHERE identity=?1 AND at <= (
                SELECT at FROM host_metrics WHERE identity=?1 ORDER BY at DESC LIMIT 1 OFFSET 240
            )",
            [key],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn host_history(
        &self,
        name: &str,
        host: &ComputeHost,
    ) -> anyhow::Result<Vec<Sample>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            let since = chrono::Utc::now().timestamp_millis() - 3600000;
            let rows = crate::pg::ops_b::block_on(pg.host_history(&aad(name, host)?, since))?;
            return rows
                .iter()
                .map(|s| -> anyhow::Result<Sample> { Ok(serde_json::from_str(s)?) })
                .collect();
        }
        let conn = self.conn.lock().unwrap();
        let mut query = conn
            .prepare("SELECT sample FROM host_metrics WHERE identity=?1 AND at>=?2 ORDER BY at")?;
        let rows = query.query_map(
            params![
                aad(name, host)?,
                chrono::Utc::now().timestamp_millis() - 3600000
            ],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
    }
}

#[test]
fn history_is_bounded_and_scoped_to_ssh_identity() {
    let db = Storage::open_in_memory().unwrap();
    let mut host: ComputeHost = toml::from_str("host='gpu.local'\nuser='runner'").unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    for n in 0..242 {
        db.record_host_sample(
            "gpu",
            &host,
            &Sample {
                at: now - 241 + n,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let history = db.host_history("gpu", &host).unwrap();
    assert_eq!(history.len(), 240);
    assert_eq!(history[0].at, now - 239);
    host.user = "other".into();
    assert!(db.host_history("gpu", &host).unwrap().is_empty());
}
