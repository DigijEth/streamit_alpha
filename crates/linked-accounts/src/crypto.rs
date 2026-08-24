//! AES-256-GCM encryption for `linked_accounts.access_token_enc` /
//! `refresh_token_enc`. Key comes from the `LINKED_ACCOUNTS_ENC_KEY` env var
//! (base64-encoded, must decode to exactly 32 bytes) — see
//! PHASE1_DESIGN.md's "OAuth tokens live in `linked_accounts`, encrypted at
//! rest" note. Absence or a wrong-length key is a returned [`LinkedAccountsError`],
//! never a panic.

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

use crate::error::{LinkedAccountsError, Result};

/// AES-256-GCM key length in bytes.
pub const KEY_LEN: usize = 32;
/// AES-GCM standard nonce length in bytes (96 bits).
pub const NONCE_LEN: usize = 12;

/// A validated AES-256-GCM key. Wrapping the raw bytes (rather than passing
/// `[u8; 32]` around) keeps the key out of accidental `Debug`/log output and
/// keeps validation (env var presence + length) in one place.
pub struct EncryptionKey(Key<Aes256Gcm>);

impl std::fmt::Debug for EncryptionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EncryptionKey(..)")
    }
}

impl EncryptionKey {
    /// Reads and validates `LINKED_ACCOUNTS_ENC_KEY`. Returns a clear error
    /// — never panics — if the var is absent, not valid base64, or doesn't
    /// decode to exactly [`KEY_LEN`] bytes.
    pub fn from_env() -> Result<Self> {
        let raw = std::env::var("LINKED_ACCOUNTS_ENC_KEY")
            .map_err(|_| LinkedAccountsError::MissingEncryptionKey)?;
        Self::from_base64(&raw)
    }

    /// Same validation as [`Self::from_env`], for callers that already have
    /// the encoded key (tests, or a config source other than the env var).
    pub fn from_base64(encoded: &str) -> Result<Self> {
        let bytes = BASE64
            .decode(encoded.trim())
            .map_err(|e| LinkedAccountsError::InvalidEncryptionKeyEncoding(e.to_string()))?;
        if bytes.len() != KEY_LEN {
            return Err(LinkedAccountsError::InvalidEncryptionKeyLength(bytes.len()));
        }
        Ok(Self(*Key::<Aes256Gcm>::from_slice(&bytes)))
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(&self.0)
    }
}

/// Encrypts `plaintext` (an access/refresh token), returning `nonce ||
/// ciphertext` ready to store directly in `access_token_enc`/
/// `refresh_token_enc`.
pub fn encrypt_token(key: &EncryptionKey, plaintext: &str) -> Result<Vec<u8>> {
    let cipher = key.cipher();
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|_| LinkedAccountsError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(nonce.as_slice());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Reverses [`encrypt_token`].
pub fn decrypt_token(key: &EncryptionKey, data: &[u8]) -> Result<String> {
    if data.len() < NONCE_LEN {
        return Err(LinkedAccountsError::TruncatedCiphertext);
    }
    let (nonce_bytes, ciphertext) = data.split_at(NONCE_LEN);
    let nonce = Nonce::from_slice(nonce_bytes);

    let plaintext = key
        .cipher()
        .decrypt(nonce, ciphertext)
        .map_err(|_| LinkedAccountsError::DecryptionFailed)?;
    String::from_utf8(plaintext).map_err(|_| LinkedAccountsError::InvalidTokenEncoding)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> EncryptionKey {
        // 32 raw bytes, base64-encoded.
        EncryptionKey::from_base64(&BASE64.encode([7u8; KEY_LEN])).unwrap()
    }

    #[test]
    fn round_trips() {
        let key = test_key();
        let enc = encrypt_token(&key, "super-secret-token").unwrap();
        assert_eq!(decrypt_token(&key, &enc).unwrap(), "super-secret-token");
    }

    #[test]
    fn rejects_wrong_length_key() {
        let short = BASE64.encode([1u8; 16]);
        match EncryptionKey::from_base64(&short) {
            Err(LinkedAccountsError::InvalidEncryptionKeyLength(16)) => {}
            other => panic!("expected InvalidEncryptionKeyLength(16), got {other:?}"),
        }
    }

    #[test]
    fn rejects_tampered_ciphertext() {
        let key = test_key();
        let mut enc = encrypt_token(&key, "super-secret-token").unwrap();
        let last = enc.len() - 1;
        enc[last] ^= 0xFF;
        assert!(matches!(
            decrypt_token(&key, &enc),
            Err(LinkedAccountsError::DecryptionFailed)
        ));
    }
}
