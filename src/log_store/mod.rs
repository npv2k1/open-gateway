//! Best-effort JSON body storage for opted-in request traces.

mod capture;
mod db;
mod spool;

#[cfg(test)]
mod tests;

use capture::QueuedTrace;
pub(crate) use capture::{Capture, ClientBody};

use crate::{capture::redact::LogBodyRedactor, config::LogStoreConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

const MIB: usize = 1024 * 1024;
const MAX_UPSTREAM_BODIES: usize = 16;
const MAX_STORED_BYTES: usize = (MAX_UPSTREAM_BODIES + 2) * (MIB + 256);
const RETENTION_DAYS: i64 = 30;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct BodyPart {
    kind: String,
    span_id: Option<Uuid>,
    body: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
struct StoredTrace {
    ts: String,
    trace_id: Uuid,
    gateway: String,
    bodies: Vec<BodyPart>,
}

impl StoredTrace {
    fn expired(&self) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.ts)
            .is_ok_and(|ts| ts < chrono::Utc::now() - chrono::Duration::days(RETENTION_DAYS))
    }
}

#[derive(Default)]
struct Stats {
    ready: AtomicBool,
    spool_ready: AtomicBool,
    queued_rows: AtomicUsize,
    spooled_rows: AtomicUsize,
    dropped_rows: AtomicUsize,
    omitted_bodies: AtomicUsize,
}

#[derive(Default, Serialize)]
pub(crate) struct LogStoreStatus {
    enabled: bool,
    ready: bool,
    spool_ready: bool,
    queued_rows: usize,
    spooled_rows: usize,
    dropped_rows: usize,
    omitted_bodies: usize,
    reserved_bytes: usize,
}

pub(crate) struct Store {
    config: LogStoreConfig,
    spool_path: PathBuf,
    pool: Option<sqlx::PgPool>,
    send: mpsc::Sender<QueuedTrace>,
    budget: Arc<Semaphore>,
    stats: Arc<Stats>,
}

impl Store {
    pub(crate) fn start(config: &LogStoreConfig, sqlite_path: &str) -> Option<Arc<Self>> {
        if !config.enabled {
            return None;
        }
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let options = db::options(&config.url_env);
        let aad = options.as_ref().map(destination_aad);
        let key = std::env::var(&config.spool_key_env)
            .ok()
            .and_then(|raw| crate::oauth::crypto::parse_secret_key_b64(&raw).ok());
        let pool = options.map(db::pool);
        let (send, recv) = mpsc::channel(1024);
        let stats = Arc::new(Stats::default());
        let spool_path = config.spool_path(sqlite_path);
        runtime.spawn(run_worker(
            recv,
            pool.clone(),
            key.zip(aad),
            spool_path.clone(),
            config.clone(),
            stats.clone(),
        ));
        Some(Arc::new(Self {
            config: config.clone(),
            spool_path,
            pool,
            send,
            budget: Arc::new(Semaphore::new(config.queue_max_mb * MIB)),
            stats,
        }))
    }

    pub(crate) fn matches(&self, config: &LogStoreConfig, sqlite_path: &str) -> bool {
        self.config == *config && self.spool_path == config.spool_path(sqlite_path)
    }

    pub(crate) fn enabled_for(&self, gateway: &str) -> bool {
        self.config
            .gateways
            .iter()
            .any(|allowed| allowed == gateway)
    }

    pub(crate) fn capture(
        self: &Arc<Self>,
        id: Uuid,
        ts: String,
        gateway: Option<&str>,
        redactor: &Arc<LogBodyRedactor>,
    ) -> Option<Arc<Capture>> {
        if self.config.gateways.is_empty() || gateway.is_some_and(|id| !self.enabled_for(id)) {
            return None;
        }
        Some(Arc::new(Capture::new(
            self.clone(),
            id,
            ts,
            gateway.map(str::to_owned),
            redactor.clone(),
        )))
    }

    fn reserve(&self, amount: usize) -> Option<OwnedSemaphorePermit> {
        self.budget
            .clone()
            .try_acquire_many_owned(amount as u32)
            .ok()
    }

    fn enqueue(&self, trace: QueuedTrace) {
        self.stats.queued_rows.fetch_add(1, Relaxed);
        if self.send.try_send(trace).is_err() {
            self.stats.queued_rows.fetch_sub(1, Relaxed);
            self.stats.dropped_rows.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn status(&self) -> LogStoreStatus {
        LogStoreStatus {
            enabled: true,
            ready: self.stats.ready.load(Relaxed),
            spool_ready: self.stats.spool_ready.load(Relaxed),
            queued_rows: self.stats.queued_rows.load(Relaxed),
            spooled_rows: self.stats.spooled_rows.load(Relaxed),
            dropped_rows: self.stats.dropped_rows.load(Relaxed),
            omitted_bodies: self.stats.omitted_bodies.load(Relaxed),
            reserved_bytes: self.config.queue_max_mb * MIB - self.budget.available_permits(),
        }
    }

    pub(crate) async fn read(&self, trace_id: Uuid) -> anyhow::Result<Option<Vec<BodyPart>>> {
        let pool = self
            .pool
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Log store unavailable"))?;
        tokio::time::timeout(
            db::DB_TIMEOUT,
            db::read(pool, &self.config.gateways, trace_id),
        )
        .await?
    }

    pub(crate) async fn verify(config: &LogStoreConfig) -> anyhow::Result<()> {
        let options = db::options(&config.url_env)
            .ok_or_else(|| anyhow::anyhow!("Log store URL unavailable"))?;
        let pool = db::pool(options);
        tokio::time::timeout(db::DB_TIMEOUT, db::probe(&pool, config.enabled)).await?
    }
}

fn destination_aad(options: &sqlx::postgres::PgConnectOptions) -> Vec<u8> {
    let mut hash = Sha256::new();
    hash.update(b"open-gateway/log-spool/v1\0");
    hash.update(options.get_host().as_bytes());
    hash.update(options.get_port().to_be_bytes());
    if let Some(socket) = options.get_socket() {
        hash.update(socket.to_string_lossy().as_bytes());
    }
    hash.update(b"\0");
    hash.update(
        options
            .get_database()
            .unwrap_or(options.get_username())
            .as_bytes(),
    );
    hash.finalize().to_vec()
}

async fn run_worker(
    mut recv: mpsc::Receiver<QueuedTrace>,
    pool: Option<sqlx::PgPool>,
    encryption: Option<([u8; 32], Vec<u8>)>,
    spool_path: PathBuf,
    config: LogStoreConfig,
    stats: Arc<Stats>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut spool = match &encryption {
        Some((key, aad)) => {
            open_spool(
                spool_path.clone(),
                config.spool_max_mb * MIB,
                *key,
                aad.clone(),
                stats.clone(),
            )
            .await
        }
        None => None,
    };
    stats.spool_ready.store(spool.is_some(), Relaxed);
    let mut ready = false;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if spool.is_none() {
                    if let Some((key, aad)) = encryption.as_ref() {
                        spool = open_spool(spool_path.clone(), config.spool_max_mb * MIB, *key, aad.clone(), stats.clone()).await;
                        stats.spool_ready.store(spool.is_some(), Relaxed);
                    }
                }
                if let Some(pool) = pool.as_ref() {
                    if !ready {
                        ready = matches!(tokio::time::timeout(db::DB_TIMEOUT, db::migrate(pool)).await, Ok(Ok(())));
                    }
                    if let Some(spool) = spool.as_ref().filter(|_| ready) {
                        ready = replay(pool, spool.clone(), config.queue_max_mb * MIB, config.gateways.clone()).await;
                    }
                }
                stats.ready.store(ready, Relaxed);
            }
            message = recv.recv() => {
                let Some(message) = message else { break };
                let omitted = stats.clone();
                let row = tokio::task::spawn_blocking(move || message.redact(&omitted)).await;
                if let Ok(Some(row)) = row {
                    let wrote = match pool.as_ref().filter(|_| ready) {
                        Some(pool) => matches!(tokio::time::timeout(db::DB_TIMEOUT, db::write(pool, &row)).await, Ok(Ok(()))),
                        None => false,
                    };
                    if !wrote {
                        ready = false;
                        stats.ready.store(false, Relaxed);
                        let saved = if let Some(spool) = spool.clone() {
                            matches!(tokio::task::spawn_blocking(move || spool.append(&row)).await, Ok(Ok(())))
                        } else { false };
                        if !saved {
                            stats.dropped_rows.fetch_add(1, Relaxed);
                        }
                    }
                } else if row.is_err() {
                    stats.dropped_rows.fetch_add(1, Relaxed);
                }
                stats.queued_rows.fetch_sub(1, Relaxed);
            }
        }
    }
}

async fn open_spool(
    directory: PathBuf,
    max_bytes: usize,
    key: [u8; 32],
    aad: Vec<u8>,
    stats: Arc<Stats>,
) -> Option<Arc<spool::Spool>> {
    tokio::task::spawn_blocking(move || spool::Spool::open(directory, max_bytes, key, aad, stats))
        .await
        .ok()?
        .ok()
        .map(Arc::new)
}

async fn replay(
    pool: &sqlx::PgPool,
    spool: Arc<spool::Spool>,
    max_bytes: usize,
    gateways: Vec<String>,
) -> bool {
    let reader = spool.clone();
    let Ok(rows) = tokio::task::spawn_blocking(move || reader.batch(max_bytes, &gateways)).await
    else {
        return true;
    };
    for (path, row) in rows {
        if !matches!(
            tokio::time::timeout(db::DB_TIMEOUT, db::write(pool, &row)).await,
            Ok(Ok(()))
        ) {
            return false;
        }
        let writer = spool.clone();
        let _ = tokio::task::spawn_blocking(move || writer.acknowledge(path)).await;
    }
    true
}
