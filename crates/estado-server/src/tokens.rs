//! Cryptographic token minting, SHA-256 hashing, PKCE S256, and constant-time comparison.

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub const USER_TOKEN_PREFIX: &str = "est_u_";
pub const AGENT_TOKEN_PREFIX: &str = "est_a_";
pub const SPAWNER_TOKEN_PREFIX: &str = "est_e_";

#[derive(Clone, Debug)]
pub struct MintedToken {
    pub raw: String,
    pub prefix: String,
    pub hash: Vec<u8>,
}

/// Fill `buf` with CSPRNG bytes from `aws_lc_rs`.
pub fn random_bytes(len: usize) -> Vec<u8> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; len];
    rng.fill(&mut buf).expect("CSPRNG failure");
    buf
}

/// SHA-256 hash of raw bytes.
pub fn sha256(bytes: &[u8]) -> Vec<u8> {
    digest(&SHA256, bytes).as_ref().to_vec()
}

/// SHA-256 hash of a UTF-8 token string.
pub fn hash_token(raw: &str) -> Vec<u8> {
    sha256(raw.as_bytes())
}

/// Constant-time equality comparison for secrets/digests.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    verify_slices_are_equal(a, b).is_ok()
}

/// Mint a 256-bit opaque bearer token with the given prefix (`est_u_` or `est_a_`).
pub fn mint_token(prefix_tag: &str) -> MintedToken {
    let bytes = random_bytes(32);
    let body = URL_SAFE_NO_PAD.encode(bytes);
    let raw = format!("{prefix_tag}{body}");
    let prefix_len = raw.len().min(prefix_tag.len() + 8);
    let prefix = raw[..prefix_len].to_string();
    let hash = hash_token(&raw);
    MintedToken { raw, prefix, hash }
}

/// Mint a human or agent token specifically.
pub fn mint_user_token() -> MintedToken {
    mint_token(USER_TOKEN_PREFIX)
}

pub fn mint_agent_token() -> MintedToken {
    mint_token(AGENT_TOKEN_PREFIX)
}

pub fn mint_spawner_token() -> MintedToken {
    mint_token(SPAWNER_TOKEN_PREFIX)
}

/// Mint an unprefixed opaque URL-safe secret and its SHA-256 hash (pairing, invite, device code, state).
pub fn mint_opaque_secret(byte_len: usize) -> (String, Vec<u8>) {
    let raw = URL_SAFE_NO_PAD.encode(random_bytes(byte_len));
    let hash = hash_token(&raw);
    (raw, hash)
}

/// Mint an 8-character Crockford-style user code (`XXXX-XXXX`) for RFC 8628 device flow.
pub fn mint_user_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let bytes = random_bytes(8);
    let mut out = String::with_capacity(9);
    for (i, b) in bytes.into_iter().enumerate() {
        if i == 4 {
            out.push('-');
        }
        out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
    }
    out
}

/// Compute PKCE S256 code challenge (`BASE64URL(SHA256(verifier))`).
pub fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()))
}

/// Check whether a raw token has a recognized Estado v2 prefix.
pub fn has_valid_token_prefix(raw: &str) -> bool {
    raw.starts_with(USER_TOKEN_PREFIX)
        || raw.starts_with(AGENT_TOKEN_PREFIX)
        || raw.starts_with(SPAWNER_TOKEN_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_token_generates_unique_256bit_tokens_and_stable_hashes() {
        let t1 = mint_user_token();
        let t2 = mint_agent_token();
        let t3 = mint_spawner_token();
        assert!(t1.raw.starts_with(USER_TOKEN_PREFIX));
        assert!(t2.raw.starts_with(AGENT_TOKEN_PREFIX));
        assert!(t3.raw.starts_with(SPAWNER_TOKEN_PREFIX));
        assert!(has_valid_token_prefix(&t3.raw));
        assert_ne!(t1.raw, t2.raw);
        assert_ne!(t1.raw, t3.raw);
        assert_eq!(t1.hash, hash_token(&t1.raw));
        assert!(constant_time_eq(&t1.hash, &hash_token(&t1.raw)));
        assert!(!constant_time_eq(&t1.hash, &t2.hash));
    }

    #[test]
    fn user_code_format_and_pkce_challenge() {
        let code = mint_user_code();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
