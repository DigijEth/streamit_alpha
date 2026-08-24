//! `/stats` — recap/Wrapped-style page, backed by `GET /api/v1/me/stats`
//! (`client_api::ApiClient::get_stats`). Per `docs/FRONTEND_DESIGN.md`'s
//! "Library & recap" section and open items: "a simple dashboard: hours
//! watched, titles finished, most-rewatched show... leaning tiles-only to
//! start." `StatsResponse` has no monthly breakdown field to chart from
//! (`period`, `total_watch_time_ms`, `titles_completed`, `most_rewatched`
//! only — see `crates/api-types/src/watch_state.rs`), so the hours-by-month
//! bar chart stays a follow-up once the backend actually returns
//! month-bucketed data; tiles are the complete, correct v1 per the doc.

use client_api::ApiClient;
use dioxus::prelude::*;

use crate::auth::use_auth;

const PERIODS: [(&str, &str); 4] =
    [("week", "This week"), ("month", "This month"), ("year", "This year"), ("all", "All time")];

async fn load_stats(client: ApiClient, period: String) -> Result<api_types::StatsResponse, String> {
    client
        .get_stats(Some(&period))
        .await
        .map_err(|err| err.to_string())
}

#[component]
pub fn StatsPage() -> Element {
    let auth = use_auth();
    let client_signal = auth.client;
    let mut period = use_signal(|| "year".to_string());

    let resource = use_resource(move || {
        let client = client_signal.read().clone();
        let period_value = period.read().clone();
        async move { load_stats(client, period_value).await }
    });

    rsx! {
        div { class: "page page-stats",
            h1 { "Stats" }
            p { class: "page-subtitle", "Your recap — computed on demand, nothing tracked beyond what powers Watched/Continue Watching." }

            div { class: "stats-period-picker",
                for (value, label) in PERIODS.iter() {
                    button {
                        key: "{value}",
                        class: if *period.read() == *value { "stats-period-button active" } else { "stats-period-button" },
                        onclick: {
                            let value = value.to_string();
                            move |_| period.set(value.clone())
                        },
                        "{label}"
                    }
                }
            }

            {match &*resource.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    p { class: "page-error", "Couldn't load your stats: {err}" }
                },
                Some(Ok(stats)) => {
                    let hours_watched = stats.total_watch_time_ms as f64 / 3_600_000.0;
                    let top_rewatch = stats.most_rewatched.first();
                    rsx! {
                        div { class: "stats-tiles",
                            div { class: "stats-tile",
                                span { class: "stats-tile-value", "{hours_watched:.1}" }
                                span { class: "stats-tile-label", "Hours watched" }
                            }
                            div { class: "stats-tile",
                                span { class: "stats-tile-value", "{stats.titles_completed}" }
                                span { class: "stats-tile-label", "Titles finished" }
                            }
                            div { class: "stats-tile",
                                if let Some(top) = top_rewatch {
                                    span { class: "stats-tile-value", "{top.title}" }
                                    span { class: "stats-tile-label", "Most rewatched — {top.completed_count}\u{00d7}" }
                                } else {
                                    span { class: "stats-tile-value", "—" }
                                    span { class: "stats-tile-label", "Most rewatched" }
                                }
                            }
                        }

                        if stats.most_rewatched.len() > 1 {
                            div { class: "stats-rewatch-list",
                                h2 { "Rewatched more than once" }
                                ul {
                                    for entry in stats.most_rewatched.iter().skip(1) {
                                        li { key: "{entry.media_item_id}",
                                            "{entry.title} — {entry.completed_count}\u{00d7}"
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
