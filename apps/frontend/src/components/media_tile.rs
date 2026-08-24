//! Poster card used inside a home-page row: artwork (or a text placeholder
//! when no poster has been matched yet), a title/year caption, and a small
//! actions row — Play / More info, plus an optional Add-to-My-List or
//! Remove action depending on which row the tile lives in. Play starts a
//! playback session and jumps straight to the player when the caller wires
//! `on_play` (see `crate::playback`); otherwise it just links to the item
//! detail page, same as More info. Reuses the
//! `item-tile*` class vocabulary already used by `pages::my_list` and
//! `pages::watched` for the poster/caption parts so a future shared
//! stylesheet styles all three consistently; adds a few new classes
//! (`*-progress`, `*-actions`, `*-overlay`) for the resume bar and the
//! hover-revealed action row called for by `docs/FRONTEND_DESIGN.md`'s
//! "poster cards, hover overlay with play/info/add actions" visual
//! direction.

use dioxus::prelude::*;
use uuid::Uuid;

use crate::route::Route;

#[component]
pub fn MediaTile(
    id: Uuid,
    title: String,
    year: Option<i32>,
    poster_path: Option<String>,
    /// Resume progress, 0.0-100.0 — only set for Continue Watching tiles.
    progress_percent: Option<f64>,
    /// Present => a remove ("x") button is shown, using this string as its
    /// `title`/tooltip (e.g. "Remove from Continue Watching").
    remove_label: Option<String>,
    on_remove: Option<EventHandler<()>>,
    /// Present => a "+" add-to-My-List button is shown.
    on_add_to_list: Option<EventHandler<()>>,
    /// Present => the hover-overlay "▶" action starts a playback session
    /// for this tile's item instead of merely linking to its detail page.
    on_play: Option<EventHandler<()>>,
) -> Element {
    let item_route = Route::ItemDetail { id: id.to_string() };
    let remove_title = remove_label.unwrap_or_else(|| "Remove".to_string());

    rsx! {
        div { class: "item-tile media-tile",
            Link { class: "item-tile-poster", to: item_route.clone(),
                if let Some(path) = poster_path.as_ref() {
                    img { src: "{path}", alt: "{title}", loading: "lazy" }
                } else {
                    div { class: "item-tile-poster-placeholder", "{title}" }
                }
                if let Some(pct) = progress_percent {
                    div { class: "media-tile-progress",
                        div {
                            class: "media-tile-progress-fill",
                            style: "width: {pct.clamp(0.0, 100.0)}%",
                        }
                    }
                }
            }
            div { class: "item-tile-title", "{title}" }
            div { class: "item-tile-meta",
                if let Some(y) = year {
                    span { class: "item-tile-year", "{y}" }
                }
            }
            div { class: "media-tile-actions",
                if let Some(handler) = on_play {
                    button {
                        class: "item-tile-action",
                        r#type: "button",
                        title: "Play",
                        onclick: move |_| handler.call(()),
                        "▶"
                    }
                } else {
                    Link { class: "item-tile-action", to: item_route.clone(), title: "Play", "▶" }
                }
                Link { class: "item-tile-action", to: item_route, title: "More info", "ⓘ" }
                if let Some(handler) = on_add_to_list {
                    button {
                        class: "item-tile-action",
                        r#type: "button",
                        title: "Add to My List",
                        onclick: move |_| handler.call(()),
                        "+"
                    }
                }
                if let Some(handler) = on_remove {
                    button {
                        class: "item-tile-action media-tile-action-remove",
                        r#type: "button",
                        title: "{remove_title}",
                        onclick: move |_| handler.call(()),
                        "✕"
                    }
                }
            }
        }
    }
}
