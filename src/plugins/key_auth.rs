use super::{AccessPlugin, Rejection};
use axum::http::{HeaderMap, StatusCode};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(super) struct KeyAuth(HashSet<String>);

impl KeyAuth {
    pub(super) fn new(hashes: &[String]) -> Self {
        Self(
            hashes
                .iter()
                .map(|hash| hash.to_ascii_lowercase())
                .collect(),
        )
    }
}

impl AccessPlugin for KeyAuth {
    fn access(&self, headers: &mut HeaderMap) -> Result<(), Rejection> {
        let mut keys = headers.get_all("x-api-key").iter();
        if let Some(key) = keys.next() {
            if keys.next().is_none()
                && !key.is_empty()
                && self
                    .0
                    .contains(&format!("{:x}", Sha256::digest(key.as_bytes())))
            {
                headers.remove("x-api-key");
                return Ok(());
            }
        }
        Err((
            StatusCode::UNAUTHORIZED,
            "Invalid or missing API key".into(),
        ))
    }
}
