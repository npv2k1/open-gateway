//! Master sign-in with a PIN or password.
//!
//! The config stores only an Argon2id hash (`master_access_token.password_hash`).
//! A correct PIN/password returns a stateless session token signed with a key
//! derived from the server secret, the master tokens and the hash, so changing
//! any of them signs every session out. Session tokens are accepted wherever
//! the master token is.

use crate::config::MasterAccessTokenConfig;
use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

pub const MIN_PASSWORD_LEN: usize = 6;
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
const SESSION_PREFIX: &str = "ogs1.";
const FAILURE_WINDOW: Duration = Duration::from_secs(600);
/// Failed sign-ins allowed per window across all clients. A global limit keeps
/// a 6-digit PIN out of reach even when an attacker rotates IP addresses.
const MAX_FAILURES: usize = 10;

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        anyhow::bail!("PIN or password must be at least {MIN_PASSWORD_LEN} characters");
    }
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|e| anyhow::anyhow!("hash password: {e}"))
}

pub fn valid_hash(hash: &str) -> bool {
    PasswordHash::new(hash).is_ok()
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

pub fn eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn session_mac(auth: &MasterAccessTokenConfig, payload: &str) -> Option<Hmac<Sha256>> {
    let hash = auth.password_hash.as_deref()?;
    let mut key = Sha256::new();
    key.update(b"open-gateway-session\0");
    key.update(std::env::var(crate::oauth::crypto::SECRET_KEY_ENV).unwrap_or_default());
    for token in &auth.tokens {
        key.update(b"\0");
        key.update(token);
    }
    key.update(b"\0");
    key.update(hash);
    let mut mac = Hmac::<Sha256>::new_from_slice(&key.finalize()).ok()?;
    mac.update(payload.as_bytes());
    Some(mac)
}

/// Issue a session token, returning it with its expiry (unix seconds).
pub fn issue_session(auth: &MasterAccessTokenConfig) -> Option<(String, u64)> {
    let expires = now() + SESSION_TTL.as_secs();
    let payload = format!("{SESSION_PREFIX}{expires}");
    let sig = session_mac(auth, &payload)?.finalize().into_bytes();
    Some((
        format!("{payload}.{}", URL_SAFE_NO_PAD.encode(sig)),
        expires,
    ))
}

pub fn verify_session(auth: &MasterAccessTokenConfig, token: &str) -> bool {
    let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    let Some((payload, sig)) = token.rsplit_once('.') else {
        return false;
    };
    let Some(expires) = payload
        .strip_prefix(SESSION_PREFIX)
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return false;
    };
    if expires <= now() {
        return false;
    }
    let (Some(mac), Ok(sig)) = (session_mac(auth, payload), URL_SAFE_NO_PAD.decode(sig)) else {
        return false;
    };
    mac.verify_slice(&sig).is_ok()
}

static FAILURES: LazyLock<Mutex<VecDeque<Instant>>> = LazyLock::new(Default::default);

/// Sign-in attempts run one at a time so parallel guesses cannot slip past the
/// failure limit, and only one Argon2 computation (~19 MiB) is in flight.
pub static SIGN_IN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, PartialEq, Eq)]
pub enum CredentialCheck {
    Ok,
    Wrong,
    /// Too many failures recently: seconds to wait
    Locked(u64),
}

/// Check a master access token or the master PIN/password, counting failures
/// toward the same lockout as the web UI sign-in.
pub async fn check_master_credential(
    master: &MasterAccessTokenConfig,
    credential: &str,
) -> CredentialCheck {
    let credential = credential.trim();
    if !master.enabled || credential.is_empty() {
        return CredentialCheck::Wrong;
    }
    let _turn = SIGN_IN.lock().await;
    if let Some(wait) = locked_for() {
        return CredentialCheck::Locked(wait);
    }
    if master.validate_token(credential) {
        return CredentialCheck::Ok;
    }
    if let Some(hash) = master.password_hash.clone() {
        let password = credential.to_string();
        if tokio::task::spawn_blocking(move || verify_password(&hash, &password))
            .await
            .unwrap_or(false)
        {
            return CredentialCheck::Ok;
        }
    }
    record_failure();
    CredentialCheck::Wrong
}

/// Seconds until sign-in is allowed again, if too many attempts failed recently.
pub fn locked_for() -> Option<u64> {
    let mut failures = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    while failures
        .front()
        .is_some_and(|t| t.elapsed() >= FAILURE_WINDOW)
    {
        failures.pop_front();
    }
    (failures.len() >= MAX_FAILURES).then(|| (FAILURE_WINDOW - failures[0].elapsed()).as_secs() + 1)
}

pub fn record_failure() {
    FAILURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(hash: &str) -> MasterAccessTokenConfig {
        MasterAccessTokenConfig {
            enabled: true,
            tokens: vec!["master".into()],
            password_hash: Some(hash.into()),
            ..Default::default()
        }
    }

    #[test]
    fn password_and_session_round_trip() {
        assert!(hash_password("12345").is_err());
        let hash = hash_password("246810").unwrap();
        assert!(valid_hash(&hash));
        assert!(verify_password(&hash, "246810"));
        assert!(!verify_password(&hash, "246811"));

        let auth = auth(&hash);
        let (token, expires) = issue_session(&auth).unwrap();
        assert!(expires > now());
        assert!(auth.validate_token(&token));
        assert!(auth.validate_token(&format!("Bearer {token}")));
        assert!(!auth.validate_token(&token.replace("ogs1.", "ogs1.9")));

        // Changing the PIN signs existing sessions out.
        let rotated = self::auth(&hash_password("135790").unwrap());
        assert!(!rotated.validate_token(&token));
        // Without a password configured, session tokens are never accepted.
        let none = MasterAccessTokenConfig {
            password_hash: None,
            ..auth
        };
        assert!(!none.validate_token(&token));
    }

    #[test]
    fn expired_session_is_rejected() {
        let auth = auth(&hash_password("246810").unwrap());
        let payload = format!("{SESSION_PREFIX}{}", now() - 1);
        let sig = session_mac(&auth, &payload)
            .unwrap()
            .finalize()
            .into_bytes();
        let token = format!("{payload}.{}", URL_SAFE_NO_PAD.encode(sig));
        assert!(!verify_session(&auth, &token));
    }
}
