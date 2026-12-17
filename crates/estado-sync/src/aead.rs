//! AEAD secret store using `aws-lc-rs` AES-256-GCM with strict contextual AAD binding.
//!
//! Every connector secret is encrypted with a fresh 12-byte CSPRNG nonce prepended to
//! the ciphertext+tag, and authenticated with AAD `"{connector_id}:{project_id}:{provider}:{field}"`.
//! Moving a ciphertext across connectors, projects, providers, or fields fails decryption.

use crate::error::{SyncError, SyncResult};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use std::fmt;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;

/// 256-bit master key for AES-256-GCM encryption of connector credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey([u8; KEY_LEN]);

impl SecretKey {
    /// Generate a cryptographically secure random 256-bit key.
    pub fn generate() -> SyncResult<Self> {
        let rng = SystemRandom::new();
        let mut bytes = [0u8; KEY_LEN];
        rng.fill(&mut bytes)
            .map_err(|_| SyncError::Crypto("failed to generate random secret key".into()))?;
        Ok(Self(bytes))
    }

    /// Construct from raw 32-byte array.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// Construct from a byte slice, rejecting anything other than 32 bytes.
    pub fn from_slice(slice: &[u8]) -> SyncResult<Self> {
        if slice.len() != KEY_LEN {
            return Err(SyncError::Crypto(format!(
                "invalid secret key length: expected {KEY_LEN} bytes, got {}",
                slice.len()
            )));
        }
        let mut bytes = [0u8; KEY_LEN];
        bytes.copy_from_slice(slice);
        Ok(Self(bytes))
    }

    /// Decode a base64-encoded 32-byte key (accepts standard or URL-safe, with or without padding).
    pub fn from_base64(encoded: &str) -> SyncResult<Self> {
        let trimmed = encoded.trim();
        let decoded = STANDARD
            .decode(trimmed)
            .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
            .or_else(|_| URL_SAFE.decode(trimmed))
            .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
            .map_err(|e| SyncError::Crypto(format!("invalid base64 secret key: {e}")))?;
        Self::from_slice(&decoded)
    }

    /// Encode the key as standard base64.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        for b in &mut self.0 {
            // Best-effort volatile zeroing of key material on drop.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey([REDACTED])")
    }
}

fn build_aad(
    connector_id: &str,
    project_id: &str,
    provider: &str,
    field: &str,
) -> SyncResult<String> {
    if connector_id.is_empty() || project_id.is_empty() || provider.is_empty() || field.is_empty() {
        return Err(SyncError::Validation(
            "AEAD AAD components (connector_id, project_id, provider, field) must be non-empty"
                .into(),
        ));
    }
    Ok(format!("{connector_id}:{project_id}:{provider}:{field}"))
}

/// Encrypt `plaintext` with AES-256-GCM bound to AAD `"{connector_id}:{project_id}:{provider}:{field}"`.
/// Returns `nonce (12 bytes) || ciphertext || tag (16 bytes)`.
pub fn encrypt_secret(
    key: &SecretKey,
    connector_id: &str,
    project_id: &str,
    provider: &str,
    field: &str,
    plaintext: &str,
) -> SyncResult<Vec<u8>> {
    let aad_str = build_aad(connector_id, project_id, provider, field)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_bytes())
        .map_err(|_| SyncError::Crypto("failed to initialize AES-256-GCM key".into()))?;
    let less_safe = LessSafeKey::new(unbound);

    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| SyncError::Crypto("failed to generate CSPRNG nonce".into()))?;

    let mut in_out = plaintext.as_bytes().to_vec();
    less_safe
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_str.as_bytes()),
            &mut in_out,
        )
        .map_err(|_| SyncError::Crypto("AES-256-GCM encryption failed".into()))?;

    let mut sealed = Vec::with_capacity(NONCE_LEN + in_out.len());
    sealed.extend_from_slice(&nonce_bytes);
    sealed.extend_from_slice(&in_out);
    Ok(sealed)
}

/// Decrypt a sealed blob produced by [`encrypt_secret`].
/// Fails if any byte of the nonce, ciphertext, tag, or AAD components does not match.
pub fn decrypt_secret(
    key: &SecretKey,
    connector_id: &str,
    project_id: &str,
    provider: &str,
    field: &str,
    sealed: &[u8],
) -> SyncResult<String> {
    let aad_str = build_aad(connector_id, project_id, provider, field)?;
    let min_len = NONCE_LEN + AES_256_GCM.tag_len();
    if sealed.len() < min_len {
        return Err(SyncError::Crypto(format!(
            "sealed secret too short: expected at least {min_len} bytes, got {}",
            sealed.len()
        )));
    }

    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&sealed[..NONCE_LEN]);
    let mut ciphertext = sealed[NONCE_LEN..].to_vec();

    let unbound = UnboundKey::new(&AES_256_GCM, key.as_bytes())
        .map_err(|_| SyncError::Crypto("failed to initialize AES-256-GCM key".into()))?;
    let less_safe = LessSafeKey::new(unbound);

    let plain_bytes = less_safe
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_str.as_bytes()),
            &mut ciphertext,
        )
        .map_err(|_| {
            SyncError::Crypto(
                "AES-256-GCM decryption failed (tampered ciphertext or AAD mismatch)".into(),
            )
        })?;

    String::from_utf8(plain_bytes.to_vec())
        .map_err(|e| SyncError::Crypto(format!("decrypted secret is not valid UTF-8: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_base64_roundtrip_and_debug_redaction() {
        let key = SecretKey::generate().unwrap();
        let b64 = key.to_base64();
        let parsed = SecretKey::from_base64(&b64).unwrap();
        assert_eq!(key, parsed);
        assert_eq!(format!("{key:?}"), "SecretKey([REDACTED])");
        assert!(SecretKey::from_slice(&[1, 2, 3]).is_err());
    }

    #[test]
    fn encrypt_decrypt_and_aad_binding() {
        let key = SecretKey::generate().unwrap();
        let secret = "ghp_super_secret_token_value_123456";
        let sealed = encrypt_secret(&key, "con_1", "prj_1", "github", "token", secret).unwrap();
        let plain = decrypt_secret(&key, "con_1", "prj_1", "github", "token", &sealed).unwrap();
        assert_eq!(plain, secret);

        // Wrong connector, project, provider, field, or key must fail
        assert!(decrypt_secret(&key, "con_2", "prj_1", "github", "token", &sealed).is_err());
        assert!(decrypt_secret(&key, "con_1", "prj_2", "github", "token", &sealed).is_err());
        assert!(decrypt_secret(&key, "con_1", "prj_1", "linear", "token", &sealed).is_err());
        assert!(
            decrypt_secret(&key, "con_1", "prj_1", "github", "webhook_secret", &sealed).is_err()
        );
        let other_key = SecretKey::generate().unwrap();
        assert!(decrypt_secret(&other_key, "con_1", "prj_1", "github", "token", &sealed).is_err());

        // Bit-flip in ciphertext fails
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_secret(&key, "con_1", "prj_1", "github", "token", &tampered).is_err());
    }
}
