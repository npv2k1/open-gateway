use super::*;

impl Storage {
    /// Hash a raw virtual key to lowercase hex SHA-256
    pub fn hash_virtual_key(raw: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Generate a new virtual API key string (`sk-og-<32hex>`) and display prefix
    pub(in crate::storage) fn generate_raw_key() -> (String, String) {
        let hex_part = uuid::Uuid::new_v4().simple().to_string();
        let raw = format!("sk-og-{}", hex_part);
        let prefix = format!("{}…{}", &raw[..10], &raw[raw.len() - 4..]);
        (raw, prefix)
    }

    pub(in crate::storage) fn row_to_virtual_key(
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<VirtualKeyRecord> {
        let allowed_raw: String = row.get(3)?;
        let allowed_gw_raw: String = row.get(13)?;
        let metadata_raw: String = row.get(10)?;
        let allowed_models: Vec<String> = serde_json::from_str(&allowed_raw).unwrap_or_default();
        let allowed_gateways: Vec<String> =
            serde_json::from_str(&allowed_gw_raw).unwrap_or_default();
        let metadata: serde_json::Value =
            serde_json::from_str(&metadata_raw).unwrap_or_else(|_| serde_json::json!({}));

        Ok(VirtualKeyRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            key_prefix: row.get(2)?,
            allowed_models,
            allowed_gateways,
            allowed_mcp_servers: serde_json::from_str(&row.get::<_, String>(15)?)
                .unwrap_or_default(),
            capture: row
                .get::<_, String>(14)
                .unwrap_or_else(|_| "allow".to_string()),
            max_budget_usd: row.get(4)?,
            spend_usd: row.get(5)?,
            rpm_limit: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u32),
            tpm_limit: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
            enabled: row.get::<_, i64>(8)? != 0,
            expires_at: row.get(9)?,
            metadata,
            created_at: row.get(11)?,
            last_used_at: row.get(12)?,
        })
    }

    /// Create a new virtual API key and return the raw secret once
    pub fn create_virtual_key(
        &self,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        self.create_virtual_key_with_id(uuid::Uuid::new_v4().to_string(), req)
    }

    pub(crate) fn create_virtual_key_with_id(
        &self,
        id: String,
        req: CreateVirtualKeyRequest,
    ) -> anyhow::Result<CreatedVirtualKey> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            anyhow::bail!("Virtual key name cannot be empty");
        }

        let (raw_key, key_prefix) = Self::generate_raw_key();
        let key_hash = Self::hash_virtual_key(&raw_key);
        let allowed_models_json = serde_json::to_string(&req.allowed_models)?;
        let allowed_gateways_json = serde_json::to_string(&req.allowed_gateways)?;
        let allowed_mcp_servers_json = serde_json::to_string(&req.allowed_mcp_servers)?;
        let metadata_val = req.metadata.unwrap_or_else(|| serde_json::json!({}));
        let metadata_json = serde_json::to_string(&metadata_val)?;
        let created_at = chrono::Utc::now().to_rfc3339();

        let capture = normalize_capture_policy(req.capture.as_deref())?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        conn.execute(
            "INSERT INTO virtual_keys (
                id, name, key_prefix, key_hash, allowed_models, allowed_gateways,
                capture_policy, max_budget_usd, spend_usd, rpm_limit, tpm_limit,
                enabled, expires_at, metadata, created_at, allowed_mcp_servers
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0.0, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                id,
                name,
                key_prefix,
                key_hash,
                allowed_models_json,
                allowed_gateways_json,
                capture,
                req.max_budget_usd,
                req.rpm_limit.map(|v| v as i64),
                req.tpm_limit.map(|v| v as i64),
                if req.enabled { 1 } else { 0 },
                req.expires_at,
                metadata_json,
                created_at,
                allowed_mcp_servers_json,
            ],
        )?;

        let record = VirtualKeyRecord {
            id,
            name,
            key_prefix,
            allowed_models: req.allowed_models,
            allowed_gateways: req.allowed_gateways,
            allowed_mcp_servers: req.allowed_mcp_servers,
            capture,
            max_budget_usd: req.max_budget_usd,
            spend_usd: 0.0,
            rpm_limit: req.rpm_limit,
            tpm_limit: req.tpm_limit,
            enabled: req.enabled,
            expires_at: req.expires_at,
            metadata: metadata_val,
            created_at,
            last_used_at: None,
        };

        Ok(CreatedVirtualKey { record, raw_key })
    }

    /// List all virtual keys (newest first)
    pub fn list_virtual_keys(&self) -> anyhow::Result<Vec<VirtualKeyRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let mut stmt = conn.prepare(
            "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                    rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                    allowed_gateways, capture_policy, allowed_mcp_servers
             FROM virtual_keys
             ORDER BY created_at DESC",
        )?;

        let rows = stmt.query_map([], Self::row_to_virtual_key)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Look up a virtual key by its raw secret string
    pub fn get_virtual_key_by_raw(
        &self,
        raw_key: &str,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let hash = Self::hash_virtual_key(raw_key);
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let record = conn
            .query_row(
                "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                        allowed_gateways, capture_policy, allowed_mcp_servers
                 FROM virtual_keys
                 WHERE key_hash = ?1",
                params![hash],
                Self::row_to_virtual_key,
            )
            .optional()?;
        Ok(record)
    }

    /// Get a virtual key by ID
    pub fn get_virtual_key(&self, id: &str) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        let record = conn
            .query_row(
                "SELECT id, name, key_prefix, allowed_models, max_budget_usd, spend_usd,
                        rpm_limit, tpm_limit, enabled, expires_at, metadata, created_at, last_used_at,
                        allowed_gateways, capture_policy, allowed_mcp_servers
                 FROM virtual_keys
                 WHERE id = ?1",
                params![id],
                Self::row_to_virtual_key,
            )
            .optional()?;
        Ok(record)
    }

    /// Update mutable fields of a virtual key
    pub fn update_virtual_key(
        &self,
        id: &str,
        req: UpdateVirtualKeyRequest,
    ) -> anyhow::Result<Option<VirtualKeyRecord>> {
        let existing = match self.get_virtual_key(id)? {
            Some(k) => k,
            None => return Ok(None),
        };

        let name = req
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or(existing.name);
        let allowed_models = req.allowed_models.unwrap_or(existing.allowed_models);
        let allowed_gateways = req.allowed_gateways.unwrap_or(existing.allowed_gateways);
        let allowed_mcp_servers = req
            .allowed_mcp_servers
            .unwrap_or(existing.allowed_mcp_servers);
        let capture = match req.capture.as_deref() {
            Some(c) => normalize_capture_policy(Some(c))?,
            None => existing.capture,
        };
        let max_budget_usd = req.max_budget_usd.unwrap_or(existing.max_budget_usd);
        let rpm_limit = req.rpm_limit.unwrap_or(existing.rpm_limit);
        let tpm_limit = req.tpm_limit.unwrap_or(existing.tpm_limit);
        let enabled = req.enabled.unwrap_or(existing.enabled);
        let expires_at = req.expires_at.unwrap_or(existing.expires_at);
        let metadata = req.metadata.unwrap_or(existing.metadata);

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;

        conn.execute(
            "UPDATE virtual_keys
             SET name = ?1, allowed_models = ?2, allowed_gateways = ?3, capture_policy = ?4,
                 max_budget_usd = ?5, rpm_limit = ?6, tpm_limit = ?7, enabled = ?8,
                 expires_at = ?9, metadata = ?10, allowed_mcp_servers = ?11
             WHERE id = ?12 AND (enabled = 1 OR id NOT LIKE 'vdaily-room-%')",
            params![
                name,
                serde_json::to_string(&allowed_models)?,
                serde_json::to_string(&allowed_gateways)?,
                capture,
                max_budget_usd,
                rpm_limit.map(|v| v as i64),
                tpm_limit.map(|v| v as i64),
                if enabled { 1 } else { 0 },
                expires_at,
                serde_json::to_string(&metadata)?,
                serde_json::to_string(&allowed_mcp_servers)?,
                id,
            ],
        )?;

        drop(conn);
        self.get_virtual_key(id)
    }

    /// Reset spend_usd back to 0.0 for a virtual key
    pub fn reset_virtual_key_spend(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE virtual_keys SET spend_usd = 0.0 WHERE id = ?1",
            params![id],
        )?;
        Ok(changed > 0)
    }

    /// Delete a virtual key by ID
    pub fn delete_virtual_key(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let changed = conn.execute("DELETE FROM virtual_keys WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// A single SQLite statement serializes admission across connections and processes.
    pub(crate) fn reserve_budget(
        &self,
        request_id: &str,
        key_id: &str,
        amount: f64,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            amount.is_finite() && amount >= 0.0,
            "Invalid budget estimate"
        );
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let inserted = conn.execute(
            "INSERT INTO llm_budget_reservations(request_id, virtual_key_id, amount_usd)
             SELECT ?1, id, ?3 FROM virtual_keys
             WHERE id = ?2 AND (max_budget_usd IS NULL OR spend_usd + ?3 +
                 (SELECT COALESCE(SUM(amount_usd), 0) FROM llm_budget_reservations WHERE virtual_key_id = ?2)
                 <= max_budget_usd)",
            params![request_id, key_id, amount],
        )?;
        Ok(inserted == 1)
    }

    /// Charge reported usage and release the hold together. Replays have no effect.
    pub(crate) fn settle_budget(&self, request_id: &str, cost_usd: f64) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if cost_usd > 0.0 {
            tx.execute(
                "UPDATE virtual_keys SET spend_usd = spend_usd + ?2, last_used_at = ?3
                 WHERE id = (SELECT virtual_key_id FROM llm_budget_reservations WHERE request_id = ?1)",
                params![request_id, cost_usd, chrono::Utc::now().to_rfc3339()],
            )?;
        }
        tx.execute(
            "DELETE FROM llm_budget_reservations WHERE request_id = ?1",
            [request_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record spend and last_used_at for a virtual key
    pub fn record_virtual_key_spend(&self, id: &str, cost_usd: f64) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE virtual_keys
             SET spend_usd = spend_usd + ?1, last_used_at = ?2
             WHERE id = ?3",
            params![cost_usd, now, id],
        )?;
        Ok(())
    }

    /// Count virtual keys
    pub fn count_virtual_keys(&self) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("DB lock error: {}", e))?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM virtual_keys", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }
}
