//! Shared "start a playback session, then jump straight into the player"
//! helper used by every Play action in the app — the movie detail page, an
//! individual episode row, and a poster-card hover overlay
//! (`components::media_tile`). Fetches the item's `MediaItemDetail` to pick
//! a playable file, calls `POST /playback/sessions`
//! (`client_api::ApiClient::start_playback_session`), then navigates to
//! `Route::Watch` using the *actual* session id the server returned.
//!
//! `pages::watch::WatchPage` has no `GET /playback/sessions/{id}` to resume
//! a session by id (see its own doc comment — the backend never grew one),
//! so the already-started `PlaybackSession` + `MediaItemDetail` are handed
//! off in-memory via [`PlaybackHandoff`] rather than refetched:
//! `WatchPage` consumes it when the session id in the URL matches what's
//! sitting in the handoff, and falls back to its own "fetch by item id,
//! start on click" preplay flow otherwise (a bookmarked/refreshed
//! `/watch/:id` URL, where there's nothing to hand off).

use api_types::{MediaItemDetail, PlaybackSession, StartPlaybackSessionRequest};
use client_api::ApiClient;
use dioxus::prelude::*;
use uuid::Uuid;

use crate::route::Route;

/// What this app announces to the server on `POST /playback/sessions`, so
/// it can decide direct-play vs. transcode against what we can actually
/// decode rather than a lowest-common-denominator browser guess.
///
/// The baseline is everything FFmpeg decodes with no ceiling — the desktop
/// app decodes locally, so it direct-plays MKV/AVI/HEVC/AC3 and friends
/// natively, and announcing that is what stops the server from burning CPU
/// transcoding every non-mp4 file for nothing.
///
/// **`item_id` narrows that baseline by the viewer's own preferences.** A
/// quality/bandwidth cap set on `/settings`, or on this one title's gear
/// panel, is announced as `max_height`/`max_bitrate_kbps`; a cap the viewer
/// hasn't set is announced as "no cap" so the *server's* ceiling still
/// applies (`crate::client_prefs`'s module doc explains why the client
/// deliberately doesn't fold the server's own defaults in here). Announcing
/// unlimited unconditionally — which this did before those preferences
/// existed — made every cap in the UI a decoration.
///
/// Preferences are read from disk per call rather than cached in a signal:
/// this runs once per playback session (not per frame), the file is a few
/// hundred bytes, and a cache would have to be invalidated from three
/// different screens that can each change it.
///
/// Target-split only in where the preferences come from. The wasm32 build
/// has no player and no preferences file, so it announces the same
/// unrestricted baseline it always did; nothing there ever reaches a real
/// decision, since `pages::watch` on that target is a "playback happens in
/// the app" notice.
pub fn client_capabilities(item_id: Option<Uuid>) -> Option<api_types::ClientPlaybackCapabilities> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = item_id;
        Some(api_types::ClientPlaybackCapabilities::native_desktop())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let prefs = crate::client_prefs::load();
        let item_id = item_id.map(|id| id.to_string());
        let merged = crate::client_prefs::merged_for_item(&prefs, item_id.as_deref());
        Some(crate::client_prefs::capabilities(&merged))
    }
}

#[derive(Clone)]
pub struct PendingPlayback {
    pub session: PlaybackSession,
    pub item: MediaItemDetail,
}

/// Provided once at the app root (`app::App`, alongside `AuthContext`) and
/// read from anywhere in the tree via [`use_playback_handoff`].
pub type PlaybackHandoff = Signal<Option<PendingPlayback>>;

pub fn use_provide_playback_handoff() -> PlaybackHandoff {
    use_context_provider(|| Signal::new(None::<PendingPlayback>))
}

pub fn use_playback_handoff() -> PlaybackHandoff {
    use_context::<PlaybackHandoff>()
}

/// Starts a playback session for `item_id` and navigates to the player.
/// Shared by every Play action in the app — see this module's doc comment.
///
/// `item_id` is a movie id, or an individual episode id (never a show/season
/// id — nothing in this app renders a Play affordance at that level).
pub async fn start_playback_and_navigate(
    client: &ApiClient,
    item_id: Uuid,
    mut handoff: PlaybackHandoff,
    nav: &dioxus_router::Navigator,
) -> Result<(), String> {
    let detail = client.get_item(item_id).await.map_err(|err| err.to_string())?;
    let file = detail
        .files
        .iter()
        .find(|f| f.is_primary)
        .or_else(|| detail.files.first())
        .cloned()
        .ok_or_else(|| "This item has no playable file.".to_string())?;

    let request = StartPlaybackSessionRequest {
        media_item_id: detail.item.id,
        media_file_id: file.id,
        incognito: false,
        capabilities: client_capabilities(Some(detail.item.id)),
    };
    let session = client
        .start_playback_session(&request)
        .await
        .map_err(|err| err.to_string())?;

    let session_id = session.id;
    handoff.set(Some(PendingPlayback { session, item: detail }));
    let _ = nav.push(Route::Watch { session_id: session_id.to_string() });
    Ok(())
}
