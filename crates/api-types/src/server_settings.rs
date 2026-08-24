//! `GET`/`PATCH /admin/settings/server` and `GET /setup/status` — the
//! server's own identity and first-run state.
//!
//! `server_name` is what clients see: it is the instance name broadcast over
//! mDNS for LAN discovery, so it is a human label ("Living Room Server"),
//! not a hostname, and changing it is expected to re-announce the service.
//!
//! Persisted in `app_settings` under `server.*` / `setup.*` (see
//! `storage::repos::server_identity::keys`).

use serde::{Deserialize, Serialize};

use crate::user::StorageBackend;

/// `GET`/`PATCH /admin/settings/server` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    /// Human-readable instance name, broadcast over mDNS. Defaults to
    /// [`DEFAULT_SERVER_NAME`] until an admin sets one.
    pub server_name: String,
    /// Whether the first-run wizard has been completed. Distinct from
    /// "an admin account exists": an operator can create the admin and then
    /// abandon the wizard part-way, and the client needs to know to resume
    /// it rather than drop them into an unconfigured library list.
    pub setup_completed: bool,
    /// The running server build's version (`CARGO_PKG_VERSION`). Read-only —
    /// present here so the settings page and the About screen don't each
    /// need a separate `GET /admin/health` round trip.
    pub version: String,
}

/// The name used until an admin picks one. Kept as a constant (rather than
/// hardcoded at each site) because the mDNS responder, the setup wizard, and
/// the settings page all have to agree on it.
pub const DEFAULT_SERVER_NAME: &str = "StreamIt";

/// `PATCH /admin/settings/server` — sparse, same "`None` means leave as-is"
/// convention as [`crate::UpdateStreamingSettingsRequest`]. `version` is not
/// patchable; it is a property of the running binary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateServerSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Normally flipped to `true` by the setup wizard's final step; exposed
    /// here as well so an admin can re-open the wizard by setting it back to
    /// `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_completed: Option<bool>,
}

/// `GET /setup/status` — unauthenticated first-run probe. This is the very
/// first call a fresh client makes against a newly-discovered server, so it
/// carries everything needed to decide what screen to show *and* to label
/// the server in a picker, without a second round trip.
///
/// The two flags are not redundant: `needs_setup` is "no admin account
/// exists at all" (nobody can log in yet), while `setup_completed` is "the
/// wizard ran to the end". A server can have `needs_setup: false` and
/// `setup_completed: false` — admin created, wizard abandoned — and the
/// client must resume the wizard in that state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStatusResponse {
    pub needs_setup: bool,
    pub setup_completed: bool,
    /// Informational only — the backend is fixed by config before the
    /// process starts listening and the wizard cannot change it. See
    /// `crates/server/src/routes/setup.rs`'s module doc.
    pub storage_backend: StorageBackend,
    pub server_name: String,
    pub version: String,
}
