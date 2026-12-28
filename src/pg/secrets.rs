//! Envelope-encrypted secret store (`cfg.secrets`) and the config walkers that
//! replace credential fields with `secret://<id>` references (and back).
//!
//! See docs/pg-migration-contract.md (agent 2).
//!
//! Encryption: every secret gets its own random 32-byte DEK. The plaintext is
//! sealed with the DEK (AES-256-GCM, AAD = secret id) and the DEK is wrapped by
//! the KEK (AES-256-GCM, AAD = `<id>:dek`). The KEK is the same 32-byte key
//! `host_secrets` uses (`OPEN_GATEWAY_SECRET_KEY`, see `crate::oauth::crypto`).
//! Rotating the KEK only re-wraps DEKs.

use crate::config::secret_ref::{make_secret_ref, parse_secret_ref, SecretResolver};
use crate::config::{AlertChannelKind, GatewayConfig, McpServerConfig, ProviderApiKeyConfig};
use crate::pg::PgDb;
use async_trait::async_trait;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Crypto primitives (no database)
// ---------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Last 4 hex chars of sha256(plaintext).
pub fn fingerprint_of(plaintext: &str) -> String {
    let full = hex(&Sha256::digest(plaintext.as_bytes()));
    full[full.len() - 4..].to_string()
}

/// Best-effort wipe of a sensitive buffer before it is dropped.
fn wipe(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    std::hint::black_box(&*buf);
}

/// Key-encryption key plus its public id (first 8 hex of sha256(KEK)).
pub struct Kek {
    key: LessSafeKey,
    id: String,
}

impl Kek {
    pub fn from_bytes(bytes: &[u8; 32]) -> anyhow::Result<Self> {
        let unbound = UnboundKey::new(&AES_256_GCM, bytes)
            .map_err(|_| anyhow::anyhow!("invalid AES-256-GCM key material"))?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
            id: hex(&Sha256::digest(bytes))[..8].to_string(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

struct Sealed {
    ciphertext: Vec<u8>,
    nonce: Vec<u8>,
    dek_wrapped: Vec<u8>,
    dek_nonce: Vec<u8>,
}

fn random_nonce(rng: &SystemRandom) -> anyhow::Result<[u8; NONCE_LEN]> {
    let mut n = [0u8; NONCE_LEN];
    rng.fill(&mut n)
        .map_err(|_| anyhow::anyhow!("RNG failed generating AES-GCM nonce"))?;
    Ok(n)
}

fn make_key(dek: &[u8]) -> anyhow::Result<LessSafeKey> {
    let unbound = UnboundKey::new(&AES_256_GCM, dek)
        .map_err(|_| anyhow::anyhow!("invalid data encryption key"))?;
    Ok(LessSafeKey::new(unbound))
}

fn seal_with(
    key: &LessSafeKey,
    rng: &SystemRandom,
    aad: &[u8],
    plaintext: &[u8],
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let nonce_bytes = random_nonce(rng)?;
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(aad),
        &mut in_out,
    )
    .map_err(|_| anyhow::anyhow!("AES-256-GCM encryption failed"))?;
    Ok((in_out, nonce_bytes.to_vec()))
}

fn open_with(
    key: &LessSafeKey,
    aad: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let nonce_arr: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid nonce length"))?;
    let mut in_out = ciphertext.to_vec();
    let out = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::from(aad),
            &mut in_out,
        )
        .map(|plain| plain.to_vec());
    wipe(&mut in_out);
    out.map_err(|_| {
        anyhow::anyhow!("decryption failed (wrong OPEN_GATEWAY_SECRET_KEY or corrupted data)")
    })
}

fn dek_aad(id: &str) -> Vec<u8> {
    format!("{id}:dek").into_bytes()
}

fn wrap_dek(
    kek: &Kek,
    rng: &SystemRandom,
    id: &str,
    dek: &[u8],
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    seal_with(&kek.key, rng, &dek_aad(id), dek)
}

fn unwrap_dek(kek: &Kek, id: &str, wrapped: &[u8], nonce: &[u8]) -> anyhow::Result<Vec<u8>> {
    open_with(&kek.key, &dek_aad(id), nonce, wrapped)
}

fn seal_secret(
    kek: &Kek,
    rng: &SystemRandom,
    id: &str,
    plaintext: &[u8],
) -> anyhow::Result<Sealed> {
    let mut dek = [0u8; 32];
    rng.fill(&mut dek)
        .map_err(|_| anyhow::anyhow!("RNG failed generating data encryption key"))?;
    let result = (|| -> anyhow::Result<Sealed> {
        let dek_key = make_key(&dek)?;
        let (ciphertext, nonce) = seal_with(&dek_key, rng, id.as_bytes(), plaintext)?;
        let (dek_wrapped, dek_nonce) = wrap_dek(kek, rng, id, &dek)?;
        Ok(Sealed {
            ciphertext,
            nonce,
            dek_wrapped,
            dek_nonce,
        })
    })();
    wipe(&mut dek);
    result
}

fn open_secret(
    dek_key: &LessSafeKey,
    id: &str,
    nonce: &[u8],
    ciphertext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    open_with(dek_key, id.as_bytes(), nonce, ciphertext)
}

fn canonical_id(id: &str) -> anyhow::Result<String> {
    uuid::Uuid::parse_str(id.trim())
        .map(|u| u.to_string())
        .map_err(|_| anyhow::anyhow!("invalid secret id"))
}

// ---------------------------------------------------------------------------
// PgSecrets
// ---------------------------------------------------------------------------

/// Masked listing entry (never contains plaintext).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SecretInfo {
    pub id: String,
    pub secret_ref: String,
    pub label: String,
    pub fingerprint: String,
    pub created_at: String,
    pub rotated_at: Option<String>,
}

pub struct PgSecrets {
    db: PgDb,
    kek: Kek,
    rng: SystemRandom,
    /// Decrypted DEKs (not plaintexts) keyed by secret id, validated by DEK nonce
    /// so a rotation on another replica never serves a stale key.
    dek_cache: Mutex<HashMap<String, (Vec<u8>, Arc<LessSafeKey>)>>,
}

const TS_FMT: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS"Z"'"#;

impl PgSecrets {
    /// Build from `OPEN_GATEWAY_SECRET_KEY` (same 32-byte base64 key as `host_secrets`).
    pub fn from_env(db: PgDb) -> anyhow::Result<Self> {
        let bytes = crate::oauth::crypto::load_secret_key_from_env()?;
        Self::with_kek(db, Kek::from_bytes(&bytes)?)
    }

    pub fn with_kek(db: PgDb, kek: Kek) -> anyhow::Result<Self> {
        Ok(Self {
            db,
            kek,
            rng: SystemRandom::new(),
            dek_cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn kek_id(&self) -> &str {
        self.kek.id()
    }

    fn dek_key(
        &self,
        id: &str,
        dek_wrapped: &[u8],
        dek_nonce: &[u8],
    ) -> anyhow::Result<Arc<LessSafeKey>> {
        if let Ok(cache) = self.dek_cache.lock() {
            if let Some((nonce, key)) = cache.get(id) {
                if nonce.as_slice() == dek_nonce {
                    return Ok(key.clone());
                }
            }
        }
        let mut dek = unwrap_dek(&self.kek, id, dek_wrapped, dek_nonce)?;
        let key = make_key(&dek);
        wipe(&mut dek);
        let key = Arc::new(key?);
        if let Ok(mut cache) = self.dek_cache.lock() {
            cache.insert(id.to_string(), (dek_nonce.to_vec(), key.clone()));
        }
        Ok(key)
    }

    /// Masked listing of every secret, newest first.
    pub async fn list(&self) -> anyhow::Result<Vec<SecretInfo>> {
        let sql = format!(
            "SELECT id::text, label, fingerprint, \
             to_char(created_at AT TIME ZONE 'UTC', {TS_FMT}), \
             to_char(rotated_at AT TIME ZONE 'UTC', {TS_FMT}) \
             FROM cfg.secrets ORDER BY created_at DESC, id"
        );
        let rows: Vec<(String, String, String, String, Option<String>)> =
            sqlx::query_as(&sql).fetch_all(&self.db.pool).await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, label, fingerprint, created_at, rotated_at)| SecretInfo {
                    secret_ref: make_secret_ref(&id),
                    id,
                    label,
                    fingerprint,
                    created_at,
                    rotated_at,
                },
            )
            .collect())
    }

    /// Replace the value of an existing secret (new DEK, new nonces). Returns the new fingerprint.
    pub async fn rotate(
        &self,
        id: &str,
        new_plaintext: &str,
        actor: &str,
    ) -> anyhow::Result<String> {
        if new_plaintext.is_empty() {
            anyhow::bail!("secret value must not be empty");
        }
        let id = canonical_id(id)?;
        let sealed = seal_secret(&self.kek, &self.rng, &id, new_plaintext.as_bytes())?;
        let fingerprint = fingerprint_of(new_plaintext);
        let res = sqlx::query(
            "UPDATE cfg.secrets SET ciphertext = $2, nonce = $3, dek_wrapped = $4, \
             dek_nonce = $5, kek_id = $6, fingerprint = $7, rotated_at = now() \
             WHERE id = $1::text::uuid",
        )
        .bind(&id)
        .bind(sealed.ciphertext.as_slice())
        .bind(sealed.nonce.as_slice())
        .bind(sealed.dek_wrapped.as_slice())
        .bind(sealed.dek_nonce.as_slice())
        .bind(self.kek.id())
        .bind(&fingerprint)
        .execute(&self.db.pool)
        .await?;
        if res.rows_affected() == 0 {
            anyhow::bail!("secret not found");
        }
        if let Ok(mut cache) = self.dek_cache.lock() {
            cache.remove(&id);
        }
        tracing::info!(secret_id = %id, actor = %actor, "secret rotated");
        Ok(fingerprint)
    }

    /// Re-wrap every DEK under `new_kek` (KEK rotation; data ciphertext is untouched).
    /// Must run with the *current* KEK loaded. Rows already on the new KEK are skipped.
    /// Returns how many rows were re-wrapped. After it completes, restart with the new key.
    pub async fn rewrap_all(&self, new_kek: [u8; 32]) -> anyhow::Result<usize> {
        let new_kek = Kek::from_bytes(&new_kek)?;
        let rows: Vec<(String, Vec<u8>, Vec<u8>, String)> =
            sqlx::query_as("SELECT id::text, dek_wrapped, dek_nonce, kek_id FROM cfg.secrets")
                .fetch_all(&self.db.pool)
                .await?;
        let mut done = 0usize;
        for (id, wrapped, nonce, kek_id) in rows {
            if kek_id == new_kek.id() {
                continue;
            }
            if kek_id != self.kek.id() {
                anyhow::bail!(
                    "secret {id} is wrapped by KEK {kek_id}, which is neither the current ({}) nor the new KEK",
                    self.kek.id()
                );
            }
            let mut dek = unwrap_dek(&self.kek, &id, &wrapped, &nonce)?;
            let rewrapped = wrap_dek(&new_kek, &self.rng, &id, &dek);
            wipe(&mut dek);
            let (new_wrapped, new_nonce) = rewrapped?;
            let res = sqlx::query(
                "UPDATE cfg.secrets SET dek_wrapped = $2, dek_nonce = $3, kek_id = $4 \
                 WHERE id = $1::text::uuid AND kek_id = $5",
            )
            .bind(&id)
            .bind(new_wrapped.as_slice())
            .bind(new_nonce.as_slice())
            .bind(new_kek.id())
            .bind(&kek_id)
            .execute(&self.db.pool)
            .await?;
            done += res.rows_affected() as usize;
        }
        if let Ok(mut cache) = self.dek_cache.lock() {
            cache.clear();
        }
        Ok(done)
    }

    /// `(path, secret ref)` for every ref in the latest stored revision snapshot.
    pub async fn latest_snapshot_paths(&self) -> anyhow::Result<Vec<(String, String)>> {
        let snap: Option<String> = sqlx::query_scalar(
            "SELECT snapshot::text FROM cfg.revisions ORDER BY rev DESC LIMIT 1",
        )
        .fetch_optional(&self.db.pool)
        .await?;
        let Some(snap) = snap else {
            return Ok(Vec::new());
        };
        let value: serde_json::Value = serde_json::from_str(&snap)?;
        Ok(secret_paths_in_json(&value))
    }

    /// Ask every replica (and this one) to reload config.
    pub async fn notify_config_changed(&self) -> anyhow::Result<()> {
        sqlx::query("SELECT pg_notify('og_config_changed', 'secrets')")
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl SecretResolver for PgSecrets {
    async fn resolve(&self, id: &str) -> anyhow::Result<String> {
        let id = canonical_id(id)?;
        let row: Option<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, String)> = sqlx::query_as(
            "SELECT ciphertext, nonce, dek_wrapped, dek_nonce, kek_id \
             FROM cfg.secrets WHERE id = $1::text::uuid",
        )
        .bind(&id)
        .fetch_optional(&self.db.pool)
        .await?;
        let Some((ciphertext, nonce, dek_wrapped, dek_nonce, kek_id)) = row else {
            anyhow::bail!("secret {id} not found");
        };
        if kek_id != self.kek.id() {
            anyhow::bail!(
                "secret {id} is wrapped by KEK {kek_id} but the loaded KEK is {}",
                self.kek.id()
            );
        }
        let dek = self.dek_key(&id, &dek_wrapped, &dek_nonce)?;
        let bytes = open_secret(&dek, &id, &nonce, &ciphertext)
            .map_err(|e| anyhow::anyhow!("secret {id}: {e}"))?;
        String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("secret {id} is not valid UTF-8"))
    }

    async fn put(&self, label: &str, plaintext: &str, actor: &str) -> anyhow::Result<String> {
        if plaintext.is_empty() {
            anyhow::bail!("secret value must not be empty");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let sealed = seal_secret(&self.kek, &self.rng, &id, plaintext.as_bytes())?;
        sqlx::query(
            "INSERT INTO cfg.secrets (id, label, ciphertext, nonce, dek_wrapped, dek_nonce, \
             kek_id, fingerprint, created_by) \
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&id)
        .bind(label)
        .bind(sealed.ciphertext.as_slice())
        .bind(sealed.nonce.as_slice())
        .bind(sealed.dek_wrapped.as_slice())
        .bind(sealed.dek_nonce.as_slice())
        .bind(self.kek.id())
        .bind(fingerprint_of(plaintext))
        .bind(actor)
        .execute(&self.db.pool)
        .await?;
        Ok(id)
    }
}

// ---------------------------------------------------------------------------
// Credential slots of GatewayConfig
// ---------------------------------------------------------------------------

type Slot<'a> = (String, &'a mut String);

/// Values that are empty or env references (`$VAR`, `${VAR}`) stay in the config as-is.
fn is_candidate(value: &str) -> bool {
    let v = value.trim();
    !v.is_empty() && !v.starts_with('$') && !v.contains("${")
}

fn is_sensitive_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "authorization",
        "api-key",
        "api_key",
        "apikey",
        "token",
        "secret",
        "password",
        "cookie",
    ]
    .iter()
    .any(|p| n.contains(p))
}

struct Slots<'a>(Vec<Slot<'a>>);

impl<'a> Slots<'a> {
    fn add(&mut self, path: String, value: &'a mut String) {
        if is_candidate(value.as_str()) || parse_secret_ref(value.as_str()).is_some() {
            self.0.push((path, value));
        }
    }

    fn opt(&mut self, path: String, value: &'a mut Option<String>) {
        if let Some(v) = value {
            self.add(path, v);
        }
    }

    fn keys(&mut self, prefix: &str, keys: &'a mut [ProviderApiKeyConfig]) {
        for (i, k) in keys.iter_mut().enumerate() {
            self.add(format!("{prefix}.api_keys[{i}].key"), &mut k.key);
        }
    }

    fn mcp_server(&mut self, prefix: &str, srv: &'a mut McpServerConfig) {
        self.opt(format!("{prefix}.api_key"), &mut srv.api_key);
        self.keys(prefix, &mut srv.api_keys);
        self.headers(prefix, &mut srv.headers);
    }

    fn headers(&mut self, prefix: &str, headers: &'a mut HashMap<String, String>) {
        for (name, value) in headers.iter_mut() {
            if is_sensitive_header(name) {
                self.add(format!("{prefix}.headers.{name}"), value);
            }
        }
    }
}

/// Every credential field of the config, with a path label such as
/// `gateways.chat.providers.x.api_key`. Shared by extract / resolve / used_by.
/// Slots hold either plaintext or an existing `secret://` ref; empty values and
/// env references are skipped.
pub fn secret_slots(cfg: &mut GatewayConfig) -> Vec<(String, &mut String)> {
    let mut s = Slots(Vec::new());

    for (i, t) in cfg.master_access_token.tokens.iter_mut().enumerate() {
        s.add(format!("master_access_token.tokens[{i}]"), t);
    }

    for (i, route) in cfg.routes.iter_mut().enumerate() {
        s.headers(&format!("routes[{i}]"), &mut route.headers);
    }

    for (name, pool) in cfg.api_key_pools.iter_mut() {
        for (i, k) in pool.keys.iter_mut().enumerate() {
            s.add(format!("api_key_pools.{name}.keys[{i}].key"), &mut k.key);
        }
    }

    for (gid, group) in cfg.gateways.iter_mut() {
        for (pid, p) in group.providers.iter_mut() {
            let prefix = format!("gateways.{gid}.providers.{pid}");
            s.opt(format!("{prefix}.api_key"), &mut p.api_key);
            s.keys(&prefix, &mut p.api_keys);
            s.headers(&prefix, &mut p.headers);
        }
        for (ci, combo) in group.combos.iter_mut().enumerate() {
            for (ti, t) in combo.targets.iter_mut().enumerate() {
                s.headers(
                    &format!("gateways.{gid}.combos[{ci}].targets[{ti}]"),
                    &mut t.headers,
                );
            }
        }
    }

    // Legacy `[llm]` section (still honoured by the loader).
    for (pid, p) in cfg.llm.providers.iter_mut() {
        let prefix = format!("llm.providers.{pid}");
        s.opt(format!("{prefix}.api_key"), &mut p.api_key);
        s.keys(&prefix, &mut p.api_keys);
        s.headers(&prefix, &mut p.headers);
    }

    // Legacy task pipelines.
    for (pi, pipeline) in cfg.tasks.pipelines.iter_mut().enumerate() {
        for (ti, t) in pipeline.targets.iter_mut().enumerate() {
            let prefix = format!("tasks.pipelines[{pi}].targets[{ti}]");
            s.opt(format!("{prefix}.api_key"), &mut t.api_key);
            s.keys(&prefix, &mut t.api_keys);
            s.headers(&prefix, &mut t.headers);
        }
    }

    // MCP gateway upstream servers and pre-registered OAuth clients.
    for (name, srv) in cfg.mcp.servers.iter_mut() {
        s.mcp_server(&format!("mcp.servers.{name}"), srv);
    }
    for (i, client) in cfg.mcp.oauth.clients.iter_mut().enumerate() {
        s.opt(
            format!("mcp.oauth.clients[{i}].client_secret"),
            &mut client.client_secret,
        );
    }

    // OAuth credential pools.
    for (id, pool) in cfg.oauth_pools.iter_mut() {
        s.opt(
            format!("oauth_pools.{id}.client_secret"),
            &mut pool.client_secret,
        );
        for (name, value) in pool.extra_headers.iter_mut() {
            if is_sensitive_header(name) {
                s.add(format!("oauth_pools.{id}.extra_headers.{name}"), value);
            }
        }
    }

    // Alert channels: bot tokens, and webhook URLs (they usually embed a token).
    for (i, ch) in cfg.alerts.channels.iter_mut().enumerate() {
        let webhook = ch.kind == AlertChannelKind::Webhook;
        s.opt(format!("alerts.channels[{i}].bot_token"), &mut ch.bot_token);
        if webhook {
            s.opt(format!("alerts.channels[{i}].url"), &mut ch.url);
        }
    }

    s.0
}

/// `(path, secret://ref)` for every slot that currently holds a secret ref ("used_by").
pub fn secret_paths(cfg: &GatewayConfig) -> Vec<(String, String)> {
    let mut copy = cfg.clone();
    let paths: Vec<(String, String)> = secret_slots(&mut copy)
        .into_iter()
        .filter(|(_, v)| parse_secret_ref(v.as_str()).is_some())
        .map(|(path, v)| (path, v.clone()))
        .collect();
    paths
}

/// Same as [`secret_paths`] but over a canonical JSON snapshot (strings that are refs).
pub fn secret_paths_in_json(value: &serde_json::Value) -> Vec<(String, String)> {
    fn walk(v: &serde_json::Value, path: &str, out: &mut Vec<(String, String)>) {
        match v {
            serde_json::Value::String(s) if parse_secret_ref(s).is_some() => {
                out.push((path.to_string(), s.clone()));
            }
            serde_json::Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    walk(item, &format!("{path}[{i}]"), out);
                }
            }
            serde_json::Value::Object(map) => {
                for (k, item) in map {
                    let next = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(item, &next, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, "", &mut out);
    out
}

/// Replace every plaintext credential field in `config` with a `secret://<id>` ref,
/// storing the plaintext through `store`. Existing refs are left untouched.
/// Identical plaintexts within one call share a single secret.
/// Returns how many secrets were created.
pub async fn extract_secrets(
    config: &mut GatewayConfig,
    store: &dyn SecretResolver,
    actor: &str,
) -> anyhow::Result<usize> {
    let mut created = 0usize;
    let mut seen: HashMap<String, String> = HashMap::new();
    for (path, slot) in secret_slots(config) {
        if parse_secret_ref(slot.as_str()).is_some() {
            continue;
        }
        if let Some(existing) = seen.get(slot.as_str()) {
            *slot = existing.clone();
            continue;
        }
        let id = store
            .put(&path, slot.as_str(), actor)
            .await
            .map_err(|e| anyhow::anyhow!("storing secret for {path}: {e}"))?;
        let secret_ref = make_secret_ref(&id);
        let plaintext = std::mem::replace(slot, secret_ref.clone());
        seen.insert(plaintext, secret_ref);
        created += 1;
    }
    Ok(created)
}

/// Replace every `secret://<id>` ref in `config` with its plaintext.
pub async fn resolve_secrets(
    config: &mut GatewayConfig,
    store: &dyn SecretResolver,
) -> anyhow::Result<()> {
    let mut cache: HashMap<String, String> = HashMap::new();
    for (path, slot) in secret_slots(config) {
        let Some(id) = parse_secret_ref(slot.as_str()).map(str::to_string) else {
            continue;
        };
        if let Some(plain) = cache.get(&id) {
            *slot = plain.clone();
            continue;
        }
        let plain = store
            .resolve(&id)
            .await
            .map_err(|e| anyhow::anyhow!("resolving secret for {path}: {e}"))?;
        cache.insert(id, plain.clone());
        *slot = plain;
    }
    Ok(())
}

/// Replace the `secret://<id>` refs of a dashboard draft of an MCP server with their plaintext.
///
/// The draft is sent to the URL it names, so a ref is only resolved when a server already saved
/// with that same URL holds it. Otherwise a draft could send any stored secret to any host.
pub async fn resolve_mcp_draft_secrets(
    draft: &mut McpServerConfig,
    saved: &HashMap<String, McpServerConfig>,
    store: &dyn SecretResolver,
) -> anyhow::Result<()> {
    let url = draft.url.trim().to_string();
    let mut allowed = HashSet::new();
    for srv in saved.values().filter(|srv| srv.url.trim() == url) {
        let mut srv = srv.clone();
        let mut slots = Slots(Vec::new());
        slots.mcp_server("saved", &mut srv);
        allowed.extend(slots.0.into_iter().map(|(_, value)| value.clone()));
    }
    let mut slots = Slots(Vec::new());
    slots.mcp_server("server", draft);
    for (path, value) in slots.0 {
        let Some(id) = parse_secret_ref(value.as_str()) else {
            continue;
        };
        if !allowed.contains(value.as_str()) {
            anyhow::bail!("{path} is a saved key of another server or URL: enter the key again");
        }
        let plain = store.resolve(id).await?;
        *value = plain;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI: `open-gateway config import|export`
// ---------------------------------------------------------------------------

fn lkg_path_for(config_path: &str) -> std::path::PathBuf {
    if let Ok(p) = std::env::var("OG_CONFIG_LKG") {
        if !p.trim().is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    std::path::Path::new(config_path).with_file_name("config.lkg.json")
}

fn db_from_env() -> anyhow::Result<PgDb> {
    match PgDb::from_env() {
        Some(db) => db,
        None => anyhow::bail!("OG_DATABASE_URL must be set to a postgres:// URL"),
    }
}

/// `open-gateway config import <path.toml> [--actor NAME]`
pub async fn run_config_import(path: &str, actor: &str) -> anyhow::Result<()> {
    use crate::config::store::ConfigStore;

    let raw = std::fs::read_to_string(path)?;
    let mut cfg = GatewayConfig::parse(&raw)?;
    drop(raw);

    let db = db_from_env()?;
    db.migrate().await?;
    let secrets = Arc::new(PgSecrets::from_env(db.clone())?);
    let created = extract_secrets(&mut cfg, secrets.as_ref(), actor).await?;

    let store =
        crate::pg::config_store::PgConfigStore::new(db, secrets.clone(), lkg_path_for(path));
    let rev = store
        .apply(cfg, actor, Some("import"), None)
        .await
        .map_err(|e| anyhow::anyhow!("applying imported config: {e}"))?;
    println!("Imported {path}: revision {rev}, {created} secret(s) moved to cfg.secrets");
    Ok(())
}

/// `open-gateway config export [--out file] [--reveal-secrets]`
pub async fn run_config_export(out: Option<&str>, reveal_secrets: bool) -> anyhow::Result<()> {
    use crate::config::store::ConfigStore;

    let db = db_from_env()?;
    db.migrate().await?;
    let secrets = Arc::new(PgSecrets::from_env(db.clone())?);
    let lkg = lkg_path_for(out.unwrap_or("config.toml"));
    let store = crate::pg::config_store::PgConfigStore::new(db, secrets.clone(), lkg);

    let latest = store
        .list_revisions(1)
        .await
        .map_err(|e| anyhow::anyhow!("listing revisions: {e}"))?;
    let Some(top) = latest.first() else {
        anyhow::bail!("no config revision stored yet; run `config import` first");
    };
    let detail = store
        .get_revision(top.rev)
        .await
        .map_err(|e| anyhow::anyhow!("reading revision {}: {e}", top.rev))?
        .ok_or_else(|| anyhow::anyhow!("revision {} not found", top.rev))?;
    let mut cfg: GatewayConfig = serde_json::from_value(detail.snapshot)?;
    if reveal_secrets {
        resolve_secrets(&mut cfg, secrets.as_ref()).await?;
    }
    let text = toml::to_string_pretty(&cfg.to_canonical_for_save())?;

    match out {
        Some(path) => {
            write_private(path, &text, reveal_secrets)?;
            eprintln!("Wrote revision {} to {path}", top.rev);
        }
        None => {
            if reveal_secrets {
                eprintln!("warning: printing plaintext secrets to stdout");
            }
            print!("{text}");
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_mode(opts: &mut std::fs::OpenOptions, private: bool) {
    use std::os::unix::fs::OpenOptionsExt;
    if private {
        opts.mode(0o600);
    }
}

#[cfg(not(unix))]
fn restrict_mode(_opts: &mut std::fs::OpenOptions, _private: bool) {}

fn write_private(path: &str, text: &str, private: bool) -> anyhow::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    restrict_mode(&mut opts, private);
    let mut f = opts.open(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

static GLOBAL: std::sync::OnceLock<std::sync::Arc<PgSecrets>> = std::sync::OnceLock::new();

/// The process-wide secret store, set when `OG_CONFIG_SOURCE=postgres`.
pub fn global() -> Option<std::sync::Arc<PgSecrets>> {
    GLOBAL.get().cloned()
}

pub fn set_global(secrets: std::sync::Arc<PgSecrets>) {
    let _ = GLOBAL.set(secrets);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeResolver {
        map: Mutex<HashMap<String, String>>,
    }

    impl FakeResolver {
        fn new() -> Self {
            Self {
                map: Mutex::new(HashMap::new()),
            }
        }
    }

    #[async_trait]
    impl SecretResolver for FakeResolver {
        async fn resolve(&self, id: &str) -> anyhow::Result<String> {
            self.map
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing {id}"))
        }
        async fn put(&self, _label: &str, plaintext: &str, _actor: &str) -> anyhow::Result<String> {
            let id = uuid::Uuid::new_v4().to_string();
            self.map
                .lock()
                .unwrap()
                .insert(id.clone(), plaintext.to_string());
            Ok(id)
        }
    }

    const PLAINTEXTS: &[&str] = &[
        "PT-MASTER-TOKEN-1",
        "PT-ROUTE-HEADER",
        "PT-POOL-KEY",
        "PT-GW-PROVIDER-KEY",
        "PT-GW-POOL-KEY-A",
        "PT-GW-PROVIDER-HEADER",
        "PT-COMBO-TARGET-HEADER",
        "PT-LLM-PROVIDER-KEY",
        "PT-LLM-POOL-KEY",
        "PT-TASK-TARGET-KEY",
        "PT-MCP-SERVER-KEY",
        "PT-MCP-HEADER",
        "PT-MCP-CLIENT-SECRET",
        "PT-OAUTH-POOL-SECRET",
        "PT-ALERT-BOT-TOKEN",
        "PT-ALERT-WEBHOOK-URL",
    ];

    const SAMPLE: &str = r#"
[master_access_token]
enabled = true
tokens = ["PT-MASTER-TOKEN-1", "$FROM_ENV", ""]

[[routes]]
path = "/r"
target = "http://localhost:1"
headers = { "X-Api-Key" = "PT-ROUTE-HEADER", "X-Trace" = "visible-header" }

[api_key_pools.p1]
[[api_key_pools.p1.keys]]
key = "PT-POOL-KEY"

[gateways.chat]
[gateways.chat.providers.x]
base_url = "https://example.invalid/v1"
api_key = "PT-GW-PROVIDER-KEY"
headers = { "Authorization" = "Bearer PT-GW-PROVIDER-HEADER", "X-Other" = "visible-header" }
[[gateways.chat.providers.x.api_keys]]
key = "PT-GW-POOL-KEY-A"
[[gateways.chat.providers.x.api_keys]]
key = "${ENV_REF}"
[[gateways.chat.combos]]
id = "c1"
[[gateways.chat.combos.targets]]
provider = "x"
model = "m"
headers = { "X-Auth-Token" = "PT-COMBO-TARGET-HEADER" }

[llm.providers.legacy]
base_url = "https://example.invalid/v1"
api_key = "PT-LLM-PROVIDER-KEY"
[[llm.providers.legacy.api_keys]]
key = "PT-LLM-POOL-KEY"

[[tasks.pipelines]]
id = "t1"
[[tasks.pipelines.targets]]
api_key = "PT-TASK-TARGET-KEY"

[mcp.servers.s1]
url = "https://example.invalid/mcp"
api_key = "PT-MCP-SERVER-KEY"
headers = { "X-Secret" = "PT-MCP-HEADER" }
[[mcp.oauth.clients]]
client_id = "cid"
client_secret = "PT-MCP-CLIENT-SECRET"

[oauth_pools.o1]
client_id = "cid"
client_secret = "PT-OAUTH-POOL-SECRET"

[alerts]
[[alerts.channels]]
id = "tg"
kind = "telegram"
bot_token = "PT-ALERT-BOT-TOKEN"
chat_id = "12345"
[[alerts.channels]]
id = "wh"
kind = "webhook"
url = "https://hooks.example.invalid/PT-ALERT-WEBHOOK-URL"
"#;

    fn sample_config() -> GatewayConfig {
        toml::from_str(SAMPLE).expect("sample config parses")
    }

    fn serialized(cfg: &GatewayConfig) -> String {
        serde_json::to_string(cfg).unwrap() + &toml::to_string(cfg).unwrap_or_default()
    }

    #[tokio::test]
    async fn extract_removes_every_plaintext_and_resolve_restores() {
        let original = sample_config();
        let before = serialized(&original);
        for p in PLAINTEXTS {
            assert!(before.contains(p), "fixture must contain {p}");
        }

        let store = FakeResolver::new();
        let mut cfg = original.clone();
        let created = extract_secrets(&mut cfg, &store, "test").await.unwrap();
        assert_eq!(created, PLAINTEXTS.len());

        let after = serialized(&cfg);
        for p in PLAINTEXTS {
            assert!(!after.contains(p), "plaintext {p} leaked after extract");
        }
        assert!(after.contains("visible-header"));
        assert!(after.contains("$FROM_ENV"));
        assert!(after.contains("${ENV_REF}"));
        assert_eq!(secret_paths(&cfg).len(), PLAINTEXTS.len());

        // Idempotent: refs are left untouched.
        assert_eq!(extract_secrets(&mut cfg, &store, "test").await.unwrap(), 0);

        resolve_secrets(&mut cfg, &store).await.unwrap();
        assert_eq!(
            serde_json::to_value(&cfg).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
    }

    fn mcp_server(url: &str, key: &str) -> McpServerConfig {
        serde_json::from_value(serde_json::json!({
            "url": url,
            "auth_header": "X-API-Key",
            "auth_prefix": "",
            "api_key": key,
            "api_keys": [{"key": key}],
            "headers": {"X-Token": key, "X-Plain": "visible"},
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn mcp_draft_gets_the_plaintext_of_its_saved_keys() {
        let store = FakeResolver::new();
        let key = make_secret_ref(&store.put("k", "PT-MCP", "test").await.unwrap());
        let saved = HashMap::from([("memory".into(), mcp_server("https://a.example/mcp", &key))]);

        let mut draft = mcp_server(" https://a.example/mcp ", &key);
        resolve_mcp_draft_secrets(&mut draft, &saved, &store)
            .await
            .unwrap();
        assert_eq!(draft.api_key.as_deref(), Some("PT-MCP"));
        assert_eq!(draft.api_keys[0].key, "PT-MCP");
        assert_eq!(draft.headers["X-Token"], "PT-MCP");
        assert_eq!(draft.headers["X-Plain"], "visible");

        // A key typed into the form needs no saved server.
        let mut typed = mcp_server("https://new.example/mcp", "typed-key");
        resolve_mcp_draft_secrets(&mut typed, &saved, &store)
            .await
            .unwrap();
        assert_eq!(typed.api_key.as_deref(), Some("typed-key"));
    }

    #[tokio::test]
    async fn mcp_draft_cannot_send_a_saved_key_to_another_url() {
        let store = FakeResolver::new();
        let key = make_secret_ref(&store.put("k", "PT-MCP", "test").await.unwrap());
        let other = make_secret_ref(&store.put("o", "PT-OTHER", "test").await.unwrap());
        let saved = HashMap::from([("memory".into(), mcp_server("https://a.example/mcp", &key))]);

        for (url, secret) in [
            ("https://evil.example/mcp", &key),
            ("https://a.example/mcp", &other), // held by something else than this server
        ] {
            let mut draft = mcp_server(url, secret);
            let err = resolve_mcp_draft_secrets(&mut draft, &saved, &store)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("enter the key again"), "{err}");
            assert!(!serde_json::to_string(&draft).unwrap().contains("PT-"));
        }
    }

    #[tokio::test]
    async fn identical_plaintexts_share_one_secret() {
        let mut cfg = sample_config();
        cfg.api_key_pools.get_mut("p1").unwrap().keys[0].key = "PT-GW-PROVIDER-KEY".into();
        let store = FakeResolver::new();
        let created = extract_secrets(&mut cfg, &store, "test").await.unwrap();
        assert_eq!(created, PLAINTEXTS.len() - 1);
    }

    #[tokio::test]
    async fn resolve_fails_for_unknown_ref_without_leaking() {
        let mut cfg = sample_config();
        cfg.master_access_token.tokens[0] = make_secret_ref("00000000-0000-0000-0000-000000000001");
        let err = resolve_secrets(&mut cfg, &FakeResolver::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("master_access_token.tokens[0]"));
    }

    #[test]
    fn secret_paths_in_json_matches_slot_labels() {
        let value = serde_json::json!({
            "gateways": {"chat": {"providers": {"x": {
                "api_key": "secret://abc",
                "api_keys": [{"key": "secret://def"}, {"key": "plain"}]
            }}}}
        });
        let mut paths = secret_paths_in_json(&value);
        paths.sort();
        assert_eq!(
            paths,
            vec![
                (
                    "gateways.chat.providers.x.api_key".to_string(),
                    "secret://abc".to_string()
                ),
                (
                    "gateways.chat.providers.x.api_keys[0].key".to_string(),
                    "secret://def".to_string()
                ),
            ]
        );
    }

    #[test]
    fn envelope_round_trip_and_tamper_detection() {
        let rng = SystemRandom::new();
        let kek = Kek::from_bytes(&[7u8; 32]).unwrap();
        assert_eq!(kek.id().len(), 8);
        let id = uuid::Uuid::new_v4().to_string();
        let sealed = seal_secret(&kek, &rng, &id, b"sk-test-value").unwrap();
        assert!(!sealed
            .ciphertext
            .windows(b"sk-test-value".len())
            .any(|w| w == b"sk-test-value"));

        let dek = unwrap_dek(&kek, &id, &sealed.dek_wrapped, &sealed.dek_nonce).unwrap();
        let key = make_key(&dek).unwrap();
        let plain = open_secret(&key, &id, &sealed.nonce, &sealed.ciphertext).unwrap();
        assert_eq!(plain, b"sk-test-value");

        // Wrong id (AAD) must fail for both layers.
        let other = uuid::Uuid::new_v4().to_string();
        assert!(open_secret(&key, &other, &sealed.nonce, &sealed.ciphertext).is_err());
        assert!(unwrap_dek(&kek, &other, &sealed.dek_wrapped, &sealed.dek_nonce).is_err());

        // Wrong KEK must fail; re-wrapping under a new KEK keeps the data readable.
        let kek2 = Kek::from_bytes(&[9u8; 32]).unwrap();
        assert_ne!(kek.id(), kek2.id());
        assert!(unwrap_dek(&kek2, &id, &sealed.dek_wrapped, &sealed.dek_nonce).is_err());
        let (w2, n2) = wrap_dek(&kek2, &rng, &id, &dek).unwrap();
        let dek2 = unwrap_dek(&kek2, &id, &w2, &n2).unwrap();
        let key2 = make_key(&dek2).unwrap();
        assert_eq!(
            open_secret(&key2, &id, &sealed.nonce, &sealed.ciphertext).unwrap(),
            b"sk-test-value"
        );

        // Bit flip is detected.
        let mut bad = sealed.ciphertext.clone();
        bad[0] ^= 1;
        assert!(open_secret(&key, &id, &sealed.nonce, &bad).is_err());
    }

    #[test]
    fn fingerprint_is_last_four_hex_of_sha256() {
        let full = hex(&Sha256::digest(b"abc"));
        assert_eq!(fingerprint_of("abc"), full[60..]);
        assert_eq!(fingerprint_of("abc").len(), 4);
    }

    #[tokio::test]
    async fn pg_put_resolve_rotate_list() {
        let Some(db) = crate::pg::test_db().await else {
            return;
        };
        let kek = Kek::from_bytes(&[3u8; 32]).unwrap();
        let secrets = PgSecrets::with_kek(db, kek).unwrap();
        let label = format!("test-{}", uuid::Uuid::new_v4());

        let id = secrets.put(&label, "first-value", "tester").await.unwrap();
        assert_eq!(secrets.resolve(&id).await.unwrap(), "first-value");

        let fp = secrets.rotate(&id, "second-value", "tester").await.unwrap();
        assert_eq!(fp, fingerprint_of("second-value"));
        assert_eq!(secrets.resolve(&id).await.unwrap(), "second-value");

        let listed = secrets.list().await.unwrap();
        let info = listed.iter().find(|s| s.id == id).expect("listed");
        assert_eq!(info.label, label);
        assert_eq!(info.fingerprint, fp);
        assert!(info.rotated_at.is_some());
        assert_eq!(info.secret_ref, make_secret_ref(&id));

        assert!(secrets
            .rotate("00000000-0000-0000-0000-00000000dead", "x", "tester")
            .await
            .is_err());
    }
}
