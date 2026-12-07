//! Gateway-owned Responses objects and conversation lineage.

use super::Storage;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use std::sync::LazyLock;

static RUN_ID: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().simple().to_string());

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS llm_responses (
            id TEXT PRIMARY KEY,
            gateway TEXT NOT NULL,
            owner_key_id TEXT,
            previous_response_id TEXT,
            created_at INTEGER NOT NULL,
            status TEXT NOT NULL,
            run_id TEXT NOT NULL,
            response_json TEXT NOT NULL,
            input_items_json TEXT NOT NULL,
            assistant_json TEXT NOT NULL DEFAULT '[]'
        );
        CREATE INDEX IF NOT EXISTS idx_llm_responses_created ON llm_responses(created_at);",
    )
}

pub(crate) fn cutoff(retention_days: u32) -> i64 {
    chrono::Utc::now().timestamp() - i64::from(retention_days) * 86_400
}

pub(crate) struct ResponseScope<'a> {
    pub gateway: &'a str,
    /// None is reserved for callers with master access.
    pub owner: Option<&'a str>,
    pub cutoff: i64,
}

pub(crate) struct StoredResponse {
    pub response: Value,
    pub input: Vec<Value>,
    pub assistant: Vec<Value>,
    previous: Option<String>,
}

pub(crate) enum History {
    Items(Vec<(Vec<Value>, Vec<Value>)>),
    Missing,
    NotReady,
    Limit,
}

fn parse_column<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    let raw: String = row.get(index)?;
    serde_json::from_str(&raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn lookup(
    conn: &Connection,
    scope: &ResponseScope<'_>,
    id: &str,
) -> rusqlite::Result<Option<StoredResponse>> {
    conn.query_row(
        "SELECT response_json,input_items_json,assistant_json,previous_response_id
         FROM llm_responses WHERE id=?1 AND gateway=?2 AND (?3 IS NULL OR owner_key_id=?3)
           AND created_at>=?4",
        params![id, scope.gateway, scope.owner, scope.cutoff],
        |row| {
            Ok(StoredResponse {
                response: parse_column(row, 0)?,
                input: parse_column(row, 1)?,
                assistant: parse_column(row, 2)?,
                previous: row.get(3)?,
            })
        },
    )
    .optional()
}

impl Storage {
    pub(crate) fn insert_response(
        &self,
        scope: &ResponseScope<'_>,
        response: &Value,
        input: &[Value],
    ) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        conn.execute(
            "INSERT INTO llm_responses
             (id,gateway,owner_key_id,previous_response_id,created_at,status,run_id,response_json,input_items_json)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![response["id"].as_str(), scope.gateway, scope.owner, response["previous_response_id"].as_str(),
                response["created_at"].as_i64(), response["status"].as_str(), RUN_ID.as_str(),
                serde_json::to_string(response)?, serde_json::to_string(input)?],
        )?;
        Ok(())
    }

    pub(crate) fn get_response(
        &self,
        scope: &ResponseScope<'_>,
        id: &str,
    ) -> anyhow::Result<Option<StoredResponse>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        Ok(lookup(&conn, scope, id)?)
    }

    pub(crate) fn response_history(
        &self,
        scope: &ResponseScope<'_>,
        previous: &str,
    ) -> anyhow::Result<History> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        let mut turns = Vec::new();
        let mut current = Some(previous.to_owned());
        let mut bytes = 0usize;
        while let Some(id) = current {
            if turns.len() == 256 {
                return Ok(History::Limit);
            }
            let Some(record) = lookup(&conn, scope, &id)? else {
                return Ok(History::Missing);
            };
            if !matches!(
                record.response["status"].as_str(),
                Some("completed" | "incomplete")
            ) {
                return Ok(History::NotReady);
            }
            for item in record.input.iter().chain(&record.assistant) {
                bytes = bytes.saturating_add(item.to_string().len());
            }
            if bytes > 16 * 1024 * 1024 {
                return Ok(History::Limit);
            }
            current = record.previous;
            turns.push((record.input, record.assistant));
        }
        turns.reverse();
        Ok(History::Items(turns))
    }

    /// Updates a reserved row without overwriting a cancellation or resurrecting a deletion.
    pub(crate) fn update_response(
        &self,
        response: &Value,
        assistant: &[Value],
    ) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        Ok(conn.execute(
            "UPDATE llm_responses SET status=?1,response_json=?2,assistant_json=?3
             WHERE id=?4 AND status IN ('queued','in_progress')",
            params![
                response["status"].as_str(),
                serde_json::to_string(response)?,
                serde_json::to_string(assistant)?,
                response["id"].as_str()
            ],
        )? > 0)
    }

    pub(crate) fn response_is_cancelled(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        Ok(conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM llm_responses WHERE id=?1 AND status<>'cancelled')",
            [id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn cancel_response(
        &self,
        scope: &ResponseScope<'_>,
        id: &str,
    ) -> anyhow::Result<Option<Value>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        let tx = conn.transaction()?;
        let Some(mut record) = lookup(&tx, scope, id)? else {
            return Ok(None);
        };
        if record.response["background"] == true
            && matches!(
                record.response["status"].as_str(),
                Some("queued" | "in_progress")
            )
        {
            record.response["status"] = json!("cancelled");
            tx.execute(
                "UPDATE llm_responses SET status='cancelled',response_json=?1 WHERE id=?2",
                params![serde_json::to_string(&record.response)?, id],
            )?;
        }
        tx.commit()?;
        Ok(Some(record.response))
    }

    pub(crate) fn delete_response(
        &self,
        scope: &ResponseScope<'_>,
        id: &str,
    ) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        Ok(conn.execute(
            "DELETE FROM llm_responses WHERE id=?1 AND gateway=?2 AND (?3 IS NULL OR owner_key_id=?3)
             AND created_at>=?4",
            params![id, scope.gateway, scope.owner, scope.cutoff],
        )? > 0)
    }

    pub fn cleanup_responses(&self, retention_days: u32) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        Ok(conn.execute(
            "DELETE FROM llm_responses WHERE created_at<?1",
            [cutoff(retention_days)],
        )?)
    }

    pub(crate) fn interrupt_orphaned_responses(&self) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("response DB lock poisoned"))?;
        conn.execute(
            "UPDATE llm_responses SET status='failed', response_json=json_set(response_json, '$.status', 'failed',
                      '$.error', json_object('code', 'server_error', 'message', 'Gateway restarted'))
             WHERE status IN ('queued','in_progress') AND run_id<>?1",
            [RUN_ID.as_str()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_cleanup_removes_expired_rows_and_fences_late_workers() {
        let storage = Storage::open_in_memory().unwrap();
        let scope = ResponseScope {
            gateway: "llm",
            owner: Some("owner"),
            cutoff: cutoff(30),
        };
        let now = chrono::Utc::now().timestamp();
        let old = json!({"id":"resp_old","status":"queued","created_at":now-40*86_400});
        let recent = json!({"id":"resp_recent","status":"completed","created_at":now});
        storage.insert_response(&scope, &old, &[]).unwrap();
        storage.insert_response(&scope, &recent, &[]).unwrap();
        assert!(storage.get_response(&scope, "resp_old").unwrap().is_none());
        assert_eq!(storage.cleanup_responses(30).unwrap(), 1);
        assert!(!storage.update_response(&old, &[]).unwrap());
        assert!(storage
            .get_response(&scope, "resp_recent")
            .unwrap()
            .is_some());
    }
}
