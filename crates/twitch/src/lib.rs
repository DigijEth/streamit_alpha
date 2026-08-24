//! `twitch` — `StreamingAccountService` impl for Twitch: OAuth2 authorize/
//! exchange/refresh against `id.twitch.tv`, and Helix-backed search, per
//! PHASE1_DESIGN.md's "YouTube & Twitch integration". Built on
//! `linked-accounts`'s `OAuthClient` (OAuth2 mechanics) and token
//! repository (encrypted-at-rest storage).
//!
//! Also exposes `get_followed_channels`, `get_channel_stream_schedule`, and
//! `get_live_status` — Helix helpers for the [ChannelNow](../../../docs/CHANNELNOW_DESIGN.md)
//! plugin to build on later; not wired to anything in this crate.

pub mod config;
pub mod error;
pub mod models;
pub mod service;

pub use config::TwitchConfig;
pub use error::{Result, TwitchError};
pub use service::TwitchService;
