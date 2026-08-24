//! `/mylist` — permanent "want to watch" list view, backed by
//! `GET /api/v1/me/watchlist` (`client_api::ApiClient::list_watchlist`),
//! independent of `watch_state` per `PHASE1_DESIGN.md`'s data model. See
//! `docs/FRONTEND_DESIGN.md`'s "Library & recap" section.

use client_api::ApiClient;
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

/// One row in the My List grid — `WatchlistEntry` only carries
/// `media_item_id` + `added_at`, joined here with the item's title/poster
/// fetched separately via `GET /items/{id}`.
#[derive(Clone, PartialEq)]
struct WatchlistRow {
    item_id: String,
    title: String,
    year: Option<i32>,
    poster_path: Option<String>,
    added_at: String,
}

async fn load_watchlist(client: ApiClient) -> Result<Vec<WatchlistRow>, String> {
    let mut entries = client
        .list_watchlist()
        .await
        .map_err(|err| err.to_string())?;
    // Most recently added first.
    entries.sort_by(|a, b| b.added_at.cmp(&a.added_at));

    // Each entry's item detail is an independent read — fetched
    // concurrently rather than one at a time, with order preserved by
    // `join_all` so the sort above still holds for the rendered list.
    let details =
        futures::future::join_all(entries.iter().map(|entry| client.get_item(entry.media_item_id)))
            .await;

    let mut rows = Vec::with_capacity(entries.len());
    for (entry, detail) in entries.into_iter().zip(details) {
        // An item can be deleted/rescanned out from under a stale watchlist
        // row — skip it rather than failing the whole page over one 404.
        if let Ok(detail) = detail {
            let added_at = format!(
                "{:04}-{:02}-{:02}",
                entry.added_at.year(),
                u8::from(entry.added_at.month()),
                entry.added_at.day()
            );
            rows.push(WatchlistRow {
                item_id: detail.item.id.to_string(),
                title: detail.item.title,
                year: detail.item.year,
                poster_path: detail.item.primary_poster_path,
                added_at,
            });
        }
    }
    Ok(rows)
}

#[component]
pub fn MyListPage() -> Element {
    let auth = use_auth();
    let client_signal = auth.client;

    let mut resource = use_resource(move || {
        let client = client_signal.read().clone();
        async move { load_watchlist(client).await }
    });

    rsx! {
        div { class: "page page-my-list",
            h1 { "My List" }
            p { class: "page-subtitle", "Titles you've saved to watch later." }
            {match &*resource.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    p { class: "page-error", "Couldn't load My List: {err}" }
                },
                Some(Ok(rows)) if rows.is_empty() => rsx! {
                    p { class: "page-empty",
                        "Your list is empty — add titles from their detail page to save them here."
                    }
                },
                Some(Ok(rows)) => rsx! {
                    div { class: "item-grid",
                        for row in rows.iter() {
                            {
                                let item_id_for_remove = row.item_id.clone();
                                rsx! {
                                    div { key: "{row.item_id}", class: "item-tile",
                                        Link { to: Route::ItemDetail { id: row.item_id.clone() },
                                            div { class: "item-tile-poster",
                                                if let Some(poster) = &row.poster_path {
                                                    img { src: "{poster}", alt: "{row.title}" }
                                                } else {
                                                    div { class: "item-tile-poster-placeholder", "{row.title}" }
                                                }
                                            }
                                            div { class: "item-tile-title", "{row.title}" }
                                        }
                                        div { class: "item-tile-meta",
                                            if let Some(year) = row.year {
                                                span { class: "item-tile-year", "{year}" }
                                            }
                                        }
                                        div { class: "item-tile-date", "Added {row.added_at}" }
                                        button {
                                            class: "item-tile-action",
                                            title: "Remove from My List",
                                            onclick: move |_| {
                                                let client = client_signal.read().clone();
                                                let item_id = item_id_for_remove.clone();
                                                spawn(async move {
                                                    let _ = client.remove_from_watchlist(item_id).await;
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
