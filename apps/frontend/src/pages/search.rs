//! `/search` — title search. No dedicated backend search endpoint exists
//! (see `client-api`'s `items` module — `list_items` only filters by
//! `library_id`/`parent_id`), so, same as `browse_movies`/`browse_tv`, this
//! fetches every library's items and filters client-side by title — a
//! personal-media-library-sized catalog comfortably supports that. The
//! query lives in the URL (`/search?q=...`, `Route::Search { q }`) rather
//! than page-local-only state, so `crate::layout::AppShell`'s nav-bar
//! search box can just navigate here instead of reaching into this page's
//! internals, and a search is bookmarkable/shareable.

use api_types::{MatchStatus, MediaItemSummary, MediaItemType};
use client_api::{ApiClient, ListItemsParams};
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

async fn load_all_items(client: ApiClient) -> Result<Vec<MediaItemSummary>, String> {
    let libraries = client.list_libraries().await.map_err(|err| err.to_string())?;
    // One page request per library, independent of one another — fetched
    // concurrently instead of one library at a time.
    let pages = futures::future::join_all(libraries.iter().map(|library| {
        let params = ListItemsParams::by_library(library.id).page_size(1000);
        let client = &client;
        async move { client.list_items(&params).await }
    }))
    .await;
    let mut items = Vec::new();
    for page in pages {
        items.extend(page.map_err(|err| err.to_string())?.items);
    }
    Ok(items)
}

#[component]
pub fn SearchPage(q: String) -> Element {
    let auth = use_auth();
    let nav = use_navigator();
    let client_signal = auth.client;

    // The text box's live-edited value. Seeded from the `q` prop on first
    // mount; if the prop changes out from under an already-mounted page
    // (e.g. a link elsewhere on the same page navigates to a different
    // `?q=` without a full remount) this plain render-time comparison
    // re-seeds it, same "derived state" pattern `use_effect` would need a
    // tracked signal to express and `q` — a plain prop, not a signal — isn't.
    let mut query_input = use_signal(|| q.clone());
    let mut last_seen_q = use_signal(|| q.clone());
    if *last_seen_q.read() != q {
        last_seen_q.set(q.clone());
        query_input.set(q.clone());
    }

    let items_resource = use_resource(move || {
        let client = client_signal.read().clone();
        async move { load_all_items(client).await }
    });

    let submit = move || {
        let value = query_input.read().trim().to_string();
        nav.push(Route::Search { q: value });
    };

    let trimmed = q.trim().to_string();

    rsx! {
        div { class: "page page-search",
            h1 { "Search" }

            form {
                class: "search-form",
                onsubmit: move |evt| {
                    evt.prevent_default();
                    submit();
                },
                input {
                    r#type: "search",
                    placeholder: "Search movies and shows…",
                    value: "{query_input}",
                    autofocus: true,
                    oninput: move |evt| query_input.set(evt.value()),
                }
                button { r#type: "submit", "Search" }
            }

            if trimmed.is_empty() {
                p { class: "page-subtitle", "Search your library by title." }
            } else {
                {match &*items_resource.read() {
                    None => rsx! { p { class: "page-loading", "Loading…" } },
                    Some(Err(err)) => rsx! { p { class: "page-error", "Search failed: {err}" } },
                    Some(Ok(items)) => {
                        let needle = trimmed.to_lowercase();
                        let mut results: Vec<&MediaItemSummary> = items
                            .iter()
                            .filter(|item| {
                                matches!(item.item_type, MediaItemType::Movie | MediaItemType::Show)
                                    && item.title.to_lowercase().contains(&needle)
                            })
                            .collect();
                        results.sort_by(|a, b| a.title.cmp(&b.title));

                        if results.is_empty() {
                            rsx! { p { class: "page-empty", "No titles match \"{trimmed}\"." } }
                        } else {
                            rsx! {
                                div { class: "browse-grid",
                                    for item in results.into_iter() {
                                        Link {
                                            key: "{item.id}",
                                            class: "grid-tile",
                                            to: Route::ItemDetail { id: item.id.to_string() },
                                            div { class: "grid-tile-poster",
                                                if let Some(poster) = &item.primary_poster_path {
                                                    img { src: "{poster}", alt: "{item.title}" }
                                                } else {
                                                    div { class: "poster-placeholder", "{item.title}" }
                                                }
                                                if item.match_status != MatchStatus::Matched {
                                                    span { class: "needs-review-badge", "Needs review" }
                                                }
                                            }
                                            div { class: "grid-tile-title", "{item.title}" }
                                            div { class: "grid-tile-meta",
                                                if let Some(y) = item.year {
                                                    span { class: "grid-tile-year", "{y}" }
                                                }
                                                span { class: "grid-tile-type",
                                                    {if item.item_type == MediaItemType::Show { "TV Show" } else { "Movie" }}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }}
            }
        }
    }
}
