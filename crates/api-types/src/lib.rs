//! Wire DTOs shared between the StreamIt server and the (future) frontend.
//!
//! This crate must stay `wasm32-unknown-unknown` clean: it depends on
//! nothing heavier than `serde`, `serde_json`, `uuid`, and `time`. No
//! `tokio`, `sqlx`, `sea-orm`, `reqwest`, or `async-trait` — those are
//! server-internal concerns. Verify with:
//!
//! ```text
//! cargo check --target wasm32-unknown-unknown -p api-types
//! ```
//!
//! Timestamp convention: every timestamp in this crate is a
//! `time::OffsetDateTime` serialized as RFC 3339 text.
//!
//! `linked_accounts` intentionally has no token fields anywhere in this
//! crate — access/refresh tokens are server-internal and are never placed
//! on a wire DTO.

pub mod rating;
pub mod artwork;
pub mod auth_settings;
pub mod common;
pub mod device;
pub mod enums;
pub mod library;
pub mod linked_account;
pub mod media_file;
pub mod media_item;
pub mod metadata;
pub mod network_settings;
pub mod plugin;
pub mod preferences;
pub mod provider_settings;
pub mod requests;
pub mod rom;
pub mod scan_job;
pub mod server_settings;
pub mod skip_segment;
pub mod streaming_settings;
pub mod subtitle;
pub mod trickplay;
pub mod user;
pub mod watch_state;
pub mod watchlist;

pub use artwork::*;
pub use auth_settings::*;
pub use common::*;
pub use device::*;
pub use enums::*;
pub use library::*;
pub use linked_account::*;
pub use media_file::*;
pub use media_item::*;
pub use metadata::*;
pub use network_settings::*;
pub use plugin::*;
pub use preferences::*;
pub use provider_settings::*;
pub use requests::*;
pub use rom::*;
pub use scan_job::*;
pub use server_settings::*;
pub use skip_segment::*;
pub use streaming_settings::*;
pub use subtitle::*;
pub use trickplay::*;
pub use user::*;
pub use watch_state::*;
pub use watchlist::*;
pub use rating::{Rating, RatingSource};
