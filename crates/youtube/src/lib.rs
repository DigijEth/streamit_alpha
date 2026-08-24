//! `youtube` — [`linked_accounts::StreamingAccountService`] implementation
//! for YouTube, per PHASE1_DESIGN.md's "YouTube & Twitch integration":
//!
//! - Google OAuth2 (accounts.google.com) authorize URL + token
//!   exchange/refresh, built on [`linked_accounts::OAuthClient`] (itself
//!   `oauth2`-crate-backed).
//! - `search()` against the YouTube Data API v3 `search` endpoint, using the
//!   linked account's stored (and, if expired, refreshed) OAuth token —
//!   mapped into `api_types::linked_account::StreamingSearchResult`, the
//!   type `StreamingAccountService::search` returns.
//! - [`YouTubeService::resolve_channel_latest_upload`] — not part of
//!   `StreamingAccountService`; a helper
//!   [ChannelNow](../../docs/CHANNELNOW_DESIGN.md) will call later to turn a
//!   channel id into its most recent video, unused (and unwired) for now.
//!
//! Playback itself is client-side via the YouTube IFrame Player API — this
//! crate never touches video bytes, same as the design doc's ffmpeg-
//! subprocess reasoning: don't re-host what the platform already serves.

pub mod api;
pub mod config;
pub mod service;

pub use config::YouTubeConfig;
pub use service::{VideoId, YouTubeService};

/// This crate has no error type of its own — every `StreamingAccountService`
/// method must return `linked_accounts`'s `Result` (the trait is defined in
/// terms of it), so `youtube` reuses it rather than inventing a parallel one
/// callers would have to convert between at every call site.
pub use linked_accounts::{LinkedAccountsError, Result};
