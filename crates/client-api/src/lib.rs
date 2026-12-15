//! Thin HTTP client for `apps/frontend` wrapping every `api-types`
//! request/response type against the StreamIt server's `/api/v1` surface.
//!
//! Every endpoint method lives on [`ApiClient`], grouped into one module
//! per `PHASE1_DESIGN.md`'s "HTTP API surface" section (`items`, `me`,
//! `auth`, ...) — same grouping the server's own `routes/` uses. This
//! crate holds no DTOs of its own: request bodies and response payloads
//! are always an `api_types` type, so a backend field rename is a compile
//! error here, not a runtime surprise (same guarantee `api-types`'s own
//! doc comment promises the rest of the workspace).
//!
//! Deliberately out of scope, per `docs/FRONTEND_DESIGN.md`'s routing note
//! (ChannelNow/Watch Party aren't implemented on the backend yet):
//! `/channels`, `/friends`, `/party` have no methods here. Also out of
//! scope: `/livetv` (server-side "mounted but inert, 501 on every route"
//! placeholder — nothing to wrap yet) and `/events` (Server-Sent Events,
//! not a JSON request/response — a page component that needs it should
//! open an `EventSource` directly against `client.url("/events")`).
//!
//! Must stay `wasm32-unknown-unknown` clean — this is the crate
//! `apps/frontend`'s web build calls directly from the browser. Verify with:
//! ```text
//! cargo check --target wasm32-unknown-unknown -p client-api
//! ```
//!
//! Also builds natively for `apps/frontend`'s desktop target (no browser to
//! lean on there) — the HTTP transport itself is target-split (`gloo-net`
//! on `wasm32`, `reqwest` everywhere else; see `client.rs`'s doc comment),
//! but every domain module below is written once and compiles unchanged on
//! both. Verify the native side with a plain `cargo check -p client-api`.

mod admin;
mod admin_settings;
mod auth;
mod client;
mod devices;
mod error;
mod items;
mod libraries;
mod linked_accounts;
mod me;
mod network_settings;
#[cfg(not(target_arch = "wasm32"))]
mod pinned_tls;
mod playback;
mod plugins;
mod review_queue;
mod roms;
mod setup;
mod subtitles;
mod users;

pub use client::ApiClient;
pub use error::{ApiError, ApiResult};
/// Trust-on-first-use certificate pinning for the desktop client's HTTP
/// transport — see [`pinned_tls`]'s module docs. Native only; the browser
/// build has no socket to pin.
#[cfg(not(target_arch = "wasm32"))]
pub use pinned_tls::{forget as forget_pinned_transport, last_mismatch, newly_pinned, pinned_rustls_config, use_pin_store};
pub use items::ListItemsParams;
