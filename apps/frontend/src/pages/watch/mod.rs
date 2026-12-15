//! `/watch/:sessionId` — the native desktop player.
//!
//! **Playback is desktop-app only.** The browser-hosted web admin UI the
//! server serves still exists for library/settings/metadata management,
//! but it does not play media: its former `<video>`+`hls.js` player (and
//! the browser-only WebXR stereo mode that went with it) was deleted
//! outright rather than left dual-maintained, which is what removed the
//! last JavaScript dependency from this project. On wasm32 this route
//! resolves to a short "use the desktop app" notice (bottom of this file)
//! so the router's shape stays identical across both targets — deleting
//! the route itself on one target only invites the exact
//! route-table-corruption class of bug that has bitten this file before.
//!
//! Everything below the desktop banner is the real player: demux/decode/
//! AV-sync via `streamit-media-player` (FFmpeg FFI, D3D11VA hardware decode
//! with software fallback), GDI presentation into an owned overlay window
//! (`native_player`), native OpenXR stereo output for physical headsets
//! (`xr_native`), Skip Intro/Recap, autoplay Up Next, trickplay scrub
//! preview, track/chapter/volume/subtitle controls, and an incognito
//! toggle.
//!
//! **Route-param dual meaning:** the dynamic segment is spelled
//! `session_id` end to end (`route.rs`'s `Route::Watch { session_id }`),
//! and every Play affordance in the app (`pages::item_detail`,
//! `pages::item_detail::episodes`, `components::media_tile`, all via
//! `crate::playback`) really does start a session first and navigate here
//! with the *real* session id it got back. But there's still no
//! `GET /playback/sessions/{id}` to resume one by id from a bare URL
//! (`client-api`'s `playback` module only has start/heartbeat/stop) — so a
//! real session can only be *played*, not *fetched*, here.
//! `crate::playback::PlaybackHandoff` bridges the gap: the caller that
//! started the session hands the already-fetched `PlaybackSession` +
//! `MediaItemDetail` straight to this page in memory instead of this page
//! trying to look either up by the id alone. When the handoff is empty or
//! stale (a bookmarked/refreshed `/watch/:id` URL, or a mismatched id),
//! this page falls back to treating the segment as a *media item id*,
//! fetching that item, and starting the session itself from its own
//! preplay screen.

// All desktop-only now that the browser build has no player: these were
// shared with the deleted wasm32 player, and leaving them ungated would
// compile a moduleful of dead code into the web bundle for nothing.
#[cfg(not(target_arch = "wasm32"))]
mod native_player;
#[cfg(not(target_arch = "wasm32"))]
mod skip_segments;
#[cfg(not(target_arch = "wasm32"))]
mod stereo_mode;
#[cfg(not(target_arch = "wasm32"))]
mod trickplay;
#[cfg(not(target_arch = "wasm32"))]
mod up_next;
#[cfg(not(target_arch = "wasm32"))]
mod xr_native;

use dioxus::prelude::*;

/// wasm32 stand-in for the real player below — see this module's doc
/// comment for why the route still exists on a target that can't play
/// anything.
#[cfg(target_arch = "wasm32")]
#[component]
pub fn WatchPage(session_id: String) -> Element {
    let _ = session_id;
    rsx! {
        div { class: "page page-watch",
            div { class: "watch-preplay",
                h1 { "Playback happens in the StreamIt app" }
                p {
                    "This browser view manages your libraries and settings. \
                     To watch something, open the StreamIt desktop app."
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use api_types::{PlaybackHeartbeatRequest, SkipSegmentType, StartPlaybackSessionRequest};
#[cfg(not(target_arch = "wasm32"))]
use client_api::ApiClient;
#[cfg(not(target_arch = "wasm32"))]
use stereo_mode::{StereoModeControls, StereoPlaybackMode};

#[cfg(not(target_arch = "wasm32"))]
use crate::auth::use_auth;
#[cfg(not(target_arch = "wasm32"))]
use crate::playback::use_playback_handoff;
#[cfg(not(target_arch = "wasm32"))]
use crate::route::Route;

#[cfg(not(target_arch = "wasm32"))]
use dioxus::desktop::tao::window::Fullscreen;
#[cfg(not(target_arch = "wasm32"))]
use native_player::NativePlayer;
#[cfg(not(target_arch = "wasm32"))]
use skip_segments::{active_segment, skip_label};
#[cfg(not(target_arch = "wasm32"))]
use streamit_media_player::{Chapter, Player, TrackInfo, TrackKind};
#[cfg(not(target_arch = "wasm32"))]
use trickplay::{sprite_sheet_image_url, TrickplayPreview};
#[cfg(not(target_arch = "wasm32"))]
use up_next::UpNextToast;
#[cfg(not(target_arch = "wasm32"))]
use xr_native::{NativeXrSession, XrSessionState};

#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL_MS: u64 = 250;
#[cfg(not(target_arch = "wasm32"))]
const HEARTBEAT_INTERVAL_MS: i64 = 10_000;
#[cfg(not(target_arch = "wasm32"))]
const UP_NEXT_COUNTDOWN_SECONDS: i32 = 15;
#[cfg(not(target_arch = "wasm32"))]
const UP_NEXT_END_OF_FILE_WINDOW_MS: i64 = 15_000;
/// How often the "View in XR" present tick pumps OpenXR's event queue and
/// (once a session is `Running`) submits the latest decoded frame — separate
/// from `native_player.rs`'s own 2D present thread (which keeps running the
/// whole time, per this file's module doc comment: XR presentation is
/// "alongside, not instead of" the 2D window). 20ms (~50Hz) rather than
/// that thread's 16ms since this loop runs on the UI task executor
/// (`spawn`, not a dedicated OS thread) alongside every other `use_effect`
/// task on the same executor.
#[cfg(not(target_arch = "wasm32"))]
const XR_PRESENT_INTERVAL_MS: u64 = 20;

#[cfg(not(target_arch = "wasm32"))]
#[component]
pub fn WatchPage(session_id: String) -> Element {
    let auth = use_auth();
    let nav = use_navigator();
    let mut handoff = use_playback_handoff();
    let desktop_window = dioxus::desktop::use_window();

    let initial_pending = use_hook(|| {
        let pending = handoff.peek().clone();
        if pending.as_ref().is_some_and(|p| p.session.id.to_string() == session_id) {
            handoff.set(None);
            pending
        } else {
            None
        }
    });
    let item_id = initial_pending
        .as_ref()
        .map(|p| p.item.item.id.to_string())
        .unwrap_or(session_id);

    use_effect(move || {
        if !auth.is_authenticated() {
            nav.replace(Route::Login {});
        }
    });

    let seeded_item = initial_pending.as_ref().map(|p| p.item.clone());
    let item = use_resource({
        let item_id = item_id.clone();
        move || {
            let item_id = item_id.clone();
            let seeded_item = seeded_item.clone();
            let client = auth.client;
            async move {
                if let Some(detail) = seeded_item {
                    return Ok(detail);
                }
                client.read().clone().get_item(&item_id).await
            }
        }
    });

    let mut incognito_choice = use_signal(|| false);
    let mut session = use_signal(|| initial_pending.as_ref().map(|p| p.session.clone()));
    let mut starting = use_signal(|| false);
    let mut start_error = use_signal(|| None::<String>);

    let mut stereo_mode_sig = use_signal(stereo_mode::load);
    let mut paused = use_signal(|| false);

    // ---- track/chapter/volume/subtitle UI state --------------------------
    // `audio_tracks`/`subtitle_tracks`/`chapters_list` are populated once,
    // right after `NativePlayer::new` succeeds (see the attach effect below)
    // — `Player::tracks`/`chapters` are themselves fixed at open time, so
    // there's nothing to refresh later. `selected_audio`/`selected_subtitle`
    // track only what *this UI* has explicitly picked, starting at `None`:
    // the engine has no "which audio stream did decode.rs's best-stream pick
    // land on" getter to seed an initial highlight from (see this
    // workflow's final report), so an unhighlighted picker until the viewer
    // picks something is the honest state rather than a guessed default.
    // `selected_subtitle = None` is accurate as a default, though — no
    // subtitle track is ever auto-selected (`decode.rs`'s own documented
    // "subtitles off by default" behavior).
    let mut audio_tracks = use_signal(Vec::<TrackInfo>::new);
    let mut subtitle_tracks = use_signal(Vec::<TrackInfo>::new);
    let mut chapters_list = use_signal(Vec::<Chapter>::new);
    let mut selected_audio = use_signal(|| None::<usize>);
    let mut selected_subtitle = use_signal(|| None::<usize>);
    let mut volume = use_signal(|| 1.0f32);
    let mut subtitle_cue_text = use_signal(|| None::<String>);
    // Real OS-level fullscreen (the whole app window goes borderless and
    // covers the monitor), not just an in-page "expand the video" layout
    // trick — mirrors what a Play/Pause-style hardware button does in
    // VLC/YouTube. The video overlay window itself needs no special
    // handling for this: entering/exiting fullscreen changes the main
    // window's `inner_position()`/size, which the existing bounds-sync
    // poll loop already picks up and re-applies next tick.
    let mut fullscreen = use_signal(|| false);

    // ---- native OpenXR "View in XR" session -------------------------------
    // `is_supported()` loads `openxr_loader.dll` and probes for a real HMD
    // system, then tears everything back down — cheap enough (and this
    // page's whole lifetime is "one playback session") to run once via
    // `use_hook` rather than re-checking on every render, same rationale as
    // the wasm32 player's own one-shot `use_resource` feature-detect.
    let xr_supported = use_hook(NativeXrSession::is_supported);
    let xr_session: Rc<RefCell<Option<NativeXrSession>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut xr_active = use_signal(|| false);
    let mut xr_error = use_signal(|| None::<String>);

    let mut start_playback = move || {
        let Some(Ok(detail)) = item.read().clone() else {
            return;
        };
        let Some(file) = detail
            .files
            .iter()
            .find(|f| f.is_primary)
            .or_else(|| detail.files.first())
            .cloned()
        else {
            start_error.set(Some("This item has no playable file.".to_string()));
            return;
        };

        let incognito = *incognito_choice.read();
        let client = auth.client.read().clone();
        let media_item_id = detail.item.id;
        starting.set(true);
        start_error.set(None);
        spawn(async move {
            let request = StartPlaybackSessionRequest {
                media_item_id,
                media_file_id: file.id,
                incognito,
                capabilities: crate::playback::client_capabilities(Some(media_item_id)),
            };
            match client.start_playback_session(&request).await {
                Ok(new_session) => {
                    session.set(Some(new_session));
                    starting.set(false);
                }
                Err(err) => {
                    start_error.set(Some(err.to_string()));
                    starting.set(false);
                }
            }
        });
    };

    let mut skip_segments_list = use_signal(Vec::new);
    let mut trickplay_sprite = use_signal(|| None);
    let mut duration_ms = use_signal(|| 0i64);

    use_effect(move || {
        let Some(Ok(detail)) = item.read().clone() else {
            return;
        };
        if let Some(file) = detail
            .files
            .iter()
            .find(|f| f.is_primary)
            .or_else(|| detail.files.first())
        {
            if let Some(d) = file.duration_ms {
                duration_ms.set(d);
            }
        }

        let client = auth.client.read().clone();
        let media_item_id = detail.item.id;
        spawn(async move {
            let (skip_segments_res, trickplay_res) = futures::join!(
                client.get_skip_segments(media_item_id),
                client.trickplay(media_item_id),
            );
            if let Ok(resp) = skip_segments_res {
                skip_segments_list.set(resp.segments);
            }
            if let Ok(resp) = trickplay_res {
                trickplay_sprite.set(resp.sprite);
            }
        });
    });

    // ---- native player attach + bounds/position/heartbeat loop ----------
    let mut current_time_ms = use_signal(|| 0i64);
    let player: Rc<RefCell<Option<NativePlayer>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let video_slot: Rc<RefCell<Option<Rc<MountedData>>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let loop_active: Rc<Cell<bool>> = use_hook(|| Rc::new(Cell::new(true)));
    let stop_target: Rc<RefCell<Option<(ApiClient, uuid::Uuid)>>> = use_hook(|| Rc::new(RefCell::new(None)));

    use_effect({
        let player = player.clone();
        let video_slot = video_slot.clone();
        let loop_active = loop_active.clone();
        let stop_target = stop_target.clone();
        let desktop_window = desktop_window.clone();
        move || {
            let Some(active_session) = session.read().clone() else {
                return;
            };
            let client = auth.client.read().clone();
            let token = auth.session_token.read().clone();
            let stereo_left_eye = *stereo_mode_sig.read() == StereoPlaybackMode::LeftEye;

            *stop_target.borrow_mut() = Some((client.clone(), active_session.id));

            let player = player.clone();
            let video_slot = video_slot.clone();
            let loop_active = loop_active.clone();
            let desktop_window = desktop_window.clone();

            spawn(async move {
                let Some(hwnd) = native_player::main_window_hwnd(&*desktop_window.window) else {
                    log_desktop_player_error("streamit: couldn't resolve the native window handle");
                    return;
                };

                let stream_url = if active_session.direct_play {
                    client.direct_stream_url(active_session.id)
                } else if let Some(playlist_url) = active_session.playlist_url.clone() {
                    playlist_url
                } else {
                    log_desktop_player_error("streamit: session has neither a direct-play nor an HLS URL");
                    return;
                };
                let auth_header = token.as_deref().map(|t| format!("Authorization: Bearer {t}"));

                // Unlike the old mpv `loadfile` (fire-and-forget: mpv opens
                // the stream on its own internal thread), `Player::open`
                // *blocks the calling thread* until the decode thread has
                // actually opened the input — a slow HTTP/HLS handshake can
                // take real wall-clock time. Running that inline on this
                // task would stall the whole executor this `spawn` runs
                // on for as long as that takes, which — since Dioxus
                // desktop drives rendering/event handling from that same
                // executor — would freeze the entire UI, not just this
                // page. `spawn_blocking` moves just that blocking open to a
                // worker thread; the returned `Player` (unlike
                // `NativePlayer`) really is `Send` — no window handle in
                // it, just a command channel + shared atomics/mutexes + a
                // `JoinHandle` — so this is a plain, ordinary
                // spawn-and-await, no unsafe handle-smuggling needed. The
                // window/present-thread half (`NativePlayer::attach`) stays
                // on this task, cheap and synchronous exactly like the old
                // mpv `Mpv::with_initializer` call was.
                let base_url = client.base_url().to_string();
                let direct_play = active_session.direct_play;
                let open_result = tokio::task::spawn_blocking(move || {
                    open_player(stream_url, auth_header, &base_url, direct_play)
                })
                .await;

                let opened_player = match open_result {
                    Ok(Ok(opened_player)) => opened_player,
                    Ok(Err(err)) => {
                        log_desktop_player_error(&format!("streamit: native player open failed: {err}"));
                        return;
                    }
                    Err(join_err) => {
                        log_desktop_player_error(&format!("streamit: native player open task panicked: {join_err}"));
                        return;
                    }
                };

                let new_player = match NativePlayer::attach(hwnd, opened_player) {
                    Ok(new_player) => new_player,
                    Err(err) => {
                        log_desktop_player_error(&format!("streamit: native player attach failed: {err}"));
                        return;
                    }
                };

                if stereo_left_eye {
                    new_player.set_left_eye_crop(true);
                }
                let all_tracks = new_player.tracks();
                audio_tracks.set(all_tracks.iter().filter(|t| t.kind == TrackKind::Audio).cloned().collect());
                subtitle_tracks.set(all_tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).cloned().collect());
                chapters_list.set(new_player.chapters());

                // ---- apply this viewer's language preferences ------------
                // The engine picks a "best" audio stream of its own at open
                // time and never auto-selects a subtitle track (`decode.rs`'s
                // documented behaviour), so this is where a preferred
                // language actually takes effect — the capability
                // announcement on `POST /playback/sessions` carries quality
                // caps, not language, because the server has no field for
                // one. Both pickers are updated alongside the engine so the
                // UI shows what is actually playing rather than an
                // unhighlighted control.
                //
                // Known gap, deliberate: a preference left on "use server
                // default" cannot be honoured here. Reading the server's
                // defaults needs `GET /admin/settings/streaming`, which is
                // admin-gated and would `403` for an ordinary profile
                // mid-playback. So an *inherited* subtitle preference leaves
                // the engine's own "subtitles off" behaviour in place, and
                // only an explicit client-side choice changes it. Closing
                // that gap needs a non-admin read of the streaming defaults
                // on the server side; there is nothing this file can do
                // about it alone.
                let prefs = crate::client_prefs::load();
                let item_key = active_session.media_item_id.to_string();
                let merged = crate::client_prefs::merged_for_item(&prefs, Some(item_key.as_str()));

                let by_kind = |kind: TrackKind| -> Vec<(usize, Option<String>)> {
                    all_tracks
                        .iter()
                        .filter(|t| t.kind == kind)
                        .map(|t| (t.index, t.language.clone()))
                        .collect()
                };

                if let Some(language) =
                    merged.audio_language.as_deref().filter(|l| !l.is_empty())
                {
                    if let Some(index) = crate::client_prefs::pick_language_track(
                        &by_kind(TrackKind::Audio),
                        language,
                    ) {
                        new_player.select_audio_track(index);
                        selected_audio.set(Some(index));
                    }
                }

                if merged.subtitles_enabled == Some(true) {
                    let candidates = by_kind(TrackKind::Subtitle);
                    // "Subtitles on, no language preference" means the first
                    // track the file offers — the alternative (leaving them
                    // off because no language matched) would silently ignore
                    // the setting the viewer did make.
                    let chosen = match merged
                        .subtitle_language
                        .as_deref()
                        .filter(|l| !l.is_empty())
                    {
                        Some(language) => {
                            crate::client_prefs::pick_language_track(&candidates, language)
                        }
                        None => candidates.first().map(|(index, _)| *index),
                    };
                    if let Some(index) = chosen {
                        new_player.select_subtitle_track(Some(index));
                        selected_subtitle.set(Some(index));
                    }
                }

                *player.borrow_mut() = Some(new_player);

                let mut since_heartbeat = 0i64;
                while loop_active.get() {
                    tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
                    if !loop_active.get() {
                        break;
                    }

                    let mounted = video_slot.borrow().clone();
                    if let Some(mounted) = mounted {
                        if let Ok(rect) = mounted.get_client_rect().await {
                            if let Some(p) = player.borrow().as_ref() {
                                // `get_client_rect()` is in logical/CSS
                                // pixels relative to the webview's own
                                // viewport; the overlay window needs
                                // absolute *physical* screen pixels (see
                                // native_player.rs's doc comment on why
                                // it's a top-level window, not a child) —
                                // `inner_position()` is the window's client
                                // area's screen origin in physical pixels,
                                // so scaling the rect by `scale_factor()`
                                // before adding that origin converts both
                                // halves into the same physical-pixel space.
                                let scale = desktop_window.window.scale_factor();
                                let origin = desktop_window.window.inner_position().unwrap_or_default();
                                p.set_bounds(
                                    origin.x + (rect.origin.x * scale).round() as i32,
                                    origin.y + (rect.origin.y * scale).round() as i32,
                                    (rect.size.width * scale).round() as i32,
                                    (rect.size.height * scale).round() as i32,
                                );
                            }
                        }
                    }

                    let (pos_secs, dur_secs, cue) = {
                        let guard = player.borrow();
                        match guard.as_ref() {
                            Some(p) => (p.position_secs(), p.duration_secs(), p.current_subtitle_cue()),
                            None => continue,
                        }
                    };

                    let t_ms = (pos_secs * 1000.0) as i64;
                    current_time_ms.set(t_ms);
                    subtitle_cue_text.set(cue);
                    since_heartbeat += POLL_INTERVAL_MS as i64;
                    if since_heartbeat >= HEARTBEAT_INTERVAL_MS {
                        since_heartbeat = 0;
                        let _ = client
                            .playback_heartbeat(
                                active_session.id,
                                &PlaybackHeartbeatRequest { position_ms: t_ms },
                            )
                            .await;
                    }
                    if dur_secs > 0.0 {
                        duration_ms.set((dur_secs * 1000.0) as i64);
                    }
                }
            });
        }
    });

    // Runs only while `xr_active` is true — pumps OpenXR's event queue and
    // (once the session reaches `Running`) submits the latest decoded frame
    // every tick, alongside `native_player.rs`'s own always-running 2D
    // present thread, not instead of it (see this module's doc comment).
    // `poll_events` must be called every tick regardless of whether a frame
    // is ready — it's the only place `xrBeginSession`/session-state
    // transitions happen (see `xr_native`'s own doc comment) — so this loop
    // runs it unconditionally each iteration rather than only when
    // presenting.
    use_effect({
        let player = player.clone();
        let xr_session = xr_session.clone();
        move || {
            if !*xr_active.read() {
                return;
            }
            let player = player.clone();
            let xr_session = xr_session.clone();
            spawn(async move {
                loop {
                    if !*xr_active.read() {
                        break;
                    }
                    let state = {
                        let mut guard = xr_session.borrow_mut();
                        guard.as_mut().map(|s| s.poll_events())
                    };
                    match state {
                        Some(XrSessionState::Running) => {
                            let frame = player.borrow().as_ref().and_then(|p| p.latest_frame());
                            if let Some(frame) = frame {
                                if let Some(s) = xr_session.borrow_mut().as_mut() {
                                    if let Err(err) = s.present_stereo_frame(&frame) {
                                        log_desktop_player_error(&format!("streamit: XR present failed: {err}"));
                                    }
                                }
                            }
                        }
                        Some(XrSessionState::UserRequestedExit) | Some(XrSessionState::Lost) => {
                            xr_session.borrow_mut().take();
                            xr_active.set(false);
                            break;
                        }
                        // The player unmounted/tore down the session out
                        // from under this loop (e.g. the "View in XR"
                        // button was clicked again) — nothing left to pump.
                        None => break,
                    }
                    tokio::time::sleep(Duration::from_millis(XR_PRESENT_INTERVAL_MS)).await;
                }
            });
        }
    });

    use_drop({
        let player = player.clone();
        let loop_active = loop_active.clone();
        let stop_target = stop_target.clone();
        let xr_session = xr_session.clone();
        move || {
            loop_active.set(false);
            player.borrow_mut().take();
            xr_session.borrow_mut().take();
            if let Some((client, session_id)) = stop_target.borrow_mut().take() {
                spawn(async move {
                    let _ = client.stop_playback_session(session_id).await;
                });
            }
        }
    });

    // ---- Up Next -----------------------------------------------------
    let mut up_next_visible = use_signal(|| false);
    let mut up_next_dismissed = use_signal(|| false);
    let mut up_next_seconds_left = use_signal(|| UP_NEXT_COUNTDOWN_SECONDS);
    let mut next_item_summary = use_signal(|| None);
    let mut next_item_fetch_started = use_signal(|| false);

    use_effect(move || {
        let t = *current_time_ms.read();
        let dur = *duration_ms.read();
        if session.read().is_none() || *up_next_dismissed.read() || *up_next_visible.read() {
            return;
        }

        let segments = skip_segments_list.read();
        let hit_credits = active_segment(&segments, t, &[SkipSegmentType::Credits]).is_some();
        let has_credits_segment = segments
            .iter()
            .any(|s| s.segment_type == SkipSegmentType::Credits);
        drop(segments);
        let near_eof = dur > 0 && !has_credits_segment && (dur - t) <= UP_NEXT_END_OF_FILE_WINDOW_MS && t > 0;

        if !hit_credits && !near_eof {
            return;
        }

        up_next_visible.set(true);
        up_next_seconds_left.set(UP_NEXT_COUNTDOWN_SECONDS);

        if !*next_item_fetch_started.read() {
            next_item_fetch_started.set(true);
            let Some(Ok(detail)) = item.read().clone() else {
                return;
            };
            let client = auth.client.read().clone();
            let media_item_id = detail.item.id;
            spawn(async move {
                if let Ok(resp) = client.next_item(media_item_id).await {
                    next_item_summary.set(resp.next_item);
                }
            });
        }
    });

    let mut advance_to_next = move || {
        up_next_visible.set(false);
        if let Some(next) = next_item_summary.read().clone() {
            nav.push(Route::Watch {
                session_id: next.id.to_string(),
            });
        }
    };

    use_effect(move || {
        if !*up_next_visible.read() {
            return;
        }
        spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                if !*up_next_visible.read() {
                    break;
                }
                let remaining = *up_next_seconds_left.read() - 1;
                if remaining <= 0 {
                    advance_to_next();
                    break;
                }
                up_next_seconds_left.set(remaining);
            }
        });
    });

    // ---- trickplay hover state -----------------------------------------
    let mut hover_time_ms = use_signal(|| None::<i64>);
    let mut hover_left_percent = use_signal(|| 0.0f64);
    let scrubbar_slot: Rc<RefCell<Option<Rc<MountedData>>>> = use_hook(|| Rc::new(RefCell::new(None)));

    let seek_to = {
        let player = player.clone();
        move |fraction: f64| {
            let dur = *duration_ms.read();
            if dur <= 0 {
                return;
            }
            let t_ms = (fraction * dur as f64) as i64;
            if let Some(p) = player.borrow().as_ref() {
                p.seek_absolute(t_ms as f64 / 1000.0);
            }
            current_time_ms.set(t_ms);
        }
    };

    // `evt`'s x-coordinate as a 0.0-1.0 fraction of the scrub bar's current
    // on-screen width — the desktop equivalent of the wasm32 player's
    // `scrub_fraction_from_event` (which used `getBoundingClientRect()`
    // directly); here the width comes from the `MountedData` captured on
    // the scrub bar's `onmounted`.
    let scrub_fraction = {
        let scrubbar_slot = scrubbar_slot.clone();
        move |x: f64| {
            let scrubbar_slot = scrubbar_slot.clone();
            async move {
                let mounted = scrubbar_slot.borrow().clone()?;
                let rect = mounted.get_client_rect().await.ok()?;
                if rect.size.width <= 0.0 {
                    return None;
                }
                Some((x / rect.size.width).clamp(0.0, 1.0))
            }
        }
    };

    let progress_percent = {
        let dur = *duration_ms.read();
        if dur > 0 {
            (*current_time_ms.read() as f64 / dur as f64 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    };

    if !auth.is_authenticated() {
        return rsx! { Fragment {} };
    }

    rsx! {
        div { class: "page page-watch",
            match item.read().clone() {
                None => rsx! { div { class: "watch-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    div { class: "watch-error form-error", role: "alert",
                        "Couldn't load this title: {err}"
                    }
                },
                Some(Ok(detail)) => {
                    let title = detail.item.title.clone();
                    let item_uuid = detail.item.id;

                    let playing_file = session
                        .read()
                        .as_ref()
                        .and_then(|active| detail.files.iter().find(|f| f.id == active.media_file_id).cloned());
                    let stereo_format = playing_file.as_ref().and_then(|f| f.stereo_format);
                    // Drives `.watch-video-native-slot`'s `--native-video-aspect`
                    // (see styles.css) so the native player's otherwise-empty
                    // `<div>` gets a real height instead of collapsing to ~0px —
                    // full frame aspect ratio, not halved like the stereo-crop
                    // wrap's own `--stereo-eye-aspect` below.
                    let native_video_style = match (
                        playing_file.as_ref().and_then(|f| f.width),
                        playing_file.as_ref().and_then(|f| f.height),
                    ) {
                        (Some(w), Some(h)) if w > 0 && h > 0 => format!("--native-video-aspect: {w} / {h};"),
                        _ => String::new(),
                    };

                    rsx! {
                        if session.read().is_none() {
                            div { class: "watch-preplay",
                                h1 { "{title}" }

                                if let Some(msg) = start_error.read().as_ref() {
                                    div { class: "form-error", role: "alert", "{msg}" }
                                }

                                label { class: "watch-incognito-toggle",
                                    input {
                                        r#type: "checkbox",
                                        checked: *incognito_choice.read(),
                                        oninput: move |evt| incognito_choice.set(evt.value() == "true"),
                                    }
                                    " Incognito mode — this session won't be recorded (no watch history, no Continue Watching row)."
                                }

                                button {
                                    r#type: "button",
                                    disabled: *starting.read(),
                                    onclick: move |_| start_playback(),
                                    {if *starting.read() { "Starting…" } else { "Play" }}
                                }
                            }
                        } else if session.read().is_some() {
                            div {
                                // `watch-player-native` scopes the edge-to-edge/
                                // centered-16:9/fullscreen layout rules (see
                                // styles.css) to the desktop player only —
                                // `watch-player` alone is shared with the
                                // wasm32 web player above and stays exactly as
                                // it already was for that build.
                                class: if *fullscreen.read() { "watch-player watch-player-native fullscreen" } else { "watch-player watch-player-native" },

                                // Deliberately a normal in-flow row *above* the
                                // video, not a `position: absolute` overlay on
                                // top of it (the way the Netflix reference's
                                // back chevron sits over the video pixels) —
                                // see this file's own module doc comment /
                                // `native_player.rs`: the video area is a real
                                // opaque top-level OS window layered on top of
                                // the webview, so anything DOM that needs to
                                // stay clickable has to live outside the
                                // screen rect that window occupies. Putting it
                                // in-flow above the video (rather than in the
                                // controls bar below) is what gets it the
                                // conventional top-left placement without
                                // fighting that constraint. Always rendered —
                                // not gated on `*fullscreen.read()` — so it's
                                // reachable in both modes, same reasoning as
                                // the fullscreen-safety-net comment on
                                // `.watch-player-native.fullscreen` below.
                                div { class: "watch-native-topbar",
                                    button {
                                        r#type: "button",
                                        class: "watch-back-button",
                                        "aria-label": "Back to {title}",
                                        onclick: move |_| {
                                            nav.push(Route::ItemDetail { id: item_uuid.to_string() });
                                        },
                                        span { class: "watch-back-icon", "‹" }
                                        span { "Back" }
                                    }
                                }

                                if let Some(format) = stereo_format {
                                    StereoModeControls {
                                        format,
                                        mode: *stereo_mode_sig.read(),
                                        on_change: {
                                            let player = player.clone();
                                            move |mode| {
                                                stereo_mode_sig.set(mode);
                                                stereo_mode::save(mode);
                                                if let Some(p) = player.borrow().as_ref() {
                                                    p.set_left_eye_crop(mode == StereoPlaybackMode::LeftEye);
                                                }
                                            }
                                        },
                                    }

                                    // Same gate the wasm32 player's own
                                    // `XrModeButton` uses (`stereo_format.is_some()`)
                                    // plus this module's own independent
                                    // runtime-support probe — renders
                                    // nothing at all rather than a button
                                    // that would just fail on click when no
                                    // OpenXR runtime/headset is present.
                                    if xr_supported {
                                        div { class: "watch-xr-controls",
                                            button {
                                                r#type: "button",
                                                class: "watch-xr-button",
                                                disabled: *xr_active.read(),
                                                onclick: {
                                                    let xr_session = xr_session.clone();
                                                    let playing_file = playing_file.clone();
                                                    move |_| {
                                                        if *xr_active.read() {
                                                            xr_session.borrow_mut().take();
                                                            xr_active.set(false);
                                                            return;
                                                        }
                                                        let dims = playing_file
                                                            .as_ref()
                                                            .and_then(|f| Some((f.width?, f.height?)));
                                                        let Some((w, h)) = dims else {
                                                            xr_error.set(Some("Unknown video dimensions.".to_string()));
                                                            return;
                                                        };
                                                        if w <= 0 || h <= 0 || w % 2 != 0 {
                                                            xr_error.set(Some(
                                                                "This file's resolution isn't a supported \
                                                                 packed-stereo layout."
                                                                    .to_string(),
                                                            ));
                                                            return;
                                                        }
                                                        match NativeXrSession::start((w / 2) as u32, h as u32) {
                                                            Ok(session) => {
                                                                *xr_session.borrow_mut() = Some(session);
                                                                xr_active.set(true);
                                                                xr_error.set(None);
                                                            }
                                                            Err(err) => xr_error.set(Some(err)),
                                                        }
                                                    }
                                                },
                                                {if *xr_active.read() { "In XR…" } else { "View in XR" }}
                                            }
                                            if let Some(msg) = xr_error.read().as_ref() {
                                                span { class: "watch-xr-error", role: "alert", "{msg}" }
                                            }
                                        }
                                    }
                                }

                                div {
                                    class: "watch-video-stereo-wrap",

                                    div {
                                        class: "watch-video watch-video-native-slot",
                                        style: "{native_video_style}",
                                        onmounted: move |evt| {
                                            *video_slot.borrow_mut() = Some(evt.data());
                                        },
                                    }

                                    if let Some(cue) = subtitle_cue_text.read().as_ref() {
                                        div { class: "watch-native-subtitle-overlay", "{cue}" }
                                    }
                                }

                                if let Some(seg) = active_segment(
                                    &skip_segments_list.read(),
                                    *current_time_ms.read(),
                                    &[SkipSegmentType::Intro, SkipSegmentType::Recap],
                                ) {
                                    button {
                                        class: "skip-segment-button",
                                        r#type: "button",
                                        onclick: {
                                            let player = player.clone();
                                            move |_| {
                                                if let Some(p) = player.borrow().as_ref() {
                                                    p.seek_absolute(seg.end_ms as f64 / 1000.0);
                                                }
                                                current_time_ms.set(seg.end_ms);
                                            }
                                        },
                                        {skip_label(seg.segment_type)}
                                    }
                                }

                                if *up_next_visible.read() {
                                    if let Some(next) = next_item_summary.read().clone() {
                                        UpNextToast {
                                            title: next.title.clone(),
                                            seconds_left: *up_next_seconds_left.read(),
                                            on_play_now: move |_| advance_to_next(),
                                            on_cancel: move |_| {
                                                up_next_visible.set(false);
                                                up_next_dismissed.set(true);
                                            },
                                        }
                                    }
                                }

                                // A single dark bar below the video (never on
                                // top of it — see the topbar's doc comment
                                // above for why): scrub bar on its own row,
                                // then transport controls on the row below.
                                // Reuses exactly the same click-to-seek/hover
                                // logic the old standalone scrub bar had
                                // (`scrubbar_slot`/`scrub_fraction`/`seek_to`,
                                // all defined earlier in this component) —
                                // only the markup around it and its CSS
                                // changed.
                                div { class: "watch-native-controls",
                                    div {
                                        class: "watch-scrubbar watch-native-scrub-row",
                                        onmounted: {
                                            let scrubbar_slot = scrubbar_slot.clone();
                                            move |evt: Event<MountedData>| {
                                                *scrubbar_slot.borrow_mut() = Some(evt.data());
                                            }
                                        },
                                        onclick: {
                                            let scrub_fraction = scrub_fraction.clone();
                                            let seek_to = seek_to.clone();
                                            move |evt: Event<MouseData>| {
                                                let x = evt.element_coordinates().x;
                                                let scrub_fraction = scrub_fraction.clone();
                                                let mut seek_to = seek_to.clone();
                                                spawn(async move {
                                                    if let Some(fraction) = scrub_fraction(x).await {
                                                        seek_to(fraction);
                                                    }
                                                });
                                            }
                                        },
                                        onmousemove: {
                                            let scrub_fraction = scrub_fraction.clone();
                                            move |evt: Event<MouseData>| {
                                                let dur = *duration_ms.read();
                                                if dur <= 0 {
                                                    return;
                                                }
                                                let x = evt.element_coordinates().x;
                                                let scrub_fraction = scrub_fraction.clone();
                                                spawn(async move {
                                                    if let Some(fraction) = scrub_fraction(x).await {
                                                        hover_time_ms.set(Some((fraction * dur as f64) as i64));
                                                        hover_left_percent.set(fraction * 100.0);
                                                    }
                                                });
                                            }
                                        },
                                        onmouseleave: move |_| hover_time_ms.set(None),

                                        div {
                                            class: "watch-scrubbar-fill",
                                            style: "width: {progress_percent}%",
                                        }
                                        div {
                                            class: "watch-scrubbar-thumb",
                                            style: "left: {progress_percent}%",
                                        }

                                        if let (Some(t), Some(sprite)) = (*hover_time_ms.read(), trickplay_sprite.read().clone()) {
                                            TrickplayPreview {
                                                image_url: sprite_sheet_image_url(&auth.client.read(), item_uuid),
                                                tile_width: sprite.tile_width,
                                                tile_height: sprite.tile_height,
                                                tile_count: sprite.tile_count,
                                                interval_ms: sprite.interval_ms,
                                                time_ms: t,
                                                left_percent: *hover_left_percent.read(),
                                            }
                                        }
                                    }

                                    div { class: "watch-native-controls-row",
                                        div { class: "watch-native-controls-left",
                                            button {
                                                r#type: "button",
                                                class: "watch-icon-button watch-playpause-button",
                                                "aria-label": if *paused.read() { "Play" } else { "Pause" },
                                                onclick: {
                                                    let player = player.clone();
                                                    move |_| {
                                                        let next_paused = !*paused.read();
                                                        paused.set(next_paused);
                                                        if let Some(p) = player.borrow().as_ref() {
                                                            p.set_paused(next_paused);
                                                        }
                                                    }
                                                },
                                                {if *paused.read() { "▶" } else { "❚❚" }}
                                            }

                                            span { class: "watch-time-display",
                                                "{format_time_ms(*current_time_ms.read())} / {format_time_ms(*duration_ms.read())}"
                                            }
                                        }

                                        div { class: "watch-native-controls-right",
                                            div { class: "watch-volume-control",
                                                span {
                                                    class: "watch-volume-icon",
                                                    "aria-hidden": "true",
                                                    {volume_icon(*volume.read())}
                                                }
                                                label {
                                                    class: "watch-native-sr-only",
                                                    r#for: "watch-volume-slider",
                                                    "Volume",
                                                }
                                                input {
                                                    id: "watch-volume-slider",
                                                    class: "watch-volume-slider",
                                                    r#type: "range",
                                                    min: "0",
                                                    max: "200",
                                                    value: "{(*volume.read() * 100.0) as i32}",
                                                    oninput: {
                                                        let player = player.clone();
                                                        move |evt: Event<FormData>| {
                                                            if let Ok(pct) = evt.value().parse::<f32>() {
                                                                let v = (pct / 100.0).clamp(0.0, 2.0);
                                                                volume.set(v);
                                                                if let Some(p) = player.borrow().as_ref() {
                                                                    p.set_volume(v);
                                                                }
                                                            }
                                                        }
                                                    },
                                                }
                                            }

                                            if !audio_tracks.read().is_empty() {
                                                div { class: "watch-track-picker watch-audio-track-picker",
                                                    span { class: "watch-track-picker-icon", "aria-hidden": "true", "🎵" }
                                                    label {
                                                        class: "watch-native-sr-only",
                                                        r#for: "watch-audio-track-select",
                                                        "Audio track",
                                                    }
                                                    select {
                                                        id: "watch-audio-track-select",
                                                        onchange: {
                                                            let player = player.clone();
                                                            move |evt: Event<FormData>| {
                                                                if let Ok(idx) = evt.value().parse::<usize>() {
                                                                    if let Some(p) = player.borrow().as_ref() {
                                                                        p.select_audio_track(idx);
                                                                    }
                                                                    selected_audio.set(Some(idx));
                                                                }
                                                            }
                                                        },
                                                        for track in audio_tracks.read().iter() {
                                                            option {
                                                                key: "{track.index}",
                                                                value: "{track.index}",
                                                                selected: *selected_audio.read() == Some(track.index),
                                                                {track_label(track)}
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            div { class: "watch-track-picker watch-subtitle-track-picker",
                                                span { class: "watch-track-picker-icon", "aria-hidden": "true", "CC" }
                                                label {
                                                    class: "watch-native-sr-only",
                                                    r#for: "watch-subtitle-track-select",
                                                    "Subtitles",
                                                }
                                                select {
                                                    id: "watch-subtitle-track-select",
                                                    onchange: {
                                                        let player = player.clone();
                                                        move |evt: Event<FormData>| {
                                                            let value = evt.value();
                                                            let idx = if value == "off" { None } else { value.parse::<usize>().ok() };
                                                            if let Some(p) = player.borrow().as_ref() {
                                                                p.select_subtitle_track(idx);
                                                            }
                                                            selected_subtitle.set(idx);
                                                        }
                                                    },
                                                    option { value: "off", selected: selected_subtitle.read().is_none(), "Off" }
                                                    for track in subtitle_tracks.read().iter() {
                                                        option {
                                                            key: "{track.index}",
                                                            value: "{track.index}",
                                                            selected: *selected_subtitle.read() == Some(track.index),
                                                            {track_label(track)}
                                                        }
                                                    }
                                                }
                                            }

                                            if !chapters_list.read().is_empty() {
                                                div { class: "watch-track-picker watch-chapter-picker",
                                                    span { class: "watch-track-picker-icon", "aria-hidden": "true", "▤" }
                                                    label {
                                                        class: "watch-native-sr-only",
                                                        r#for: "watch-chapter-select",
                                                        "Chapters",
                                                    }
                                                    select {
                                                        id: "watch-chapter-select",
                                                        onchange: {
                                                            let player = player.clone();
                                                            move |evt: Event<FormData>| {
                                                                if let Ok(idx) = evt.value().parse::<usize>() {
                                                                    if let Some(chapter) = chapters_list.read().get(idx) {
                                                                        let start_secs = chapter.start_secs;
                                                                        if let Some(p) = player.borrow().as_ref() {
                                                                            p.seek_absolute(start_secs);
                                                                        }
                                                                        current_time_ms.set((start_secs * 1000.0) as i64);
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        for (chapter_index, chapter) in chapters_list.read().iter().cloned().enumerate() {
                                                            option {
                                                                key: "{chapter_index}",
                                                                value: "{chapter_index}",
                                                                "{chapter.title}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            button {
                                                r#type: "button",
                                                class: "watch-icon-button watch-fullscreen-button",
                                                "aria-label": if *fullscreen.read() { "Exit fullscreen" } else { "Fullscreen" },
                                                onclick: {
                                                    let desktop_window = desktop_window.clone();
                                                    move |_| {
                                                        let next_fullscreen = !*fullscreen.read();
                                                        fullscreen.set(next_fullscreen);
                                                        desktop_window.window.set_fullscreen(
                                                            next_fullscreen.then_some(Fullscreen::Borderless(None)),
                                                        );
                                                    }
                                                },
                                                {if *fullscreen.read() { "⤡" } else { "⤢" }}
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            Fragment {}
                        }
                    }
                }
            }
        }
    }
}

/// Display label for one entry in the audio/subtitle track pickers —
/// language when the file carries one (the common, useful case), falling
/// back to the raw stream index + codec name (e.g. "Track 3 (subrip)") when
/// it doesn't, same fallback shape either picker needs since `TrackInfo`
/// doesn't distinguish "no language tag" from "language tag not parsed".
#[cfg(not(target_arch = "wasm32"))]
fn track_label(track: &TrackInfo) -> String {
    match &track.language {
        Some(lang) => format!("{lang} ({})", track.codec_name),
        None => format!("Track {} ({})", track.index, track.codec_name),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn log_desktop_player_error(msg: &str) {
    eprintln!("{msg}");
}

/// Opens the player for a session. With the experimental "Use HTTP/3 for
/// video" setting on and a direct-play stream, it first tries the server's
/// HTTP/3 listener (StreamIt fetches the bytes over QUIC and FFmpeg reads
/// them through `media_h3::RangeReader`); anything that goes wrong there
/// falls back to the normal HTTPS open, so the setting can only ever add a
/// path, never lose playback. Blocking.
#[cfg(not(target_arch = "wasm32"))]
fn open_player(
    stream_url: String,
    auth_header: Option<String>,
    base_url: &str,
    direct_play: bool,
) -> Result<Player, streamit_media_player::PlayerError> {
    if direct_play && crate::client_prefs::load().http3_experimental {
        match open_over_http3(&stream_url, auth_header.as_deref(), base_url) {
            Ok(player) => return Ok(player),
            Err(err) => log_desktop_player_error(&format!("streamit: HTTP/3 unavailable ({err}); using HTTPS")),
        }
    }
    Player::open(&stream_url, auth_header)
}

#[cfg(not(target_arch = "wasm32"))]
fn open_over_http3(stream_url: &str, auth_header: Option<&str>, base_url: &str) -> Result<Player, String> {
    use std::sync::Arc;
    let target = media_h3::Target::parse(stream_url).map_err(|e| e.to_string())?;
    // The same pinned certificate check as HTTPS, keyed by the server's base URL.
    let tls = client_api::pinned_rustls_config(base_url).ok_or("no pinned TLS config for this server")?;
    let conn = Arc::new(
        media_h3::H3Connection::connect(&target.host, target.port, tls, std::time::Duration::from_secs(2))
            .map_err(|e| e.to_string())?,
    );
    let headers = auth_header
        .and_then(|h| h.split_once(':'))
        .map(|(name, value)| vec![(name.trim().to_ascii_lowercase(), value.trim().to_string())])
        .unwrap_or_default();
    let mut reader = conn.reader(&target.path, headers);
    // A quick request first, so a server without HTTP/3 (or a refusal)
    // fails here, before FFmpeg gets involved.
    reader.len().map_err(|e| e.to_string())?;
    let name = target.path.rsplit('/').next().unwrap_or("media").split('?').next().unwrap_or("media").to_string();
    Player::open_source(streamit_media_player::Source::Stream { stream: Box::new(reader), name })
        .map_err(|e| e.to_string())
}

/// `mm:ss`, switching to `hh:mm:ss` once the value reaches an hour — matches
/// the convention nearly every video player (this file's own Netflix
/// reference included) uses for its time display, and covers both the
/// current-position and duration halves of the "0:32 / 45:11" pair the
/// control bar shows (a negative/garbage input, e.g. before `duration_ms`
/// has been populated, clamps to `0` rather than rendering a negative sign).
#[cfg(not(target_arch = "wasm32"))]
fn format_time_ms(ms: i64) -> String {
    let total_secs = (ms.max(0)) / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Which of the three speaker glyphs the volume control's icon shows —
/// purely a display affordance (there's no separate "muted" flag in this
/// file's state, matching `streamit-media-player`'s own `Player::set_volume`
/// which has no distinct mute call either); dragging the slider to exactly
/// `0.0` reads as muted the same way it would in any other player.
#[cfg(not(target_arch = "wasm32"))]
fn volume_icon(volume: f32) -> &'static str {
    if volume <= 0.0 {
        "🔇"
    } else if volume < 1.0 {
        "🔈"
    } else {
        "🔊"
    }
}
