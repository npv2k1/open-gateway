# TimescaleDB log store

The gateway defaults to metadata-only request traces. Opt in by naming the gateway groups whose authenticated HTTP JSON requests and responses should be captured.

```toml
[log_store]
enabled = true
gateways = ["chat"]
url_env = "OG_LOGS_DB_URL"
spool_key_env = "OPEN_GATEWAY_SECRET_KEY"
max_body_kb = 256
queue_max_mb = 16
spool_max_mb = 256
# spool_dir = "/data/log-store-spool"
```

Set the database URL and the base64-encoded 32-byte spool key in the gateway's secret environment. The settings page shows the variable names. Use a private spool directory on persistent storage, with a quota independent of SQLite. The default directory is `log-store-spool` beside the SQLite database. Set `spool_dir` explicitly when the SQLite volume is not suitable. The worker refuses plaintext spooling. Missing credentials, unavailable disk or exhausted spool quota can result in dropped traces, counted in Settings.

Use a database with the TimescaleDB extension already installed. The gateway uses the application role to create and migrate its own tables. It makes the body table a hypertable on `ts`, compresses after seven days and applies a 30-day retention policy. The unique key includes `ts`. Encrypted spool files are replayed using their original trace IDs and timestamps, so retries after a successful insert and interrupted cleanup are safe. The spool is encrypted with AES-256-GCM and bound to the database destination. Retain the key and destination identity until the pending spool is drained.

The Logs timeline can fetch redacted client JSON and JSON captured by the chat, embeddings and decisions send paths. The Logs body endpoint and the Settings checks require a master access token. SSE, other non-JSON data, invalid or oversized JSON, and unauthenticated traffic remain metadata-only for those body parts. A virtual key's `capture = "never"` policy disables body collection. Configure additional paths and patterns in `[capture]` before enabling body storage. Existing explicit Capture sessions and SQLite usage accounting have their own storage paths.

## Jenkins verification proposal

The deployment Jenkinsfile lives outside this repository. Add this check after the existing gateway health check, for deployments where Log Store is enabled. Keep the current deploy and rollback commands. The gateway runs the migration and the API verifies the schema and performs a write/read probe in a rolled-back transaction.

```groovy
stage('Verify Log Store') {
    when { environment name: 'OG_LOG_STORE_ENABLED', value: 'true' }
    steps {
        withCredentials([string(credentialsId: 'open-gateway-master-header-value', variable: 'OG_ADMIN_VALUE')]) {
            sh '''
                set +x
                curl --silent --show-error --fail --retry 8 --retry-delay 2 --max-time 8 \
                  --header "${OG_ADMIN_HEADER:-Authorization}: ${OG_ADMIN_VALUE}" \
                  --request POST "${OG_UI_BASE_URL%/}/api/log-store/verify"
            '''
        }
    }
}
```

Use the existing authenticated UI base URL, including its UI path prefix, and the configured master-token header. A saved, disabled Log Store checks connectivity only. The pipeline gate should reflect the active gateway configuration.

Back up TimescaleDB independently with an encrypted PostgreSQL dump and verify recovery into an isolated TimescaleDB instance. Image rollback leaves the database schema intact. Start with one gateway and compare queue drops, spool usage and latency before expanding capture.

The hypertable key and retention behavior follow the [TimescaleDB unique index](https://www.tigerdata.com/docs/build/performance-optimization/hypertables-and-unique-indexes) and [retention policy](https://www.tigerdata.com/docs/reference/timescaledb/data-retention/add_retention_policy) documentation.
