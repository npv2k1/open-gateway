//! PostgreSQL backend for config, secrets, operational state and logs.
//!
//! Ownership (see docs/pg-migration-contract.md):
//! - `config_store` — schema `cfg` resources/revisions/audit (agent 1)
//! - `secrets`      — `cfg.secrets` envelope encryption, import/export (agent 2)
//! - `ops_a`        — virtual keys, budget reservations, oauth connections (agent 3)
//! - `ops_b`        — mcp oauth, host secrets, arena, combo SLO, sqlite copy, leader lock (agent 4)
//! - `logs`         — usage/trace/capture/mcp tool logs in TimescaleDB (agent 6)

pub mod config_store;
pub mod logs;
pub mod ops_a;
pub mod ops_b;
pub mod secrets;

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    ConnectOptions, PgPool,
};
use std::time::Duration;

/// Environment variable holding the gateway's own database URL.
pub const DATABASE_URL_ENV: &str = "OG_DATABASE_URL";
/// Environment variable used by tests: tests needing Postgres skip when unset.
pub const TEST_DATABASE_URL_ENV: &str = "OG_TEST_PG_URL";

/// Ordered schema migrations. Each agent owns exactly one file; never renumber.
pub const MIGRATIONS: &[(i32, &str, &str)] = &[
    (1, "cfg", include_str!("migrations/0001_cfg.sql")),
    (2, "secrets", include_str!("migrations/0002_secrets.sql")),
    (3, "ops_a", include_str!("migrations/0003_ops_a.sql")),
    (4, "ops_b", include_str!("migrations/0004_ops_b.sql")),
    (5, "logs", include_str!("migrations/0005_logs.sql")),
];

const MIGRATION_LOCK: i64 = 0x6f67_7067_6d69_6772; // "ogpgmigr"

#[derive(Clone)]
pub struct PgDb {
    pub pool: PgPool,
}

impl PgDb {
    pub fn connect_lazy(url: &str, max_connections: u32) -> anyhow::Result<Self> {
        let options: PgConnectOptions = url.parse()?;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(options.disable_statement_logging());
        Ok(Self { pool })
    }

    /// Connect using `OG_DATABASE_URL`. `None` when unset or not a postgres URL.
    pub fn from_env() -> Option<anyhow::Result<Self>> {
        let url = std::env::var(DATABASE_URL_ENV).ok()?;
        if !url.starts_with("postgres://") && !url.starts_with("postgresql://") {
            return None;
        }
        Some(Self::connect_lazy(&url, 16))
    }

    /// Apply pending migrations in one transaction each, serialized across replicas.
    pub async fn migrate(&self) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MIGRATION_LOCK)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS public.og_schema_migrations (
                version integer PRIMARY KEY,
                name text NOT NULL,
                applied_at timestamptz NOT NULL DEFAULT now()
            )",
        )
        .execute(&mut *tx)
        .await?;
        for &(version, name, sql) in MIGRATIONS {
            let applied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.og_schema_migrations WHERE version = $1)",
            )
            .bind(version)
            .fetch_one(&mut *tx)
            .await?;
            if applied {
                continue;
            }
            sqlx::raw_sql(sql)
                .execute(&mut *tx)
                .await
                .map_err(|e| anyhow::anyhow!("pg migration {version} ({name}) failed: {e}"))?;
            sqlx::query("INSERT INTO public.og_schema_migrations (version, name) VALUES ($1, $2)")
                .bind(version)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// Test helper: a migrated database from `OG_TEST_PG_URL`, or `None` to skip.
#[cfg(test)]
pub(crate) async fn test_db() -> Option<PgDb> {
    let url = std::env::var(TEST_DATABASE_URL_ENV).ok()?;
    let db = PgDb::connect_lazy(&url, 4).expect("OG_TEST_PG_URL must be a postgres URL");
    db.migrate().await.expect("pg migrations");
    Some(db)
}
