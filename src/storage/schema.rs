use super::*;

impl Storage {
    /// Open or create a SQLite database at `path`
    pub fn open(path: &str) -> anyhow::Result<Self> {
        if path != ":memory:" {
            if let Some(parent) = Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!("Failed to create parent directory for DB '{}'", path)
                    })?;
                }
            }
        }

        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite database '{}'", path))?;
        Self::init_conn(conn, (path != ":memory:").then_some(path))
    }

    /// Open an isolated in-memory SQLite database (for unit/integration tests)
    pub fn open_in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn, None)
    }

    pub(in crate::storage) fn init_conn(
        conn: Connection,
        db_path: Option<&str>,
    ) -> anyhow::Result<Self> {
        response_cache::init(&conn)?;
        mcp_oauth::init(&conn)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS host_metrics (
                identity BLOB NOT NULL,
                at INTEGER NOT NULL,
                sample TEXT NOT NULL,
                PRIMARY KEY(identity, at)
            );

            CREATE INDEX IF NOT EXISTS host_metrics_time ON host_metrics(at);

            CREATE TABLE IF NOT EXISTS host_secrets (
                name TEXT PRIMARY KEY,
                ciphertext BLOB NOT NULL
            );

            CREATE TABLE IF NOT EXISTS virtual_keys (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                key_prefix TEXT NOT NULL,
                key_hash TEXT NOT NULL UNIQUE,
                allowed_models TEXT NOT NULL DEFAULT '[]',
                allowed_gateways TEXT NOT NULL DEFAULT '[]',
                allowed_mcp_servers TEXT NOT NULL DEFAULT '[]',
                capture_policy TEXT NOT NULL DEFAULT 'allow',
                max_budget_usd REAL,
                spend_usd REAL NOT NULL DEFAULT 0.0,
                rpm_limit INTEGER,
                tpm_limit INTEGER,
                enabled INTEGER NOT NULL DEFAULT 1,
                expires_at TEXT,
                metadata TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                last_used_at TEXT
            );

            CREATE TABLE IF NOT EXISTS llm_budget_reservations (
                request_id TEXT PRIMARY KEY,
                virtual_key_id TEXT NOT NULL,
                amount_usd REAL NOT NULL CHECK(amount_usd >= 0)
            );
            CREATE INDEX IF NOT EXISTS idx_budget_reservations_key
                ON llm_budget_reservations(virtual_key_id);

            CREATE TABLE IF NOT EXISTS llm_usage_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                request_id TEXT NOT NULL,
                gateway TEXT NOT NULL DEFAULT '',
                timestamp TEXT NOT NULL,
                virtual_key_id TEXT,
                virtual_key_name TEXT,
                ingress_format TEXT NOT NULL,
                requested_model TEXT NOT NULL,
                resolved_provider TEXT NOT NULL,
                resolved_model TEXT NOT NULL,
                upstream_key_label TEXT,
                fallback_count INTEGER NOT NULL DEFAULT 0,
                stream INTEGER NOT NULL DEFAULT 0,
                status_code INTEGER NOT NULL,
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                total_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                latency_ms REAL NOT NULL,
                ttft_ms REAL,
                error_message TEXT,
                prompt_cache_json TEXT
            );

            CREATE TABLE IF NOT EXISTS llm_upstream_key_counters (
                key_id TEXT NOT NULL,
                counter TEXT NOT NULL,
                window INTEGER NOT NULL,
                used REAL NOT NULL,
                generation INTEGER NOT NULL,
                PRIMARY KEY (key_id, counter)
            );

            CREATE TABLE IF NOT EXISTS llm_provider_attempts (
                request_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                key_label TEXT,
                outcome TEXT NOT NULL,
                status_code INTEGER,
                latency_ms REAL NOT NULL,
                timestamp TEXT,
                PRIMARY KEY (request_id, ordinal)
            );

            CREATE TABLE IF NOT EXISTS llm_combo_slo_thresholds (
                combo TEXT PRIMARY KEY,
                success_target_pct REAL NOT NULL,
                p95_target_ms REAL,
                min_samples INTEGER NOT NULL,
                updated_at TEXT
            );

            CREATE TABLE IF NOT EXISTS provider_models (
                gateway TEXT NOT NULL,
                provider TEXT NOT NULL,
                base_url_hash TEXT NOT NULL,
                models_json TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                source TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                error TEXT,
                PRIMARY KEY (gateway, provider)
            );

            CREATE TABLE IF NOT EXISTS captures (
                id TEXT PRIMARY KEY,
                request_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                gateway TEXT NOT NULL,
                combo TEXT NOT NULL,
                virtual_key_id TEXT,
                status INTEGER NOT NULL,
                latency_ms REAL NOT NULL,
                fallback_count INTEGER NOT NULL DEFAULT 0,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                truncated INTEGER NOT NULL DEFAULT 0,
                session_id TEXT,
                traffic_type TEXT NOT NULL DEFAULT '',
                split_parent_id TEXT
            );

            CREATE TABLE IF NOT EXISTS capture_parts (
                capture_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                attempt_no INTEGER NOT NULL DEFAULT 0,
                provider TEXT,
                model TEXT,
                status INTEGER,
                headers_json TEXT NOT NULL DEFAULT '{}',
                body BLOB NOT NULL,
                body_mime TEXT NOT NULL DEFAULT 'application/json',
                truncated INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (capture_id, seq),
                FOREIGN KEY (capture_id) REFERENCES captures(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_captures_request_id ON captures(request_id);
            CREATE INDEX IF NOT EXISTS idx_captures_created_at ON captures(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_captures_gateway ON captures(gateway);

            CREATE INDEX IF NOT EXISTS idx_llm_logs_request ON llm_usage_logs(request_id);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_ts ON llm_usage_logs(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_model ON llm_usage_logs(requested_model);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_provider ON llm_usage_logs(resolved_provider);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_vkey ON llm_usage_logs(virtual_key_id);

            CREATE TABLE IF NOT EXISTS oauth_connections (
                id TEXT PRIMARY KEY,
                pool_id TEXT NOT NULL,
                owner TEXT,
                label TEXT,
                subject TEXT,
                email TEXT,
                scopes TEXT NOT NULL DEFAULT '[]',
                state TEXT NOT NULL DEFAULT 'active',
                enabled INTEGER NOT NULL DEFAULT 1,
                token_preview TEXT NOT NULL DEFAULT '',
                secret_ciphertext BLOB NOT NULL,
                issued_at INTEGER,
                expires_at INTEGER,
                last_refreshed_at INTEGER,
                last_used_at INTEGER,
                use_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                metadata TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_conn_pool ON oauth_connections(pool_id);
            CREATE INDEX IF NOT EXISTS idx_oauth_conn_state ON oauth_connections(state);

            CREATE TABLE IF NOT EXISTS oauth_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                actor TEXT NOT NULL,
                action TEXT NOT NULL,
                pool_id TEXT NOT NULL,
                connection_id TEXT,
                detail TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_audit_ts ON oauth_audit(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_oauth_audit_pool ON oauth_audit(pool_id);

            CREATE TABLE IF NOT EXISTS gemini_thought_signatures (
                call_id TEXT PRIMARY KEY,
                signature TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_gemini_thought_sig_created ON gemini_thought_signatures(created_at);

            CREATE TABLE IF NOT EXISTS alert_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                at TEXT NOT NULL,
                kind TEXT NOT NULL,
                subject TEXT NOT NULL,
                status TEXT NOT NULL,
                message TEXT NOT NULL,
                channels TEXT NOT NULL,
                delivery_result TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_alert_events_at ON alert_events(at DESC, id DESC);
            ",
        )?;

        // Serialize the schema check and ALTER so concurrent reloads can both open older databases.
        let migration =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
        for (table, column, col_type) in [
            (
                "virtual_keys",
                "allowed_gateways",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "virtual_keys",
                "capture_policy",
                "TEXT NOT NULL DEFAULT 'allow'",
            ),
            (
                "virtual_keys",
                "allowed_mcp_servers",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            ("llm_usage_logs", "gateway", "TEXT NOT NULL DEFAULT ''"),
            ("llm_usage_logs", "prompt_cache_json", "TEXT"),
            ("llm_usage_logs", "upstream_key_label", "TEXT"),
            ("llm_usage_logs", "saved_cost_usd", "REAL"),
            ("llm_usage_logs", "grounded", "INTEGER NOT NULL DEFAULT 0"),
            ("llm_usage_logs", "audio_input_seconds", "REAL"),
            ("llm_usage_logs", "audio_output_seconds", "REAL"),
            ("llm_usage_logs", "tool_loop_json", "TEXT"),
            ("llm_provider_attempts", "key_label", "TEXT"),
            ("llm_provider_attempts", "timestamp", "TEXT"),
            ("llm_provider_attempts", "trace_history", "TEXT"),
            ("llm_provider_attempts", "trace_gateway", "TEXT"),
            ("captures", "traffic_type", "TEXT NOT NULL DEFAULT ''"),
            ("captures", "split_parent_id", "TEXT"),
        ] {
            let exists: bool = migration.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}')"),
                [],
                |row| row.get(0),
            )?;
            if !exists {
                migration.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {col_type}"),
                    [],
                )?;
            }
        }
        request_trace::init(&migration)?;
        migration.commit()?;

        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_llm_logs_gateway
                ON llm_usage_logs(gateway);
            CREATE INDEX IF NOT EXISTS idx_llm_logs_upstream_key
                ON llm_usage_logs(resolved_provider, upstream_key_label);
            CREATE INDEX IF NOT EXISTS idx_captures_traffic_type
                ON captures(traffic_type);
            CREATE INDEX IF NOT EXISTS idx_captures_split_parent
                ON captures(split_parent_id);
            CREATE INDEX IF NOT EXISTS idx_llm_attempts_ts
                ON llm_provider_attempts(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_llm_attempts_provider_key
                ON llm_provider_attempts(provider, key_label);
            ",
        )?;

        arena::init(&conn)?;
        interactions::init(&conn)?;
        responses::init(&conn)?;
        mcp_tool_logs::init(&conn)?;

        let path = db_path.map(std::fs::canonicalize).transpose()?;
        // Postgres mode coordinates replicas with the advisory leader lock instead.
        let reservation_lock = if let Some(path) = path
            .as_ref()
            .filter(|_| !crate::pg::ops_b::postgres_backend_requested())
        {
            let mut lock_path = path.clone().into_os_string();
            lock_path.push(".reservations.lock");
            let lock = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)?;
            match lock.try_lock() {
                Ok(()) => {
                    // No process can own a live request. Reclaim holds abandoned by a crash.
                    conn.execute("DELETE FROM llm_budget_reservations", [])?;
                    conn.execute(
                        "UPDATE arena_runs SET status = 'interrupted' WHERE status = 'running'",
                        [],
                    )?;
                    lock.unlock()?;
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
            lock.lock_shared()?;
            Some(Arc::new(lock))
        } else {
            None
        };

        Ok(Self {
            _reservation_lock: reservation_lock,
            path,
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}
