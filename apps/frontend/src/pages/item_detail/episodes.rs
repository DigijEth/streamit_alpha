//! Show-only section of `/item/:id`: Shuffle Play, the season/episode list
//! with watched checkmarks + manual mark-watched circles + bulk "Mark
//! season watched", a hide-watched toggle, and spoiler-guarded unwatched
//! thumbnails. See `docs/FRONTEND_DESIGN.md`'s "Show detail page" section.
//!
//! Self-contained: fetches its own seasons/episodes (`GET /items/{id}` only
//! returns a show's *immediate* children — seasons — so episodes need a
//! second `GET /items?parent_id=...` per season) and its own watch-state
//! list, rather than taking them as props from `item_detail/mod.rs`. This
//! sidesteps passing `Vec<MediaItemSummary>`/`WatchState` through a
//! `#[component]` prop, which isn't possible — neither type implements
//! `PartialEq` (see `api-types`), which a component's generated `Props`
//! struct requires — at the cost of one extra pair of requests.

use std::collections::HashMap;

use api_types::{BulkWatchStateRequest, MediaItemSummary, UpdateWatchStateRequest, WatchState};
use client_api::ListItemsParams;
use dioxus::prelude::*;
use uuid::Uuid;

use crate::auth::use_auth;
use crate::playback::{start_playback_and_navigate, use_playback_handoff};
use crate::route::Route;

#[component]
pub fn EpisodeSection(item_id: String) -> Element {
    let auth = use_auth();
    let nav = use_navigator();
    let handoff = use_playback_handoff();

    let seasons_resource = use_resource({
        let item_id = item_id.clone();
        move || {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            async move {
                let seasons_page = client
                    .list_items(&ListItemsParams::by_parent(item_id.clone()).page_size(500))
                    .await?;
                let mut seasons: Vec<MediaItemSummary> = seasons_page.items;
                seasons.sort_by_key(|s| s.index_number.unwrap_or(i32::MAX));

                // Each season's episode list is an independent request —
                // fetched concurrently instead of one season at a time, with
                // order preserved by `join_all` (seasons are already sorted
                // above).
                let episode_pages = futures::future::join_all(seasons.iter().map(|season| {
                    let params = ListItemsParams::by_parent(season.id.to_string()).page_size(2000);
                    let client = &client;
                    async move { client.list_items(&params).await }
                }))
                .await;

                let mut out: Vec<(MediaItemSummary, Vec<MediaItemSummary>)> = Vec::new();
                for (season, episodes_page) in seasons.into_iter().zip(episode_pages) {
                    let mut episodes: Vec<MediaItemSummary> = episodes_page?.items;
                    episodes.sort_by_key(|e| e.index_number.unwrap_or(i32::MAX));
                    out.push((season, episodes));
                }
                Ok::<_, client_api::ApiError>(out)
            }
        }
    });

    let mut watch_resource = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.list_watch_state().await }
    });

    let mut hide_watched = use_signal(|| false);
    let mut shuffle_pending = use_signal(|| false);
    let mut shuffle_status = use_signal(|| None::<String>);
    let mut play_pending = use_signal(|| None::<Uuid>);
    let mut play_error = use_signal(|| None::<String>);

    let watch_map: HashMap<Uuid, WatchState> = watch_resource
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|states| states.iter().cloned().map(|w| (w.media_item_id, w)).collect())
        .unwrap_or_default();

    let shuffle_play = {
        let item_id = item_id.clone();
        move |_| {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            spawn(async move {
                shuffle_pending.set(true);
                shuffle_status.set(None);
                match client.random_episode(item_id).await {
                    Ok(resp) => match resp.item {
                        Some(ep) => {
                            let _ = nav.push(Route::ItemDetail { id: ep.id.to_string() });
                        }
                        None => shuffle_status.set(Some("No episodes available yet.".to_string())),
                    },
                    Err(err) => shuffle_status.set(Some(err.to_string())),
                }
                shuffle_pending.set(false);
            });
        }
    };

    // Individual episode Play — distinct from Shuffle Play above, which
    // picks a random episode; this starts a session for the exact episode
    // the caller clicked.
    let play_episode = move |episode_id: Uuid| {
        let client = auth.client.read().clone();
        let nav = nav;
        spawn(async move {
            play_pending.set(Some(episode_id));
            play_error.set(None);
            if let Err(err) = start_playback_and_navigate(&client, episode_id, handoff, &nav).await {
                play_error.set(Some(err));
            }
            play_pending.set(None);
        });
    };

    let mark_season_watched = move |season_id: Uuid| {
        let client = auth.client.read().clone();
        spawn(async move {
            let _ = client
                .bulk_watch_state(season_id, &BulkWatchStateRequest { watched: true })
                .await;
            watch_resource.restart();
        });
    };

    let toggle_episode_watched = move |episode_id: Uuid, currently_watched: bool| {
        let client = auth.client.read().clone();
        spawn(async move {
            let req = UpdateWatchStateRequest {
                watched: Some(!currently_watched),
                ..Default::default()
            };
            let _ = client.patch_watch_state(episode_id, &req).await;
            watch_resource.restart();
        });
    };

    let hide_watched_val = *hide_watched.read();

    rsx! {
        section { class: "episode-section",
            div { class: "episode-toolbar",
                button {
                    class: "shuffle-play-button",
                    disabled: *shuffle_pending.read(),
                    onclick: shuffle_play,
                    "Shuffle Play"
                }
                label { class: "hide-watched-toggle",
                    input {
                        r#type: "checkbox",
                        checked: hide_watched_val,
                        onchange: move |e| hide_watched.set(e.checked()),
                    }
                    "Hide watched"
                }
            }
            if let Some(msg) = &*shuffle_status.read() {
                p { class: "shuffle-status", "{msg}" }
            }
            if let Some(msg) = &*play_error.read() {
                p { class: "error", "{msg}" }
            }

            {match &*seasons_resource.read() {
                None => rsx! { p { class: "loading", "Loading episodes…" } },
                Some(Err(err)) => {
                    let msg = err.to_string();
                    rsx! { p { class: "error", "Failed to load episodes: {msg}" } }
                }
                Some(Ok(seasons)) if seasons.is_empty() => rsx! {
                    p { class: "empty", "No seasons found for this show yet." }
                },
                Some(Ok(seasons)) => rsx! {
                    for (season, episode_list) in seasons.iter() {
                        {
                            let season_id = season.id;
                            let season_title = season.title.clone();
                            rsx! {
                                div { key: "{season_id}", class: "season-block",
                                    div { class: "season-header",
                                        h3 { "{season_title}" }
                                        button {
                                            class: "mark-season-watched",
                                            onclick: move |_| mark_season_watched(season_id),
                                            "Mark season watched"
                                        }
                                    }
                                    div { class: "episode-list",
                                        for ep in episode_list.iter() {
                                            {render_episode_row(
                                                ep,
                                                watch_map.get(&ep.id),
                                                hide_watched_val,
                                                toggle_episode_watched,
                                                play_episode,
                                                *play_pending.read() == Some(ep.id),
                                            )}
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }}
        }
    }
}

/// One episode row: spoiler-guarded thumbnail (a neutral placeholder until
/// a `watch_state` row exists at all, regardless of its `watched` value),
/// title, rewatch badge (`completed_count`), and either a green watched
/// checkmark or a manual mark-watched circle. Plain function rather than
/// `#[component]` — see `EpisodeSection`'s doc comment on why
/// `MediaItemSummary`/`WatchState` can't cross a component prop boundary.
fn render_episode_row(
    ep: &MediaItemSummary,
    watch_state: Option<&WatchState>,
    hide_watched: bool,
    on_toggle: impl Fn(Uuid, bool) + 'static,
    on_play: impl Fn(Uuid) + 'static,
    play_pending: bool,
) -> Element {
    let watched = watch_state.map(|w| w.watched).unwrap_or(false);
    if hide_watched && watched {
        return rsx! { Fragment {} };
    }

    let has_watch_row = watch_state.is_some();
    let completed_count = watch_state.map(|w| w.completed_count).unwrap_or(0);
    let ep_id = ep.id;
    let ep_title = ep.title.clone();
    let ep_index = ep.index_number;
    let thumb = ep.primary_poster_path.clone();

    rsx! {
        div { key: "{ep_id}", class: "episode-row",
            div { class: "episode-thumb",
                if has_watch_row {
                    if let Some(t) = &thumb {
                        img { src: "{t}", alt: "{ep_title}" }
                    } else {
                        div { class: "thumb-placeholder", "No image" }
                    }
                } else {
                    div { class: "thumb-placeholder spoiler-guard", title: "Hidden until watched", "🔒" }
                }
            }
            div { class: "episode-info",
                if let Some(n) = ep_index {
                    span { class: "episode-index", "E{n} " }
                }
                span { class: "episode-title", "{ep_title}" }
                if completed_count > 0 {
                    span { class: "rewatch-badge", " · Watched {completed_count}×" }
                }
            }
            div { class: "episode-actions",
                button {
                    class: "episode-play-button",
                    title: "Play",
                    disabled: play_pending,
                    onclick: move |_| on_play(ep_id),
                    "▶"
                }
                if watched {
                    button {
                        class: "watched-checkmark",
                        title: "Mark unwatched",
                        onclick: move |_| on_toggle(ep_id, true),
                        "✓"
                    }
                } else {
                    button {
                        class: "mark-watched-circle",
                        title: "Mark watched",
                        onclick: move |_| on_toggle(ep_id, false),
                        "○"
                    }
                }
            }
        }
    }
}
