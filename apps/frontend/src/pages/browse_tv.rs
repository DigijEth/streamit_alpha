//! `/browse/tv` — grid browse with filters (TV library). Backs onto
//! `GET /api/v1/items?library_id=...` (`client_api::ApiClient::list_items`
//! with `ListItemsParams::by_library`). Mirrors `browse_movies.rs` — see
//! that file's doc comment for why filtering/sorting happen client-side and
//! why the library id is resolved via a chained resource — except this page
//! resolves the library whose `item_type == Show` and each grid tile links
//! into a show's `/item/:id`, which is where season/episode browsing lives
//! (see `pages/item_detail/episodes.rs`).

use api_types::{MatchStatus, MediaItemSummary, MediaItemType};
use client_api::ListItemsParams;
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

#[derive(Clone, Copy, PartialEq)]
enum SortOrder {
    TitleAsc,
    TitleDesc,
    YearNewest,
    YearOldest,
}

#[component]
pub fn BrowseTvPage() -> Element {
    let auth = use_auth();

    let mut libraries_resource = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.list_libraries().await }
    });

    // See `browse_movies.rs`'s matching comment: the library-id read has to
    // happen inside this closure (not hoisted into a plain `let` above) for
    // `items_resource` to correctly re-run once the library list loads.
    let mut items_resource = use_resource(move || {
        let client = auth.client.read().clone();
        let library_id = libraries_resource.read().as_ref().and_then(|r| {
            r.as_ref().ok().and_then(|libs| {
                libs.iter()
                    .find(|lib| lib.item_type == MediaItemType::Show)
                    .map(|lib| lib.id)
            })
        });
        async move {
            match library_id {
                Some(id) => Some(
                    client
                        .list_items(&ListItemsParams::by_library(id).page_size(500))
                        .await,
                ),
                None => None,
            }
        }
    });

    let mut search = use_signal(String::new);
    let mut year_filter = use_signal(|| None::<i32>);
    let mut unmatched_only = use_signal(|| false);
    let mut sort_order = use_signal(|| SortOrder::TitleAsc);

    let years: Vec<i32> = {
        let mut years: Vec<i32> = items_resource
            .read()
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .and_then(|r| r.as_ref().ok())
            .map(|page| page.items.iter().filter_map(|i| i.year).collect())
            .unwrap_or_default();
        years.sort_unstable();
        years.dedup();
        years
    };

    rsx! {
        div { class: "page page-browse-tv",
            h1 { "TV Shows" }

            div { class: "browse-filters",
                input {
                    class: "filter-search",
                    r#type: "search",
                    placeholder: "Search shows…",
                    value: "{search}",
                    oninput: move |e| search.set(e.value()),
                }
                select {
                    class: "filter-year",
                    onchange: move |e| {
                        let v = e.value();
                        year_filter.set(if v.is_empty() { None } else { v.parse::<i32>().ok() });
                    },
                    option { value: "", "All years" }
                    for y in years.iter() {
                        option { value: "{y}", "{y}" }
                    }
                }
                select {
                    class: "filter-sort",
                    onchange: move |e| {
                        sort_order.set(match e.value().as_str() {
                            "title_desc" => SortOrder::TitleDesc,
                            "year_newest" => SortOrder::YearNewest,
                            "year_oldest" => SortOrder::YearOldest,
                            _ => SortOrder::TitleAsc,
                        });
                    },
                    option { value: "title_asc", "Title (A–Z)" }
                    option { value: "title_desc", "Title (Z–A)" }
                    option { value: "year_newest", "Year (newest)" }
                    option { value: "year_oldest", "Year (oldest)" }
                }
                label { class: "filter-unmatched",
                    input {
                        r#type: "checkbox",
                        checked: *unmatched_only.read(),
                        onchange: move |e| unmatched_only.set(e.checked()),
                    }
                    "Needs review only"
                }
                button {
                    class: "filter-refresh",
                    onclick: move |_| {
                        libraries_resource.restart();
                        items_resource.restart();
                    },
                    "Refresh"
                }
            }

            {match &*items_resource.read() {
                None => rsx! { p { class: "loading", "Loading libraries…" } },
                Some(None) => rsx! { p { class: "empty", "No TV library configured yet." } },
                Some(Some(Err(err))) => {
                    let msg = err.to_string();
                    rsx! { p { class: "error", "Failed to load shows: {msg}" } }
                }
                Some(Some(Ok(page))) => {
                    let mut items: Vec<&MediaItemSummary> = page
                        .items
                        .iter()
                        .filter(|i| {
                            let q = search.read();
                            let matches_search = q.is_empty()
                                || i.title.to_lowercase().contains(&q.to_lowercase());
                            let matches_year = year_filter.read().is_none_or(|y| i.year == Some(y));
                            let matches_status = !*unmatched_only.read()
                                || i.match_status != MatchStatus::Matched;
                            matches_search && matches_year && matches_status
                        })
                        .collect();

                    match *sort_order.read() {
                        SortOrder::TitleAsc => items.sort_by(|a, b| a.title.cmp(&b.title)),
                        SortOrder::TitleDesc => items.sort_by(|a, b| b.title.cmp(&a.title)),
                        SortOrder::YearNewest => items.sort_by(|a, b| b.year.cmp(&a.year)),
                        SortOrder::YearOldest => items.sort_by(|a, b| a.year.cmp(&b.year)),
                    }

                    if items.is_empty() {
                        rsx! { p { class: "empty", "No shows match the current filters." } }
                    } else {
                        rsx! {
                            div { class: "browse-grid",
                                for item in items.into_iter() {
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
                                        if let Some(y) = item.year {
                                            div { class: "grid-tile-year", "{y}" }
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
