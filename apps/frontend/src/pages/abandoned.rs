//! `/abandoned` — Abandoned category (`watch_state.status == 'abandoned'`,
//! user-set or inferred after an idle period). See
//! `docs/FRONTEND_DESIGN.md`'s "Library & recap" section: "Abandoned can be
//! user-set explicitly or inferred after an idle period — UI exposes an
//! explicit 'Mark as abandoned' action either way rather than silently
//! guessing." This page is that explicit surface in both directions: the
//! main grid lists abandoned titles with a "Restore" action
//! (`PATCH /me/watch-state/{itemId}` back to `in_progress`), and a
//! secondary "Currently watching" section lists in-progress titles with a
//! "Mark as abandoned" action — the two mutations of the same primitive,
//! same endpoint, opposite `status` value.

use api_types::{UpdateWatchStateRequest, WatchStatus};
use client_api::ApiClient;
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

/// A `watch_state` row joined with the item's title/poster (`WatchState`
/// itself only carries `media_item_id`, not display fields).
#[derive(Clone, PartialEq)]
struct StateEntry {
    item_id: String,
    title: String,
    year: Option<i32>,
    poster_path: Option<String>,
}

async fn load_item_row(
    client: &ApiClient,
    media_item_id: impl std::fmt::Display,
) -> Option<StateEntry> {
    let detail = client.get_item(media_item_id).await.ok()?;
    Some(StateEntry {
        item_id: detail.item.id.to_string(),
        title: detail.item.title,
        year: detail.item.year,
        poster_path: detail.item.primary_poster_path,
    })
}

async fn load_abandoned_data(client: ApiClient) -> Result<(Vec<StateEntry>, Vec<StateEntry>), String> {
    let states = client
        .list_watch_state()
        .await
        .map_err(|err| err.to_string())?;

    // The abandoned and in-progress sections are independent of each other,
    // and every row within a section is an independent item lookup too —
    // all fetched concurrently instead of one row at a time.
    let (abandoned, in_progress) = futures::join!(
        futures::future::join_all(
            states
                .iter()
                .filter(|state| matches!(state.status, WatchStatus::Abandoned))
                .map(|state| load_item_row(&client, state.media_item_id)),
        ),
        futures::future::join_all(
            states
                .iter()
                .filter(|state| matches!(state.status, WatchStatus::InProgress))
                .map(|state| load_item_row(&client, state.media_item_id)),
        ),
    );
    let abandoned = abandoned.into_iter().flatten().collect();
    let in_progress = in_progress.into_iter().flatten().collect();

    Ok((abandoned, in_progress))
}

#[component]
pub fn AbandonedPage() -> Element {
    let auth = use_auth();
    let client_signal = auth.client;

    let mut resource = use_resource(move || {
        let client = client_signal.read().clone();
        async move { load_abandoned_data(client).await }
    });

    rsx! {
        div { class: "page page-abandoned",
            h1 { "Abandoned" }
            p { class: "page-subtitle",
                "Titles you've stepped away from. Marked explicitly, or after StreamIt notices you've been idle partway through — never silently hidden."
            }
            {match &*resource.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    p { class: "page-error", "Couldn't load Abandoned: {err}" }
                },
                Some(Ok((abandoned, in_progress))) => rsx! {
                    section { class: "abandoned-section",
                        if abandoned.is_empty() {
                            p { class: "page-empty", "Nothing abandoned right now." }
                        } else {
                            div { class: "item-grid",
                                for entry in abandoned.iter() {
                                    {
                                        let item_id_for_restore = entry.item_id.clone();
                                        rsx! {
                                            div { key: "{entry.item_id}", class: "item-tile",
                                                Link { to: Route::ItemDetail { id: entry.item_id.clone() },
                                                    div { class: "item-tile-poster",
                                                        if let Some(poster) = &entry.poster_path {
                                                            img { src: "{poster}", alt: "{entry.title}" }
                                                        } else {
                                                            div { class: "item-tile-poster-placeholder", "{entry.title}" }
                                                        }
                                                    }
                                                    div { class: "item-tile-title", "{entry.title}" }
                                                }
                                                div { class: "item-tile-meta",
                                                    if let Some(year) = entry.year {
                                                        span { class: "item-tile-year", "{year}" }
                                                    }
                                                }
                                                button {
                                                    class: "item-tile-action",
                                                    title: "Restore — move back to in progress",
                                                    onclick: move |_| {
                                                        let client = client_signal.read().clone();
                                                        let item_id = item_id_for_restore.clone();
                                                        spawn(async move {
                                                            let req = UpdateWatchStateRequest {
                                                                status: Some(WatchStatus::InProgress),
                                                                ..Default::default()
                                                            };
                                                            let _ = client.patch_watch_state(item_id, &req).await;
                                                            resource.restart();
                                                        });
                                                    },
                                                    "Restore"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    section { class: "in-progress-section",
                        h2 { "Currently watching" }
                        if in_progress.is_empty() {
                            p { class: "page-empty", "Nothing in progress." }
                        } else {
                            ul { class: "in-progress-list",
                                for entry in in_progress.iter() {
                                    {
                                        let item_id_for_abandon = entry.item_id.clone();
                                        rsx! {
                                            li { key: "{entry.item_id}", class: "in-progress-row",
                                                Link { to: Route::ItemDetail { id: entry.item_id.clone() },
                                                    span { class: "in-progress-title", "{entry.title}" }
                                                }
                                                button {
                                                    class: "item-tile-action",
                                                    title: "Mark as abandoned",
                                                    onclick: move |_| {
                                                        let client = client_signal.read().clone();
                                                        let item_id = item_id_for_abandon.clone();
                                                        spawn(async move {
                                                            let req = UpdateWatchStateRequest {
                                                                status: Some(WatchStatus::Abandoned),
                                                                ..Default::default()
                                                            };
                                                            let _ = client.patch_watch_state(item_id, &req).await;
                                                            resource.restart();
                                                        });
                                                    },
                                                    "Mark as abandoned"
                                                }
                                            }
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
