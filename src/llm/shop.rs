//! Retail keys share a PostgreSQL wallet across every key owned by a customer.
use super::types::openai_error_response;
use crate::storage::Storage;
use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex, Once},
    time::Duration,
};

static LIVE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static REAPER: Once = Once::new();

#[derive(Clone)]
pub(super) struct Shop {
    pool: PgPool,
    owner: String,
}

pub(super) fn token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let raw = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .unwrap_or(raw);
    let raw = if raw.is_empty() {
        headers.get("x-api-key")?.to_str().ok()?
    } else {
        raw
    };
    raw.trim().starts_with("sk-og-shop-").then_some(raw.trim())
}

fn digest(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.as_bytes()))
}

fn unavailable() -> Response {
    openai_error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "billing_unavailable",
        "Wallet temporarily unavailable",
    )
}

impl Shop {
    pub fn configured(storage: Arc<Storage>) -> Option<Self> {
        let host = std::env::var("SHOP_PGHOST")
            .ok()
            .filter(|s| !s.is_empty())?;
        let options = PgConnectOptions::new()
            .host(&host)
            .username("shop")
            .database("shop")
            .password(&std::env::var("SHOP_DB_PASSWORD").unwrap_or_default());
        let shop = Self {
            pool: PgPoolOptions::new()
                .max_connections(12)
                .connect_lazy_with(options),
            owner: std::env::var("SHOP_GATEWAY_INSTANCE").unwrap_or_else(|_| "primary".into()),
        };
        REAPER.call_once(|| {
            let worker = shop.clone();
            tokio::spawn(async move {
                loop {
                    if let Err(e) = worker.reconcile(&storage).await {
                        tracing::warn!(%e, "Wallet reconciliation failed");
                    }
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            });
        });
        Some(shop)
    }

    async fn reconcile(&self, storage: &Storage) -> anyhow::Result<()> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM shop_requests WHERE owner=$1 AND status='held' AND created_at < now()-interval '1 minute'")
            .bind(&self.owner).fetch_all(&self.pool).await?;
        for id in ids {
            if !LIVE.lock().unwrap().contains(&id) {
                self.settle(&id, storage.shop_usage(&id)?).await?;
            }
        }
        Ok(())
    }

    async fn settle(&self, id: &str, usage: Option<(i64, i64, bool)>) -> anyhow::Result<()> {
        let (input, output, status) = match usage {
            Some((i, o, err)) if i > 0 || o > 0 => (
                Some(i),
                Some(o),
                if err { "interrupted" } else { "settled" },
            ),
            Some((_, _, true)) => (None, None, "failed"),
            _ => (None, None, "review"),
        };
        sqlx::query("SELECT shop_finish($1,$2,$3,$4)")
            .bind(id)
            .bind(input)
            .bind(output)
            .bind(status)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn models(&self, raw: &str) -> Result<Vec<String>, Response> {
        let mut tx = self.pool.begin().await.map_err(|_| unavailable())?;
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM shop_keys k JOIN shop_users u ON u.id=k.user_id WHERE digest=$1 AND k.active AND u.active)")
            .bind(digest(raw)).fetch_one(&mut *tx).await.map_err(|_| unavailable())?;
        if !valid {
            return Err(openai_error_response(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid shop key",
            ));
        }
        sqlx::query_scalar("SELECT model FROM shop_models WHERE active ORDER BY model")
            .fetch_all(&mut *tx)
            .await
            .map_err(|_| unavailable())
    }

    pub async fn reserve(&self, raw: &str, id: &str, body: &mut Value) -> Result<Hold, Response> {
        let invalid = || {
            openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Invalid output limit or completion count",
            )
        };
        if body.get("n").is_some_and(|v| v.as_u64() != Some(1))
            || (body.get("max_tokens").is_some() && body.get("max_completion_tokens").is_some())
        {
            return Err(invalid());
        }
        let field = if body.get("max_completion_tokens").is_some() {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        let cap = body
            .get(field)
            .map(|v| v.as_i64().ok_or_else(invalid))
            .transpose()?;
        let model = body
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let size = body.to_string().len() as i64;
        LIVE.lock().unwrap().insert(id.into());
        let hold = Hold {
            id: id.into(),
            shop: self.clone(),
        };
        let result: i32 = sqlx::query_scalar("SELECT shop_reserve($1,$2,$3,$4,$5,$6)")
            .bind(id)
            .bind(digest(raw))
            .bind(model)
            .bind(size)
            .bind(cap)
            .bind(&self.owner)
            .fetch_one(&self.pool)
            .await
            .map_err(|_| unavailable())?;
        if result < 0 {
            let (status, message) = match result {
                -401 => (StatusCode::UNAUTHORIZED, "Invalid shop key"),
                -402 => (StatusCode::PAYMENT_REQUIRED, "Insufficient credit"),
                -403 => (StatusCode::FORBIDDEN, "Model unavailable for purchase"),
                _ => return Err(invalid()),
            };
            return Err(openai_error_response(status, "shop_request_error", message));
        }
        body[field] = json!(result);
        if body["stream"] == true {
            body["stream_options"] = json!({"include_usage":true});
        }
        Ok(hold)
    }
}

pub(super) struct Hold {
    pub id: String,
    shop: Shop,
}
impl Hold {
    pub async fn finish(&self, usage: super::types::UsageInfo, failed: bool) {
        let tokens = Some((
            usage.prompt_tokens as i64,
            usage.completion_tokens as i64,
            failed,
        ));
        if let Err(e) = self.shop.settle(&self.id, tokens).await {
            tracing::warn!(%e, "Wallet settlement pending");
        }
    }
}
impl Drop for Hold {
    fn drop(&mut self) {
        LIVE.lock().unwrap().remove(&self.id);
    }
}
