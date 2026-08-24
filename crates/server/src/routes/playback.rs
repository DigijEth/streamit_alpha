//! `/api/v1/playback` — session start (direct-play-vs-transcode decision,
//! incognito flag), heartbeat/stop, and the stream endpoints themselves
//! (direct-play byte range serving + HLS playlist/segment serving for a
//! transcoded session).
//!
//! Simplification flagged clearly: a transcoding session's `ffmpeg`
//! process is started via `streaming::HlsPackagingJob::start` and left to
//! run to completion in a detached `tokio::spawn` — `AppState` doesn't
//! carry a `session_id -> HlsPackagingJob` handle registry, so `stop`
//! marks the DB row `stopped` but can't `kill()` an in-flight transcode.
//! The eviction sweep (`streaming::spawn_eviction_loop`, wired in
//! `main.rs`) still reclaims the cache directory on the configured TTL
//! either way. A follow-up iteration should add that registry (an
//! `Arc<Mutex<HashMap<Uuid, HlsPackagingJob>>>` in `AppState`) so `stop`
//! can kill the process immediately.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use uuid::Uuid;

use api_types::{PlaybackHeartbeatRequest, PlaybackSession as ApiPlaybackSession, StartPlaybackSessionRequest};
use storage::{MediaFileRepository, PlaybackSessionRepository, WatchStateRepository};
use streaming::{HlsCache, HLS_PLAYLIST_CONTENT_TYPE, HLS_SEGMENT_CONTENT_TYPE};
use api_types::StreamingSettings;
use storage::StreamingSettingsRepository;
use transcode::{ClientCapabilities, DirectPlayDecision};

use plugin_api::AppState;

use crate::auth::AuthUser;
use crate::error::ApiError;

fn to_api_session(
    session: storage::entities::playback_sessions::Model,
    decision: &DirectPlayDecision,
    state: &AppState,
) -> ApiPlaybackSession {
    let (direct_play, playlist_url) = match decision {
        DirectPlayDecision::DirectPlay => (true, None),
        DirectPlayDecision::Transcode(_) => (
            false,
            Some(format!("/api/v1/playback/sessions/{}/hls/stream.m3u8", session.id)),
        ),
    };
    let _ = state;
    ApiPlaybackSession {
        id: session.id,
        media_item_id: session.media_item_id,
        media_file_id: session.media_file_id,
        incognito: session.incognito,
        direct_play,
        playlist_url,
    }
}

/// Maps the wire-level capability announcement onto `transcode`'s own
/// enums. Unrecognized codec tokens are dropped rather than rejected — a
/// client announcing something this server's `VideoCodec`/`AudioCodec`
/// vocabulary doesn't know about should degrade to "we'll transcode that
/// for you," never to a failed request. Container tokens pass through as
/// free strings since that's exactly how `MediaProbe::container_tokens`
/// compares them.
fn client_caps_from_wire(wire: &api_types::ClientPlaybackCapabilities) -> ClientCapabilities {
    ClientCapabilities {
        supported_video_codecs: wire
            .supported_video_codecs
            .iter()
            .filter_map(|name| transcode::VideoCodec::from_ffprobe_name(name))
            .collect(),
        supported_audio_codecs: wire
            .supported_audio_codecs
            .iter()
            .filter_map(|name| transcode::AudioCodec::from_ffprobe_name(name))
            .collect(),
        supported_containers: wire.supported_containers.clone(),
        max_width: wire.max_width,
        max_height: wire.max_height,
        max_bitrate_kbps: wire.max_bitrate_kbps,
    }
}

/// Clamps what a client *claims* it can play down to what the server's
/// streaming settings *permit* it to be sent. Everything here is a
/// narrowing operation — server policy can only restrict a client, never
/// grant it something it didn't announce, so a client is never handed a
/// stream it can't decode.
///
/// This is the single point where `StreamingSettings` reaches playback.
/// It runs before `DirectPlayDecision::evaluate`, so the resulting
/// direct-play-vs-transcode choice and the chosen transcode profile both
/// already reflect the admin's ceilings.
fn apply_server_policy(mut caps: ClientCapabilities, settings: &StreamingSettings) -> ClientCapabilities {
    /// `min` where `None` on either side means "no limit from that side".
    fn tighter<T: Ord>(client: Option<T>, server: Option<T>) -> Option<T> {
        match (client, server) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    }

    // A `0` ceiling in settings means "unlimited" (the UI's own convention
    // for an empty cap field), not "block everything" — treating it
    // literally would make every file un-playable the moment an admin
    // cleared the box.
    let max_h = (settings.max_quality_height > 0).then_some(settings.max_quality_height as i32);
    let max_kbps = (settings.max_quality_bitrate_kbps > 0).then_some(settings.max_quality_bitrate_kbps as i64);

    caps.max_height = tighter(caps.max_height, max_h);
    caps.max_bitrate_kbps = tighter(caps.max_bitrate_kbps, max_kbps);
    // Width follows from the height ceiling rather than being capped on its
    // own: a height cap is what "1080p max" actually means, and clamping
    // width independently would wrongly force a transcode on legitimately
    // ultrawide content that is already within the height limit. Derived at
    // a generous 21:9 so ultrawide passes but a genuinely oversized frame
    // still trips the check.
    caps.max_width = tighter(caps.max_width, max_h.map(|h| h.saturating_mul(21) / 9));

    // Direct play disabled: drop every container the client claimed, which
    // makes `is_directly_playable`'s container check fail and routes the
    // session through the transcoder. Expressed as a capability narrowing
    // rather than a special case inside the decision logic so there stays
    // exactly one place that decides direct-play-vs-transcode.
    if !settings.direct_play_enabled {
        caps.supported_containers.clear();
    }

    caps
}

/// Applies the server's *encoding* settings to a chosen transcode profile:
/// which hardware encoder to use, and how many audio channels to emit.
///
/// Separate from [`apply_server_policy`] because the two answer different
/// questions at different points — that one narrows what the client may be
/// sent (and therefore whether a transcode happens at all), this one
/// configures the transcode once it's already going to happen.
async fn apply_encode_settings(
    mut profile: transcode::TranscodeProfile,
    settings: &StreamingSettings,
) -> transcode::TranscodeProfile {
    profile.hw_accel = if settings.hardware_acceleration_enabled {
        resolve_hw_accel(settings.hardware_acceleration_method, profile.video_codec).await
    } else {
        None
    };

    // `downmix_to_stereo` is the stronger statement, so it wins over a
    // higher channel ceiling rather than the two fighting. A `0` ceiling
    // means "unlimited", same convention as the resolution/bitrate caps.
    profile.audio_channels = if settings.downmix_to_stereo {
        Some(2)
    } else if settings.max_audio_channels > 0 {
        Some(i32::from(settings.max_audio_channels).min(profile.audio_channels.unwrap_or(i32::MAX)))
    } else {
        profile.audio_channels
    };

    profile
}

/// Resolves the admin's chosen hardware-acceleration method into a concrete
/// encoder, or `None` for software.
///
/// `Auto` means what it says: ask what this machine can actually do and
/// take the best of it (`transcode::best_hw_encoder_for`, which lists
/// ffmpeg's built-in encoders and then *test-encodes* with each candidate,
/// so a backend that was compiled in but has no GPU behind it is rejected).
/// It does not mean "software", and it does not mean "guess".
///
/// An explicitly named backend is honored as given rather than
/// second-guessed — the admin picking `Nvenc` is a deliberate instruction,
/// and quietly substituting something else would hide a real
/// misconfiguration. If that encoder is unusable, ffmpeg fails loudly,
/// which is the correct outcome for an explicit choice.
async fn resolve_hw_accel(
    method: api_types::HardwareAccelMethod,
    codec: transcode::VideoCodec,
) -> Option<transcode::HwAccel> {
    use api_types::HardwareAccelMethod as M;
    Some(match method {
        M::Auto => return transcode::best_hw_encoder_for(codec).await,
        M::None => return None,
        M::Nvenc => transcode::HwAccel::Nvenc,
        M::Qsv => transcode::HwAccel::Qsv,
        M::Vaapi => transcode::HwAccel::Vaapi,
        M::Amf => transcode::HwAccel::Amf,
        M::VideoToolbox => transcode::HwAccel::VideoToolbox,
        M::V4l2m2m => transcode::HwAccel::V4l2m2m,
    })
}

pub async fn start_session(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StartPlaybackSessionRequest>,
) -> Result<Json<ApiPlaybackSession>, ApiError> {
    let file = state
        .storage
        .get_media_file(req.media_file_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("media file {}", req.media_file_id)))?;
    if file.media_item_id != req.media_item_id {
        return Err(ApiError::BadRequest(
            "media_file_id does not belong to media_item_id".to_string(),
        ));
    }

    let path = std::path::PathBuf::from(&file.path);
    let probe = transcode::probe(&path).await?;

    // Honor the client's own capability announcement when it makes one
    // (StreamIt's native desktop player does — it decodes via FFmpeg
    // locally and can direct-play essentially anything, so forcing it
    // through the browser profile below would needlessly transcode every
    // MKV/AVI on the server's CPU). Clients that announce nothing (the
    // browser-hosted web UI, older builds) keep the previous
    // lowest-common-denominator behavior exactly.
    let caps = req
        .capabilities
        .as_ref()
        .map(client_caps_from_wire)
        .unwrap_or_else(ClientCapabilities::broadly_compatible);

    // A client's announcement says what it *can* play; the server's
    // streaming settings say what it's *allowed* to be sent. Applying the
    // server policy here — after the announcement, before the decision —
    // is what makes the admin Streaming settings page actually mean
    // something. Without this the page was purely decorative: every value
    // was stored, validated, and read by nothing.
    let settings = state.storage.get_streaming_settings().await?;
    let caps = apply_server_policy(caps, &settings);

    let (session, decision) = streaming::create_session(
        &state.storage,
        user.user_id,
        req.media_item_id,
        req.media_file_id,
        &probe,
        &caps,
        req.incognito,
    )
    .await?;

    // Transcoding disabled server-side means exactly that: refuse rather
    // than quietly transcode anyway. Reported as a real error the client
    // can show, because the alternative — starting a session that can
    // never produce playable output — looks like a hang to the user.
    if matches!(decision, DirectPlayDecision::Transcode(_)) && !settings.transcoding_enabled {
        return Err(ApiError::BadRequest(format!(
            "This file needs transcoding to play on this client, but transcoding is              disabled in the server's streaming settings. Enable transcoding, or play              it on a client that supports this file directly. (container: {}, video: {}, audio: {})",
            probe.container.as_deref().unwrap_or("unknown"),
            probe.video_codec.as_deref().unwrap_or("none"),
            probe.audio_codec.as_deref().unwrap_or("none"),
        )));
    }

    if let DirectPlayDecision::Transcode(profile) = decision.clone() {
        // The decision picked *what* to transcode to; the server's settings
        // decide *how* it's produced. Applied here rather than inside
        // `pick_profile` because `transcode` has no access to
        // `StreamingSettings` by design (see `apply_server_policy`).
        let profile = apply_encode_settings(profile, &settings).await;
        let cache = HlsCache::new(state.transcode_cache_dir.clone());
        let session_id = session.id;
        tokio::spawn(async move {
            match streaming::HlsPackagingJob::start(&cache, session_id, &path, profile).await {
                Ok(mut job) => {
                    if let Err(err) = job.wait().await {
                        tracing::warn!(session_id = %session_id, error = %err, "HLS transcode job failed");
                    }
                }
                Err(err) => {
                    tracing::warn!(session_id = %session_id, error = %err, "failed to start HLS transcode job");
                }
            }
        });
    }

    Ok(Json(to_api_session(session, &decision, &state)))
}

pub async fn heartbeat(
    user: AuthUser,
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
    Json(req): Json<PlaybackHeartbeatRequest>,
) -> Result<Json<EmptyOk>, ApiError> {
    let session = streaming::heartbeat(&state.storage, session_id, req.position_ms).await?;

    if !session.incognito {
        let duration_ms = state
            .storage
            .get_media_file(session.media_file_id)
            .await?
            .and_then(|f| f.duration_ms);
        state
            .storage
            .record_heartbeat(user.user_id, session.media_item_id, req.position_ms, duration_ms)
            .await?;
    }

    Ok(Json(EmptyOk {}))
}

pub async fn stop_session(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<EmptyOk>, ApiError> {
    streaming::stop_session(&state.storage, session_id).await?;
    Ok(Json(EmptyOk {}))
}

#[derive(serde::Serialize)]
pub struct EmptyOk {}

pub async fn direct_stream(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = state
        .storage
        .get_playback_session(session_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("playback session {session_id}")))?;
    let file = state
        .storage
        .get_media_file(session.media_file_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("media file {}", session.media_file_id)))?;

    let content_type = file
        .container
        .as_deref()
        .map(container_content_type)
        .unwrap_or("application/octet-stream");

    let path = std::path::PathBuf::from(&file.path);
    Ok(streaming::serve_file(&path, &headers, content_type).await?)
}

fn container_content_type(container: &str) -> &'static str {
    if container.contains("mp4") || container.contains("m4a") || container.contains("m4v") {
        "video/mp4"
    } else if container.contains("webm") {
        "video/webm"
    } else if container.contains("matroska") {
        "video/x-matroska"
    } else {
        "application/octet-stream"
    }
}

pub async fn hls_playlist(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let cache = HlsCache::new(state.transcode_cache_dir.clone());
    // ffmpeg only writes the playlist once the first segment(s) are ready;
    // give it a reasonable window before giving up.
    streaming::wait_for_playlist(
        &cache.playlist_path(session_id),
        std::time::Duration::from_secs(20),
        std::time::Duration::from_millis(250),
    )
    .await?;
    let bytes = streaming::read_playlist(&cache, session_id).await?;
    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, HLS_PLAYLIST_CONTENT_TYPE)],
        Body::from(bytes),
    )
        .into_response())
}

pub async fn hls_segment(
    _user: AuthUser,
    State(state): State<AppState>,
    Path((session_id, segment_name)): Path<(Uuid, String)>,
) -> Result<Response, ApiError> {
    let cache = HlsCache::new(state.transcode_cache_dir.clone());
    let bytes = streaming::read_segment(&cache, session_id, &segment_name).await?;
    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, HLS_SEGMENT_CONTENT_TYPE)],
        Body::from(bytes),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use api_types::HardwareAccelMethod;
    use transcode::{AudioCodec, TranscodeProfile, VideoCodec};

    /// Server settings with every gate open and no ceilings — the baseline
    /// a fresh install runs with, where policy should be a no-op.
    fn permissive() -> StreamingSettings {
        StreamingSettings {
            transcoding_enabled: true,
            direct_play_enabled: true,
            hardware_acceleration_enabled: false,
            hardware_acceleration_method: HardwareAccelMethod::Auto,
            max_quality_height: 0,
            max_quality_bitrate_kbps: 0,
            max_audio_channels: 0,
            downmix_to_stereo: false,
            ..StreamingSettings::default()
        }
    }

    fn native_client() -> ClientCapabilities {
        ClientCapabilities {
            supported_video_codecs: vec![VideoCodec::H264, VideoCodec::Hevc],
            supported_audio_codecs: vec![AudioCodec::Aac, AudioCodec::Ac3],
            supported_containers: vec!["matroska".to_string(), "mp4".to_string()],
            max_width: None,
            max_height: None,
            max_bitrate_kbps: None,
        }
    }

    #[test]
    fn unlimited_settings_leave_client_caps_untouched() {
        let caps = apply_server_policy(native_client(), &permissive());
        assert_eq!(caps.max_height, None);
        assert_eq!(caps.max_bitrate_kbps, None);
        assert!(!caps.supported_containers.is_empty());
    }

    /// The headline fix: an admin's ceiling has to actually reach a client
    /// that announced no limit of its own, or the settings page is inert.
    #[test]
    fn server_ceiling_applies_to_an_unlimited_client() {
        let settings = StreamingSettings {
            max_quality_height: 1080,
            max_quality_bitrate_kbps: 8_000,
            ..permissive()
        };
        let caps = apply_server_policy(native_client(), &settings);
        assert_eq!(caps.max_height, Some(1080));
        assert_eq!(caps.max_bitrate_kbps, Some(8_000));
    }

    /// Policy narrows, never widens: a client asking for less than the
    /// server permits keeps its own stricter limit.
    #[test]
    fn stricter_client_limit_wins_over_looser_server_ceiling() {
        let settings = StreamingSettings { max_quality_height: 2160, ..permissive() };
        let caps = ClientCapabilities { max_height: Some(720), ..native_client() };
        assert_eq!(apply_server_policy(caps, &settings).max_height, Some(720));
    }

    #[test]
    fn disabling_direct_play_forces_transcode() {
        let settings = StreamingSettings { direct_play_enabled: false, ..permissive() };
        let caps = apply_server_policy(native_client(), &settings);
        assert!(
            caps.supported_containers.is_empty(),
            "no announced container may survive, or the file would still direct-play"
        );
    }

    #[tokio::test]
    async fn hardware_encoder_is_selected_only_when_enabled() {
        let profile = TranscodeProfile::preset_1080p();

        let off = apply_encode_settings(profile.clone(), &permissive()).await;
        assert_eq!(off.hw_accel, None);

        let on = apply_encode_settings(
            profile,
            &StreamingSettings {
                hardware_acceleration_enabled: true,
                hardware_acceleration_method: HardwareAccelMethod::Nvenc,
                ..permissive()
            },
        )
        .await;
        assert_eq!(on.hw_accel, Some(transcode::HwAccel::Nvenc));
    }

    /// "Auto" resolves against what this machine can really do, so its
    /// result is environment-dependent by design (a box with NVENC gets
    /// NVENC; a box with no usable hardware gets software). What must hold
    /// everywhere is that it never invents a backend ffmpeg would reject:
    /// whatever it picks has to be a real encoder for the target codec.
    #[tokio::test]
    async fn auto_hardware_method_resolves_to_a_usable_encoder_or_software() {
        let profile = TranscodeProfile::preset_1080p();
        let codec = profile.video_codec;
        let on = apply_encode_settings(
            profile,
            &StreamingSettings {
                hardware_acceleration_enabled: true,
                hardware_acceleration_method: HardwareAccelMethod::Auto,
                ..permissive()
            },
        )
        .await;

        match on.hw_accel {
            None => {}
            Some(hw) => assert!(
                hw.encoder_for(codec).is_some(),
                "Auto picked {hw:?}, which has no encoder for {codec:?}"
            ),
        }
    }

    /// An explicitly named backend is honored as given — the admin asked
    /// for it on purpose, and silently substituting something else would
    /// hide a real misconfiguration.
    #[tokio::test]
    async fn explicit_hardware_method_is_honored_verbatim() {
        let on = apply_encode_settings(
            TranscodeProfile::preset_1080p(),
            &StreamingSettings {
                hardware_acceleration_enabled: true,
                hardware_acceleration_method: HardwareAccelMethod::Qsv,
                ..permissive()
            },
        )
        .await;
        assert_eq!(on.hw_accel, Some(transcode::HwAccel::Qsv));
    }

    #[tokio::test]
    async fn downmix_beats_a_higher_channel_ceiling() {
        let out = apply_encode_settings(
            TranscodeProfile::preset_1080p(),
            &StreamingSettings { downmix_to_stereo: true, max_audio_channels: 6, ..permissive() },
        )
        .await;
        assert_eq!(out.audio_channels, Some(2));
    }
}
