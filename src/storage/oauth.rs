//! SQLite persistence for encrypted OAuth connections and OAuth audit logs.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Storage;

pub const OAUTH_STATE_ACTIVE: &str = "active";
pub const OAUTH_STATE_EXPIRING: &str = "expiring";
pub const OAUTH_STATE_REFRESHING: &str = "refreshing";
pub const OAUTH_STATE_NEEDS_REAUTH: &str = "needs_reauth";
pub const OAUTH_STATE_REVOKED: &str = "revoked";
pub const OAUTH_STATE_ERROR: &str = "error";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OAuthConnectionSecret {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dcr_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dcr_client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_account_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OAuthConnectionRow {
    pub id: String,
    pub pool_id: String,
    pub owner: Option<String>,
    pub label: Option<String>,
    pub subject: Option<String>,
    pub email: Option<String>,
    pub scopes: Vec<String>,
    pub state: String,
    pub enabled: bool,
    pub token_preview: String,
    pub secret_ciphertext: Vec<u8>,
    pub issued_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub last_refreshed_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub use_count: u64,
    pub last_error: Option<String>,
    pub metadata: Value,
    pub created_at: String,
    pub updated_at: String,
}

/// Safe public summary returned over Admin API and UI (never includes raw secrets or ciphertexts).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthConnectionSummary {
    pub id: String,
    pub pool_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub scopes: Vec<String>,
    pub state: String,
    pub enabled: bool,
    pub token_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refreshed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    pub use_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub metadata: Value,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&OAuthConnectionRow> for OAuthConnectionSummary {
    fn from(r: &OAuthConnectionRow) -> Self {
        Self {
            id: r.id.clone(),
            pool_id: r.pool_id.clone(),
            owner: r.owner.clone(),
            label: r.label.clone(),
            subject: r.subject.clone(),
            email: r.email.clone(),
            scopes: r.scopes.clone(),
            state: r.state.clone(),
            enabled: r.enabled,
            token_preview: r.token_preview.clone(),
            issued_at: r.issued_at,
            expires_at: r.expires_at,
            last_refreshed_at: r.last_refreshed_at,
            last_used_at: r.last_used_at,
            use_count: r.use_count,
            last_error: r.last_error.clone(),
            metadata: r.metadata.clone(),
            created_at: r.created_at.clone(),
            updated_at: r.updated_at.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthAuditEntry {
    pub id: i64,
    pub timestamp: String,
    pub actor: String,
    pub action: String,
    pub pool_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn row_from_rusqlite(row: &rusqlite::Row<'_>) -> rusqlite::Result<OAuthConnectionRow> {
    let scopes_raw: String = row.get(6)?;
    let scopes: Vec<String> = serde_json::from_str(&scopes_raw).unwrap_or_default();
    let meta_raw: String = row.get(17)?;
    let metadata: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| serde_json::json!({}));
    Ok(OAuthConnectionRow {
        id: row.get(0)?,
        pool_id: row.get(1)?,
        owner: row.get(2)?,
        label: row.get(3)?,
        subject: row.get(4)?,
        email: row.get(5)?,
        scopes,
        state: row.get(7)?,
        enabled: row.get::<_, i64>(8)? != 0,
        token_preview: row.get(9)?,
        secret_ciphertext: row.get(10)?,
        issued_at: row.get(11)?,
        expires_at: row.get(12)?,
        last_refreshed_at: row.get(13)?,
        last_used_at: row.get(14)?,
        use_count: row.get::<_, i64>(15)?.max(0) as u64,
        last_error: row.get(16)?,
        metadata,
        created_at: row.get(18)?,
        updated_at: row.get(19)?,
    })
}

impl Storage {
    pub fn upsert_oauth_connection(&self, row: &OAuthConnectionRow) -> anyhow::Result<()> {
        let scopes_json = serde_json::to_string(&row.scopes)?;
        let meta_json = serde_json::to_string(&row.metadata)?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO oauth_connections (
                id, pool_id, owner, label, subject, email, scopes, state, enabled,
                token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at,
                last_used_at, use_count, last_error, metadata, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
             ON CONFLICT(id) DO UPDATE SET
                pool_id = excluded.pool_id,
                owner = excluded.owner,
                label = excluded.label,
                subject = excluded.subject,
                email = excluded.email,
                scopes = excluded.scopes,
                state = excluded.state,
                enabled = excluded.enabled,
                token_preview = excluded.token_preview,
                secret_ciphertext = excluded.secret_ciphertext,
                issued_at = excluded.issued_at,
                expires_at = excluded.expires_at,
                last_refreshed_at = excluded.last_refreshed_at,
                last_used_at = excluded.last_used_at,
                use_count = excluded.use_count,
                last_error = excluded.last_error,
                metadata = excluded.metadata,
                updated_at = excluded.updated_at",
            params![
                row.id,
                row.pool_id,
                row.owner,
                row.label,
                row.subject,
                row.email,
                scopes_json,
                row.state,
                if row.enabled { 1i64 } else { 0i64 },
                row.token_preview,
                row.secret_ciphertext,
                row.issued_at,
                row.expires_at,
                row.last_refreshed_at,
                row.last_used_at,
                row.use_count as i64,
                row.last_error,
                meta_json,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_oauth_connection_row(&self, id: &str) -> anyhow::Result<Option<OAuthConnectionRow>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT id, pool_id, owner, label, subject, email, scopes, state, enabled,
                        token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at,
                        last_used_at, use_count, last_error, metadata, created_at, updated_at
                 FROM oauth_connections WHERE id = ?1",
                params![id],
                row_from_rusqlite,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_oauth_connection_rows(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionRow>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows = Vec::new();
        if let Some(pid) = pool_id {
            let mut stmt = conn.prepare(
                "SELECT id, pool_id, owner, label, subject, email, scopes, state, enabled,
                        token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at,
                        last_used_at, use_count, last_error, metadata, created_at, updated_at
                 FROM oauth_connections WHERE pool_id = ?1 ORDER BY created_at ASC, id ASC",
            )?;
            let iter = stmt.query_map(params![pid], row_from_rusqlite)?;
            for item in iter {
                rows.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, pool_id, owner, label, subject, email, scopes, state, enabled,
                        token_preview, secret_ciphertext, issued_at, expires_at, last_refreshed_at,
                        last_used_at, use_count, last_error, metadata, created_at, updated_at
                 FROM oauth_connections ORDER BY pool_id ASC, created_at ASC, id ASC",
            )?;
            let iter = stmt.query_map([], row_from_rusqlite)?;
            for item in iter {
                rows.push(item?);
            }
        }
        Ok(rows)
    }

    pub fn list_oauth_connections(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionSummary>> {
        let rows = self.list_oauth_connection_rows(pool_id)?;
        Ok(rows.iter().map(OAuthConnectionSummary::from).collect())
    }

    pub fn record_oauth_connection_used(&self, id: &str, now_unix: i64) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE oauth_connections SET use_count = use_count + 1, last_used_at = ?2 WHERE id = ?1",
            params![id, now_unix],
        )?;
        Ok(())
    }

    pub fn update_oauth_connection_state(
        &self,
        id: &str,
        state: &str,
        last_error: Option<&str>,
        updated_at: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE oauth_connections SET state = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, state, last_error, updated_at],
        )?;
        Ok(())
    }

    pub fn set_oauth_connection_enabled(
        &self,
        id: &str,
        enabled: bool,
        updated_at: &str,
    ) -> anyhow::Result<bool> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn.execute(
            "UPDATE oauth_connections SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, if enabled { 1i64 } else { 0i64 }, updated_at],
        )?;
        Ok(n > 0)
    }

    pub fn delete_oauth_connection(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn.execute("DELETE FROM oauth_connections WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    pub fn count_oauth_connections_by_state(&self) -> anyhow::Result<Vec<(String, String, usize)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT pool_id, state, COUNT(*) FROM oauth_connections GROUP BY pool_id, state",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?.max(0) as usize,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn count_oauth_needs_reauth(&self) -> anyhow::Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let c: i64 = conn.query_row(
            "SELECT COUNT(*) FROM oauth_connections WHERE enabled = 1 AND state = ?1",
            params![OAUTH_STATE_NEEDS_REAUTH],
            |r| r.get(0),
        )?;
        Ok(c.max(0) as usize)
    }

    pub fn insert_oauth_audit(
        &self,
        timestamp: &str,
        actor: &str,
        action: &str,
        pool_id: &str,
        connection_id: Option<&str>,
        detail: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO oauth_audit (timestamp, actor, action, pool_id, connection_id, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![timestamp, actor, action, pool_id, connection_id, detail],
        )?;
        Ok(())
    }

    pub fn list_oauth_audit(
        &self,
        pool_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<OAuthAuditEntry>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let cap = limit.clamp(1, 500) as i64;
        let mut out = Vec::new();
        if let Some(pid) = pool_id {
            let mut stmt = conn.prepare(
                "SELECT id, timestamp, actor, action, pool_id, connection_id, detail
                 FROM oauth_audit WHERE pool_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pid, cap], |r| {
                Ok(OAuthAuditEntry {
                    id: r.get(0)?,
                    timestamp: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    pool_id: r.get(4)?,
                    connection_id: r.get(5)?,
                    detail: r.get(6)?,
                })
            })? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, timestamp, actor, action, pool_id, connection_id, detail
                 FROM oauth_audit ORDER BY id DESC LIMIT ?1",
            )?;
            for row in stmt.query_map(params![cap], |r| {
                Ok(OAuthAuditEntry {
                    id: r.get(0)?,
                    timestamp: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    pool_id: r.get(4)?,
                    connection_id: r.get(5)?,
                    detail: r.get(6)?,
                })
            })? {
                out.push(row?);
            }
        }
        Ok(out)
    }
}
