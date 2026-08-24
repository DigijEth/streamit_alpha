//! Scrub-bar hover/drag thumbnail preview, driven by `GET
//! /items/{id}/trickplay`'s sprite sheet metadata
//! (`docs/PHASE1_DESIGN.md`'s "Trickplay scrub thumbnails" section).
//!
//! **Sprite grid assumption, flagged clearly:** `api_types::TrickplaySprite`
//! records `tile_count`/`tile_width`/`tile_height` but not the sheet's
//! column count, so which row/column a given tile sits in isn't fully
//! determined by the DTO alone. This renders the sheet as a square-ish grid
//! (`columns = ceil(sqrt(tile_count))`, the common layout `ffmpeg`'s tile
//! filter defaults to) — correct if `media-analysis` generates sheets that
//! way, wrong otherwise. Ideal fix is a `columns` field on the DTO; out of
//! scope for this page (`crates/api-types` isn't touched here).
//!
//! **Sprite image URL, flagged clearly:** `TrickplaySprite::sprite_sheet_path`
//! is a raw server-side filesystem path (`trickplay_sprites.sprite_sheet_path`,
//! see `crates/storage/src/entities/trickplay_sprites.rs`), and there is no
//! static-file route serving it yet under `crates/server/src/routes` — only
//! the JSON metadata endpoint this module consumes exists. This assumes the
//! conventional `GET /items/{id}/trickplay/sprite` image route documented on
//! [`sprite_sheet_image_url`] below; until a server route like that exists,
//! the `<img>` element renders a broken image but the hover/position math
//! (tile index, background offset, time label) is fully implemented and
//! ready the moment that route lands.

use api_types::TrickplaySprite;
use client_api::ApiClient;
use dioxus::prelude::*;
use uuid::Uuid;

/// `(column, row)` of the tile covering `time_ms`, under the square-grid
/// assumption documented on this module. Kept as the struct-based public
/// entry point (exercised by this module's tests below) alongside
/// [`tile_position_raw`], which is what [`TrickplayPreview`] actually calls.
#[allow(dead_code)]
pub fn tile_position(sprite: &TrickplaySprite, time_ms: i64) -> (u32, u32) {
    tile_position_raw(sprite.tile_count, sprite.interval_ms, time_ms)
}

/// Field-level version of [`tile_position`] — used by [`TrickplayPreview`]
/// directly since its props are the sprite's individual fields, not the
/// (non-`PartialEq`) `TrickplaySprite` struct itself.
pub fn tile_position_raw(tile_count: i32, interval_ms: i64, time_ms: i64) -> (u32, u32) {
    let tile_count_i64 = (tile_count.max(1)) as i64;
    let interval = interval_ms.max(1);
    let index = (time_ms / interval).clamp(0, tile_count_i64 - 1);
    let columns = ((tile_count.max(1)) as f64).sqrt().ceil() as i64;
    let columns = columns.max(1);
    ((index % columns) as u32, (index / columns) as u32)
}

/// Assumed sprite-image URL — see this module's doc comment.
pub fn sprite_sheet_image_url(client: &ApiClient, item_id: Uuid) -> String {
    client.url(&format!("/items/{item_id}/trickplay/sprite"))
}

/// Formats milliseconds as `H:MM:SS`/`M:SS` for the label under the preview.
pub fn format_timestamp(ms: i64) -> String {
    let total_seconds = (ms.max(0)) / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The floating preview card itself, positioned by the caller (`mod.rs`)
/// via `left_percent` along the scrub bar.
///
/// Takes the sprite's individual fields rather than `TrickplaySprite`
/// itself — `api_types::TrickplaySprite` doesn't derive `PartialEq`, which
/// `#[component]` requires of every prop (Dioxus memoizes components by
/// comparing old/new props), and adding that derive would mean touching
/// `crates/api-types`, out of scope for this page.
#[component]
pub fn TrickplayPreview(
    image_url: String,
    tile_width: i32,
    tile_height: i32,
    tile_count: i32,
    interval_ms: i64,
    time_ms: i64,
    left_percent: f64,
) -> Element {
    let (col, row) = tile_position_raw(tile_count, interval_ms, time_ms);
    let bg_x = -(col as i32 * tile_width);
    let bg_y = -(row as i32 * tile_height);

    rsx! {
        div {
            class: "trickplay-preview",
            style: "left: {left_percent}%",

            div {
                class: "trickplay-preview-image",
                style: "width: {tile_width}px; height: {tile_height}px; \
                        background-image: url('{image_url}'); \
                        background-position: {bg_x}px {bg_y}px;",
            }
            div { class: "trickplay-preview-time", "{format_timestamp(time_ms)}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn sprite() -> TrickplaySprite {
        TrickplaySprite {
            id: Uuid::new_v4(),
            media_file_id: Uuid::new_v4(),
            interval_ms: 10_000,
            sprite_sheet_path: "/tmp/sheet.jpg".to_string(),
            tile_width: 160,
            tile_height: 90,
            tile_count: 100,
        }
    }

    #[test]
    fn maps_time_to_first_tile() {
        assert_eq!(tile_position(&sprite(), 0), (0, 0));
    }

    #[test]
    fn wraps_into_next_row() {
        // columns = ceil(sqrt(100)) = 10, so tile index 10 is (0, 1).
        assert_eq!(tile_position(&sprite(), 100_000), (0, 1));
    }

    #[test]
    fn clamps_past_last_tile() {
        assert_eq!(tile_position(&sprite(), 999_000_000), (9, 9));
    }

    #[test]
    fn formats_timestamp() {
        assert_eq!(format_timestamp(0), "0:00");
        assert_eq!(format_timestamp(65_000), "1:05");
        assert_eq!(format_timestamp(3_661_000), "1:01:01");
    }
}
