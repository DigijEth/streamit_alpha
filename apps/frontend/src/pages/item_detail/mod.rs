//! `/item/:id` — detail page (movie or show). Split into this file (the
//! shared header + orchestration) plus two sub-modules:
//!
//! - `episodes.rs` — the show-only section: Shuffle Play, season/episode
//!   list with watched checkmarks and bulk mark-watched, hide-watched
//!   toggle, spoiler-guarded thumbnails. See `docs/FRONTEND_DESIGN.md`'s
//!   "Show detail page" section.
//! - `correction.rs` — the admin-only correction UI: candidate matches,
//!   manual provider search, per-field edit-with-lock, field history. See
//!   `docs/PHASE1_DESIGN.md`'s "Correction workflow (end to end)" section.
//!   wasm32 (web) only — a server-administration surface, out of scope
//!   for the desktop client app entirely (see that module's doc comment);
//!   on desktop this page renders neither the panel nor its "Fix Match"
//!   toggle button, pure browse-and-play only.

mod actions;
#[cfg(target_arch = "wasm32")]
mod correction;
mod episodes;
/// Desktop-only, the mirror image of `correction`: the per-title playback
/// override behind this page's gear icon. Playback only happens in the
/// desktop app, so there is nothing for the web build to override.
#[cfg(not(target_arch = "wasm32"))]
mod item_prefs;

use api_types::{MatchStatus, MediaItemType};
use dioxus::prelude::*;
use uuid::Uuid;

use crate::auth::use_auth;
use crate::playback::{start_playback_and_navigate, use_playback_handoff};
use actions::ItemActionsMenu;
#[cfg(target_arch = "wasm32")]
use correction::CorrectionPanel;
use episodes::EpisodeSection;

/// Owned, primitive snapshot of the parts of a loaded item this page
/// renders in its header — pulled out of the `item_resource`'s `Ref` guard
/// up front so the rest of the component (other signal/resource reads,
/// child components) doesn't have to juggle that borrow alongside its own.
struct HeaderData {
    title: String,
    overview: Option<String>,
    year: Option<i32>,
    runtime_minutes: Option<i32>,
    poster: Option<String>,
    backdrop: Option<String>,
    match_status: MatchStatus,
    match_status_label: String,
    /// Scores from the rating sites, as the matched provider supplied them.
    /// Empty is the ordinary state for an unmatched title and renders nothing
    /// rather than an empty row.
    ratings: Vec<api_types::Rating>,
    /// How many files hold this title. Duplicates are collapsed in listings,
    /// so this is what tells the gear menu whether there is a source to pick.
    source_count: usize,
    locked: bool,
    item_type: MediaItemType,
}

#[component]
pub fn ItemDetailPage(id: String) -> Element {
    let auth = use_auth();
    let nav = use_navigator();
    let handoff = use_playback_handoff();
    // Which gear-menu entry was chosen. The menu itself only reports a
    // choice; acting on it belongs here, where the page's own state lives.
    let mut chosen_action = use_signal(|| None::<String>);
    let mut play_pending = use_signal(|| false);
    let mut play_error = use_signal(|| None::<String>);

    let start_play = {
        let id = id.clone();
        move |_| {
            let Ok(item_uuid) = Uuid::parse_str(&id) else { return };
            let client = auth.client.read().clone();
            let nav = nav;
            spawn(async move {
                play_pending.set(true);
                play_error.set(None);
                if let Err(err) =
                    start_playback_and_navigate(&client, item_uuid, handoff, &nav).await
                {
                    play_error.set(Some(err));
                }
                play_pending.set(false);
            });
        }
    };

    let mut item_resource = use_resource({
        let id = id.clone();
        move || {
            let client = auth.client.read().clone();
            let id = id.clone();
            async move { client.get_item(id).await }
        }
    });

    let watch_state_resource = use_resource({
        let id = id.clone();
        move || {
            let client = auth.client.read().clone();
            let id = id.clone();
            async move { client.get_watch_state(id).await }
        }
    });

    let loading = item_resource.read().is_none();
    let load_error = item_resource
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().err().map(|e| e.to_string()));

    let header: Option<HeaderData> = item_resource.read().as_ref().and_then(|r| r.as_ref().ok()).map(|detail| {
        let item = &detail.item;
        HeaderData {
            title: item.title.clone(),
            overview: item.overview.clone(),
            year: item.year,
            runtime_minutes: item.runtime_minutes,
            poster: item.primary_poster_path.clone(),
            backdrop: item.primary_backdrop_path.clone(),
            match_status: item.match_status,
            match_status_label: format!("{:?}", item.match_status),
            ratings: detail.ratings.clone(),
            source_count: detail.files.len(),
            locked: item.locked,
            item_type: item.item_type,
        }
    });

    // `watch_state` 404s (surfaced as an `Err`) when the current user has
    // never played this item — that's not an error worth showing, it just
    // means no rewatch counter yet.
    let rewatch_count: Option<i32> = watch_state_resource
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|ws| ws.completed_count);

    rsx! {
        div { class: "page page-item-detail",
            if loading {
                p { class: "loading", "Loading…" }
            }
            if let Some(err) = &load_error {
                p { class: "error", "Failed to load item: {err}" }
            }
            if let Some(header) = &header {
                div { class: "item-header",
                    if let Some(backdrop) = &header.backdrop {
                        div { class: "item-backdrop", img { src: "{backdrop}", alt: "" } }
                    }
                    div { class: "item-poster",
                        if let Some(poster) = &header.poster {
                            img { src: "{poster}", alt: "{header.title}" }
                        }
                    }
                    div { class: "item-meta",
                        h1 { "{header.title}" }
                        div { class: "item-subline",
                            if let Some(y) = header.year {
                                span { class: "item-year", "{y}" }
                            }
                            if let Some(rt) = header.runtime_minutes {
                                span { class: "item-runtime", "{rt} min" }
                            }
                            span { class: "item-match-status", "{header.match_status_label}" }
                            if header.locked {
                                span { class: "item-locked-badge", "Locked" }
                            }
                            if !header.ratings.is_empty() {
                                div { class: "item-ratings",
                                    for rating in header.ratings.iter() {
                                        span {
                                            class: "item-rating",
                                            title: "{rating.source.label()}",
                                            span { class: "item-rating-badge",
                                                "{rating.source.label()}"
                                            }
                                            "{rating.display}"
                                        }
                                    }
                                }
                            }
                            // The gear sits on this line deliberately: the
                            // actions behind it answer "is this the right
                            // title, and how is it being served?", which is
                            // the question the match status raises.
                            ItemActionsMenu {
                                is_admin: *auth.is_admin.read(),
                                has_library: true,
                                sources: header.source_count,
                                on_action: move |id: &'static str| {
                                    chosen_action.set(Some(id.to_string()));
                                },
                            }
                        }
                        if let Some(count) = rewatch_count {
                            if count > 0 {
                                p { class: "rewatch-counter", "Watched {count}×" }
                            }
                        }
                        if header.item_type == MediaItemType::Movie {
                            button {
                                class: "item-play-button",
                                r#type: "button",
                                disabled: *play_pending.read(),
                                onclick: start_play,
                                {if *play_pending.read() { "Starting…" } else { "▶ Play" }}
                            }
                        }
                        if let Some(msg) = &*play_error.read() {
                            p { class: "error", "{msg}" }
                        }
                        // Next to Play on purpose: the settings behind it
                        // (quality cap, audio/subtitle language) are the
                        // ones a viewer reaches for *because* of what just
                        // happened when they pressed Play.
                        ItemPrefsSection {
                            item_id: id.clone(),
                            // Both entries land here: this panel IS the
                            // per-title transcode configuration, the same
                            // controls the settings page carries.
                            open_externally: matches!(
                                chosen_action.read().as_deref(),
                                Some("transcode") | Some("audio")
                            ),
                        }
                        if let Some(overview) = &header.overview {
                            p { class: "item-overview", "{overview}" }
                        }
                    }
                }

                if header.item_type == MediaItemType::Show {
                    EpisodeSection { item_id: id.clone() }
                }

                CorrectionSection {
                    item_id: id.clone(),
                    match_status: header.match_status,
                    is_admin: *auth.is_admin.read(),
                    on_changed: move |_| item_resource.restart(),
                }
            }
        }
    }
}

/// Toggle button + admin correction panel for a Matched/NeedsReview/Unmatched
/// item. Two full implementations picked by target — same "swap the whole
/// component at compile time" pattern as `pages::watch::WatchPage` — rather
/// than a `#[cfg]` inside the `rsx!` tree itself (this codebase's own stated
/// preference; see `pages::connect`'s doc comment on its `discovered` signal
/// for why). **wasm32 (web) only** for real content: correcting metadata is
/// a server-administration action, not something the desktop client app
/// should ever offer — same reasoning as `pages::admin` — so the desktop
/// build gets the do-nothing stub below instead, and neither the panel nor
/// the "Fix Match" button exists in that binary at all.
#[cfg(target_arch = "wasm32")]
#[component]
fn CorrectionSection(
    item_id: String,
    match_status: MatchStatus,
    is_admin: bool,
    on_changed: EventHandler<()>,
) -> Element {
    let mut manually_opened = use_signal(|| false);

    if !is_admin {
        return rsx! { Fragment {} };
    }

    rsx! {
        if *manually_opened.read() || match_status != MatchStatus::Matched {
            CorrectionPanel {
                item_id: item_id.clone(),
                on_changed: move |_| on_changed.call(()),
            }
        } else {
            button {
                class: "fix-match-button",
                r#type: "button",
                onclick: move |_| manually_opened.set(true),
                "Fix Match"
            }
        }
    }
}

/// The gear icon + per-title playback override panel. Desktop-only for real
/// content, the exact mirror of `CorrectionSection` above (which is web-only
/// for its own): overriding playback settings is meaningless in a build with
/// no player, exactly as correcting metadata is meaningless in a build with
/// no admin surface. Same compile-time component swap, so neither binary
/// carries the other's affordance at all.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn ItemPrefsSection(item_id: String, open_externally: bool) -> Element {
    rsx! { item_prefs::ItemPrefsPanel { item_id, open_externally } }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn ItemPrefsSection(item_id: String, open_externally: bool) -> Element {
    let _ = (item_id, open_externally);
    rsx! { Fragment {} }
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
fn CorrectionSection(
    item_id: String,
    match_status: MatchStatus,
    is_admin: bool,
    on_changed: EventHandler<()>,
) -> Element {
    let _ = (item_id, match_status, is_admin, on_changed);
    rsx! { Fragment {} }
}
