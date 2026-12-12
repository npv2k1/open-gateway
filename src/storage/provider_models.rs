use super::*;

impl Storage {
    pub fn get_provider_models_cache(
        &self,
        gateway: &str,
        provider: &str,
    ) -> anyhow::Result<Option<CachedProviderModels>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT gateway, provider, base_url_hash, models_json, metadata_json, source, fetched_at, error
                 FROM provider_models
                 WHERE gateway = ?1 AND provider = ?2",
                params![gateway, provider],
                |r| {
                    let models_json: String = r.get(3)?;
                    let meta_json: String = r.get(4)?;
                    let models: Vec<String> =
                        serde_json::from_str(&models_json).unwrap_or_default();
                    let metadata: std::collections::HashMap<String, ProviderModelMeta> =
                        serde_json::from_str(&meta_json).unwrap_or_default();
                    Ok(CachedProviderModels {
                        gateway: r.get(0)?,
                        provider: r.get(1)?,
                        base_url_hash: r.get(2)?,
                        models,
                        metadata,
                        source: r.get(5)?,
                        fetched_at: r.get(6)?,
                        error: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn upsert_provider_models_cache(&self, entry: &CachedProviderModels) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        let models_json = serde_json::to_string(&entry.models)?;
        let metadata_json = serde_json::to_string(&entry.metadata)?;
        conn.execute(
            "INSERT INTO provider_models (gateway, provider, base_url_hash, models_json, metadata_json, source, fetched_at, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(gateway, provider) DO UPDATE SET
               base_url_hash = excluded.base_url_hash,
               models_json = excluded.models_json,
               metadata_json = excluded.metadata_json,
               source = excluded.source,
               fetched_at = excluded.fetched_at,
               error = excluded.error",
            params![
                entry.gateway,
                entry.provider,
                entry.base_url_hash,
                models_json,
                metadata_json,
                entry.source,
                entry.fetched_at,
                entry.error
            ],
        )?;
        Ok(())
    }

    pub fn set_provider_models_error(
        &self,
        gateway: &str,
        provider: &str,
        error: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE provider_models SET error = ?3 WHERE gateway = ?1 AND provider = ?2",
            params![gateway, provider, error],
        )?;
        Ok(())
    }
}
