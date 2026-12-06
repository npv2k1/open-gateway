//! AES-256-GCM encryption for OAuth secrets persisted in SQLite.

use base64::{engine::general_purpose, Engine as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

/// v2 binds the ciphertext to its row through AAD.
const CIPHER_VERSION: u8 = 2;
pub const SECRET_KEY_ENV: &str = "OPEN_GATEWAY_SECRET_KEY";

/// Decode and validate a 32-byte base64 key string (rejects missing/wrong-length keys).
pub fn parse_secret_key_b64(raw: &str) -> anyhow::Result<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!(
            "{} is empty. Generate a 32-byte base64 key with: openssl rand -base64 32",
            SECRET_KEY_ENV
        );
    }
    let decoded = general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| general_purpose::URL_SAFE.decode(trimmed))
        .or_else(|_| general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|e| {
            anyhow::anyhow!(
                "{} must be valid base64 encoding 32 bytes ({})",
                SECRET_KEY_ENV,
                e
            )
        })?;
    if decoded.len() != 32 {
        anyhow::bail!(
            "{} must decode to exactly 32 bytes (256-bit key), got {} bytes. Generate one with: openssl rand -base64 32",
            SECRET_KEY_ENV,
            decoded.len()
        );
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

/// Load the 32-byte key from `OPEN_GATEWAY_SECRET_KEY` in process environment.
/// Never auto-generates a key.
pub fn load_secret_key_from_env() -> anyhow::Result<[u8; 32]> {
    let raw = std::env::var(SECRET_KEY_ENV).map_err(|_| {
        anyhow::anyhow!(
            "{} is not set. OAuth credentials require an explicit 32-byte base64 key. Run: export {}=\"$(openssl rand -base64 32)\"",
            SECRET_KEY_ENV,
            SECRET_KEY_ENV
        )
    })?;
    parse_secret_key_b64(&raw)
}

/// AES-256-GCM symmetric cipher bound to a 32-byte key.
pub struct OAuthCipher {
    key: LessSafeKey,
    rng: SystemRandom,
}

impl OAuthCipher {
    pub fn from_key_bytes(key_bytes: [u8; 32]) -> anyhow::Result<Self> {
        let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
            .map_err(|_| anyhow::anyhow!("Invalid AES-256-GCM key material"))?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
        })
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let bytes = load_secret_key_from_env()?;
        Self::from_key_bytes(bytes)
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| anyhow::anyhow!("RNG failed generating AES-GCM nonce"))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut in_out = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(aad), &mut in_out)
            .map_err(|_| anyhow::anyhow!("AES-256-GCM encryption failed"))?;

        let mut out = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
        out.push(CIPHER_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&in_out);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8], aad: &[u8]) -> anyhow::Result<Vec<u8>> {
        if blob.len() < 1 + NONCE_LEN + AES_256_GCM.tag_len() {
            anyhow::bail!("Encrypted OAuth secret payload is truncated");
        }
        if blob[0] != CIPHER_VERSION {
            anyhow::bail!(
                "Unsupported encrypted OAuth secret version {}; delete and reconnect this connection",
                blob[0]
            );
        }
        let nonce_slice: [u8; NONCE_LEN] = blob[1..1 + NONCE_LEN]
            .try_into()
            .map_err(|_| anyhow::anyhow!("Invalid nonce length"))?;
        let nonce = Nonce::assume_unique_for_key(nonce_slice);
        let mut in_out = blob[1 + NONCE_LEN..].to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(aad), &mut in_out)
            .map_err(|_| anyhow::anyhow!("Failed decrypting OAuth secret (wrong OPEN_GATEWAY_SECRET_KEY, corrupted or relocated ciphertext)"))?;
        Ok(plain.to_vec())
    }
}

/// AAD of a connection secret: `pool_id:connection_id`.
pub fn connection_aad(pool_id: &str, connection_id: &str) -> Vec<u8> {
    format!("{pool_id}:{connection_id}").into_bytes()
}

/// Mask an access token for UI / API display (e.g. `ya29…abcd`). Never returns raw secrets.
pub fn mask_token_preview(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > 10 {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{}…{}", head, tail)
    } else if chars.len() > 4 {
        let head: String = chars[..2].iter().collect();
        let tail: String = chars[chars.len() - 2..].iter().collect();
        format!("{}…{}", head, tail)
    } else {
        "****".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_256_gcm_roundtrip_and_tamper_rejection() {
        let key = [0x42u8; 32];
        let cipher = OAuthCipher::from_key_bytes(key).unwrap();
        let plain = br#"{"access_token":"ya29.super-secret-value","refresh_token":"1//rt"}"#;
        let enc = cipher.encrypt(plain, b"pool:a").unwrap();
        assert_ne!(enc, plain);
        assert!(!String::from_utf8_lossy(&enc).contains("super-secret-value"));

        let dec = cipher.decrypt(&enc, b"pool:a").unwrap();
        assert_eq!(dec, plain);

        let mut tampered = enc.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(cipher.decrypt(&tampered, b"pool:a").is_err());
        // Ciphertext moved to another row must not decrypt
        assert!(cipher.decrypt(&enc, b"pool:b").is_err());

        let wrong_cipher = OAuthCipher::from_key_bytes([0x99u8; 32]).unwrap();
        assert!(wrong_cipher.decrypt(&enc, b"pool:a").is_err());
    }

    #[test]
    fn parse_secret_key_validates_exact_32_bytes() {
        let valid_b64 = general_purpose::STANDARD.encode([0x11u8; 32]);
        assert_eq!(parse_secret_key_b64(&valid_b64).unwrap(), [0x11u8; 32]);

        let short_b64 = general_purpose::STANDARD.encode([0x11u8; 16]);
        let err = parse_secret_key_b64(&short_b64).unwrap_err().to_string();
        assert!(err.contains("32 bytes"), "got: {err}");
        assert!(parse_secret_key_b64("").is_err());
        assert!(parse_secret_key_b64("not-valid-base64!!!").is_err());
    }

    #[test]
    fn mask_token_preview_hides_middle() {
        assert_eq!(
            mask_token_preview("ya29.a0AfH6SMC_long_secret_abcd"),
            "ya29…abcd"
        );
        assert_eq!(mask_token_preview("short"), "sh…rt");
        assert_eq!(mask_token_preview("abc"), "****");
    }
}
