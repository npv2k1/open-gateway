//! PostgreSQL config store: schema `cfg` resources, revisions and audit log.
//!
//! Layout (see docs/plan-postgres-config.md section 3.2):
//! - `cfg.resources` holds one row per config entity (gateway group, provider, combo,
//!   mcp server, oauth pool, host, route, api key pool and one `settings.<section>`
//!   row per remaining top-level section). It is a queryable projection.
//! - `cfg.revisions` holds the canonical snapshot of every revision. The data plane
//!   loads the latest snapshot; rollback re-applies an older one.
//! - Snapshots only ever contain `secret://` references, never plaintext.
//!
//! The data plane never reads this store on the hot path: `load()` returns a full
//! `GatewayConfig` that is hot-swapped by the server.

use crate::config::secret_ref::{parse_secret_ref, SecretResolver};
use crate::config::store::{
    ConfigSourceKind, ConfigSourceStatus, ConfigStore, ConfigStoreError, LoadedConfig,
    RevisionDetail, RevisionSummary,
};
use crate::config::{
    ComputeHost, GatewayComboConfig, GatewayConfig, GatewayGroupConfig, GatewayProviderConfig,
    OAuthPoolConfig,
};
use crate::pg::PgDb;
use anyhow::Context;
use async_trait::async_trait;
use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::watch;
use tracing::{error, info, warn};

/// LISTEN/NOTIFY channel used to announce a new revision.
pub const NOTIFY_CHANNEL: &str = "og_config_changed";
/// Environment variable selecting the config source (`file` or `postgres`).
pub const CONFIG_SOURCE_ENV: &str = "OG_CONFIG_SOURCE";
/// Environment variable with the last-known-good file path.
pub const LKG_PATH_ENV: &str = "OG_CONFIG_LKG";

const DEFAULT_TENANT: &str = "00000000-0000-0000-0000-000000000000";
/// Transaction-scoped advisory lock serialising config writers across replicas.
const WRITE_LOCK: i64 = 0x6f67_6366_6777_7269; // "ogcfgwri"
const POLL_INTERVAL: Duration = Duration::from_secs(10);

pub const KIND_GATEWAY_GROUP: &str = "gateway_group";
pub const KIND_PROVIDER: &str = "provider";
pub const KIND_COMBO: &str = "combo";
pub const KIND_MCP_SERVER: &str = "mcp_server";
pub const KIND_OAUTH_POOL: &str = "oauth_pool";
pub const KIND_HOST: &str = "host";
pub const KIND_ROUTE: &str = "route";
pub const KIND_API_KEY_POOL: &str = "api_key_pool";
const SETTINGS_PREFIX: &str = "settings.";

/// Top-level sections stored as a single `settings.<section>` resource.
/// `mcp` is stored without its `servers` map, which becomes `mcp_server` resources.
const SETTINGS_SECTIONS: &[&str] = &[
    "server",
    "metrics",
    "health",
    "admin",
    "master_access_token",
    "ui",
    "static_files",
    "llm",
    "mcp",
    "tasks",
    "capture",
    "log_store",
    "oauth",
    "live",
    "responses",
    "tracing",
    "alerts",
    "budget",
    "model_list_ttl_hours",
];

impl From<sqlx::Error> for ConfigStoreError {
    fn from(e: sqlx::Error) -> Self {
        ConfigStoreError::Other(e.into())
    }
}

impl From<serde_json::Error> for ConfigStoreError {
    fn from(e: serde_json::Error) -> Self {
        ConfigStoreError::Other(e.into())
    }
}

// ---------------------------------------------------------------------------
// Process-wide handle
// ---------------------------------------------------------------------------

static GLOBAL: OnceLock<Arc<dyn ConfigStore>> = OnceLock::new();

/// The config store selected at startup, `None` in file mode.
pub fn global() -> Option<Arc<dyn ConfigStore>> {
    GLOBAL.get().cloned()
}

/// Register the process-wide store. Only the first call wins.
pub fn set_global(store: Arc<dyn ConfigStore>) {
    let _ = GLOBAL.set(store);
}

/// True when `OG_CONFIG_SOURCE=postgres`.
pub fn postgres_source_requested() -> bool {
    std::env::var(CONFIG_SOURCE_ENV)
        .map(|v| v.trim().eq_ignore_ascii_case("postgres"))
        .unwrap_or(false)
}

/// Build the store from the environment (`OG_DATABASE_URL`, `OG_CONFIG_LKG`,
/// `OPEN_GATEWAY_SECRET_KEY`), run migrations and register it globally.
/// Idempotent: a second call returns the already registered store.
pub async fn init_from_env(config_path: &str) -> anyhow::Result<Arc<dyn ConfigStore>> {
    if let Some(store) = global() {
        return Ok(store);
    }
    let db = match PgDb::from_env() {
        Some(db) => db?,
        None => anyhow::bail!(
            "{CONFIG_SOURCE_ENV}=postgres requires {} to be a postgres:// URL",
            crate::pg::DATABASE_URL_ENV
        ),
    };
    db.migrate().await.context("run postgres migrations")?;
    let secrets = Arc::new(crate::pg::secrets::PgSecrets::from_env(db.clone())?);
    crate::pg::secrets::set_global(secrets.clone());
    let lkg_path = std::env::var(LKG_PATH_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(config_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default()
                .join("config.lkg.json")
        });
    let store: Arc<dyn ConfigStore> = Arc::new(PgConfigStore::new(db, secrets, lkg_path));
    set_global(store.clone());
    Ok(store)
}

// ---------------------------------------------------------------------------
// Resource decomposition
// ---------------------------------------------------------------------------

/// One configuration entity stored in `cfg.resources`.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    pub kind: String,
    pub name: String,
    pub parent: Option<String>,
    pub spec: Value,
    pub enabled: bool,
    /// Order among siblings of the same kind (and parent), to rebuild ordered lists.
    pub position: i32,
}

impl Resource {
    fn new(
        kind: &str,
        name: impl Into<String>,
        parent: Option<String>,
        spec: Value,
        position: usize,
    ) -> Self {
        let enabled = spec.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        Self {
            kind: kind.to_string(),
            name: name.into(),
            parent,
            spec,
            enabled,
            position: position as i32,
        }
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn unique_name(seen: &mut HashSet<String>, base: String, index: usize) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let name = format!("{base}#{index}");
    seen.insert(name.clone());
    name
}

/// Split a config into resources. Pure; the inverse of [`compose`].
pub fn decompose(config: &GatewayConfig) -> Vec<Resource> {
    let mut out = Vec::new();

    for (gi, (gid, group)) in config.gateways.iter().enumerate() {
        let mut spec = to_value(group);
        if let Some(obj) = spec.as_object_mut() {
            obj.remove("providers");
            obj.remove("combos");
        }
        out.push(Resource::new(
            KIND_GATEWAY_GROUP,
            gid.clone(),
            None,
            spec,
            gi,
        ));
        for (pi, (pid, provider)) in group.providers.iter().enumerate() {
            out.push(Resource::new(
                KIND_PROVIDER,
                format!("{gid}/{pid}"),
                Some(gid.clone()),
                to_value(provider),
                pi,
            ));
        }
        let mut seen = HashSet::new();
        for (ci, combo) in group.combos.iter().enumerate() {
            let name = unique_name(&mut seen, format!("{gid}/{}", combo.id), ci);
            out.push(Resource::new(
                KIND_COMBO,
                name,
                Some(gid.clone()),
                to_value(combo),
                ci,
            ));
        }
    }

    let mut servers: Vec<_> = config.mcp.servers.iter().collect();
    servers.sort_by(|a, b| a.0.cmp(b.0));
    for (i, (name, server)) in servers.into_iter().enumerate() {
        out.push(Resource::new(
            KIND_MCP_SERVER,
            name.clone(),
            None,
            to_value(server),
            i,
        ));
    }

    for (i, (name, pool)) in config.oauth_pools.iter().enumerate() {
        out.push(Resource::new(
            KIND_OAUTH_POOL,
            name.clone(),
            None,
            to_value(pool),
            i,
        ));
    }
    for (i, (name, host)) in config.hosts.iter().enumerate() {
        out.push(Resource::new(
            KIND_HOST,
            name.clone(),
            None,
            to_value(host),
            i,
        ));
    }

    let mut seen = HashSet::new();
    for (i, route) in config.routes.iter().enumerate() {
        let base = route
            .name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("route-{i}"));
        let name = unique_name(&mut seen, base, i);
        out.push(Resource::new(KIND_ROUTE, name, None, to_value(route), i));
    }

    let mut pools: Vec<_> = config.api_key_pools.iter().collect();
    pools.sort_by(|a, b| a.0.cmp(b.0));
    for (i, (name, pool)) in pools.into_iter().enumerate() {
        out.push(Resource::new(
            KIND_API_KEY_POOL,
            name.clone(),
            None,
            to_value(pool),
            i,
        ));
    }

    if let Value::Object(root) = to_value(config) {
        for section in SETTINGS_SECTIONS {
            let Some(value) = root.get(*section) else {
                continue;
            };
            let mut spec = value.clone();
            if *section == "mcp" {
                if let Some(obj) = spec.as_object_mut() {
                    obj.remove("servers");
                }
            }
            out.push(Resource::new(
                &format!("{SETTINGS_PREFIX}{section}"),
                "default",
                None,
                spec,
                0,
            ));
        }
    }
    out
}

fn parse_spec<T: DeserializeOwned>(resource: &Resource) -> anyhow::Result<T> {
    serde_json::from_value(resource.spec.clone())
        .with_context(|| format!("invalid {} resource '{}'", resource.kind, resource.name))
}

fn by_kind<'a>(resources: &'a [Resource], kind: &str) -> Vec<&'a Resource> {
    let mut items: Vec<&Resource> = resources.iter().filter(|r| r.kind == kind).collect();
    items.sort_by_key(|r| r.position);
    items
}

/// Rebuild a config from live (not deleted) resources. Inverse of [`decompose`].
pub fn compose(resources: &[Resource]) -> anyhow::Result<GatewayConfig> {
    let mut root = Map::new();
    for r in resources {
        if let Some(section) = r.kind.strip_prefix(SETTINGS_PREFIX) {
            root.insert(section.to_string(), r.spec.clone());
        }
    }

    let servers = by_kind(resources, KIND_MCP_SERVER);
    if !servers.is_empty() {
        let mcp = root
            .entry("mcp".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = mcp.as_object_mut() {
            let map: Map<String, Value> = servers
                .iter()
                .map(|r| (r.name.clone(), r.spec.clone()))
                .collect();
            obj.insert("servers".to_string(), Value::Object(map));
        }
    }

    let routes = by_kind(resources, KIND_ROUTE);
    if !routes.is_empty() {
        root.insert(
            "routes".to_string(),
            Value::Array(routes.iter().map(|r| r.spec.clone()).collect()),
        );
    }
    let pools = by_kind(resources, KIND_API_KEY_POOL);
    if !pools.is_empty() {
        let map: Map<String, Value> = pools
            .iter()
            .map(|r| (r.name.clone(), r.spec.clone()))
            .collect();
        root.insert("api_key_pools".to_string(), Value::Object(map));
    }

    let mut config: GatewayConfig = serde_json::from_value(Value::Object(root))
        .context("compose configuration from resources")?;

    // IndexMaps are rebuilt from `position` because a JSON object loses key order.
    let providers = by_kind(resources, KIND_PROVIDER);
    let combos = by_kind(resources, KIND_COMBO);
    let mut gateways: IndexMap<String, GatewayGroupConfig> = IndexMap::new();
    for r in by_kind(resources, KIND_GATEWAY_GROUP) {
        let mut group: GatewayGroupConfig = parse_spec(r)?;
        let prefix = format!("{}/", r.name);
        let mut group_providers = IndexMap::new();
        for p in providers
            .iter()
            .filter(|p| p.parent.as_deref() == Some(r.name.as_str()))
        {
            let key = p.name.strip_prefix(&prefix).unwrap_or(&p.name).to_string();
            group_providers.insert(key, parse_spec::<GatewayProviderConfig>(p)?);
        }
        group.providers = group_providers;
        group.combos = combos
            .iter()
            .filter(|c| c.parent.as_deref() == Some(r.name.as_str()))
            .map(|c| parse_spec::<GatewayComboConfig>(c))
            .collect::<anyhow::Result<Vec<_>>>()?;
        gateways.insert(r.name.clone(), group);
    }
    for p in &providers {
        let known = p
            .parent
            .as_deref()
            .is_some_and(|parent| gateways.contains_key(parent));
        if !known {
            anyhow::bail!("provider '{}' has no gateway_group parent", p.name);
        }
    }
    config.gateways = gateways;

    let mut hosts: IndexMap<String, ComputeHost> = IndexMap::new();
    for r in by_kind(resources, KIND_HOST) {
        hosts.insert(r.name.clone(), parse_spec(r)?);
    }
    config.hosts = hosts;
    let mut pools: IndexMap<String, OAuthPoolConfig> = IndexMap::new();
    for r in by_kind(resources, KIND_OAUTH_POOL) {
        pools.insert(r.name.clone(), parse_spec(r)?);
    }
    config.oauth_pools = pools;
    Ok(config)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn checksum_of(config: &GatewayConfig) -> String {
    let mut value = to_value(config);
    value.sort_all_objects();
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

/// `If-Match` value (`"7"`, `W/"7"` or `7`) against the current revision number.
pub fn rev_matches(if_match: &str, current: u64) -> bool {
    let tag = if_match.trim();
    let tag = tag.strip_prefix("W/").unwrap_or(tag);
    tag.trim_matches('"') == current.to_string()
}

/// ETag header value for a revision number.
pub fn rev_etag(rev: u64) -> String {
    format!("\"{rev}\"")
}

/// Validation messages for upstream URLs can embed credentials; drop that tail.
fn safe_message(error: &anyhow::Error) -> String {
    let message = error.to_string();
    message
        .split(", got '")
        .next()
        .unwrap_or("Invalid configuration")
        .to_owned()
}

/// Where `new` still holds the plaintext that `resolved` held and `snapshot` stored
/// as a `secret://` ref, put the ref back. Prevents creating a duplicate secret for
/// an unchanged credential when a caller sends the runtime (plaintext) config.
fn reuse_refs(new: &mut Value, resolved: &Value, snapshot: &Value) {
    match (new, resolved, snapshot) {
        (Value::String(n), Value::String(r), Value::String(s)) => {
            if n == r && parse_secret_ref(s).is_some() {
                *n = s.clone();
            }
        }
        (Value::Object(n), Value::Object(r), Value::Object(s)) => {
            for (key, nv) in n.iter_mut() {
                if let (Some(rv), Some(sv)) = (r.get(key), s.get(key)) {
                    reuse_refs(nv, rv, sv);
                }
            }
        }
        (Value::Array(n), Value::Array(r), Value::Array(s)) => {
            for (i, nv) in n.iter_mut().enumerate() {
                if let (Some(rv), Some(sv)) = (r.get(i), s.get(i)) {
                    reuse_refs(nv, rv, sv);
                }
            }
        }
        _ => {}
    }
}

fn reorder<'a, T>(map: &mut IndexMap<String, T>, order: impl Iterator<Item = &'a String>) {
    let mut old = std::mem::take(map);
    for key in order {
        if let Some(value) = old.shift_remove(key) {
            map.insert(key.clone(), value);
        }
    }
    for (key, value) in old {
        map.insert(key, value);
    }
}

/// A JSON round trip sorts object keys; put the IndexMap orders back.
fn restore_order(updated: &mut GatewayConfig, original: &GatewayConfig) {
    reorder(&mut updated.gateways, original.gateways.keys());
    for (gid, group) in &original.gateways {
        if let Some(target) = updated.gateways.get_mut(gid) {
            reorder(&mut target.providers, group.providers.keys());
        }
    }
    reorder(&mut updated.hosts, original.hosts.keys());
    reorder(&mut updated.oauth_pools, original.oauth_pools.keys());
}

// ---------------------------------------------------------------------------
// The store
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Shared {
    /// True while the running config came from memory/LKG because the DB was unusable.
    from_lkg: bool,
    detail: Option<String>,
    last_rev: u64,
    /// Last good runtime config (plaintext secrets), kept in memory only.
    last_good: Option<(u64, GatewayConfig)>,
    /// (resolved config, snapshot) of the last loaded revision, used by `reuse_refs`.
    ref_cache: Option<Arc<(Value, Value)>>,
}

struct Inner {
    db: PgDb,
    secrets: Arc<dyn SecretResolver>,
    lkg_path: PathBuf,
    tx: watch::Sender<u64>,
    background_started: AtomicBool,
    shared: Mutex<Shared>,
}

pub struct PgConfigStore {
    inner: Arc<Inner>,
}

impl PgConfigStore {
    pub fn new(db: PgDb, secrets: Arc<dyn SecretResolver>, lkg_path: PathBuf) -> Self {
        let (tx, _) = watch::channel(0u64);
        Self {
            inner: Arc::new(Inner {
                db,
                secrets,
                lkg_path,
                tx,
                background_started: AtomicBool::new(false),
                shared: Mutex::new(Shared::default()),
            }),
        }
    }

    fn start_background(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self.inner.background_started.swap(true, Ordering::SeqCst) {
            return;
        }
        tokio::spawn(listen_task(self.inner.clone()));
        tokio::spawn(poll_task(self.inner.clone()));
    }
}

async fn listen_task(inner: Arc<Inner>) {
    loop {
        match sqlx::postgres::PgListener::connect_with(&inner.db.pool).await {
            Ok(mut listener) => match listener.listen(NOTIFY_CHANNEL).await {
                Ok(()) => loop {
                    match listener.recv().await {
                        Ok(notification) => {
                            let payload = notification.payload().trim();
                            if payload == "secrets" {
                                // A secret changed value but the revision did not: wake
                                // followers so they re-resolve the same revision.
                                inner.tx.send_modify(|_| {});
                            } else if let Ok(rev) = payload.parse::<u64>() {
                                inner.bump(rev);
                            }
                        }
                        Err(e) => {
                            warn!("config LISTEN connection lost: {e}");
                            break;
                        }
                    }
                },
                Err(e) => warn!("config LISTEN failed: {e}"),
            },
            Err(e) => warn!("config LISTEN connect failed: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Fallback for lost notifications: compare `max(rev)` every 10 seconds.
async fn poll_task(inner: Arc<Inner>) {
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    loop {
        ticker.tick().await;
        if let Ok(rev) = inner.current_rev().await {
            inner.bump(rev);
        }
    }
}

impl Inner {
    fn bump(&self, rev: u64) {
        self.tx.send_if_modified(|current| {
            if rev > *current {
                *current = rev;
                true
            } else {
                false
            }
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn current_rev(&self) -> Result<u64, sqlx::Error> {
        let rev: Option<i64> = sqlx::query_scalar("SELECT max(rev) FROM cfg.revisions")
            .fetch_one(&self.db.pool)
            .await?;
        Ok(rev.unwrap_or(0).max(0) as u64)
    }

    async fn fetch_latest(&self) -> Result<Option<(i64, String)>, sqlx::Error> {
        sqlx::query_as::<_, (i64, String)>(
            "SELECT rev, snapshot::text FROM cfg.revisions ORDER BY rev DESC LIMIT 1",
        )
        .fetch_optional(&self.db.pool)
        .await
    }

    /// Parse a snapshot, resolve its secrets and validate it.
    async fn materialize(&self, text: &str) -> anyhow::Result<(GatewayConfig, Value, Value)> {
        let mut config: GatewayConfig =
            serde_json::from_str(text).context("parse config snapshot")?;
        let snapshot: Value = serde_json::from_str(text).context("parse config snapshot")?;
        crate::pg::secrets::resolve_secrets(&mut config, self.secrets.as_ref())
            .await
            .context("resolve secrets")?;
        config.normalize_gateways();
        config.validate()?;
        let resolved = to_value(&config);
        Ok((config, resolved, snapshot))
    }

    fn reuse_existing_refs(&self, config: &mut GatewayConfig) {
        let cache = self.lock().ref_cache.clone();
        let Some(cache) = cache else {
            return;
        };
        let mut value = to_value(&*config);
        reuse_refs(&mut value, &cache.0, &cache.1);
        if let Ok(mut updated) = serde_json::from_value::<GatewayConfig>(value) {
            restore_order(&mut updated, config);
            *config = updated;
        }
    }

    /// Write the snapshot (secret refs only) as `<header line>\n<snapshot json>`.
    fn write_lkg(&self, rev: u64, snapshot_text: &str) {
        if let Err(e) = write_lkg_file(&self.lkg_path, rev, snapshot_text) {
            warn!("could not write last-known-good config file: {e}");
        }
    }

    fn read_lkg(&self) -> anyhow::Result<(u64, String)> {
        let raw = std::fs::read_to_string(&self.lkg_path)
            .with_context(|| format!("read {}", self.lkg_path.display()))?;
        let (header, snapshot) = raw
            .split_once('\n')
            .context("malformed last-known-good file")?;
        let header: Value = serde_json::from_str(header).context("malformed LKG header")?;
        let rev = header.get("revision").and_then(Value::as_u64).unwrap_or(0);
        Ok((rev, snapshot.to_string()))
    }

    /// The database or the stored revision is unusable: keep running on the last good
    /// config. TODO: secrets are not cached on disk, so a cold start with the database
    /// down can only use the LKG file if the secret resolver still works.
    async fn fallback(&self, reason: String) -> anyhow::Result<LoadedConfig> {
        {
            let mut shared = self.lock();
            if let Some((rev, config)) = shared.last_good.clone() {
                shared.from_lkg = true;
                shared.detail = Some(reason.clone());
                warn!("config store unusable ({reason}); keeping in-memory config rev {rev}");
                return Ok(LoadedConfig {
                    config,
                    revision: rev,
                    from_lkg: true,
                });
            }
        }
        let (rev, text) = self.read_lkg().with_context(|| {
            format!("config store unusable ({reason}) and no last-known-good config available")
        })?;
        let (config, resolved, snapshot) = self.materialize(&text).await.with_context(|| {
            format!(
                "config store unusable ({reason}); last-known-good rev {rev} cannot be used because \
                 its secrets could not be resolved"
            )
        })?;
        let mut shared = self.lock();
        shared.from_lkg = true;
        shared.detail = Some(reason);
        shared.last_rev = rev;
        shared.last_good = Some((rev, config.clone()));
        shared.ref_cache = Some(Arc::new((resolved, snapshot)));
        warn!("running on last-known-good config rev {rev}");
        Ok(LoadedConfig {
            config,
            revision: rev,
            from_lkg: true,
        })
    }

    async fn commit(
        &self,
        config: GatewayConfig,
        actor: &str,
        reason: Option<&str>,
        if_match: Option<&str>,
    ) -> Result<u64, ConfigStoreError> {
        let snapshot_text = serde_json::to_string(&config)?;
        let checksum = checksum_of(&config);
        let resources = decompose(&config);

        let mut tx = self.db.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(WRITE_LOCK)
            .execute(&mut *tx)
            .await?;

        let current: Option<i64> = sqlx::query_scalar("SELECT max(rev) FROM cfg.revisions")
            .fetch_one(&mut *tx)
            .await?;
        let current = current.unwrap_or(0);
        if let Some(expected) = if_match {
            if !rev_matches(expected, current.max(0) as u64) {
                return Err(ConfigStoreError::Conflict {
                    expected: expected.to_string(),
                    current: current.to_string(),
                });
            }
        }
        if current > 0 {
            let previous: Option<String> =
                sqlx::query_scalar("SELECT checksum FROM cfg.revisions WHERE rev = $1")
                    .bind(current)
                    .fetch_optional(&mut *tx)
                    .await?;
            if previous.as_deref() == Some(checksum.as_str()) {
                return Ok(current as u64);
            }
        }

        struct Existing {
            parent: Option<String>,
            spec: Value,
            enabled: bool,
            position: i32,
            version: i64,
            deleted: bool,
        }
        let rows =
            sqlx::query_as::<_, (String, String, Option<String>, String, bool, i32, i64, bool)>(
                "SELECT kind, name, parent, spec::text, enabled, position, version, \
             deleted_at IS NOT NULL FROM cfg.resources WHERE tenant_id = $1::text::uuid",
            )
            .bind(DEFAULT_TENANT)
            .fetch_all(&mut *tx)
            .await?;
        let mut existing: HashMap<(String, String), Existing> = HashMap::new();
        for (kind, name, parent, spec, enabled, position, version, deleted) in rows {
            existing.insert(
                (kind, name),
                Existing {
                    parent,
                    spec: serde_json::from_str(&spec)?,
                    enabled,
                    position,
                    version,
                    deleted,
                },
            );
        }

        let mut changes: Vec<Value> = Vec::new();
        let mut present: HashSet<(String, String)> = HashSet::new();
        for r in &resources {
            let key = (r.kind.clone(), r.name.clone());
            present.insert(key.clone());
            let (op, before, after) = match existing.get(&key) {
                None => ("create", 0, 1),
                Some(e) if e.deleted => ("create", e.version, e.version + 1),
                Some(e)
                    if e.parent != r.parent
                        || e.spec != r.spec
                        || e.enabled != r.enabled
                        || e.position != r.position =>
                {
                    ("update", e.version, e.version + 1)
                }
                Some(_) => continue,
            };
            sqlx::query(
                "INSERT INTO cfg.resources \
                 (tenant_id, kind, name, parent, spec, enabled, position, version, updated_by) \
                 VALUES ($1::text::uuid, $2, $3, $4, $5::text::jsonb, $6, $7, $8, $9) \
                 ON CONFLICT (tenant_id, kind, name) DO UPDATE SET \
                 parent = EXCLUDED.parent, spec = EXCLUDED.spec, enabled = EXCLUDED.enabled, \
                 position = EXCLUDED.position, version = EXCLUDED.version, \
                 updated_at = now(), updated_by = EXCLUDED.updated_by, deleted_at = NULL",
            )
            .bind(DEFAULT_TENANT)
            .bind(&r.kind)
            .bind(&r.name)
            .bind(&r.parent)
            .bind(r.spec.to_string())
            .bind(r.enabled)
            .bind(r.position)
            .bind(after)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            changes.push(json!({
                "kind": r.kind, "name": r.name, "op": op,
                "before_version": before, "after_version": after,
            }));
        }
        for ((kind, name), e) in &existing {
            if e.deleted || present.contains(&(kind.clone(), name.clone())) {
                continue;
            }
            sqlx::query(
                "UPDATE cfg.resources SET deleted_at = now(), version = version + 1, \
                 updated_at = now(), updated_by = $4 \
                 WHERE tenant_id = $1::text::uuid AND kind = $2 AND name = $3",
            )
            .bind(DEFAULT_TENANT)
            .bind(kind)
            .bind(name)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            changes.push(json!({
                "kind": kind, "name": name, "op": "delete",
                "before_version": e.version, "after_version": e.version + 1,
            }));
        }
        changes.sort_by_key(|c| c.to_string());

        let changes_text = Value::Array(changes.clone()).to_string();
        let rev: i64 = sqlx::query_scalar(
            "INSERT INTO cfg.revisions (actor, reason, changes, snapshot, checksum) \
             VALUES ($1, $2, $3::text::jsonb, $4::text::json, $5) RETURNING rev",
        )
        .bind(actor)
        .bind(reason)
        .bind(&changes_text)
        .bind(&snapshot_text)
        .bind(&checksum)
        .fetch_one(&mut *tx)
        .await?;

        let detail = json!({ "changes": changes.len(), "reason": reason, "checksum": checksum });
        sqlx::query(
            "INSERT INTO cfg.audit_log (actor, action, target_kind, target_name, rev, detail) \
             VALUES ($1, 'config.apply', 'config', 'gateway', $2, $3::text::jsonb)",
        )
        .bind(actor)
        .bind(rev)
        .bind(detail.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(NOTIFY_CHANNEL)
            .bind(rev.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        info!(
            "config revision {rev} applied by {actor} ({} change(s))",
            changes.len()
        );
        self.bump(rev as u64);
        Ok(rev as u64)
    }
}

fn write_lkg_file(path: &Path, rev: u64, snapshot_text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        writeln!(file, "{}", json!({ "revision": rev }))?;
        file.write_all(snapshot_text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[async_trait]
impl ConfigStore for PgConfigStore {
    fn kind(&self) -> ConfigSourceKind {
        ConfigSourceKind::Postgres
    }

    async fn load(&self) -> anyhow::Result<LoadedConfig> {
        let inner = &self.inner;
        match inner.fetch_latest().await {
            Ok(Some((rev, text))) => {
                let rev = rev.max(0) as u64;
                match inner.materialize(&text).await {
                    Ok((config, resolved, snapshot)) => {
                        inner.write_lkg(rev, &text);
                        {
                            let mut shared = inner.lock();
                            shared.from_lkg = false;
                            shared.detail = None;
                            shared.last_rev = rev;
                            shared.last_good = Some((rev, config.clone()));
                            shared.ref_cache = Some(Arc::new((resolved, snapshot)));
                        }
                        inner.bump(rev);
                        Ok(LoadedConfig {
                            config,
                            revision: rev,
                            from_lkg: false,
                        })
                    }
                    Err(e) => {
                        error!("config revision {rev} could not be loaded: {e:#}");
                        inner
                            .fallback(format!("revision {rev} unusable: {e:#}"))
                            .await
                    }
                }
            }
            Ok(None) => anyhow::bail!(
                "cfg.revisions is empty: run `open-gateway config import <config.toml>` \
                 to import an existing configuration into PostgreSQL first"
            ),
            Err(e) => {
                error!("config store unreachable: {e}");
                inner.fallback(format!("postgres unreachable: {e}")).await
            }
        }
    }

    async fn apply(
        &self,
        new_config: GatewayConfig,
        actor: &str,
        reason: Option<&str>,
        if_match: Option<&str>,
    ) -> Result<u64, ConfigStoreError> {
        let inner = &self.inner;
        // Cheap early check so a stale client does not leave orphan secrets behind.
        if let Some(expected) = if_match {
            let current = inner.current_rev().await?;
            if !rev_matches(expected, current) {
                return Err(ConfigStoreError::Conflict {
                    expected: expected.to_string(),
                    current: current.to_string(),
                });
            }
        }
        let mut config = new_config;
        config.normalize_gateways();
        if let Err(e) = config.validate() {
            return Err(ConfigStoreError::Invalid(safe_message(&e)));
        }
        let mut config = config.to_canonical_for_save();
        inner.reuse_existing_refs(&mut config);
        crate::pg::secrets::extract_secrets(&mut config, inner.secrets.as_ref(), actor).await?;
        inner.commit(config, actor, reason, if_match).await
    }

    async fn status(&self) -> ConfigSourceStatus {
        let inner = &self.inner;
        let probe = inner.current_rev().await;
        let (from_lkg, detail, last_rev) = {
            let shared = inner.lock();
            (shared.from_lkg, shared.detail.clone(), shared.last_rev)
        };
        match probe {
            Ok(revision) => ConfigSourceStatus {
                source: ConfigSourceKind::Postgres,
                revision,
                healthy: true,
                from_lkg,
                detail,
            },
            Err(e) => ConfigSourceStatus {
                source: ConfigSourceKind::Postgres,
                revision: last_rev,
                healthy: false,
                from_lkg,
                detail: Some(format!("postgres unreachable: {e}")),
            },
        }
    }

    async fn list_revisions(&self, limit: u32) -> Result<Vec<RevisionSummary>, ConfigStoreError> {
        let limit = i64::from(limit.clamp(1, 500));
        let rows = sqlx::query_as::<_, (i64, String, String, Option<String>, String, String)>(
            "SELECT rev, created_at::text, actor, reason, changes::text, checksum \
             FROM cfg.revisions ORDER BY rev DESC LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.inner.db.pool)
        .await?;
        rows.into_iter()
            .map(|(rev, created_at, actor, reason, changes, checksum)| {
                Ok::<_, ConfigStoreError>(RevisionSummary {
                    rev: rev.max(0) as u64,
                    created_at,
                    actor,
                    reason,
                    changes: serde_json::from_str(&changes)?,
                    checksum,
                })
            })
            .collect()
    }

    async fn get_revision(&self, rev: u64) -> Result<Option<RevisionDetail>, ConfigStoreError> {
        let row = sqlx::query_as::<_, (i64, String, String, Option<String>, String, String, String)>(
            "SELECT rev, created_at::text, actor, reason, changes::text, checksum, snapshot::text \
             FROM cfg.revisions WHERE rev = $1",
        )
        .bind(rev as i64)
        .fetch_optional(&self.inner.db.pool)
        .await?;
        let Some((rev, created_at, actor, reason, changes, checksum, snapshot)) = row else {
            return Ok(None);
        };
        Ok(Some(RevisionDetail {
            summary: RevisionSummary {
                rev: rev.max(0) as u64,
                created_at,
                actor,
                reason,
                changes: serde_json::from_str(&changes)?,
                checksum,
            },
            snapshot: serde_json::from_str(&snapshot)?,
        }))
    }

    async fn rollback(&self, rev: u64, actor: &str) -> Result<u64, ConfigStoreError> {
        let text: Option<String> =
            sqlx::query_scalar("SELECT snapshot::text FROM cfg.revisions WHERE rev = $1")
                .bind(rev as i64)
                .fetch_optional(&self.inner.db.pool)
                .await?;
        let Some(text) = text else {
            return Err(ConfigStoreError::Invalid(format!(
                "revision {rev} not found"
            )));
        };
        // The snapshot only holds secret refs, which `extract_secrets` leaves untouched.
        let config: GatewayConfig = serde_json::from_str(&text)?;
        let reason = format!("rollback to {rev}");
        self.apply(config, actor, Some(&reason), None).await
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.start_background();
        self.inner.tx.subscribe()
    }

    async fn latest_snapshot_text(&self) -> anyhow::Result<Option<(u64, String)>> {
        Ok(self
            .inner
            .fetch_latest()
            .await?
            .map(|(rev, text)| (rev.max(0) as u64, text)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[server]
host = "127.0.0.1"
port = 3000

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
strip_prefix = true
api_key_pool = "default"

[api_key_pools.default]
strategy = "round_robin"
header_name = "X-API-Key"
keys = [
{ key = "key1", weight = 2, enabled = true },
]

[gateways.llm]
kind = "llm"
path = "/llm/v1"
default = true
enabled = true

[gateways.llm.providers.zeta]
format = "openai"
base_url = "http://localhost:1/v1"
api_key = "k-zeta"

[gateways.llm.providers.alpha]
format = "openai"
base_url = "http://localhost:2/v1"
api_key = "k-alpha"

[[gateways.llm.combos]]
id = "chat"
targets = [{ provider = "zeta", model = "m1" }]

[[gateways.llm.combos]]
id = "backup"
targets = [{ provider = "alpha", model = "m2" }]

[mcp]
enabled = true

[mcp.servers.docs]
url = "http://localhost:9/mcp"

[tracing]
retention_days = 7
"#;

    fn sample() -> GatewayConfig {
        GatewayConfig::parse(SAMPLE).expect("sample config parses")
    }

    #[test]
    fn decompose_compose_round_trip() {
        let config = sample();
        let resources = decompose(&config);
        let kinds: HashSet<&str> = resources.iter().map(|r| r.kind.as_str()).collect();
        for kind in [
            KIND_GATEWAY_GROUP,
            KIND_PROVIDER,
            KIND_COMBO,
            KIND_MCP_SERVER,
            KIND_ROUTE,
            KIND_API_KEY_POOL,
            "settings.server",
            "settings.mcp",
            "settings.tracing",
        ] {
            assert!(kinds.contains(kind), "missing resource kind {kind}");
        }
        let provider = resources
            .iter()
            .find(|r| r.kind == KIND_PROVIDER && r.name == "llm/zeta")
            .expect("provider resource");
        assert_eq!(provider.parent.as_deref(), Some("llm"));
        let mcp = resources
            .iter()
            .find(|r| r.kind == "settings.mcp")
            .expect("mcp settings");
        assert!(mcp.spec.get("servers").is_none());

        let composed = compose(&resources).expect("compose");
        assert_eq!(to_value(&composed), to_value(&config));
        let order: Vec<&str> = composed.gateways["llm"]
            .providers
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(order, ["zeta", "alpha"]);
        let combos: Vec<&str> = composed.gateways["llm"]
            .combos
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(combos, ["chat", "backup"]);
    }

    #[test]
    fn compose_survives_resource_shuffle() {
        let config = sample();
        let mut resources = decompose(&config);
        resources.reverse();
        let composed = compose(&resources).expect("compose");
        assert_eq!(to_value(&composed), to_value(&config));
        assert_eq!(
            composed.gateways["llm"]
                .providers
                .keys()
                .next()
                .map(String::as_str),
            Some("zeta")
        );
    }

    #[test]
    fn compose_rejects_orphan_provider() {
        let config = sample();
        let resources: Vec<Resource> = decompose(&config)
            .into_iter()
            .filter(|r| r.kind != KIND_GATEWAY_GROUP)
            .collect();
        assert!(compose(&resources).is_err());
    }

    #[test]
    fn if_match_forms() {
        assert!(rev_matches("\"7\"", 7));
        assert!(rev_matches("W/\"7\"", 7));
        assert!(rev_matches(" 7 ", 7));
        assert!(!rev_matches("\"6\"", 7));
        assert!(!rev_matches("\"abc\"", 7));
        assert_eq!(rev_etag(3), "\"3\"");
    }

    #[test]
    fn reuse_refs_restores_unchanged_secrets_only() {
        let resolved = json!({"a": {"api_key": "plain"}, "b": ["x", "y"], "c": "same"});
        let snapshot =
            json!({"a": {"api_key": "secret://1"}, "b": ["secret://2", "y"], "c": "same"});
        let mut new = json!({"a": {"api_key": "plain"}, "b": ["changed", "y"], "c": "same"});
        reuse_refs(&mut new, &resolved, &snapshot);
        assert_eq!(new["a"]["api_key"], "secret://1");
        assert_eq!(new["b"][0], "changed");
        assert_eq!(new["c"], "same");
    }

    // ---- database tests (skipped without OG_TEST_PG_URL) ----

    static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[derive(Default)]
    struct MemSecrets(Mutex<HashMap<String, String>>);

    #[async_trait]
    impl SecretResolver for MemSecrets {
        async fn resolve(&self, id: &str) -> anyhow::Result<String> {
            self.0
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown secret {id}"))
        }
        async fn put(&self, _label: &str, plaintext: &str, _actor: &str) -> anyhow::Result<String> {
            let id = uuid::Uuid::new_v4().to_string();
            self.0
                .lock()
                .unwrap()
                .insert(id.clone(), plaintext.to_string());
            Ok(id)
        }
    }

    fn test_store(db: PgDb) -> PgConfigStore {
        let lkg = std::env::temp_dir().join(format!("og-lkg-{}.json", uuid::Uuid::new_v4()));
        PgConfigStore::new(db, Arc::new(MemSecrets::default()), lkg)
    }

    fn marked_config(marker: &str) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        config.server.name = Some(marker.to_string());
        config
    }

    #[tokio::test]
    async fn apply_load_round_trip_and_noop() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let _guard = DB_LOCK.lock().await;
        let store = test_store(db);
        let marker = format!("rt-{}", uuid::Uuid::new_v4());
        let before = store.inner.current_rev().await.unwrap();

        let rev = store
            .apply(marked_config(&marker), "test", Some("first"), None)
            .await
            .unwrap();
        assert!(rev > before);

        let loaded = store.load().await.unwrap();
        assert_eq!(loaded.revision, rev);
        assert!(!loaded.from_lkg);
        assert_eq!(loaded.config.server.name.as_deref(), Some(marker.as_str()));
        assert!(store.inner.lkg_path.exists());

        let detail = store.get_revision(rev).await.unwrap().expect("revision");
        assert_eq!(detail.summary.actor, "test");
        assert_eq!(detail.summary.reason.as_deref(), Some("first"));
        assert_eq!(detail.snapshot["server"]["name"], marker.as_str());
        let listed = store.list_revisions(5).await.unwrap();
        assert_eq!(listed[0].rev, rev);

        // Applying the identical config creates no new revision.
        let again = store
            .apply(marked_config(&marker), "test", None, None)
            .await
            .unwrap();
        assert_eq!(again, rev);
        assert_eq!(store.status().await.revision, rev);
        let _ = std::fs::remove_file(&store.inner.lkg_path);
    }

    #[tokio::test]
    async fn if_match_conflict() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let _guard = DB_LOCK.lock().await;
        let store = test_store(db);
        let rev = store
            .apply(
                marked_config(&format!("a-{}", uuid::Uuid::new_v4())),
                "test",
                None,
                None,
            )
            .await
            .unwrap();
        let ok = store
            .apply(
                marked_config(&format!("b-{}", uuid::Uuid::new_v4())),
                "test",
                None,
                Some(&rev_etag(rev)),
            )
            .await
            .unwrap();
        assert!(ok > rev);
        let stale = store
            .apply(
                marked_config(&format!("c-{}", uuid::Uuid::new_v4())),
                "test",
                None,
                Some(&rev_etag(rev)),
            )
            .await;
        assert!(matches!(stale, Err(ConfigStoreError::Conflict { .. })));
    }

    #[tokio::test]
    async fn rollback_creates_new_revision_with_old_content() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let _guard = DB_LOCK.lock().await;
        let store = test_store(db);
        let first = format!("first-{}", uuid::Uuid::new_v4());
        let second = format!("second-{}", uuid::Uuid::new_v4());
        let r1 = store
            .apply(marked_config(&first), "test", None, None)
            .await
            .unwrap();
        let r2 = store
            .apply(marked_config(&second), "test", None, None)
            .await
            .unwrap();
        assert!(r2 > r1);

        let r3 = store.rollback(r1, "tester").await.unwrap();
        assert!(r3 > r2);
        let detail = store.get_revision(r3).await.unwrap().unwrap();
        assert_eq!(
            detail.summary.reason.as_deref(),
            Some(format!("rollback to {r1}").as_str())
        );
        let loaded = store.load().await.unwrap();
        assert_eq!(loaded.revision, r3);
        assert_eq!(loaded.config.server.name.as_deref(), Some(first.as_str()));

        let missing = store.rollback(i64::MAX as u64, "tester").await;
        assert!(matches!(missing, Err(ConfigStoreError::Invalid(_))));
        let _ = std::fs::remove_file(&store.inner.lkg_path);
    }
}
