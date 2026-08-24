use thiserror::Error;

#[derive(Debug, Error)]
pub enum LinkedAccountsError {
    /// `LINKED_ACCOUNTS_ENC_KEY` was not set. Returned, never panicked, so
    /// callers (the server startup path, or a lazy first use) can surface a
    /// clear operator-facing error instead of crashing.
    #[error(
        "LINKED_ACCOUNTS_ENC_KEY is not set — set it to a base64-encoded 32-byte AES-256 key"
    )]
    MissingEncryptionKey,

    #[error(
        "LINKED_ACCOUNTS_ENC_KEY must decode (base64) to exactly 32 bytes for AES-256-GCM, got {0}"
    )]
    InvalidEncryptionKeyLength(usize),

    #[error("LINKED_ACCOUNTS_ENC_KEY is not valid base64: {0}")]
    InvalidEncryptionKeyEncoding(String),

    #[error("token encryption failed")]
    EncryptionFailed,

    #[error("token decryption failed (wrong key or corrupted data)")]
    DecryptionFailed,

    #[error("encrypted token payload is truncated (missing nonce)")]
    TruncatedCiphertext,

    #[error("decrypted token is not valid UTF-8")]
    InvalidTokenEncoding,

    #[error("OAuth2 configuration error: {0}")]
    OAuthConfig(String),

    #[error("OAuth2 request failed: {0}")]
    OAuthRequest(String),

    /// Non-OAuth provider API call failed (e.g. Twitch Helix `search/channels`,
    /// YouTube Data API `search`) — distinct from [`Self::OAuthRequest`],
    /// which is specifically the token exchange/refresh leg.
    #[error("provider API request failed: {0}")]
    ApiRequest(String),

    #[error("linked account not found for user {user_id} / service {service}")]
    NotLinked { user_id: uuid::Uuid, service: &'static str },

    #[error(transparent)]
    Storage(#[from] storage::StorageError),
}

pub type Result<T> = std::result::Result<T, LinkedAccountsError>;
