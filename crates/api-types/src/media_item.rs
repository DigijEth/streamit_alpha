//! `media_items` — polymorphic base row for movie/show/season/episode.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::MatchStatus;
use crate::enums::MediaItemType;
use crate::media_file::MediaFile;

/// A single row from `media_items`. `parent_id` is a self-FK: episodes point
/// at seasons, seasons point at shows, movies/shows have no parent.
/// Display fields (title/overview/year/...) are denormalized and kept in
/// sync from `metadata_field_values` by the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: Uuid,
    pub library_id: Uuid,
    pub item_type: MediaItemType,
    pub parent_id: Option<Uuid>,

    // Ordering within a parent (season/episode number). None for movies/shows.
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,

    // Denormalized display fields, synced from metadata_field_values.
    pub title: String,
    pub sort_title: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,
    pub primary_poster_path: Option<String>,
    pub primary_backdrop_path: Option<String>,

    pub match_status: MatchStatus,
    pub match_confidence: Option<f64>,
    pub locked: bool,
    pub is_missing: bool,

    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Expanded detail view for `GET /items/{id}` — the base row plus its
/// technical files and (for shows/seasons) immediate children summaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemDetail {
    #[serde(flatten)]
    pub item: MediaItem,
    pub files: Vec<MediaFile>,
    pub children: Vec<MediaItemSummary>,
    /// Genres, as the matched provider gave them. Stored in
    /// `metadata_field_values` like every other provider-supplied field; read
    /// out here because nothing else surfaced them and a library that groups
    /// by genre has no other source.
    #[serde(default)]
    pub genres: Vec<String>,
    /// Scores from whichever rating sites the matched provider knows about.
    /// Empty when nothing matched, or when the providers that did match
    /// publish no scores — never a zero.
    #[serde(default)]
    pub ratings: Vec<crate::Rating>,
}

/// Lightweight row used in list/browse responses and as a child summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemSummary {
    pub id: Uuid,
    pub item_type: MediaItemType,
    pub parent_id: Option<Uuid>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub primary_poster_path: Option<String>,
    pub match_status: MatchStatus,
    /// Genres, so a library view can group by them without a request per row.
    #[serde(default)]
    pub genres: Vec<String>,
}

/// `GET /items/{id}/next` response — autoplay/up-next resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NextItemResponse {
    pub next_item: Option<MediaItemSummary>,
    /// Why nothing was found (end of series, etc.) when `next_item` is `None`.
    pub reason: Option<String>,
}

/// `GET /items/{id}/random-episode` response — Shuffle Play.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RandomEpisodeResponse {
    pub item: Option<MediaItemSummary>,
}
