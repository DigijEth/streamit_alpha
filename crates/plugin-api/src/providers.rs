//! Rebuildable metadata/subtitle provider registries + YouTube/Twitch
//! services, and the DB-first/env-fallback credential resolution chain that
//! feeds them.
//!
//! **Credential precedence** (per provider credential field):
//! 1. `app_settings` row under key `"provider.<provider_key>.<field>"`
//!    (see [`settings_key`]) — written via `PATCH
//!    /admin/providers/{providerKey}/settings`.
//! 2. The env var / `AppConfig` value the same field would have used before
//!    this feature existed (`TMDB_API_KEY`, `AppConfig::youtube.client_id`,
//!    ...) — so an existing env-var-only deployment keeps working unchanged
//!    with nothing set in the DB.
//! 3. Unset. There is deliberately no compiled-in default credential for
//!    any provider yet (a future step, once real bundled keys exist) — an
//!    unconfigured provider is constructed anyway (matching every existing
//!    `from_env()`'s "never fails at construction" contract) and just
//!    errors the first time `search`/`fetch` is actually called.
//!
//! [`build_provider_state`] is the single place this resolution happens —
//! called once at server startup (`crates/server/src/main.rs`) and again,
//! unchanged, by [`crate::AppState::reload_providers`] whenever an admin
//! saves a credential. Both call sites produce a [`ProviderState`], so
//! startup and hot-reload can never drift apart into two different
//! construction paths.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use config::AppConfig;
use linked_accounts::EncryptionKey;
use metadata::{
    IgdbProvider, LibretroThumbnailsProvider, MetadataProvider, OmdbProvider, ProviderRegistry,
    TmdbProvider, TuimdbProvider, TvdbProvider, TvmazeProvider,
};
use storage::{MetadataSourceRepository, SettingsRepository, StreamitStorage};
use subtitles::{OpenSubtitlesProvider, SubtitleProviderRegistry};
use twitch::{TwitchConfig, TwitchService};
use youtube::{YouTubeConfig, YouTubeService};

/// Everything [`crate::AppState::reload_providers`] swaps in atomically as
/// one unit — an in-flight request that already loaded a `ProviderState`
/// (via [`crate::AppState::provider_state`]) keeps using that exact
/// generation for its whole lifetime; every request after a reload sees the
/// new one. Grouping them into one struct (rather than one `ArcSwap` per
/// field) means a request can never observe e.g. a rebuilt
/// `metadata_registry` alongside a stale `youtube` service from the
/// previous generation.
pub struct ProviderState {
    pub metadata_registry: Arc<ProviderRegistry>,
    pub subtitle_registry: Arc<SubtitleProviderRegistry>,
    pub youtube: Option<Arc<YouTubeService>>,
    pub twitch: Option<Arc<TwitchService>>,
}

/// Wraps a freshly-built [`ProviderState`] in the hot-swap cell
/// [`crate::AppState::providers`] holds. A free function (not an
/// `ArcSwap`-returning method on `AppState`) so `server`/`test_support`/
/// `integration-tests`, which all construct an `AppState` literal directly,
/// don't need an `arc-swap` dependency of their own just to build this one
/// field — the type only needs naming here, inside this crate.
pub fn providers_cell(state: ProviderState) -> Arc<ArcSwap<ProviderState>> {
    Arc::new(ArcSwap::from_pointee(state))
}

/// Where a resolved credential field's value actually came from — see this
/// module's doc comment for the full precedence chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Database,
    Config,
    Unset,
}

struct ResolvedCredential {
    value: Option<String>,
    source: CredentialSource,
}

/// One credential field's status for one provider — the non-secret half of
/// [`credential_status`]'s result, converted to `api_types::ProviderCredentialField`
/// by `server`'s admin route (this crate doesn't depend on `api-types`).
pub struct CredentialFieldStatus {
    pub field: &'static str,
    pub set: bool,
    pub source: CredentialSource,
}

pub struct ProviderCredentialStatus {
    pub provider_key: &'static str,
    pub fields: Vec<CredentialFieldStatus>,
}

/// The `app_settings` key a given provider credential field is stored
/// under, e.g. `settings_key("tmdb", "api_key") == "provider.tmdb.api_key"`.
/// This is the one place that naming convention is spelled out — every
/// reader/writer of a provider credential goes through this function rather
/// than formatting the string inline.
pub fn settings_key(provider_key: &str, field: &str) -> String {
    format!("provider.{provider_key}.{field}")
}

/// Every known provider and the credential field names it accepts, in the
/// order surfaced by `GET /admin/providers/settings`. The single source of
/// truth both [`credential_status`] and [`known_fields`] walk — a provider
/// with no configurable credential yet (`"tvdb"`, whose real HTTP
/// implementation hasn't landed) is still listed, with an empty field list,
/// so the frontend doesn't need a hardcoded provider list either.
fn known_provider_fields() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("tmdb", &["api_key"]),
        ("tvdb", &[]),
        ("omdb", &["api_key"]),
        ("tvmaze", &[]),
        ("tuimdb", &[]),
        ("igdb", &["client_id", "client_secret"]),
        ("libretro", &[]),
        ("opensubtitles", &["api_key"]),
        ("youtube", &["client_id", "client_secret", "api_key"]),
        ("twitch", &["client_id", "client_secret"]),
    ]
}

/// The credential field names accepted by `provider_key`, or `None` if it
/// isn't a known provider at all (distinct from a known provider with zero
/// fields, e.g. `"tvdb"`) — used by the `PATCH .../settings` handler to
/// reject an unknown `providerKey` path segment vs. an unknown field name
/// for a known one.
pub fn known_fields(provider_key: &str) -> Option<&'static [&'static str]> {
    known_provider_fields()
        .iter()
        .find(|(key, _)| *key == provider_key)
        .map(|(_, fields)| *fields)
}

/// The env var / `AppConfig` value `provider_key`'s `field` would have
/// resolved to before this feature existed — precedence step 2. `None` for
/// any `(provider_key, field)` pair this function doesn't recognize
/// (including every field of an unknown provider), which naturally falls
/// through to [`CredentialSource::Unset`] in [`resolve_credential`].
fn env_fallback_for(provider_key: &str, field: &str, config: &AppConfig) -> Option<String> {
    match (provider_key, field) {
        ("tmdb", "api_key") => std::env::var("TMDB_API_KEY").ok(),
        ("omdb", "api_key") => std::env::var("OMDB_API_KEY").ok(),
        ("igdb", "client_id") => std::env::var("IGDB_CLIENT_ID").ok(),
        ("igdb", "client_secret") => std::env::var("IGDB_CLIENT_SECRET").ok(),
        ("opensubtitles", "api_key") => std::env::var("OPENSUBTITLES_API_KEY").ok(),
        ("youtube", "client_id") => config.youtube.client_id.clone(),
        ("youtube", "client_secret") => config.youtube.client_secret.clone(),
        ("youtube", "api_key") => config.youtube.api_key.clone(),
        ("twitch", "client_id") => config.twitch.client_id.clone(),
        ("twitch", "client_secret") => config.twitch.client_secret.clone(),
        _ => None,
    }
}

/// Runs the full three-step precedence chain for one credential field: a
/// DB error is treated the same as "no DB row" (logged, then falls through
/// to the env/config value) rather than failing provider construction
/// outright — matches every existing provider's "a missing/bad credential
/// is a normal, non-panicking state" contract.
async fn resolve_credential(
    storage: &StreamitStorage,
    provider_key: &str,
    field: &str,
    env_fallback: Option<String>,
) -> ResolvedCredential {
    let key = settings_key(provider_key, field);

    let db_value = match storage.get(&key).await {
        Ok(Some(model)) => match serde_json::from_str::<String>(&model.value) {
            Ok(value) => Some(value),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    key,
                    "app_settings row for provider credential isn't a JSON string; ignoring"
                );
                None
            }
        },
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(error = %err, key, "failed to read provider credential from app_settings; falling back");
            None
        }
    };

    match db_value.filter(|v| !v.trim().is_empty()) {
        Some(value) => ResolvedCredential {
            value: Some(value),
            source: CredentialSource::Database,
        },
        None => match env_fallback.filter(|v| !v.trim().is_empty()) {
            Some(value) => ResolvedCredential {
                value: Some(value),
                source: CredentialSource::Config,
            },
            None => ResolvedCredential {
                value: None,
                source: CredentialSource::Unset,
            },
        },
    }
}

/// `GET /admin/providers/settings`'s data: every known provider's fields,
/// each resolved (DB-first, env/config fallback) down to just "is something
/// set, and from where" — never the value itself.
pub async fn credential_status(storage: &StreamitStorage, config: &AppConfig) -> Vec<ProviderCredentialStatus> {
    let mut out = Vec::new();
    for (provider_key, fields) in known_provider_fields() {
        let mut field_statuses = Vec::with_capacity(fields.len());
        for field in *fields {
            let env_fallback = env_fallback_for(provider_key, field, config);
            let resolved = resolve_credential(storage, provider_key, field, env_fallback).await;
            field_statuses.push(CredentialFieldStatus {
                field,
                set: resolved.value.is_some(),
                source: resolved.source,
            });
        }
        out.push(ProviderCredentialStatus {
            provider_key,
            fields: field_statuses,
        });
    }
    out
}

/// Builds every compile-time-known metadata provider with its
/// DB-first/env-fallback-resolved API key, ensures each has a
/// `metadata_sources` row (idempotent — see
/// `MetadataSourceRepository::ensure_metadata_source`'s doc comment), then
/// includes in the returned registry only the ones `metadata_sources.enabled`
/// currently allows. Every candidate gets its row ensured *before* the
/// enabled-filter runs, and regardless of whether it passes that filter —
/// otherwise a provider disabled before it was ever seen would have no row
/// for an admin UI to list/re-enable it by.
async fn build_metadata_registry(storage: &StreamitStorage, config: &AppConfig) -> ProviderRegistry {
    let tmdb_key = resolve_credential(
        storage,
        "tmdb",
        "api_key",
        env_fallback_for("tmdb", "api_key", config),
    )
    .await;
    let omdb_key = resolve_credential(
        storage,
        "omdb",
        "api_key",
        env_fallback_for("omdb", "api_key", config),
    )
    .await;
    // IGDB authenticates through Twitch, so it has two credential halves
    // rather than one key; both go through the same resolution chain, and
    // the provider treats "only one of them set" as unconfigured.
    let igdb_client_id = resolve_credential(
        storage,
        "igdb",
        "client_id",
        env_fallback_for("igdb", "client_id", config),
    )
    .await;
    let igdb_client_secret = resolve_credential(
        storage,
        "igdb",
        "client_secret",
        env_fallback_for("igdb", "client_secret", config),
    )
    .await;

    // TVDB has no real HTTP implementation (and so no api_key field) yet —
    // see `metadata::providers::tvdb`'s module doc comment — so there's
    // nothing to resolve for it; it's still included here so it goes
    // through the same ensure-row/enabled-filter treatment as every other
    // provider once it does grow real credentials.
    //
    // TVmaze needs no credential at all (genuinely keyless public API — see
    // `metadata::providers::tvmaze`'s module doc comment), so unlike
    // TMDB/OMDb there's nothing to resolve for it either; it still goes
    // through the same ensure-row/enabled-filter treatment as every other
    // provider so an admin can disable it like any other source.
    //
    // TUIMDB is also genuinely keyless, but unlike TVmaze it publishes no
    // Terms of Service — see `metadata::providers::tuimdb`'s module doc
    // comment — so it must not go live for a deployment automatically.
    // `OPT_IN_PROVIDER_KEYS` below is what enforces that: every other
    // candidate's `metadata_sources` row is seeded `enabled = true` on
    // first insert (the same as `ensure_metadata_source`'s longstanding
    // default); a key listed here is instead seeded `enabled = false`, so
    // it's excluded by the same enabled-filter loop just like an
    // admin-disabled provider — until an admin explicitly flips it on
    // (`PATCH /admin/providers/tuimdb`, or the DB row directly), it is
    // never registered and `search()`/`fetch()` are never called.
    //
    // IGDB and libretro thumbnails are the two game-metadata sources; both
    // are enabled by default, for different reasons. IGDB needs a Twitch
    // client id and secret and returns no candidates at all until it has
    // them (see `metadata::providers::igdb`'s module doc comment), so
    // leaving it registered while unconfigured costs nothing and means an
    // admin who pastes credentials in gets results on the next scan with no
    // second switch to find. libretro thumbnails need no credential and
    // publish terms permitting exactly this use, so like TVmaze they are
    // ready to go out of the box — and, being keyless, they are what keeps
    // a fresh install's ROM shelves from being blank.
    let candidates: Vec<Arc<dyn MetadataProvider>> = vec![
        Arc::new(TmdbProvider::new(tmdb_key.value)),
        Arc::new(TvdbProvider::from_env()),
        Arc::new(OmdbProvider::new(omdb_key.value)),
        Arc::new(TvmazeProvider::new()),
        Arc::new(TuimdbProvider::new()),
        Arc::new(IgdbProvider::new(igdb_client_id.value, igdb_client_secret.value)),
        Arc::new(LibretroThumbnailsProvider::new()),
    ];
    const OPT_IN_PROVIDER_KEYS: &[&str] = &["tuimdb"];

    for provider in &candidates {
        let default_enabled = !OPT_IN_PROVIDER_KEYS.contains(&provider.key());
        let result = storage
            .ensure_metadata_source_with_default_enabled(provider.key(), provider.key(), default_enabled)
            .await;
        if let Err(err) = result {
            tracing::warn!(error = %err, provider = provider.key(), "failed to ensure metadata_sources row");
        }
    }

    let enabled: HashMap<String, bool> = match storage.list_metadata_sources().await {
        Ok(rows) => rows.into_iter().map(|r| (r.key, r.enabled)).collect(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to read metadata_sources; defaulting every provider to enabled"
            );
            HashMap::new()
        }
    };

    let mut registry = ProviderRegistry::new();
    for provider in candidates {
        // Missing row (e.g. `ensure_metadata_source` itself just failed
        // above) defaults to enabled, matching the table's own column
        // default and this feature's pre-existing "always include" behavior.
        let is_enabled = enabled.get(provider.key()).copied().unwrap_or(true);
        if is_enabled {
            registry.register(provider);
        } else {
            tracing::info!(
                provider = provider.key(),
                "metadata provider disabled via metadata_sources.enabled; excluded from registry"
            );
        }
    }
    registry
}

async fn build_subtitle_registry(storage: &StreamitStorage, config: &AppConfig, download_dir: &Path) -> SubtitleProviderRegistry {
    let api_key = resolve_credential(
        storage,
        "opensubtitles",
        "api_key",
        env_fallback_for("opensubtitles", "api_key", config),
    )
    .await;

    let mut registry = SubtitleProviderRegistry::new();
    registry.register(Arc::new(OpenSubtitlesProvider::new(api_key.value, download_dir.to_path_buf())));
    registry
}

async fn build_youtube_service(
    storage: &StreamitStorage,
    config: &AppConfig,
    enc_key: Option<Arc<EncryptionKey>>,
) -> Option<Arc<YouTubeService>> {
    let enc_key = enc_key?;
    let client_id = resolve_credential(
        storage,
        "youtube",
        "client_id",
        env_fallback_for("youtube", "client_id", config),
    )
    .await
    .value?;
    let client_secret = resolve_credential(
        storage,
        "youtube",
        "client_secret",
        env_fallback_for("youtube", "client_secret", config),
    )
    .await
    .value?;
    // Not a secret (just where Google redirects back to) — config-only, no
    // app_settings entry, same as before this feature existed.
    let redirect_url = config.youtube.redirect_url.clone()?;
    let api_key = resolve_credential(
        storage,
        "youtube",
        "api_key",
        env_fallback_for("youtube", "api_key", config),
    )
    .await
    .value;

    let yt_config = YouTubeConfig {
        client_id,
        client_secret,
        redirect_url,
        api_key,
    };

    match YouTubeService::new(yt_config, storage.clone(), enc_key) {
        Ok(svc) => Some(Arc::new(svc)),
        Err(err) => {
            tracing::warn!(error = %err, "failed to construct YouTubeService; /youtube routes disabled");
            None
        }
    }
}

async fn build_twitch_service(
    storage: &StreamitStorage,
    config: &AppConfig,
    enc_key: Option<Arc<EncryptionKey>>,
) -> Option<Arc<TwitchService>> {
    let enc_key = enc_key?;
    let client_id = resolve_credential(
        storage,
        "twitch",
        "client_id",
        env_fallback_for("twitch", "client_id", config),
    )
    .await
    .value?;
    let client_secret = resolve_credential(
        storage,
        "twitch",
        "client_secret",
        env_fallback_for("twitch", "client_secret", config),
    )
    .await
    .value?;
    let redirect_url = config.twitch.redirect_url.clone()?;

    let tw_config = TwitchConfig {
        client_id,
        client_secret,
        redirect_url,
    };

    match TwitchService::new(tw_config, storage.clone(), enc_key) {
        Ok(svc) => Some(Arc::new(svc)),
        Err(err) => {
            tracing::warn!(error = %err, "failed to construct TwitchService; /twitch routes disabled");
            None
        }
    }
}

/// Builds a complete [`ProviderState`] from currently-effective settings —
/// the one construction path both server startup and
/// [`crate::AppState::reload_providers`] call, per this module's doc
/// comment.
pub async fn build_provider_state(
    storage: &StreamitStorage,
    config: &AppConfig,
    subtitle_download_dir: &Path,
    linked_accounts_key: Option<Arc<EncryptionKey>>,
) -> ProviderState {
    let metadata_registry = build_metadata_registry(storage, config).await;
    let subtitle_registry = build_subtitle_registry(storage, config, subtitle_download_dir).await;
    let youtube = build_youtube_service(storage, config, linked_accounts_key.clone()).await;
    let twitch = build_twitch_service(storage, config, linked_accounts_key).await;

    ProviderState {
        metadata_registry: Arc::new(metadata_registry),
        subtitle_registry: Arc::new(subtitle_registry),
        youtube,
        twitch,
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use storage::entities::metadata_sources;

    use super::*;

    async fn test_storage() -> StreamitStorage {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("connect to in-memory sqlite");
        storage.migrate().await.expect("run migrations");
        storage
    }

    #[test]
    fn settings_key_formats_provider_and_field() {
        assert_eq!(settings_key("tmdb", "api_key"), "provider.tmdb.api_key");
        assert_eq!(
            settings_key("youtube", "client_secret"),
            "provider.youtube.client_secret"
        );
    }

    #[test]
    fn known_fields_distinguishes_unknown_provider_from_a_provider_with_no_fields() {
        assert_eq!(known_fields("not-a-real-provider"), None);
        // TVDB is a known provider with nothing configurable yet — an empty
        // slice, not "unknown provider".
        assert_eq!(known_fields("tvdb"), Some(&[][..]));
        assert_eq!(known_fields("tmdb"), Some(&["api_key"][..]));
        assert_eq!(
            known_fields("youtube"),
            Some(&["client_id", "client_secret", "api_key"][..])
        );
    }

    #[tokio::test]
    async fn resolve_credential_prefers_database_over_env_fallback() {
        let storage = test_storage().await;
        storage
            .set(&settings_key("tmdb", "api_key"), &serde_json::to_string("db-key").unwrap())
            .await
            .expect("write db credential");

        let resolved = resolve_credential(&storage, "tmdb", "api_key", Some("env-key".to_string())).await;

        assert_eq!(resolved.value.as_deref(), Some("db-key"));
        assert_eq!(resolved.source, CredentialSource::Database);
    }

    #[tokio::test]
    async fn resolve_credential_falls_back_to_env_when_db_unset() {
        let storage = test_storage().await;

        let resolved = resolve_credential(&storage, "tmdb", "api_key", Some("env-key".to_string())).await;

        assert_eq!(resolved.value.as_deref(), Some("env-key"));
        assert_eq!(resolved.source, CredentialSource::Config);
    }

    #[tokio::test]
    async fn resolve_credential_is_unset_when_neither_db_nor_env_has_a_value() {
        let storage = test_storage().await;

        let resolved = resolve_credential(&storage, "tmdb", "api_key", None).await;

        assert_eq!(resolved.value, None);
        assert_eq!(resolved.source, CredentialSource::Unset);
    }

    #[tokio::test]
    async fn resolve_credential_treats_empty_db_value_as_unset_and_falls_back() {
        let storage = test_storage().await;
        storage
            .set(&settings_key("tmdb", "api_key"), &serde_json::to_string("").unwrap())
            .await
            .expect("write empty db credential");

        let resolved = resolve_credential(&storage, "tmdb", "api_key", Some("env-key".to_string())).await;

        assert_eq!(resolved.value.as_deref(), Some("env-key"));
        assert_eq!(resolved.source, CredentialSource::Config);
    }

    #[tokio::test]
    async fn credential_status_reports_every_known_provider_and_field() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        let status = credential_status(&storage, &config).await;

        let provider_keys: Vec<&str> = status.iter().map(|p| p.provider_key).collect();
        assert_eq!(
            provider_keys,
            [
                "tmdb",
                "tvdb",
                "omdb",
                "tvmaze",
                "tuimdb",
                "igdb",
                "libretro",
                "opensubtitles",
                "youtube",
                "twitch"
            ]
        );

        let tvdb = status.iter().find(|p| p.provider_key == "tvdb").unwrap();
        assert!(tvdb.fields.is_empty(), "tvdb has no configurable credential yet");

        let tmdb = status.iter().find(|p| p.provider_key == "tmdb").unwrap();
        assert_eq!(tmdb.fields.len(), 1);
        assert_eq!(tmdb.fields[0].field, "api_key");
        assert!(!tmdb.fields[0].set, "nothing configured yet in this fresh DB/empty env");
        assert_eq!(tmdb.fields[0].source, CredentialSource::Unset);
    }

    #[tokio::test]
    async fn credential_status_reflects_a_saved_database_credential() {
        let storage = test_storage().await;
        let config = AppConfig::default();
        storage
            .set(
                &settings_key("omdb", "api_key"),
                &serde_json::to_string("saved-key").unwrap(),
            )
            .await
            .expect("write db credential");

        let status = credential_status(&storage, &config).await;

        let omdb = status.iter().find(|p| p.provider_key == "omdb").unwrap();
        assert!(omdb.fields[0].set);
        assert_eq!(omdb.fields[0].source, CredentialSource::Database);
    }

    #[tokio::test]
    async fn build_metadata_registry_ensures_every_provider_has_a_metadata_sources_row() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        build_metadata_registry(&storage, &config).await;

        let sources = storage.list_metadata_sources().await.expect("list sources");
        let keys: Vec<&str> = sources.iter().map(|s| s.key.as_str()).collect();
        assert!(keys.contains(&"tmdb"));
        assert!(keys.contains(&"tvdb"));
        assert!(keys.contains(&"omdb"));
        assert!(keys.contains(&"tvmaze"));
        assert!(keys.contains(&"tuimdb"));
    }

    #[tokio::test]
    async fn build_metadata_registry_includes_tvmaze_enabled_by_default_with_no_credential() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        let registry = build_metadata_registry(&storage, &config).await;

        assert!(
            registry.get("tvmaze").is_some(),
            "tvmaze needs no credential, so it should be enabled out of the box"
        );
    }

    #[tokio::test]
    async fn build_metadata_registry_excludes_tuimdb_by_default_despite_needing_no_credential() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        // Unlike tvmaze (also keyless), tuimdb must come up disabled — it
        // has no published Terms of Service (see
        // `metadata::providers::tuimdb`'s module doc comment).
        let registry = build_metadata_registry(&storage, &config).await;

        assert!(
            registry.get("tuimdb").is_none(),
            "tuimdb must not be auto-enabled despite needing no credential"
        );

        // But its row must still exist so an admin can find and enable it.
        let sources = storage.list_metadata_sources().await.expect("list sources");
        let tuimdb = sources.iter().find(|s| s.key == "tuimdb").expect("tuimdb row exists");
        assert!(!tuimdb.enabled, "tuimdb's first-seeded row must be disabled");
    }

    #[tokio::test]
    async fn build_metadata_registry_includes_tuimdb_once_an_admin_enables_it() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        // First pass creates the metadata_sources rows, tuimdb disabled.
        build_metadata_registry(&storage, &config).await;

        // Flip it on, exactly like an admin "enable this provider" action.
        let row = metadata_sources::Entity::find()
            .filter(metadata_sources::Column::Key.eq("tuimdb"))
            .one(&storage.conn)
            .await
            .unwrap()
            .expect("tuimdb metadata_sources row exists after first build");
        let mut active: metadata_sources::ActiveModel = row.into();
        active.enabled = Set(true);
        active.update(&storage.conn).await.expect("enable tuimdb");

        let registry = build_metadata_registry(&storage, &config).await;

        assert!(
            registry.get("tuimdb").is_some(),
            "an admin-enabled tuimdb row must be included in the registry"
        );
    }

    #[tokio::test]
    async fn build_metadata_registry_excludes_a_provider_disabled_via_metadata_sources() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        // First pass creates the metadata_sources rows (all enabled by
        // default).
        let registry = build_metadata_registry(&storage, &config).await;
        assert!(registry.get("tmdb").is_some());

        // Flip tmdb's row to disabled directly, exactly like an admin
        // "disable this provider" action would.
        let row = metadata_sources::Entity::find()
            .filter(metadata_sources::Column::Key.eq("tmdb"))
            .one(&storage.conn)
            .await
            .unwrap()
            .expect("tmdb metadata_sources row exists after first build");
        let mut active: metadata_sources::ActiveModel = row.into();
        active.enabled = Set(false);
        active.update(&storage.conn).await.expect("disable tmdb");

        let registry = build_metadata_registry(&storage, &config).await;

        assert!(registry.get("tmdb").is_none(), "disabled provider must be excluded from the registry");
        assert!(registry.get("omdb").is_some(), "other providers stay enabled");
        // Still has its row (just disabled) — the admin UI can still list
        // and re-enable it.
        let sources = storage.list_metadata_sources().await.unwrap();
        assert!(sources.iter().any(|s| s.key == "tmdb" && !s.enabled));
    }

    #[tokio::test]
    async fn build_metadata_registry_registers_both_game_providers_on_a_fresh_install() {
        let storage = test_storage().await;
        let config = AppConfig::default();

        let registry = build_metadata_registry(&storage, &config).await;

        assert!(
            registry.get("libretro").is_some(),
            "keyless box art must be available out of the box"
        );
        assert!(
            registry.get("igdb").is_some(),
            "igdb stays registered while unconfigured; it answers with no candidates"
        );
    }

    #[tokio::test]
    async fn an_unconfigured_igdb_returns_no_candidates_rather_than_failing_the_scan() {
        let storage = test_storage().await;
        let config = AppConfig::default();
        let registry = build_metadata_registry(&storage, &config).await;

        let query = metadata::SearchQuery::new("Chrono Trigger", api_types::MediaItemType::Game)
            .with_system(Some("snes".to_string()));
        let igdb = registry.get("igdb").expect("igdb registered");

        let results = igdb.search(&query).await.expect("must not error without credentials");
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn igdb_credentials_resolve_through_the_same_database_first_chain() {
        let storage = test_storage().await;
        let config = AppConfig::default();
        storage
            .set(
                &settings_key("igdb", "client_id"),
                &serde_json::to_string("igdb-db-id").unwrap(),
            )
            .await
            .expect("write db credential");

        let resolved = resolve_credential(
            &storage,
            "igdb",
            "client_id",
            env_fallback_for("igdb", "client_id", &config),
        )
        .await;
        assert_eq!(resolved.value.as_deref(), Some("igdb-db-id"));
        assert_eq!(resolved.source, CredentialSource::Database);

        let status = credential_status(&storage, &config).await;
        let igdb = status.iter().find(|p| p.provider_key == "igdb").unwrap();
        let fields: Vec<&str> = igdb.fields.iter().map(|f| f.field).collect();
        assert_eq!(fields, ["client_id", "client_secret"]);
        assert!(igdb.fields[0].set);
        assert_eq!(igdb.fields[0].source, CredentialSource::Database);
        assert!(
            !igdb.fields[1].set,
            "the secret was never written, so it stays unset"
        );
    }

    #[tokio::test]
    async fn libretro_has_no_configurable_credential() {
        assert_eq!(known_fields("libretro"), Some(&[][..]));

        let storage = test_storage().await;
        let config = AppConfig::default();
        let status = credential_status(&storage, &config).await;
        let libretro = status.iter().find(|p| p.provider_key == "libretro").unwrap();
        assert!(libretro.fields.is_empty());
    }

    #[tokio::test]
    async fn build_provider_state_resolves_opensubtitles_key_from_database() {
        let storage = test_storage().await;
        let config = AppConfig::default();
        storage
            .set(
                &settings_key("opensubtitles", "api_key"),
                &serde_json::to_string("os-db-key").unwrap(),
            )
            .await
            .expect("write db credential");

        let state = build_provider_state(&storage, &config, std::env::temp_dir().as_path(), None).await;

        // No direct accessor for the resolved key on the constructed
        // provider (by design — it's opaque behind the trait object), but
        // `credential_status` reading the same DB row back confirms the
        // write this test made is exactly what `build_provider_state` would
        // have resolved too.
        assert_eq!(state.subtitle_registry.keys().count(), 1);
        let status = credential_status(&storage, &config).await;
        let opensubtitles = status.iter().find(|p| p.provider_key == "opensubtitles").unwrap();
        assert!(opensubtitles.fields[0].set);
        assert_eq!(opensubtitles.fields[0].source, CredentialSource::Database);
    }
}
