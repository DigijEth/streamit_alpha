//! Playback session lifecycle (create/heartbeat/stop), backed by
//! `storage::PlaybackSessionRepository`. This is the `streaming` crate's
//! side of `POST /playback/sessions` from PHASE1_DESIGN.md's HTTP API
//! surface: given a probed file and a client's capability announcement,
//! run `transcode::DirectPlayDecision::evaluate`, persist the outcome, and
//! track the session through heartbeats to stop.

use storage::entities::playback_sessions;
use storage::{PlaybackSessionRepository, StorageError, StreamitStorage};
use transcode::{ClientCapabilities, DirectPlayDecision, MediaProbe};
use uuid::Uuid;

use crate::error::{Result, StreamingError};

/// `playback_sessions.decision` value for a direct-play session.
pub const DECISION_DIRECT_PLAY: &str = "direct_play";
/// `playback_sessions.decision` value for a transcoded session.
pub const DECISION_TRANSCODE: &str = "transcode";

/// Creates a playback session for `media_item_id`/`media_file_id`: runs
/// [`DirectPlayDecision::evaluate`] against `probe`/`caps` and persists the
/// outcome via `storage::PlaybackSessionRepository`.
///
/// Per PHASE1_DESIGN.md's "Incognito session" note, `incognito` only ever
/// gates `watch_state` writes (owned by `storage::WatchStateRepository`,
/// not this crate/function) — the session row itself is always
/// created/tracked normally, incognito or not, so heartbeat/stop still
/// work and the session can still be reaped if abandoned.
pub async fn create_session(
    storage: &StreamitStorage,
    user_id: Uuid,
    media_item_id: Uuid,
    media_file_id: Uuid,
    probe: &MediaProbe,
    caps: &ClientCapabilities,
    incognito: bool,
) -> Result<(playback_sessions::Model, DirectPlayDecision)> {
    let decision = DirectPlayDecision::evaluate(probe, caps);
    let (decision_kind, profile_name) = match &decision {
        DirectPlayDecision::DirectPlay => (DECISION_DIRECT_PLAY, None),
        DirectPlayDecision::Transcode(profile) => {
            (DECISION_TRANSCODE, Some(profile.name.as_str()))
        }
    };

    let session = storage
        .create_playback_session(
            user_id,
            media_item_id,
            media_file_id,
            decision_kind,
            profile_name,
            incognito,
        )
        .await?;

    Ok((session, decision))
}

/// Playback heartbeat: bumps the session's `last_heartbeat_at` liveness
/// stamp and tracked position. Callers separately drive
/// `storage::WatchStateRepository::record_heartbeat` for per-user
/// watched/continue-watching state (skipped entirely for incognito
/// sessions per the design doc) — this only updates the session's own
/// bookkeeping, which is tracked regardless of incognito.
pub async fn heartbeat(
    storage: &StreamitStorage,
    session_id: Uuid,
    position_ms: i64,
) -> Result<playback_sessions::Model> {
    map_not_found(
        storage
            .heartbeat_playback_session(session_id, position_ms)
            .await,
        session_id,
    )
}

/// Ends a playback session (client stopped/closed the player, or the
/// session was reaped as stale by [`list_stale_sessions`]). Idempotent at
/// the storage layer: stopping an already-stopped session just re-stamps
/// `stopped_at`.
pub async fn stop_session(
    storage: &StreamitStorage,
    session_id: Uuid,
) -> Result<playback_sessions::Model> {
    map_not_found(storage.stop_playback_session(session_id).await, session_id)
}

/// `status = 'active'` sessions with no heartbeat more recently than
/// `stale_after` — a client that crashed or lost connectivity without
/// calling stop. A caller (typically a periodic task alongside
/// [`crate::cache::spawn_eviction_loop`]) can [`stop_session`] each of
/// these to free up any associated transcode resources.
pub async fn list_stale_sessions(
    storage: &StreamitStorage,
    stale_after: time::Duration,
) -> Result<Vec<playback_sessions::Model>> {
    Ok(storage.list_stale_playback_sessions(stale_after).await?)
}

fn map_not_found<T>(
    result: std::result::Result<T, StorageError>,
    session_id: Uuid,
) -> Result<T> {
    result.map_err(|err| match err {
        StorageError::NotFound(_) => StreamingError::SessionNotFound(session_id),
        other => StreamingError::Storage(other),
    })
}
