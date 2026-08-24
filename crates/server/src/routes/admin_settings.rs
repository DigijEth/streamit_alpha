//! `/api/v1/admin/settings/*` — the server-wide streaming defaults and the
//! server's own identity.
//!
//! Both surfaces are backed by `app_settings` through the typed repos
//! (`storage::StreamingSettingsRepository` /
//! `storage::ServerIdentityRepository`), so no literal setting key appears
//! in this file — see those modules for the key strings and their defaulting
//! rules.
//!
//! Every handler is `AdminUser`-gated in both directions, matching
//! `admin::get_multi_user_setting`'s reasoning: "what quality is this server
//! willing to serve" and "what is this server called" are operational facts,
//! and the write side obviously must not be reachable by a non-admin.
//!
//! `PATCH` semantics are read-merge-write, with the merge performed by
//! `api_types::UpdateStreamingSettingsRequest::apply_to` rather than being
//! re-derived here — the same function the client uses to preview a change,
//! so the two can't disagree about what a sparse patch means.

use axum::extract::State;
use axum::Json;

use api_types::{
    ServerSettings, SetupStatusResponse, StreamingSettings, UpdateServerSettingsRequest,
    UpdateStreamingSettingsRequest,
};
use plugin_api::AppState;
use storage::{ServerIdentityRepository, StreamingSettingsRepository, UserRepository};

use crate::auth::AdminUser;
use crate::error::ApiError;

/// The running build's version, reported by [`ServerSettings::version`] and
/// [`SetupStatusResponse::version`]. Read from *this* crate's manifest —
/// same source `admin::health` uses — so all three can never disagree.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `GET /api/v1/admin/settings/streaming`.
pub async fn get_streaming_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<StreamingSettings>, ApiError> {
    Ok(Json(state.storage.get_streaming_settings().await?))
}

/// `PATCH /api/v1/admin/settings/streaming` — sparse update; returns the
/// full settings as they now stand, so a caller never has to follow a write
/// with a read to learn the merged result.
pub async fn update_streaming_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<UpdateStreamingSettingsRequest>,
) -> Result<Json<StreamingSettings>, ApiError> {
    let current = state.storage.get_streaming_settings().await?;
    let next = req.apply_to(&current);
    validate_streaming_settings(&next)?;
    state.storage.set_streaming_settings(&next).await?;
    Ok(Json(next))
}

/// Rejects combinations that would leave the server unable to start *any*
/// session, rather than storing them and failing later at playback time
/// where the cause is far less obvious.
fn validate_streaming_settings(settings: &StreamingSettings) -> Result<(), ApiError> {
    if !settings.transcoding_enabled && !settings.direct_play_enabled {
        return Err(ApiError::BadRequest(
            "transcoding and direct play cannot both be disabled — the server would be unable \
             to start any playback session"
                .to_string(),
        ));
    }

    // 1/2/6/8 are the channel layouts the transcoder can actually target;
    // anything else silently degrades to a downmix nobody asked for.
    if !matches!(settings.max_audio_channels, 1 | 2 | 6 | 8) {
        return Err(ApiError::BadRequest(format!(
            "max_audio_channels must be 1, 2, 6, or 8 (got {})",
            settings.max_audio_channels
        )));
    }

    // `0` means "no cap" on the max side and "match source" on the default
    // side, so it can't participate in the ordering check.
    let capped_height = settings.max_quality_height != 0 && settings.default_quality_height != 0;
    if capped_height && settings.default_quality_height > settings.max_quality_height {
        return Err(ApiError::BadRequest(format!(
            "default_quality_height ({}) cannot exceed max_quality_height ({})",
            settings.default_quality_height, settings.max_quality_height
        )));
    }

    let capped_bitrate =
        settings.max_quality_bitrate_kbps != 0 && settings.default_quality_bitrate_kbps != 0;
    if capped_bitrate && settings.default_quality_bitrate_kbps > settings.max_quality_bitrate_kbps {
        return Err(ApiError::BadRequest(format!(
            "default_quality_bitrate_kbps ({}) cannot exceed max_quality_bitrate_kbps ({})",
            settings.default_quality_bitrate_kbps, settings.max_quality_bitrate_kbps
        )));
    }

    Ok(())
}

/// `GET /api/v1/admin/settings/server`.
pub async fn get_server_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<ServerSettings>, ApiError> {
    Ok(Json(load_server_settings(&state).await?))
}

/// `PATCH /api/v1/admin/settings/server` — sparse: `None` leaves that field
/// alone. Renaming the server is expected to trigger an mDNS re-announce;
/// that lives in the discovery layer, which reads the same setting.
pub async fn update_server_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<UpdateServerSettingsRequest>,
) -> Result<Json<ServerSettings>, ApiError> {
    if let Some(name) = &req.server_name {
        // The repo rejects a blank name (it would advertise an unlabelled
        // row in every client's discovery picker); surface that as a 400
        // rather than a 500 via `StorageError::InvalidInput`'s mapping.
        state.storage.set_server_name(name).await?;
    }
    if let Some(completed) = req.setup_completed {
        state.storage.set_setup_completed(completed).await?;
    }
    Ok(Json(load_server_settings(&state).await?))
}

async fn load_server_settings(state: &AppState) -> Result<ServerSettings, ApiError> {
    Ok(ServerSettings {
        server_name: state.storage.get_server_name().await?,
        setup_completed: state.storage.is_setup_completed().await?,
        version: SERVER_VERSION.to_string(),
    })
}

/// Builds the unauthenticated first-run status payload. Shared with
/// `routes::setup::setup_status` so the wizard and the admin settings page
/// can never disagree about whether setup is finished.
///
/// `needs_setup` and `setup_completed` are deliberately independent: the
/// first is "no admin account exists at all", the second is "the wizard ran
/// to the end". An operator who creates the admin and then closes the tab
/// leaves the server in `needs_setup: false, setup_completed: false`, and a
/// connecting client must resume the wizard in that state rather than drop
/// the user into an unconfigured library list.
pub async fn build_setup_status(
    state: &AppState,
    storage_backend: api_types::StorageBackend,
) -> Result<SetupStatusResponse, ApiError> {
    Ok(SetupStatusResponse {
        needs_setup: !state.storage.any_admin_exists().await?,
        setup_completed: state.storage.is_setup_completed().await?,
        storage_backend,
        server_name: state.storage.get_server_name().await?,
        version: SERVER_VERSION.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use api_types::{HardwareAccelMethod, DEFAULT_SERVER_NAME};

    use crate::auth::AuthUser;
    use crate::test_support::test_app_state;

    use super::*;

    fn fake_admin() -> AdminUser {
        AdminUser(AuthUser {
            user_id: Uuid::new_v4(),
            is_admin: true,
        })
    }

    #[tokio::test]
    async fn streaming_settings_default_on_a_fresh_server() {
        let (state, _db_dir) = test_app_state().await;
        let Json(settings) = get_streaming_settings(fake_admin(), State(state))
            .await
            .expect("get");
        assert_eq!(settings, StreamingSettings::default());
    }

    /// A sparse patch changes only what it names and returns the merged
    /// result, so the caller needs no follow-up read.
    #[tokio::test]
    async fn streaming_patch_is_sparse_and_returns_the_merged_result() {
        let (state, _db_dir) = test_app_state().await;

        let Json(after) = update_streaming_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateStreamingSettingsRequest {
                hardware_acceleration_enabled: Some(true),
                hardware_acceleration_method: Some(HardwareAccelMethod::Nvenc),
                ..Default::default()
            }),
        )
        .await
        .expect("patch");

        assert!(after.hardware_acceleration_enabled);
        assert_eq!(after.hardware_acceleration_method, HardwareAccelMethod::Nvenc);
        assert!(
            after.direct_play_enabled,
            "an unnamed field must keep its previous value"
        );

        let Json(reread) = get_streaming_settings(fake_admin(), State(state))
            .await
            .expect("get");
        assert_eq!(reread, after, "GET must reflect the just-written value");
    }

    /// Turning both playback paths off would leave the server unable to
    /// start any session at all — refused at write time, where the message
    /// can explain itself, rather than at playback time.
    #[tokio::test]
    async fn disabling_both_transcoding_and_direct_play_is_refused() {
        let (state, _db_dir) = test_app_state().await;

        let err = update_streaming_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateStreamingSettingsRequest {
                transcoding_enabled: Some(false),
                direct_play_enabled: Some(false),
                ..Default::default()
            }),
        )
        .await
        .expect_err("both off must be refused");
        assert!(matches!(err, ApiError::BadRequest(_)));

        let Json(after) = get_streaming_settings(fake_admin(), State(state))
            .await
            .expect("get");
        assert_eq!(
            after,
            StreamingSettings::default(),
            "a refused patch must not have written anything"
        );
    }

    #[tokio::test]
    async fn default_quality_above_the_cap_is_refused() {
        let (state, _db_dir) = test_app_state().await;

        let err = update_streaming_settings(
            fake_admin(),
            State(state),
            Json(UpdateStreamingSettingsRequest {
                default_quality_height: Some(2160),
                max_quality_height: Some(1080),
                ..Default::default()
            }),
        )
        .await
        .expect_err("a default above its own cap must be refused");
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn server_settings_round_trip() {
        let (state, _db_dir) = test_app_state().await;

        let Json(initial) = get_server_settings(fake_admin(), State(state.clone()))
            .await
            .expect("get");
        assert_eq!(initial.server_name, DEFAULT_SERVER_NAME);
        assert!(!initial.setup_completed);
        assert_eq!(initial.version, SERVER_VERSION);

        let Json(after) = update_server_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateServerSettingsRequest {
                server_name: Some("Living Room Server".to_string()),
                setup_completed: Some(true),
            }),
        )
        .await
        .expect("patch");
        assert_eq!(after.server_name, "Living Room Server");
        assert!(after.setup_completed);
    }

    #[tokio::test]
    async fn blank_server_name_is_a_bad_request_not_an_internal_error() {
        let (state, _db_dir) = test_app_state().await;

        let err = update_server_settings(
            fake_admin(),
            State(state),
            Json(UpdateServerSettingsRequest {
                server_name: Some("   ".to_string()),
                setup_completed: None,
            }),
        )
        .await
        .expect_err("blank name must be refused");
        assert!(matches!(err, ApiError::BadRequest(_)));
    }
}
