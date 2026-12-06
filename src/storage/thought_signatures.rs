//! SQLite persistence for Gemini `thoughtSignature` tokens keyed by tool call ID.

use super::Storage;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};

pub const THOUGHT_SIGNATURE_TTL_SECS: i64 = 24 * 60 * 60;
pub const THOUGHT_SIGNATURE_MAX_ROWS: usize = 10_000;

impl Storage {
    /// Store a `thoughtSignature` associated with `call_id` (evicting expired and excess rows).
    pub fn put_thought_signature(&self, call_id: &str, signature: &str) -> anyhow::Result<()> {
        self.put_thought_signature_at(
            call_id,
            signature,
            Utc::now().timestamp(),
            THOUGHT_SIGNATURE_MAX_ROWS,
        )
    }

    /// Look up an unexpired `thoughtSignature` for `call_id`.
    pub fn get_thought_signature(&self, call_id: &str) -> anyhow::Result<Option<String>> {
        self.get_thought_signature_at(call_id, Utc::now().timestamp())
    }

    pub(crate) fn put_thought_signature_at(
        &self,
        call_id: &str,
        signature: &str,
        now_secs: i64,
        max_rows: usize,
    ) -> anyhow::Result<()> {
        let call_id = call_id.trim();
        let signature = signature.trim();
        if call_id.is_empty() || signature.is_empty() {
            return Ok(());
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "INSERT INTO gemini_thought_signatures (call_id, signature, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(call_id) DO UPDATE SET
                 signature = excluded.signature,
                 created_at = excluded.created_at",
            params![call_id, signature, now_secs],
        )?;

        let cutoff = now_secs - THOUGHT_SIGNATURE_TTL_SECS;
        conn.execute(
            "DELETE FROM gemini_thought_signatures WHERE created_at < ?1",
            params![cutoff],
        )?;

        conn.execute(
            "DELETE FROM gemini_thought_signatures
             WHERE call_id IN (
                 SELECT call_id FROM gemini_thought_signatures
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT -1 OFFSET ?1
             )",
            params![max_rows as i64],
        )?;

        Ok(())
    }

    pub(crate) fn get_thought_signature_at(
        &self,
        call_id: &str,
        now_secs: i64,
    ) -> anyhow::Result<Option<String>> {
        let call_id = call_id.trim();
        if call_id.is_empty() {
            return Ok(None);
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT signature, created_at FROM gemini_thought_signatures WHERE call_id = ?1",
                params![call_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        match row {
            Some((signature, created_at)) => {
                if created_at < now_secs - THOUGHT_SIGNATURE_TTL_SECS {
                    let _ = conn.execute(
                        "DELETE FROM gemini_thought_signatures WHERE call_id = ?1",
                        params![call_id],
                    );
                    Ok(None)
                } else {
                    Ok(Some(signature))
                }
            }
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thought_signature_roundtrip_ttl_and_eviction() {
        let storage = Storage::open_in_memory().unwrap();
        let base_ts = 1_700_000_000;

        storage
            .put_thought_signature_at("call_a", "sig_alpha", base_ts, 3)
            .unwrap();
        assert_eq!(
            storage
                .get_thought_signature_at("call_a", base_ts + 60)
                .unwrap()
                .as_deref(),
            Some("sig_alpha")
        );

        // Expired after >24h
        assert_eq!(
            storage
                .get_thought_signature_at("call_a", base_ts + THOUGHT_SIGNATURE_TTL_SECS + 1)
                .unwrap(),
            None
        );

        // Max rows eviction keeps newest rows
        storage
            .put_thought_signature_at("call_1", "sig_1", base_ts + 10, 2)
            .unwrap();
        storage
            .put_thought_signature_at("call_2", "sig_2", base_ts + 20, 2)
            .unwrap();
        storage
            .put_thought_signature_at("call_3", "sig_3", base_ts + 30, 2)
            .unwrap();

        assert_eq!(
            storage
                .get_thought_signature_at("call_1", base_ts + 35)
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .get_thought_signature_at("call_2", base_ts + 35)
                .unwrap()
                .as_deref(),
            Some("sig_2")
        );
        assert_eq!(
            storage
                .get_thought_signature_at("call_3", base_ts + 35)
                .unwrap()
                .as_deref(),
            Some("sig_3")
        );
    }
}
