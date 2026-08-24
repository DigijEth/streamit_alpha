//! `libraries`, `library_paths`, `library_provider_config`.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::MediaItemType;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Library {
    pub id: Uuid,
    pub name: String,
    /// What kind of top-level items this library holds (movies vs. shows vs. games).
    pub item_type: MediaItemType,
    pub paths: Vec<LibraryPath>,
    pub provider_config: Vec<LibraryProviderConfig>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryPath {
    pub id: Uuid,
    pub library_id: Uuid,
    pub path: String,
}

/// Per-library provider priority override
/// (doc: "Per-library override via `library_provider_config.priority`").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryProviderConfig {
    pub id: Uuid,
    pub library_id: Uuid,
    /// `metadata_sources.key`, e.g. "tmdb", "tvdb", "omdb".
    pub source_key: String,
    /// Lower = tried first.
    pub priority: i32,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateLibraryRequest {
    pub name: String,
    pub item_type: MediaItemType,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateLibraryRequest {
    pub name: Option<String>,
    pub paths: Option<Vec<String>>,
    pub provider_config: Option<Vec<LibraryProviderConfig>>,
}

/// Response for `POST /libraries/{id}/scan`. The scan runs synchronously
/// (see `media_scanner::scan_library`'s doc comment) and this response
/// carries its full outcome — including `items_found`/`error`, mirroring
/// the `scan_jobs` row it just wrote — because there is no separate `GET
/// /libraries/{id}/scan-jobs`-shaped endpoint yet for a caller to poll for
/// that same information (see `apps/frontend/src/pages/admin/libraries.rs`'s
/// module doc comment).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanTriggerResponse {
    pub scan_job_id: Uuid,
    pub items_found: i32,
    /// Set when `items_found == 0` — explains *why* nothing was found
    /// (path doesn't exist, permission denied, or the path is accessible
    /// but simply holds no matching video files) rather than leaving a
    /// zero-item scan looking identical to bare success. `None` whenever at
    /// least one item was found.
    pub error: Option<String>,
}
