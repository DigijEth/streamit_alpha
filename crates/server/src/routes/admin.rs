//! `/api/v1/admin` — provider config/API keys, server settings, health.
//!
//! `GET /providers` reports which metadata/subtitle providers are currently
//! registered (i.e. actually usable — excludes anything
//! `metadata_sources.enabled = false` has turned off). Credential
//! management itself lives at `GET`/`PATCH /providers/settings` and
//! `/providers/{providerKey}/settings`: DB-backed (`app_settings`, via
//! `storage::SettingsRepository`), falling back to the env/config values a
//! deployment may already have set, and hot-reloaded into
//! `AppState::providers` on every write — see `plugin_api::providers`'s
//! doc comment for the full precedence chain. Never returns a raw secret
//! value, only whether one is set and where it came from.

use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;

use api_types::{MediaItemType, 
    CredentialSource as ApiCredentialSource, MultiUserSettingResponse, ProviderCredentialField,
    ProviderCredentialStatus, ProviderEnabledResponse, ProviderSettingsResponse,
    UpdateMultiUserSettingRequest, UpdateProviderEnabledRequest, UpdateProviderSettingsRequest,
};
use media_analysis::fpcalc_path;
use plugin_api::providers::{self, CredentialSource};
use plugin_api::AppState;
use storage::{MetadataSourceRepository, SettingsRepository};
use transcode::{ffmpeg_path, ffprobe_path};

use crate::auth::{multi_user_enabled, AdminUser, MULTI_USER_ENABLED_KEY};
use crate::error::ApiError;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
}

pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// `GET /api/v1/admin/auth/multi-user` — current
/// `auth.multi_user_enabled` state. Admin-gated: even *reading* this
/// requires an admin identity, real or implicit (see `crate::auth`'s doc
/// comment) — not because the value itself is sensitive, but for symmetry
/// with the write side below and because "is real login required right now"
/// is inherently an admin-facing operational fact.
pub async fn get_multi_user_setting(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<MultiUserSettingResponse>, ApiError> {
    Ok(Json(MultiUserSettingResponse {
        enabled: multi_user_enabled(&state).await?,
    }))
}

/// `PATCH /api/v1/admin/auth/multi-user` — turns real login enforcement on
/// or off. `AdminUser`-gated in *both* directions: turning it on requires an
/// admin (obviously), and turning it back off also requires one — so once
/// multi-user is on, a non-admin authenticated session can never disable it
/// out from under the admin who turned it on.
pub async fn update_multi_user_setting(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<UpdateMultiUserSettingRequest>,
) -> Result<Json<MultiUserSettingResponse>, ApiError> {
    let encoded = serde_json::to_string(&req.enabled)
        .map_err(|e| ApiError::Internal(format!("failed to encode multi_user_enabled value: {e}")))?;
    state.storage.set(MULTI_USER_ENABLED_KEY, &encoded).await?;
    Ok(Json(MultiUserSettingResponse { enabled: req.enabled }))
}

#[derive(Serialize)]
pub struct ProviderStatus {
    pub key: &'static str,
    /// Whether this provider has the credentials it needs. A provider with no
    /// key answers every request with an error, so a picker must not offer it.
    pub configured: bool,
    /// Whether `search` is actually implemented — separate from `configured`,
    /// because no amount of configuration fixes a missing implementation.
    pub can_search: bool,
    /// The item types it can answer for, so a picker on a game shows game
    /// providers rather than film ones.
    pub supports: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct ProvidersResponse {
    pub metadata_providers: Vec<ProviderStatus>,
    pub subtitle_providers: Vec<ProviderStatus>,
}

pub async fn providers(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Json<ProvidersResponse> {
    let current = state.provider_state();
    let metadata_providers = current
        .metadata_registry
        .all()
        .iter()
        .map(|p| {
            let mut supports = Vec::new();
            for (label, item_type) in [
                ("movie", MediaItemType::Movie),
                ("show", MediaItemType::Show),
                ("season", MediaItemType::Season),
                ("episode", MediaItemType::Episode),
                ("game", MediaItemType::Game),
            ] {
                if p.supports(item_type) {
                    supports.push(label);
                }
            }
            ProviderStatus {
                key: p.key(),
                configured: p.is_configured(),
                can_search: p.can_search(),
                supports,
            }
        })
        .collect();
    let subtitle_providers = current
        .subtitle_registry
        .keys()
        .map(|key| ProviderStatus {
            key,
            configured: true,
            can_search: true,
            supports: Vec::new(),
        })
        .collect();

    Json(ProvidersResponse {
        metadata_providers,
        subtitle_providers,
    })
}

fn to_api_credential_source(source: CredentialSource) -> ApiCredentialSource {
    match source {
        CredentialSource::Database => ApiCredentialSource::Database,
        CredentialSource::Config => ApiCredentialSource::Config,
        CredentialSource::Unset => ApiCredentialSource::Unset,
    }
}

fn to_api_provider_status(
    status: providers::ProviderCredentialStatus,
    enabled: &HashMap<String, bool>,
) -> ProviderCredentialStatus {
    ProviderCredentialStatus {
        // Absent from `metadata_sources` means this provider has no global
        // on/off switch at all (OpenSubtitles, YouTube, Twitch) — reported
        // as `None` so the admin UI omits the toggle instead of drawing one
        // whose `PATCH .../enabled` would come back `404`.
        enabled: enabled.get(status.provider_key).copied(),
        provider_key: status.provider_key.to_string(),
        fields: status
            .fields
            .into_iter()
            .map(|f| ProviderCredentialField {
                field: f.field.to_string(),
                set: f.set,
                source: to_api_credential_source(f.source),
            })
            .collect(),
    }
}

/// `metadata_sources.key -> enabled` for [`to_api_provider_status`]. A read
/// failure degrades to an empty map (every provider reported as "no switch")
/// rather than failing the whole credential-status response: the credential
/// half is the load-bearing part of this endpoint and stays useful without
/// it, matching `build_metadata_registry`'s own "a metadata_sources read
/// failure is survivable" handling.
async fn metadata_source_enabled_map(state: &AppState) -> HashMap<String, bool> {
    match state.storage.list_metadata_sources().await {
        Ok(rows) => rows.into_iter().map(|r| (r.key, r.enabled)).collect(),
        Err(err) => {
            tracing::warn!(error = %err, "failed to read metadata_sources for provider settings");
            HashMap::new()
        }
    }
}

/// `GET /api/v1/admin/providers/settings` — every known metadata/subtitle/
/// YouTube/Twitch provider credential field, resolved (DB-first, env/config
/// fallback) down to just whether it's set and where from. Never the raw
/// value.
pub async fn provider_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Json<ProviderSettingsResponse> {
    let status = providers::credential_status(&state.storage, &state.config).await;
    let enabled = metadata_source_enabled_map(&state).await;
    Json(ProviderSettingsResponse {
        providers: status
            .into_iter()
            .map(|s| to_api_provider_status(s, &enabled))
            .collect(),
    })
}

/// `PATCH /api/v1/admin/providers/{providerKey}/settings` — writes one or
/// more of `providerKey`'s credential fields to `app_settings`
/// (`provider.<providerKey>.<field>`, see `plugin_api::providers::settings_key`)
/// and hot-reloads `AppState::providers` so it's usable on the very next
/// request, no restart needed. Rejects an unknown `providerKey`, or a field
/// that provider doesn't accept (e.g. `client_id` for `"tmdb"`), as
/// `400 Bad Request`. Returns the provider's updated credential status
/// (same shape as one entry of `GET .../settings`) — never the value that
/// was just written.
pub async fn update_provider_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(provider_key): Path<String>,
    Json(req): Json<UpdateProviderSettingsRequest>,
) -> Result<Json<ProviderCredentialStatus>, ApiError> {
    let known_fields = providers::known_fields(&provider_key)
        .ok_or_else(|| ApiError::NotFound(format!("unknown provider {provider_key:?}")))?;

    let updates: Vec<(&'static str, String)> = [
        ("api_key", req.api_key),
        ("client_id", req.client_id),
        ("client_secret", req.client_secret),
    ]
    .into_iter()
    .filter_map(|(field, value)| value.map(|v| (field, v)))
    .collect();

    if updates.is_empty() {
        return Err(ApiError::BadRequest(
            "at least one of api_key, client_id, client_secret must be provided".to_string(),
        ));
    }

    for (field, _) in &updates {
        if !known_fields.contains(field) {
            return Err(ApiError::BadRequest(format!(
                "provider {provider_key:?} has no {field:?} credential field"
            )));
        }
    }

    for (field, value) in updates {
        let key = providers::settings_key(&provider_key, field);
        let encoded = serde_json::to_string(&value)
            .map_err(|e| ApiError::Internal(format!("failed to encode credential value: {e}")))?;
        state.storage.set(&key, &encoded).await?;
    }

    // Rebuild every provider from the settings just written (DB-first,
    // env/config fallback) and swap them in — usable on the very next
    // request, no restart.
    state.reload_providers().await;

    let status = providers::credential_status(&state.storage, &state.config)
        .await
        .into_iter()
        .find(|p| p.provider_key == provider_key)
        .ok_or_else(|| ApiError::Internal(format!("provider {provider_key:?} missing after reload")))?;

    let enabled = metadata_source_enabled_map(&state).await;
    Ok(Json(to_api_provider_status(status, &enabled)))
}

/// `PATCH /api/v1/admin/providers/{providerKey}/enabled` — flips
/// `metadata_sources.enabled` for `providerKey`, the global on/off switch
/// `plugin_api::providers::build_metadata_registry`'s enabled-filter
/// consults on every registry (re)build. Before this endpoint existed, the
/// only way to change it was direct DB manipulation — there was no `PATCH
/// /admin/providers/{providerKey}/settings`-style route for it (that one
/// only ever touches credential fields). Hot-reloads `AppState::providers`
/// exactly like `update_provider_settings` does, so the change is usable on
/// the very next request, no restart needed. Rejects an unknown
/// `providerKey` — no known credential fields (`providers::known_fields`
/// returning `None`) means it isn't a real provider — as `404`, same as
/// `update_provider_settings`; a known provider whose `metadata_sources`
/// row somehow doesn't exist yet (shouldn't happen in practice — every
/// registered provider's row is ensured at startup/every reload) also comes
/// back `404` via `StorageError::NotFound`'s existing `ApiError` mapping.
pub async fn update_provider_enabled(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(provider_key): Path<String>,
    Json(req): Json<UpdateProviderEnabledRequest>,
) -> Result<Json<ProviderEnabledResponse>, ApiError> {
    providers::known_fields(&provider_key)
        .ok_or_else(|| ApiError::NotFound(format!("unknown provider {provider_key:?}")))?;

    let updated = state
        .storage
        .set_metadata_source_enabled(&provider_key, req.enabled)
        .await?;

    // Rebuild the registry from the flag just written — same hot-reload
    // `update_provider_settings` performs after writing a credential, so a
    // disabled provider stops being queried (and a re-enabled one starts
    // being queried again) on the very next request.
    state.reload_providers().await;

    Ok(Json(ProviderEnabledResponse {
        provider_key: updated.key,
        enabled: updated.enabled,
    }))
}

/// How long we'll wait for a `<tool> -version` child process before giving
/// up on it. This is a detection endpoint only — it must never hang the
/// request on a wedged/misbehaving binary.
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Serialize)]
pub struct DependencyStatus {
    /// e.g. `"ffmpeg"`, `"ffprobe"`, `"fpcalc"`.
    pub name: &'static str,
    /// Whether the binary could be located/spawned at all (via
    /// `<TOOL>_PATH` env var or `PATH`), independent of whether a version
    /// string was successfully parsed from it.
    pub found: bool,
    /// The resolved path (or bare binary name if resolved via `PATH`) that
    /// was probed, present iff `found`.
    pub path: Option<String>,
    /// First non-empty line of `<tool> -version`'s output, if the process
    /// ran to completion within [`VERSION_CHECK_TIMEOUT`] and produced any
    /// output on stdout or stderr.
    pub version: Option<String>,
}

#[derive(Serialize)]
pub struct DependenciesResponse {
    pub dependencies: Vec<DependencyStatus>,
}

/// `GET /api/v1/admin/system/dependencies` — reports whether `ffmpeg`,
/// `ffprobe`, and `fpcalc` are present and what version each resolves to,
/// so the frontend can surface clear guidance for anything missing. This is
/// detection only: it never attempts to install or modify anything, and
/// path resolution is delegated to the same `*_path()` functions
/// `transcode`/`media-analysis` use to actually spawn these tools, so this
/// endpoint can never disagree with what the rest of the server would run.
pub async fn dependencies(_admin: AdminUser) -> Json<DependenciesResponse> {
    let candidates = [
        ("ffmpeg", ffmpeg_path()),
        ("ffprobe", ffprobe_path()),
        ("fpcalc", fpcalc_path()),
    ];

    // Each candidate is an independent subprocess probe (own timeout, own
    // binary) — run them concurrently instead of paying up to
    // `VERSION_CHECK_TIMEOUT` per binary, serially.
    let dependencies =
        futures::future::join_all(candidates.map(|(name, path)| check_dependency(name, path))).await;

    Json(DependenciesResponse { dependencies })
}

/// Probes a single binary by running `<path> -version` with a short
/// timeout. Three outcomes:
/// - the process ran (regardless of exit status) within the timeout ->
///   found, with a version if any output line could be parsed;
/// - the process failed to spawn at all (binary doesn't exist / isn't
///   executable) -> not found;
/// - the process spawned but didn't finish within the timeout -> still
///   reported as found (spawning succeeded, so the binary does exist), just
///   without a version, so a wedged binary can't block the response.
async fn check_dependency(name: &'static str, path: String) -> DependencyStatus {
    // Same console-window suppression every other ffmpeg/ffprobe/fpcalc
    // spawn uses (see `transcode::command`) — this one runs on demand from
    // the admin dependency panel rather than per-file, but a shell window
    // flashing up when an admin opens a settings page is just as wrong.
    let spawn_and_wait = transcode::command(&path)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match tokio::time::timeout(VERSION_CHECK_TIMEOUT, spawn_and_wait).await {
        Ok(Ok(output)) => {
            let version =
                parse_version_line(&output.stdout).or_else(|| parse_version_line(&output.stderr));
            DependencyStatus {
                name,
                found: true,
                path: Some(path),
                version,
            }
        }
        Ok(Err(_spawn_error)) => DependencyStatus {
            name,
            found: false,
            path: None,
            version: None,
        },
        Err(_timed_out) => DependencyStatus {
            name,
            found: true,
            path: Some(path),
            version: None,
        },
    }
}

/// Extracts the first non-empty, trimmed line from a `-version` command's
/// captured output (e.g. `"ffmpeg version 6.1.1 Copyright (c) 2000-2023..."`
/// from ffmpeg/ffprobe, or fpcalc's own `"fpcalc version 1.5.1"`-style
/// banner). Returns `None` for empty/whitespace-only output.
fn parse_version_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// `GET /api/v1/admin/system/browse-directory?path=...` — lets the admin
/// library-manager UI offer a real folder picker instead of a raw text
/// field: lists the immediate subdirectories under `path` (files are
/// omitted, this is a folder picker, not a file browser), plus the parent
/// path for an "up" control. Admin-gated — this walks the server's own
/// filesystem, which is exactly the kind of thing a non-admin must never
/// be able to probe.
///
/// A browser cannot hand back a real OS path from a native file dialog
/// (deliberately sandboxed), so this in-app browse-and-select pattern —
/// the same one Sonarr/Radarr/similar self-hosted apps use — is the actual
/// correct way to do this, not a native `<input type="file">` picker.
///
/// `path` omitted or empty means "show me the starting points": on
/// Windows that's the available drive letters (`C:\`, `D:\`, ...); on
/// Unix that's just `/`. From a listed entry, the frontend calls this
/// again with that entry's `path` to descend into it.
#[derive(Serialize)]
pub struct DirectoryEntry {
    /// Just the folder's own name (e.g. `"Movies"`), for display.
    pub name: String,
    /// The full path to hand back on the next call to descend into this
    /// folder, or to use as a library root path once selected.
    pub path: String,
}

#[derive(Serialize)]
pub struct BrowseDirectoryResponse {
    /// Echoes back the resolved current location — empty string at the
    /// very top (drive-list) level on Windows.
    pub current_path: String,
    /// Where "up" goes, or `None` if already at the top (nothing above
    /// the drive list / root to go up to).
    pub parent_path: Option<String>,
    pub directories: Vec<DirectoryEntry>,
}

#[derive(serde::Deserialize)]
pub struct BrowseDirectoryQuery {
    #[serde(default)]
    pub path: String,
}

pub async fn browse_directory(
    _admin: AdminUser,
    axum::extract::Query(query): axum::extract::Query<BrowseDirectoryQuery>,
) -> Result<Json<BrowseDirectoryResponse>, ApiError> {
    let path = query.path.trim();

    if path.is_empty() {
        return Ok(Json(top_level_entries()));
    }

    let dir = std::path::Path::new(path);
    let read = std::fs::read_dir(dir).map_err(|err| {
        ApiError::BadRequest(format!("can't read directory {path:?}: {err}"))
    })?;

    let mut directories: Vec<DirectoryEntry> = read
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| DirectoryEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path: entry.path().to_string_lossy().to_string(),
        })
        .collect();
    directories.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    // Going "up" from a drive root (e.g. "C:\") has no parent above the
    // drive list itself — represented as the empty-path top level, same
    // as the initial "no path given" call.
    let parent_path = dir.parent().map(|p| p.to_string_lossy().to_string()).or_else(|| {
        if cfg!(windows) && dir.components().count() <= 1 {
            Some(String::new())
        } else {
            None
        }
    });

    Ok(Json(BrowseDirectoryResponse {
        current_path: path.to_string(),
        parent_path,
        directories,
    }))
}

#[cfg(windows)]
fn top_level_entries() -> BrowseDirectoryResponse {
    let directories = (b'A'..=b'Z')
        .filter_map(|letter| {
            let drive = format!("{}:\\", letter as char);
            std::path::Path::new(&drive).exists().then(|| DirectoryEntry {
                name: drive.clone(),
                path: drive,
            })
        })
        .collect();
    BrowseDirectoryResponse { current_path: String::new(), parent_path: None, directories }
}

#[cfg(not(windows))]
fn top_level_entries() -> BrowseDirectoryResponse {
    BrowseDirectoryResponse {
        current_path: "/".to_string(),
        parent_path: None,
        directories: std::fs::read_dir("/")
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|entry| DirectoryEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry.path().to_string_lossy().to_string(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use crate::auth::AuthUser;
    use crate::test_support::test_app_state;

    use super::*;

    fn fake_admin() -> AdminUser {
        AdminUser(AuthUser {
            user_id: Uuid::new_v4(),
            is_admin: true,
        })
    }

    /// A fresh server, before anyone has touched the setting, must report
    /// `auth.multi_user_enabled = false` — the zero-login-friction default.
    #[tokio::test]
    async fn get_multi_user_setting_defaults_to_disabled() {
        let (state, _db_dir) = test_app_state().await;

        let Json(resp) = get_multi_user_setting(fake_admin(), State(state))
            .await
            .expect("get_multi_user_setting should succeed");
        assert!(!resp.enabled);
    }

    /// `PATCH` round-trips: turning it on is immediately reflected by a
    /// following `GET`, and turning it back off again works too — the
    /// "self-service toggle, but only via an admin-gated handler" flow.
    #[tokio::test]
    async fn update_multi_user_setting_round_trips_on_and_off() {
        let (state, _db_dir) = test_app_state().await;

        let Json(enabled) = update_multi_user_setting(
            fake_admin(),
            State(state.clone()),
            Json(UpdateMultiUserSettingRequest { enabled: true }),
        )
        .await
        .expect("enabling should succeed");
        assert!(enabled.enabled);

        let Json(resp) = get_multi_user_setting(fake_admin(), State(state.clone()))
            .await
            .expect("get should succeed");
        assert!(resp.enabled, "GET must reflect the just-written value");

        let Json(disabled) = update_multi_user_setting(
            fake_admin(),
            State(state.clone()),
            Json(UpdateMultiUserSettingRequest { enabled: false }),
        )
        .await
        .expect("disabling should succeed");
        assert!(!disabled.enabled);

        let Json(resp) = get_multi_user_setting(fake_admin(), State(state))
            .await
            .expect("get should succeed");
        assert!(!resp.enabled);
    }

    /// `PATCH /admin/providers/{key}/enabled` must round-trip through a real
    /// `metadata_sources` row *and* hot-reload `AppState::providers`
    /// immediately — no restart, no direct DB manipulation, matching
    /// `update_provider_settings`'s existing hot-reload contract for
    /// credentials.
    #[tokio::test]
    async fn update_provider_enabled_round_trips_and_hot_reloads_the_registry() {
        let (state, _db_dir) = test_app_state().await;

        // Mirrors real server startup: builds every provider and ensures
        // its `metadata_sources` row exists (`test_app_state` itself starts
        // with a bare empty registry and no rows at all).
        state.reload_providers().await;
        assert!(
            state.provider_state().metadata_registry.get("tmdb").is_some(),
            "tmdb is enabled by default once its row exists"
        );

        let Json(disabled) = update_provider_enabled(
            fake_admin(),
            State(state.clone()),
            Path("tmdb".to_string()),
            Json(UpdateProviderEnabledRequest { enabled: false }),
        )
        .await
        .expect("disabling should succeed");
        assert_eq!(disabled.provider_key, "tmdb");
        assert!(!disabled.enabled);
        assert!(
            state.provider_state().metadata_registry.get("tmdb").is_none(),
            "disabling must hot-reload the registry immediately, with no restart"
        );

        let Json(enabled) = update_provider_enabled(
            fake_admin(),
            State(state.clone()),
            Path("tmdb".to_string()),
            Json(UpdateProviderEnabledRequest { enabled: true }),
        )
        .await
        .expect("re-enabling should succeed");
        assert!(enabled.enabled);
        assert!(
            state.provider_state().metadata_registry.get("tmdb").is_some(),
            "re-enabling must hot-reload the registry immediately too"
        );
    }

    #[tokio::test]
    async fn update_provider_enabled_rejects_an_unknown_provider_key() {
        let (state, _db_dir) = test_app_state().await;

        let err = update_provider_enabled(
            fake_admin(),
            State(state),
            Path("not-a-real-provider".to_string()),
            Json(UpdateProviderEnabledRequest { enabled: false }),
        )
        .await
        .expect_err("unknown provider key must be rejected");
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[test]
    fn parse_version_line_takes_first_nonempty_line() {
        let output = b"ffmpeg version 6.1.1 Copyright (c) 2000-2023 the FFmpeg developers\nbuilt with gcc 12\n";
        assert_eq!(
            parse_version_line(output),
            Some("ffmpeg version 6.1.1 Copyright (c) 2000-2023 the FFmpeg developers".to_string())
        );
    }

    #[test]
    fn parse_version_line_trims_surrounding_whitespace() {
        assert_eq!(
            parse_version_line(b"   fpcalc version 1.5.1   \nsome other line\n"),
            Some("fpcalc version 1.5.1".to_string())
        );
    }

    #[test]
    fn parse_version_line_skips_leading_blank_lines() {
        assert_eq!(
            parse_version_line(b"\n\n  \nffprobe version 6.1.1\n"),
            Some("ffprobe version 6.1.1".to_string())
        );
    }

    #[test]
    fn parse_version_line_is_none_for_empty_output() {
        assert_eq!(parse_version_line(b""), None);
    }

    #[test]
    fn parse_version_line_is_none_for_whitespace_only_output() {
        assert_eq!(parse_version_line(b"\n   \n\t\n"), None);
    }

    #[test]
    fn parse_version_line_handles_invalid_utf8_without_panicking() {
        // Lone continuation byte -> from_utf8_lossy replaces it with U+FFFD
        // rather than erroring, so this must not panic and should still
        // find a "line" of replacement-character content.
        let invalid = [0x66, 0x66, 0x80, 0x0A]; // "ff" + invalid byte + '\n'
        assert!(parse_version_line(&invalid).is_some());
    }
}
