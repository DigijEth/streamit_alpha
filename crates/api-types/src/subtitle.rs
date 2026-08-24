//! `subtitles` — embedded/sidecar/downloaded, language, sync offset,
//! provider + external id for downloaded ones.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::{MediaItemType, SubtitleOrigin};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subtitle {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub media_file_id: Option<Uuid>,
    pub origin: SubtitleOrigin,
    /// BCP-47 / ISO 639-2 language code, e.g. "en", "es".
    pub language: String,
    pub path: Option<String>,
    pub sync_offset_ms: i64,
    /// `SubtitleProvider::key()` for downloaded subtitles.
    pub provider_key: Option<String>,
    pub provider_external_id: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A search result from `SubtitleProvider::search`, not yet downloaded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleCandidate {
    pub provider_key: String,
    pub provider_external_id: String,
    /// BCP-47 / ISO 639-2 language code, e.g. "en", "es".
    pub language: String,
    /// "Forced" subtitles — foreign-dialogue-only tracks meant to stay on
    /// even when the user has subtitles otherwise disabled.
    pub is_forced: bool,
    /// Subtitles for the Deaf and Hard-of-hearing (includes sound cues, not
    /// just dialogue).
    pub is_sdh: bool,
    /// Subtitle file format/extension, e.g. "srt", "vtt", when the provider
    /// exposes it up front. `None` if it's only known after `download()`.
    pub format: Option<String>,
    /// Content hash for de-duplication, when the provider exposes one
    /// before download. `None` if only known after `download()`.
    pub download_hash: Option<String>,
    pub release_name: Option<String>,
    pub download_count: Option<i64>,
    pub rating: Option<f64>,
}

/// Parameters for `SubtitleProvider::search` — the context a provider needs
/// to look up subtitles for a given `media_items` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleQuery {
    pub media_item_id: Uuid,
    pub item_type: MediaItemType,
    pub title: String,
    pub year: Option<i32>,
    /// Season/episode numbers for `item_type == Episode` queries.
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    /// Cross-reference id (e.g. IMDB), when already known from a metadata
    /// match — narrows provider search significantly when present.
    pub imdb_id: Option<String>,
    /// BCP-47 / ISO 639-2 language codes to search for; empty means
    /// "provider default" (usually all languages).
    pub languages: Vec<String>,
    /// The media file's name, for providers that support hash/name-based
    /// matching (e.g. OpenSubtitles' `moviehash`/`query` params).
    pub file_name: Option<String>,
}

/// The result of `SubtitleProvider::download` — a subtitle now saved to
/// local disk, with the fields the `subtitles` table needs for a
/// `origin = 'downloaded'` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleFile {
    pub provider_key: String,
    pub provider_external_id: String,
    pub language: String,
    pub is_forced: bool,
    pub is_sdh: bool,
    /// Subtitle file format/extension, e.g. "srt", "vtt".
    pub format: String,
    /// Content hash of the downloaded bytes, for de-duplication.
    pub download_hash: String,
    /// Absolute path the file was written to, under the caller-configured
    /// download directory.
    pub file_path: String,
    pub file_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchRequest {
    pub language: Option<String>,
    pub provider_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleDownloadRequest {
    pub provider_key: String,
    pub provider_external_id: String,
    pub language: String,
}
