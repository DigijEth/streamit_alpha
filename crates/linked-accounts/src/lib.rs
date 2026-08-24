//! `linked-accounts` — OAuth account linking (YouTube/Twitch), token
//! storage/refresh, encryption at rest. See PHASE1_DESIGN.md's "YouTube &
//! Twitch integration" for the design this crate implements:
//!
//! - [`StreamingAccountService`] — the trait `youtube`/`twitch` implement.
//! - [`oauth::OAuthClient`] — the shared `oauth2`-crate-backed
//!   authorize/exchange/refresh building block.
//! - [`crypto`] — AES-256-GCM encryption for `access_token_enc`/
//!   `refresh_token_enc`, keyed from `LINKED_ACCOUNTS_ENC_KEY`.
//! - [`repository`] — read/write helpers over `storage::LinkedAccountRepository`
//!   that encrypt/decrypt tokens at the boundary.

pub mod crypto;
pub mod error;
pub mod oauth;
pub mod repository;
pub mod service;

pub use crypto::EncryptionKey;
pub use error::{LinkedAccountsError, Result};
pub use oauth::{OAuthClient, OAuthConfig};
pub use repository::{
    list_linked_accounts, load_tokens, store_linked_account, store_refreshed_tokens,
    unlink_account,
};
pub use service::{LinkedAccountTokens, StreamingAccountService};
