//! Google Service Account JSON parser and RS256 JWT assertion signer (RFC 7523).

use base64::{engine::general_purpose, Engine as _};
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde::Deserialize;
use serde_json::json;

pub const DEFAULT_GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_JWT_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

#[derive(Debug, Clone, Deserialize)]
pub struct ServiceAccountCredentials {
    #[serde(default, rename = "type")]
    pub cred_type: Option<String>,
    pub client_email: String,
    pub private_key: String,
    #[serde(default)]
    pub private_key_id: Option<String>,
    #[serde(default)]
    pub token_uri: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

pub fn parse_service_account_json(raw: &str) -> anyhow::Result<ServiceAccountCredentials> {
    let creds: ServiceAccountCredentials = serde_json::from_str(raw.trim())
        .map_err(|e| anyhow::anyhow!("Invalid service account JSON: {}", e))?;
    if let Some(ref ty) = creds.cred_type {
        if ty != "service_account" {
            anyhow::bail!(
                "Expected Google credentials JSON with type=\"service_account\", got \"{}\"",
                ty
            );
        }
    }
    if creds.client_email.trim().is_empty() {
        anyhow::bail!("Service account JSON is missing client_email");
    }
    if creds.private_key.trim().is_empty() {
        anyhow::bail!("Service account JSON is missing private_key");
    }
    Ok(creds)
}

fn decode_pkcs8_pem(pem: &str) -> anyhow::Result<Vec<u8>> {
    if pem.contains("BEGIN RSA PRIVATE KEY") {
        anyhow::bail!(
            "Service account private_key must be PKCS#8 ('BEGIN PRIVATE KEY'), not PKCS#1 ('BEGIN RSA PRIVATE KEY')"
        );
    }
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("-----BEGIN") && !line.starts_with("-----END")
        })
        .collect::<Vec<_>>()
        .join("");
    if body.is_empty() {
        anyhow::bail!("Service account private_key PEM body is empty");
    }
    general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|e| anyhow::anyhow!("Invalid base64 in service account private_key PEM: {}", e))
}

/// Build a signed RS256 JWT assertion for Google OAuth2 Service Account token exchange.
pub fn build_service_account_jwt_assertion(
    creds: &ServiceAccountCredentials,
    scopes: &[String],
    audience_override: Option<&str>,
    now_unix: i64,
) -> anyhow::Result<String> {
    let der = decode_pkcs8_pem(&creds.private_key)?;
    let key_pair = RsaKeyPair::from_pkcs8(&der).map_err(|_| {
        anyhow::anyhow!("Failed parsing RSA PKCS#8 private key from service account JSON")
    })?;

    let aud = audience_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            creds
                .token_uri
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(DEFAULT_GOOGLE_TOKEN_URI);

    let scope_str = if scopes.is_empty() {
        "https://www.googleapis.com/auth/cloud-platform".to_string()
    } else {
        scopes.join(" ")
    };

    let header = if let Some(ref kid) = creds.private_key_id {
        json!({ "alg": "RS256", "typ": "JWT", "kid": kid })
    } else {
        json!({ "alg": "RS256", "typ": "JWT" })
    };
    let claims = json!({
        "iss": creds.client_email,
        "sub": creds.client_email,
        "scope": scope_str,
        "aud": aud,
        "iat": now_unix,
        "exp": now_unix + 3600,
    });

    let header_b64 = general_purpose::URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let claims_b64 = general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    let signing_input = format!("{}.{}", header_b64, claims_b64);

    let rng = SystemRandom::new();
    let mut sig = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut sig)
        .map_err(|_| anyhow::anyhow!("Failed signing Google service account JWT"))?;
    let sig_b64 = general_purpose::URL_SAFE_NO_PAD.encode(&sig);

    Ok(format!("{}.{}", signing_input, sig_b64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_service_account_json_rejects_bad_type() {
        let bad = r#"{"type":"authorized_user","client_email":"a@b","private_key":"k"}"#;
        assert!(parse_service_account_json(bad).is_err());
    }
}
