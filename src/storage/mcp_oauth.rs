//! Storage for the MCP OAuth authorization server: dynamically registered
//! clients, authorization codes and tokens. Codes, tokens and client secrets
//! are stored as SHA-256 hashes only; they are high-entropy random strings.

use super::*;

pub(super) fn init(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS mcp_oauth_clients (
            client_id TEXT PRIMARY KEY,
            secret_hash TEXT,
            client_name TEXT NOT NULL,
            redirect_uris TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS mcp_oauth_codes (
            code_hash TEXT PRIMARY KEY,
            client_id TEXT NOT NULL,
            redirect_uri TEXT NOT NULL,
            code_challenge TEXT NOT NULL,
            scope TEXT NOT NULL,
            subject TEXT NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS mcp_oauth_tokens (
            token_hash TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            client_id TEXT NOT NULL,
            subject TEXT NOT NULL,
            scope TEXT NOT NULL,
            family TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            revoked INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_family ON mcp_oauth_tokens(family);
        CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_expires ON mcp_oauth_tokens(expires_at);
        ",
    )?;
    Ok(())
}

pub fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A client registered through RFC 7591 dynamic client registration
#[derive(Debug, Clone)]
pub struct McpOAuthClientRow {
    pub client_id: String,
    pub secret_hash: Option<String>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
}

/// An authorization code, as issued
#[derive(Debug, Clone)]
pub struct McpOAuthCode {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scope: String,
    pub subject: String,
}

/// A live (unexpired, unrevoked) token
#[derive(Debug, Clone)]
pub struct McpOAuthToken {
    pub client_id: String,
    pub subject: String,
    pub scope: String,
    pub family: String,
}

/// Outcome of looking up a refresh token for rotation
#[derive(Debug)]
pub enum RefreshLookup {
    Live(McpOAuthToken),
    /// A rotated-out token was presented again: its family has been revoked.
    Reused,
    Invalid,
}

const MAX_DCR_CLIENTS: i64 = 500;

impl Storage {
    pub fn mcp_oauth_register_client(
        &self,
        row: &McpOAuthClientRow,
        now: i64,
    ) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_register_client(row, now));
        }
        let conn = self.conn.lock().unwrap();
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM mcp_oauth_clients", [], |r| r.get(0))?;
        if count >= MAX_DCR_CLIENTS {
            // Drop clients that never completed a sign-in, oldest first.
            conn.execute(
                "DELETE FROM mcp_oauth_clients WHERE client_id IN (
                    SELECT client_id FROM mcp_oauth_clients WHERE last_used_at IS NULL
                    ORDER BY created_at LIMIT 50)",
                [],
            )?;
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM mcp_oauth_clients", [], |r| r.get(0))?;
            anyhow::ensure!(count < MAX_DCR_CLIENTS, "too many registered clients");
        }
        conn.execute(
            "INSERT INTO mcp_oauth_clients(client_id, secret_hash, client_name, redirect_uris, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                row.client_id,
                row.secret_hash,
                row.client_name,
                serde_json::to_string(&row.redirect_uris)?,
                now
            ],
        )?;
        Ok(())
    }

    pub fn mcp_oauth_client(&self, client_id: &str) -> anyhow::Result<Option<McpOAuthClientRow>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_client(client_id));
        }
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT client_id, secret_hash, client_name, redirect_uris
             FROM mcp_oauth_clients WHERE client_id=?1",
            [client_id],
            |r| {
                let uris: String = r.get(3)?;
                Ok(McpOAuthClientRow {
                    client_id: r.get(0)?,
                    secret_hash: r.get(1)?,
                    client_name: r.get(2)?,
                    redirect_uris: serde_json::from_str(&uris).unwrap_or_default(),
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn mcp_oauth_save_code(
        &self,
        code: &str,
        row: &McpOAuthCode,
        expires_at: i64,
    ) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_save_code(code, row, expires_at));
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_oauth_codes WHERE expires_at <= ?1",
            [expires_at - 3600],
        )?;
        conn.execute(
            "INSERT INTO mcp_oauth_codes(code_hash, client_id, redirect_uri, code_challenge, scope, subject, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                hash_secret(code),
                row.client_id,
                row.redirect_uri,
                row.code_challenge,
                row.scope,
                row.subject,
                expires_at
            ],
        )?;
        Ok(())
    }

    /// Take a code: it is deleted whether or not it is still valid, so it can
    /// be redeemed at most once.
    pub fn mcp_oauth_take_code(
        &self,
        code: &str,
        now: i64,
    ) -> anyhow::Result<Option<McpOAuthCode>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_take_code(code, now));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let hash = hash_secret(code);
        let row = tx
            .query_row(
                "SELECT client_id, redirect_uri, code_challenge, scope, subject, expires_at
                 FROM mcp_oauth_codes WHERE code_hash=?1",
                [&hash],
                |r| {
                    Ok((
                        McpOAuthCode {
                            client_id: r.get(0)?,
                            redirect_uri: r.get(1)?,
                            code_challenge: r.get(2)?,
                            scope: r.get(3)?,
                            subject: r.get(4)?,
                        },
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        tx.execute("DELETE FROM mcp_oauth_codes WHERE code_hash=?1", [&hash])?;
        tx.commit()?;
        Ok(row.and_then(|(code, expires)| (expires > now).then_some(code)))
    }

    /// Store an access and a refresh token for one grant (same family).
    #[allow(clippy::too_many_arguments)]
    pub fn mcp_oauth_save_tokens(
        &self,
        access: &str,
        access_expires: i64,
        refresh: &str,
        refresh_expires: i64,
        token: &McpOAuthToken,
        now: i64,
    ) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_save_tokens(
                access,
                access_expires,
                refresh,
                refresh_expires,
                token,
                now,
            ));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        // Keep rotated-out refresh tokens until they expire (reuse detection).
        tx.execute("DELETE FROM mcp_oauth_tokens WHERE expires_at <= ?1", [now])?;
        for (secret, kind, expires) in [
            (access, "access", access_expires),
            (refresh, "refresh", refresh_expires),
        ] {
            tx.execute(
                "INSERT INTO mcp_oauth_tokens(token_hash, kind, client_id, subject, scope, family, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    hash_secret(secret),
                    kind,
                    token.client_id,
                    token.subject,
                    token.scope,
                    token.family,
                    expires,
                    now
                ],
            )?;
        }
        tx.execute(
            "UPDATE mcp_oauth_clients SET last_used_at=?2 WHERE client_id=?1",
            params![token.client_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn mcp_oauth_access_token(
        &self,
        token: &str,
        now: i64,
    ) -> anyhow::Result<Option<McpOAuthToken>> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_access_token(token, now));
        }
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT client_id, subject, scope, family FROM mcp_oauth_tokens
             WHERE token_hash=?1 AND kind='access' AND revoked=0 AND expires_at > ?2",
            params![hash_secret(token), now],
            |r| {
                Ok(McpOAuthToken {
                    client_id: r.get(0)?,
                    subject: r.get(1)?,
                    scope: r.get(2)?,
                    family: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// Redeem a refresh token for rotation: the token is revoked; presenting a
    /// revoked one again revokes every token of its grant.
    pub fn mcp_oauth_use_refresh_token(
        &self,
        token: &str,
        client_id: &str,
        now: i64,
    ) -> anyhow::Result<RefreshLookup> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(
                pg.mcp_oauth_use_refresh_token(token, client_id, now),
            );
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let hash = hash_secret(token);
        let row = tx
            .query_row(
                "SELECT client_id, subject, scope, family, revoked, expires_at FROM mcp_oauth_tokens
                 WHERE token_hash=?1 AND kind='refresh' AND client_id=?2",
                params![hash, client_id],
                |r| {
                    Ok((
                        McpOAuthToken {
                            client_id: r.get(0)?,
                            subject: r.get(1)?,
                            scope: r.get(2)?,
                            family: r.get(3)?,
                        },
                        r.get::<_, i64>(4)? != 0,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        let out = match row {
            None => RefreshLookup::Invalid,
            Some((_, _, expires)) if expires <= now => RefreshLookup::Invalid,
            Some((token, true, _)) => {
                tx.execute(
                    "UPDATE mcp_oauth_tokens SET revoked=1 WHERE family=?1",
                    [&token.family],
                )?;
                RefreshLookup::Reused
            }
            Some((token, false, _)) => {
                tx.execute(
                    "UPDATE mcp_oauth_tokens SET revoked=1 WHERE token_hash=?1",
                    [&hash],
                )?;
                // The access token issued with it is superseded too.
                tx.execute(
                    "UPDATE mcp_oauth_tokens SET revoked=1 WHERE family=?1 AND kind='access'",
                    [&token.family],
                )?;
                RefreshLookup::Live(token)
            }
        };
        tx.commit()?;
        Ok(out)
    }

    /// Revoke the grant a token belongs to (RFC 7009). Only the client the
    /// token was issued to may revoke it. Unknown tokens are ignored.
    pub fn mcp_oauth_revoke(&self, token: &str, client_id: &str) -> anyhow::Result<()> {
        if let Some(pg) = crate::pg::ops_b::global() {
            // TODO(pg-sync)
            return crate::pg::ops_b::block_on(pg.mcp_oauth_revoke(token, client_id));
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE mcp_oauth_tokens SET revoked=1 WHERE family IN (
                SELECT family FROM mcp_oauth_tokens WHERE token_hash=?1 AND client_id=?2)",
            params![hash_secret(token), client_id],
        )?;
        Ok(())
    }
}
