use super::{BodyPart, StoredTrace};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    ConnectOptions, PgPool,
};
use std::time::Duration;

pub(super) const DB_TIMEOUT: Duration = Duration::from_secs(4);

// Schema v1 uses the TimescaleDB 2.17 compression API. The extension is
// provisioned separately and this transaction runs under the application role.
const MIGRATION_V1: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS public.og_trace_bodies (
    ts timestamptz NOT NULL,
    trace_id uuid NOT NULL,
    gateway text NOT NULL,
    bodies jsonb NOT NULL,
    PRIMARY KEY (ts, trace_id)
)"#,
    r#"SELECT public.create_hypertable('public.og_trace_bodies', 'ts',
    chunk_time_interval => INTERVAL '1 day', if_not_exists => TRUE)"#,
    r#"CREATE INDEX IF NOT EXISTS og_trace_bodies_trace_id ON public.og_trace_bodies (trace_id)"#,
    r#"ALTER TABLE public.og_trace_bodies SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'gateway',
    timescaledb.compress_orderby = 'ts DESC'
)"#,
    r#"SELECT public.add_compression_policy('public.og_trace_bodies', INTERVAL '7 days', if_not_exists => TRUE)"#,
    r#"SELECT public.add_retention_policy('public.og_trace_bodies', INTERVAL '30 days', if_not_exists => TRUE)"#,
    r#"INSERT INTO public.og_log_store_migrations (version) VALUES (1)"#,
];

pub(super) fn options(url_env: &str) -> Option<PgConnectOptions> {
    let url = std::env::var(url_env).ok()?;
    if !url.starts_with("postgres://") && !url.starts_with("postgresql://") {
        return None;
    }
    url.parse::<PgConnectOptions>().ok()
}

pub(super) fn pool(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy_with(options.disable_statement_logging())
}

pub(super) async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(645393183512740112)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS public.og_log_store_migrations (version integer PRIMARY KEY)",
    )
    .execute(&mut *tx)
    .await?;
    let applied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.og_log_store_migrations WHERE version = 1)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !applied {
        for &statement in MIGRATION_V1 {
            sqlx::query(statement).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

const INSERT: &str = "INSERT INTO public.og_trace_bodies (ts, trace_id, gateway, bodies)
VALUES ($1::text::timestamptz, $2::text::uuid, $3, $4::text::jsonb)
ON CONFLICT (ts, trace_id) DO NOTHING";

pub(super) async fn write(pool: &PgPool, row: &StoredTrace) -> anyhow::Result<()> {
    sqlx::query(INSERT)
        .bind(&row.ts)
        .bind(row.trace_id.to_string())
        .bind(&row.gateway)
        .bind(serde_json::to_string(&row.bodies)?)
        .execute(pool)
        .await?;
    Ok(())
}

pub(super) async fn read(
    pool: &PgPool,
    gateways: &[String],
    id: uuid::Uuid,
) -> anyhow::Result<Option<Vec<BodyPart>>> {
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT bodies::text FROM public.og_trace_bodies
         WHERE trace_id = $1::text::uuid AND gateway = ANY($2)
         ORDER BY ts DESC LIMIT 1",
    )
    .bind(id.to_string())
    .bind(gateways)
    .fetch_optional(pool)
    .await?;
    raw.map(|value| serde_json::from_str(&value).map_err(Into::into))
        .transpose()
}

pub(super) async fn probe(pool: &PgPool, check_schema: bool) -> anyhow::Result<()> {
    if !check_schema {
        sqlx::query("SELECT 1").execute(pool).await?;
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let migrated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.og_log_store_migrations WHERE version = 1)
         AND EXISTS(SELECT 1 FROM timescaledb_information.hypertables
            WHERE hypertable_schema = 'public' AND hypertable_name = 'og_trace_bodies'
            AND compression_enabled)",
    )
    .fetch_one(&mut *tx)
    .await?;
    anyhow::ensure!(migrated, "Log store migration has not completed");
    let ts = chrono::Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(INSERT)
        .bind(&ts)
        .bind(&id)
        .bind("__probe__")
        .bind("[]")
        .execute(&mut *tx)
        .await?;
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.og_trace_bodies WHERE trace_id = $1::text::uuid
          AND ts = $2::text::timestamptz AND gateway = '__probe__')",
    )
    .bind(&id)
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    anyhow::ensure!(found, "Log store probe did not find its write");
    Ok(())
}
