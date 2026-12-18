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
            latency_ms REAL NOT NULL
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
    )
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
          http_status, outcome, cache_hit, latency_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
            row.latency_ms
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

#[derive(Deserialize)]
pub(crate) struct FlowLogFilter {
    pub from: i64,
    pub to: i64,
    pub offset: Option<u64>,
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub errors_only: Option<bool>,
    pub kind: Option<crate::live_flow::NodeKind>,
    pub label: Option<String>,
    pub depth: Option<u8>,
    pub node_gateway: Option<String>,
    pub node_provider: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct FlowLogRow {
    trace_id: String,
    request_id: Option<String>,
    started_at: String,
    operation: String,
    gateway: Option<String>,
    combo: Option<String>,
    http_status: Option<u16>,
    upstream_error_status: Option<u16>,
    outcome: String,
    latency_ms: f64,
}

#[derive(Serialize)]
pub(crate) struct FlowLogPage {
    rows: Vec<FlowLogRow>,
    more: bool,
}

impl Storage {
    pub(crate) fn flow_logs(&self, filter: &FlowLogFilter) -> anyhow::Result<FlowLogPage> {
        use crate::live_flow::NodeKind;
        const FAILED_SPAN: &str =
            "s.kind = 'send' AND s.error_type NOT IN ('cancelled', 'client_disconnected')";
        const PAGE_SIZE: usize = 25;
        let from =
            chrono::DateTime::from_timestamp(filter.from, 0).context("invalid flow start")?;
        let to = chrono::DateTime::from_timestamp(filter.to, 0).context("invalid flow end")?;
        let mut values: Vec<rusqlite::types::Value> =
            vec![from.to_rfc3339().into(), to.to_rfc3339().into()];
        let mut predicates = vec!["r.started_at >= ? AND r.started_at < ?".to_owned()];
        for (column, value) in [("r.gateway", &filter.gateway), ("r.combo", &filter.combo)] {
            if let Some(value) = value {
                predicates.push(format!("{column} = ?"));
                values.push(value.clone().into());
            }
        }

        if let (Some(kind), Some(label)) = (filter.kind, &filter.label) {
            match kind {
                NodeKind::VirtualKey => predicates.push("r.virtual_key_id = ?".into()),
                NodeKind::Application => {
                    predicates.push("(r.virtual_key_id IS NULL AND r.operation = ?)".into())
                }
                NodeKind::Gateway => predicates.push(if filter.node_gateway.is_some() {
                    "r.gateway = ?".into()
                } else {
                    "(r.gateway IS NULL AND ? = 'Unresolved gateway')".into()
                }),
                NodeKind::Combo => {
                    if let Some(gateway) = &filter.node_gateway {
                        predicates.push("r.gateway = ?".into());
                        values.push(gateway.clone().into());
                    }
                    let depth = filter.depth.unwrap_or_default().min(7);
                    let child = format!(
                        "EXISTS (SELECT 1 FROM request_trace_steps s WHERE s.trace_id = r.trace_id AND s.kind = 'send' AND json_extract(s.combo_path, '$[{depth}]') = ?)"
                    );
                    if depth == 0 {
                        predicates.push(format!("(r.combo = ? OR {child})"));
                        values.push(label.clone().into());
                    } else {
                        predicates.push(child);
                    }
                }
                NodeKind::Provider | NodeKind::Host | NodeKind::Key => {
                    let mut clause = String::from("EXISTS (SELECT 1 FROM request_trace_steps s WHERE s.trace_id = r.trace_id AND s.kind = 'send'");
                    for (column, value) in [
                        ("s.gateway", &filter.node_gateway),
                        ("s.provider", &filter.node_provider),
                    ] {
                        if let Some(value) = value {
                            clause.push_str(&format!(" AND {column} = ?"));
                            values.push(value.clone().into());
                        }
                    }
                    clause.push_str(match kind {
                        NodeKind::Provider => " AND s.host IS NULL AND s.provider = ?)",
                        NodeKind::Host => " AND s.host = ?)",
                        _ => " AND s.key_label = ?)",
                    });
                    predicates.push(clause);
                }
            }
            values.push(label.clone().into());
        }

        if filter.errors_only.unwrap_or(false) {
            predicates.push(format!(
                "(r.http_status >= 400 OR r.outcome = 'stream_error' OR EXISTS (
                    SELECT 1 FROM request_trace_steps s WHERE s.trace_id = r.trace_id AND {FAILED_SPAN}
                ))"
            ));
        }
        values.push((PAGE_SIZE as i64 + 1).into());
        values.push((filter.offset.unwrap_or_default().min(i64::MAX as u64) as i64).into());
        let query = format!(
            "SELECT r.trace_id, r.request_id, r.started_at, r.operation, r.gateway, r.combo, r.http_status,
                (SELECT s.http_status FROM request_trace_steps s
                 WHERE s.trace_id = r.trace_id AND {FAILED_SPAN} ORDER BY s.seq DESC LIMIT 1),
                r.outcome, r.latency_ms
             FROM request_traces r WHERE {} ORDER BY r.started_at DESC, r.trace_id LIMIT ? OFFSET ?",
            predicates.join(" AND ")
        );
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock error"))?;
        let mut query = conn.prepare(&query)?;
        let mut rows = query
            .query_map(rusqlite::params_from_iter(values), |r| {
                Ok(FlowLogRow {
                    trace_id: r.get(0)?,
                    request_id: r.get(1)?,
                    started_at: r.get(2)?,
                    operation: r.get(3)?,
                    gateway: r.get(4)?,
                    combo: r.get(5)?,
                    http_status: r.get(6)?,
                    upstream_error_status: r.get(7)?,
                    outcome: r.get(8)?,
                    latency_ms: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > PAGE_SIZE;
        rows.truncate(PAGE_SIZE);
        Ok(FlowLogPage { rows, more })
    }
}
