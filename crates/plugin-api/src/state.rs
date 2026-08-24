//! The real shared axum router state — [`AppState`] — that a
//! [`crate::ServerPlugin`]'s [`crate::ServerPlugin::routes`] is generic
//! over.
//!
//! INTEGRATION NOTE (resolves the placeholder this crate originally
//! shipped with): the placeholder's own TODO said the real `AppState`
//! would land once `server` (or `config`) defined it, at which point every
//! `ServerPlugin::routes` signature should be repointed at it. It's defined
//! *here*, in `plugin-api`, rather than in `server` itself — `server`
//! cannot be the home for a type `plugin-api` needs to reference in the
//! `ServerPlugin` trait signature, since the dependency arrow only points
//! one way (`server` depends on `plugin-api`, never the reverse). This
//! crate is the lowest shared point in the graph both `server` and any
//! future plugin crate (`channelnow`) can depend on, so it's the correct
//! home: `server` constructs one `AppState` at startup and uses it as its
//! own axum router state directly (no wrapping/duplicate type), and a
//! plugin crate builds its `Router<AppState>` against the same real
//! fields.
//!
//! Deliberately *not* included here: `media-scanner`/`media-analysis`/
//! `transcode`/`streaming` handles. Those crates' entry points
//! (`scan_library`, `analyze_season_by_id`, `probe`, `HlsPackagingJob`, ...)
//! are called functionally by route handlers that already have `storage`/
//! `metadata_registry` in hand — there's no long-lived service object worth
//! threading through shared state for them, unlike the provider registries
//! and linked-account services below.
//!
//! **Hot-reloadable providers**: `metadata_registry`/`subtitle_registry`/
//! `youtube`/`twitch` all used to be plain fields, built once at startup
//! from env vars and never touched again. They're now grouped into one
//! [`crate::providers::ProviderState`] behind an `arc-swap` cell
//! (`providers`) so an admin can save a provider credential
//! (`PATCH /admin/providers/{providerKey}/settings`) and have it usable
//! immediately, without a process restart: [`AppState::reload_providers`]
//! rebuilds a fresh `ProviderState` from current settings and atomically
//! swaps it in via [`AppState::provider_state`]. `ArcSwap` (rather than a
//! `tokio::sync::RwLock<Arc<...>>`) was picked because every route handler
//! reads the current providers on essentially every request while a reload
//! is a rare admin action — `ArcSwap::load`/`load_full` are lock-free reads,
//! so the common case never contends with the rare one.
use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use config::{AppConfig, ServerMode};
use linked_accounts::EncryptionKey;
use storage::StreamitStorage;

use crate::providers::{build_provider_state, ProviderState};

#[derive(Clone)]
pub struct AppState {
    pub storage: StreamitStorage,

    /// The fully-resolved config (defaults -> file -> env) from server
    /// startup — kept around so [`AppState::reload_providers`] has the same
    /// env/config-fallback values available on every later call, not just
    /// the one at process start.
    pub config: AppConfig,

    /// The server mode *actually* bound at startup — i.e. `config.server.mode`
    /// after `main.rs`'s `resolve_effective_server_mode` safeguard has run
    /// (which downgrades a configured `External` to `Local` when no admin
    /// has a password yet). Route handlers that need to know whether the
    /// server is genuinely reachable beyond the LAN right now (e.g.
    /// `routes::me::patch_password`'s "don't let external mode end up with
    /// no admin password" check) must read *this* field, not
    /// `config.server.mode` — the latter is only what was configured, not
    /// necessarily what's actually running, since the safeguard never
    /// mutates `config` itself. Set once at startup and never changed for
    /// the lifetime of the process (the safeguard itself only runs once,
    /// before the listener binds — see `main.rs`'s doc comment on why a live
    /// re-bind is out of scope).
    pub effective_server_mode: ServerMode,

    /// The TCP port this process is *actually* listening on. Same
    /// "configured is not the same as running" reasoning as
    /// [`Self::effective_server_mode`] directly above, one field further:
    /// `config.server.port` is only what the file/env layer asked for, and
    /// a `network.port` row in `app_settings` (written by the setup
    /// wizard's remote-access step) takes precedence over it at bind time.
    /// Handlers that report "what port am I reachable on" — and the admin
    /// UI's restart-required comparison — must read this, not
    /// `config.server.port`. Set once at startup and never changed: a live
    /// re-bind would drop every in-progress stream and the very request
    /// that asked for it, so a port change is deliberately a restart.
    pub bound_port: u16,

    /// Metadata/subtitle provider registries + YouTube/Twitch services.
    /// Always go through [`AppState::provider_state`] to read these — never
    /// destructure this field directly — so a reload mid-request can't be
    /// observed as a torn mix of old and new providers.
    pub providers: Arc<ArcSwap<ProviderState>>,

    /// HMAC-SHA256 signing secret for `jsonwebtoken` access/refresh tokens.
    /// Raw bytes rather than a constructed `EncodingKey`/`DecodingKey` so
    /// this crate doesn't need a `jsonwebtoken` dependency just to carry it
    /// around — `server`'s auth module builds the key types from this on
    /// each use (cheap).
    pub jwt_secret: Arc<[u8]>,
    pub access_token_ttl_seconds: i64,
    pub refresh_token_ttl_seconds: i64,

    /// `<data_dir>/transcode-cache` — HLS playlist/segment output.
    pub transcode_cache_dir: PathBuf,
    /// `<data_dir>/trickplay-cache` — scrub-bar sprite sheets.
    pub trickplay_cache_dir: PathBuf,
    /// `<data_dir>/subtitles` — downloaded subtitle files.
    pub subtitle_download_dir: PathBuf,
    /// `<data_dir>/analysis-scratch` — scratch WAV files for
    /// intro/credits/recap fingerprinting.
    pub analysis_scratch_dir: PathBuf,

    /// `None` when `LINKED_ACCOUNTS_ENC_KEY` wasn't set at startup — the
    /// `/linked-accounts/*` routes report "not configured" rather than the
    /// whole server failing to start over an optional integration.
    pub linked_accounts_key: Option<Arc<EncryptionKey>>,
}

impl AppState {
    /// The current provider generation. Returns an owned `Arc` (via
    /// `ArcSwap::load_full`, not `load`) rather than a borrowing guard —
    /// callers routinely hold the result across `.await` points (an HTTP
    /// call to a metadata/subtitle provider, a YouTube/Twitch API call),
    /// and an owned `Arc` can safely outlive those without pinning a
    /// reload in place for as long as the guard is alive the way an
    /// `ArcSwap::Guard` would.
    pub fn provider_state(&self) -> Arc<ProviderState> {
        self.providers.load_full()
    }

    /// Rebuilds every metadata/subtitle provider and the YouTube/Twitch
    /// services from currently-effective settings (`app_settings` DB rows
    /// first, falling back to the same env/config values startup used) and
    /// atomically swaps them in. Called after
    /// `PATCH /admin/providers/{providerKey}/settings` writes a new
    /// credential, so it takes effect on the very next request — no
    /// restart needed. Never fails: exactly like every provider's own
    /// `from_env()`/`new()`, a still-missing or bad credential just means
    /// that provider stays unconfigured (errors when actually called), not
    /// that the reload itself errors.
    pub async fn reload_providers(&self) {
        let fresh = build_provider_state(
            &self.storage,
            &self.config,
            &self.subtitle_download_dir,
            self.linked_accounts_key.clone(),
        )
        .await;
        self.providers.store(Arc::new(fresh));
    }
}
