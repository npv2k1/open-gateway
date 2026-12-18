use super::*;
use crate::request_trace::{Record, RequestRecord, Step};

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS request_traces (
            trace_id TEXT PRIMARY KEY,
            started_at TEXT NOT NULL,
            operation TEXT NOT NULL,
            request_id TEXT,
            gateway TEXT,
            combo TEXT,
            virtual_key_id TEXT,
            http_status INTEGER,
            outcome TEXT NOT NULL,
            cache_hit INTEGER NOT NULL,
            latency_ms REAL NOT NULL,
            upstream_sends INTEGER
        );
        CREATE TABLE IF NOT EXISTS request_trace_steps (
            trace_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            span_id TEXT,
            parent_span_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            started_at TEXT NOT NULL,
            request_id TEXT,
            gateway TEXT,
            combo_path TEXT NOT NULL,
            provider TEXT,
            model TEXT,
            key_label TEXT,
            host TEXT,
            http_status INTEGER,
            error_type TEXT,
            error_message TEXT,
            latency_ms REAL,
            PRIMARY KEY (trace_id, seq)
        );
        CREATE INDEX IF NOT EXISTS idx_trace_steps_request_id ON request_trace_steps(request_id);
        CREATE INDEX IF NOT EXISTS idx_trace_steps_started_at ON request_trace_steps(started_at);
        CREATE INDEX IF NOT EXISTS idx_trace_steps_key_started_at ON request_trace_steps(key_label, started_at);
        CREATE INDEX IF NOT EXISTS idx_request_traces_started_at ON request_traces(started_at);
        CREATE INDEX IF NOT EXISTS idx_request_traces_request_id ON request_traces(request_id);
        CREATE TABLE IF NOT EXISTS request_trace_backfill (
            id INTEGER PRIMARY KEY CHECK(id = 1),
            last_rowid INTEGER NOT NULL,
            cutoff_rowid INTEGER NOT NULL
        );
        INSERT OR IGNORE INTO request_trace_backfill
            SELECT 1, 0, COALESCE(MAX(rowid), 0) FROM llm_provider_attempts;
        ",
    )?;
    let has_sends = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('request_traces') WHERE name = 'upstream_sends')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_sends {
        conn.execute(
            "ALTER TABLE request_traces ADD COLUMN upstream_sends INTEGER",
            [],
        )?;
    }
    Ok(())
}

pub(crate) enum TraceConnection {
    File(Connection),
    Memory(Arc<Storage>),
}

impl TraceConnection {
    pub(crate) fn open(storage: Arc<Storage>) -> rusqlite::Result<Self> {
        let Some(path) = &storage.path else {
            return Ok(Self::Memory(storage));
        };
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // The trace writer yields to the synchronous billing path on a busy database.
        conn.busy_timeout(std::time::Duration::from_millis(100))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(Self::File(conn))
    }

    fn with_transaction<T>(
        &mut self,
        run: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        fn run_transaction<T>(
            conn: &mut Connection,
            run: impl FnOnce(&Connection) -> rusqlite::Result<T>,
        ) -> rusqlite::Result<T> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let result = run(&tx)?;
            tx.commit()?;
            Ok(result)
        }

        match self {
            Self::File(conn) => run_transaction(conn, run),
            Self::Memory(storage) => run_transaction(&mut storage.conn.lock().unwrap(), run),
        }
    }

    pub(crate) fn write(&mut self, batch: &[Record]) -> rusqlite::Result<()> {
        self.with_transaction(|tx| {
            for row in batch {
                match row {
                    Record::Request(row) => insert_request(tx, row)?,
                    Record::Step(row) => insert_step(tx, row)?,
                }
            }
            Ok(())
        })
    }

    pub(crate) fn cleanup_batch(&mut self, cutoff: &str, limit: u32) -> rusqlite::Result<usize> {
        self.with_transaction(|tx| {
            let steps = tx.execute(
                "WITH expired AS MATERIALIZED (
                    SELECT trace_id FROM request_traces WHERE started_at < ?1 ORDER BY started_at LIMIT ?2
                 )
                 DELETE FROM request_trace_steps WHERE rowid IN (
                    SELECT s.rowid FROM expired e JOIN request_trace_steps s USING(trace_id) LIMIT ?2
                 )",
                params![cutoff, limit],
            )?;
            let roots = tx.execute(
                "WITH expired AS MATERIALIZED (
                    SELECT trace_id FROM request_traces WHERE started_at < ?1 ORDER BY started_at LIMIT ?2
                 )
                 DELETE FROM request_traces WHERE trace_id IN (
                    SELECT trace_id FROM expired e WHERE NOT EXISTS (
                        SELECT 1 FROM request_trace_steps s WHERE s.trace_id = e.trace_id
                    )
                 )",
                params![cutoff, limit],
            )?;
            if steps + roots > 0 {
                return Ok(steps + roots);
            }
            // The bounded trace queue can persist a step whose root was dropped.
            tx.execute(
                "DELETE FROM request_trace_steps WHERE rowid IN (
                    SELECT s.rowid FROM request_trace_steps s
                    WHERE s.started_at < ?1 AND NOT EXISTS (
                        SELECT 1 FROM request_traces r WHERE r.trace_id = s.trace_id
                    )
                    ORDER BY s.started_at LIMIT ?2
                 )",
                params![cutoff, limit],
            )
        })
    }

    /// The cutoff belongs to the schema migration, so fresh attempts are never
    /// mistaken for historical records if the worker restarts or config reloads.
    pub(crate) fn backfill_batch(&mut self) -> rusqlite::Result<bool> {
        self.with_transaction(|tx| {
            let (last_rowid, cutoff_rowid): (i64, i64) = tx.query_row(
                "SELECT last_rowid, cutoff_rowid FROM request_trace_backfill WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if last_rowid >= cutoff_rowid {
                return Ok(false);
            }
            let next_rowid = tx
                .query_row(
                    "SELECT MAX(rowid) FROM (
                    SELECT rowid FROM llm_provider_attempts
                    WHERE rowid > ?1 AND rowid <= ?2 ORDER BY rowid LIMIT 256
                 )",
                    params![last_rowid, cutoff_rowid],
                    |row| row.get::<_, Option<i64>>(0),
                )?
                .unwrap_or(cutoff_rowid);

            // The legacy ordinal can represent several sends and skips. Preserve
            // it and the original fields, without inventing send IDs or ordering.
            tx.execute(
                "UPDATE llm_provider_attempts AS attempt
                 SET trace_gateway = (
                    SELECT CASE WHEN COUNT(DISTINCT gateway) = 1 THEN NULLIF(MIN(gateway), '') END
                    FROM llm_usage_logs WHERE request_id = attempt.request_id
                 )
                 WHERE rowid > ?1 AND rowid <= ?2",
                params![last_rowid, next_rowid],
            )?;
            tx.execute(
                "UPDATE llm_provider_attempts
                 SET trace_history = CASE
                    WHEN timestamp IS NULL OR key_label IS NULL OR trace_gateway IS NULL
                         OR outcome = 'skipped'
                    THEN 'legacy_unresolved' ELSE 'legacy_partial' END
                 WHERE rowid > ?1 AND rowid <= ?2",
                params![last_rowid, next_rowid],
            )?;
            tx.execute(
                "UPDATE request_trace_backfill SET last_rowid = ?1 WHERE id = 1",
                [next_rowid],
            )?;
            Ok(next_rowid < cutoff_rowid)
        })
    }
}

fn insert_request(conn: &Connection, row: &RequestRecord) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO request_traces
         (trace_id, started_at, operation, request_id, gateway, combo, virtual_key_id,
          http_status, outcome, cache_hit, latency_ms, upstream_sends)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            row.trace_id.to_string(),
            row.started_at,
            row.operation,
            row.request_id,
            row.gateway,
            row.combo,
            row.virtual_key_id,
            row.http_status,
            row.outcome,
            row.cache_hit,
            row.latency_ms,
            row.upstream_sends,
        ],
    )?;
    Ok(())
}

fn insert_step(conn: &Connection, row: &Step) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO request_trace_steps
         (trace_id, seq, span_id, parent_span_id, kind, started_at, request_id, gateway,
          combo_path, provider, model, key_label, host, http_status, error_type, error_message, latency_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            row.trace_id.to_string(), row.seq, row.span_id.map(|id| id.to_string()),
            row.parent_span_id.to_string(), row.kind, row.started_at,
            row.request_id, row.gateway, row.combo_path, row.provider, row.model, row.key_label,
            row.host, row.http_status, row.error_type, row.error_message, row.latency_ms
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_indexes_cover_request_time_and_key_queries() {
        let storage = Storage::open_in_memory().unwrap();
        let conn = storage.conn.lock().unwrap();
        for (index, columns) in [
            ("idx_trace_steps_request_id", "request_id"),
            ("idx_trace_steps_started_at", "started_at"),
            ("idx_trace_steps_key_started_at", "key_label,started_at"),
            ("idx_request_traces_started_at", "started_at"),
            ("idx_request_traces_request_id", "request_id"),
        ] {
            let indexed: String = conn.query_row(
                "SELECT group_concat(name) FROM (SELECT name FROM pragma_index_info(?1) ORDER BY seqno)",
                [index],
                |row| row.get(0),
            ).unwrap();
            assert_eq!(indexed, columns);
        }
    }

    #[test]
    fn backfill_resumes_at_checkpoint_and_preserves_legacy_primary_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE llm_provider_attempts (
                request_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
                model TEXT NOT NULL, key_label TEXT, outcome TEXT NOT NULL, status_code INTEGER,
                latency_ms REAL NOT NULL, timestamp TEXT, PRIMARY KEY (request_id, ordinal)
             );
             WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 300)
             INSERT INTO llm_provider_attempts
             SELECT 'legacy', i, 'p', 'm', 'key', 'success', 200, 1.0, '2026-12-18T00:00:00Z' FROM n;
             INSERT INTO llm_provider_attempts VALUES ('ambiguous', 1, 'p', 'm', NULL, 'skipped', NULL, 0.0, NULL);",
        ).unwrap();
        drop(conn);

        let storage = Arc::new(Storage::open(path.to_str().unwrap()).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO llm_usage_logs (
                request_id,gateway,timestamp,ingress_format,requested_model,resolved_provider,
                resolved_model,status_code,latency_ms
             ) VALUES
             ('legacy','chat','2026-12-18T00:00:00Z','openai','c','p','m',200,1.0),
             ('ambiguous','first','2026-12-18T00:00:00Z','openai','c','p','m',200,1.0),
             ('ambiguous','second','2026-12-18T00:00:00Z','openai','c','p','m',200,1.0);
             INSERT INTO llm_provider_attempts
                 VALUES ('fresh', 1, 'p', 'm', 'key', 'success', 200, 1.0, NULL, NULL, NULL);",
        )
        .unwrap();

        let mut worker = TraceConnection::open(storage.clone()).unwrap();
        assert!(worker.backfill_batch().unwrap());
        drop(worker);
        let checkpoint: i64 = conn
            .query_row(
                "SELECT last_rowid FROM request_trace_backfill WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(checkpoint, 256);

        let mut worker = TraceConnection::open(storage.clone()).unwrap();
        assert!(!worker.backfill_batch().unwrap());
        assert!(!worker.backfill_batch().unwrap());
        let row = |id: &str| {
            conn.query_row(
            "SELECT trace_history, trace_gateway FROM llm_provider_attempts WHERE request_id = ?1 AND ordinal = 1",
            [id], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        ).unwrap()
        };
        assert_eq!(
            row("legacy"),
            (Some("legacy_partial".into()), Some("chat".into()))
        );
        assert_eq!(row("ambiguous"), (Some("legacy_unresolved".into()), None));
        assert_eq!(row("fresh"), (None, None));
        assert_eq!(
            storage.query_provider_attempts("legacy").unwrap().len(),
            300
        );
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn retention_defaults_to_30_days_and_accepts_an_override() {
        use crate::config::GatewayConfig;
        assert_eq!(GatewayConfig::default().tracing.retention_days, 30);
        let config = GatewayConfig::parse("[tracing]\nretention_days = 4").unwrap();
        config.validate().unwrap();
        assert_eq!(config.tracing.retention_days, 4);
        let invalid = GatewayConfig {
            tracing: crate::config::TracingConfig { retention_days: 0 },
            ..GatewayConfig::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn retention_batches_remove_old_roots_children_and_orphans_only() {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        storage.conn.lock().unwrap().execute_batch(
            "INSERT INTO request_traces (trace_id,started_at,operation,request_id,http_status,outcome,cache_hit,latency_ms)
                VALUES ('old','2026-01-01T00:00:00Z','chat','billing',200,'complete',0,10),
                       ('new','2026-03-01T00:00:00Z','chat','new-billing',200,'complete',0,10);
             INSERT INTO request_trace_steps (trace_id,seq,parent_span_id,kind,started_at,combo_path)
                VALUES ('old',1,'old','send','2026-01-01T00:00:00Z','[]'),
                       ('old',2,'old','send','2026-03-01T00:00:00Z','[]'),
                       ('orphan-old',1,'orphan-old','send','2026-01-01T00:00:00Z','[]'),
                       ('orphan-new',1,'orphan-new','send','2026-03-01T00:00:00Z','[]'),
                       ('new',1,'new','send','2026-03-01T00:00:00Z','[]');
             INSERT INTO llm_provider_attempts (request_id,ordinal,provider,model,outcome,latency_ms)
                VALUES ('billing',1,'provider','model','success',10);"
        ).unwrap();
        let mut writer = TraceConnection::open(storage.clone()).unwrap();
        let cutoff = "2026-02-01T00:00:00Z";
        assert_eq!(writer.cleanup_batch(cutoff, 1).unwrap(), 1);
        let remaining_roots = |storage: &Storage| {
            storage
                .conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM request_traces", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(remaining_roots(&storage), 2);
        assert_eq!(writer.cleanup_batch(cutoff, 1).unwrap(), 2);
        assert_eq!(writer.cleanup_batch(cutoff, 1).unwrap(), 1);
        assert_eq!(writer.cleanup_batch(cutoff, 1).unwrap(), 0);
        assert_eq!(remaining_roots(&storage), 1);
        let remaining_steps = storage
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM request_trace_steps WHERE trace_id IN ('new','orphan-new')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(remaining_steps, 2);
        assert_eq!(storage.query_provider_attempts("billing").unwrap().len(), 1);
    }
}
