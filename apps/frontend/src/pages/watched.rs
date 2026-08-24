//! `/watched` — permanent Watched list (`watch_state.status == 'completed'`).
//! Backed by `GET /api/v1/me/watch-state` (`client_api::ApiClient::list_watch_state`),
//! filtered client-side to `WatchStatus::Completed` and enriched with each
//! item's title/poster via `GET /items/{id}`. See
//! `docs/FRONTEND_DESIGN.md`'s "Library & recap" section: this list is
//! permanent (finished titles just drop out of *discovery* rows, a
//! backend-side query filter — they stay here forever unless explicitly
//! removed).

use api_types::WatchStatus;
use client_api::ApiClient;
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

/// One row in the Watched grid — the `watch_state` fields the page renders,
/// joined with the item's display fields fetched separately (`WatchState`
/// itself only carries `media_item_id`, not title/poster).
#[derive(Clone, PartialEq)]
struct WatchedEntry {
    item_id: String,
    title: String,
    year: Option<i32>,
    poster_path: Option<String>,
    completed_count: i32,
    watched_at: Option<String>,
}

async fn load_watched(client: ApiClient) -> Result<Vec<WatchedEntry>, String> {
    let mut states = client
        .list_watch_state()
        .await
        .map_err(|err| err.to_string())?;
    states.retain(|state| matches!(state.status, WatchStatus::Completed));
    // Most recently finished first.
    states.sort_by(|a, b| b.watched_at.cmp(&a.watched_at));

    // Each state's item detail is an independent read — fetched
    // concurrently rather than one at a time, with order preserved by
    // `join_all` so the sort above still holds for the rendered list.
    let details =
        futures::future::join_all(states.iter().map(|state| client.get_item(state.media_item_id)))
            .await;

    let mut entries = Vec::with_capacity(states.len());
    for (state, detail) in states.into_iter().zip(details) {
        // An item can be deleted/rescanned out from under a stale watch_state
        // row — skip it rather than failing the whole page over one 404.
        if let Ok(detail) = detail {
            let watched_at = state.watched_at.map(|dt| {
                format!("{:04}-{:02}-{:02}", dt.year(), u8::from(dt.month()), dt.day())
            });
            entries.push(WatchedEntry {
                item_id: detail.item.id.to_string(),
                title: detail.item.title,
                year: detail.item.year,
                poster_path: detail.item.primary_poster_path,
                completed_count: state.completed_count,
                watched_at,
            });
        }
    }
    Ok(entries)
}

#[component]
pub fn WatchedPage() -> Element {
    let auth = use_auth();
    let client_signal = auth.client;

    let mut resource = use_resource(move || {
        let client = client_signal.read().clone();
        async move { load_watched(client).await }
    });

    rsx! {
        div { class: "page page-watched",
            h1 { "Watched" }
            p { class: "page-subtitle",
                "Every title you've finished — this list is permanent and only changes if you remove something yourself."
            }
            {match &*resource.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    p { class: "page-error", "Couldn't load your watched list: {err}" }
                },
                Some(Ok(entries)) if entries.is_empty() => rsx! {
                    p { class: "page-empty",
                        "Nothing here yet — titles show up once you finish watching them."
                    }
                },
                Some(Ok(entries)) => rsx! {
                    div { class: "item-grid",
                        for entry in entries.iter() {
                            {
                                let item_id_for_remove = entry.item_id.clone();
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
                                            if entry.completed_count > 1 {
                                                span { class: "item-tile-rewatch",
                                                    "Watched {entry.completed_count}\u{00d7}"
                                                }
                                            }
                                        }
                                        if let Some(date) = &entry.watched_at {
                                            div { class: "item-tile-date", "Completed {date}" }
                                        }
                                        button {
                                            class: "item-tile-action",
                                            title: "Remove from Watched",
                                            onclick: move |_| {
                                                let client = client_signal.read().clone();
                                                let item_id = item_id_for_remove.clone();
                                                spawn(async move {
                                                    let _ = client.delete_watch_state(item_id).await;
                                                    resource.restart();
                                                });
                                            },
                                            "Remove"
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
