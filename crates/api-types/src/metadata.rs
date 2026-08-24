//! `metadata_sources`, `provider_matches`, `metadata_field_values`,
//! `metadata_field_history` — the tables behind the correction workflow.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::{FieldChangeKind, FieldValueOrigin, MediaItemType};

/// `metadata_sources` — registry of provider keys (`tmdb`, `tvdb`, `omdb`,
/// `user`, `filename_parser`, ...). Deliberately a free-form key, not a
/// fixed enum, since providers are pluggable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataSource {
    pub id: Uuid,
    pub key: String,
    pub display_name: String,
    pub enabled: bool,
}

/// `provider_matches` — every candidate a provider returned for an item.
/// The full candidate list the correction UI browses (`GET /items/{id}/matches`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderMatch {
    pub id: Uuid,
    pub media_item_id: Uuid,
    /// `metadata_sources.key` this candidate came from (or `"user"` for a
    /// manually-entered match).
    pub source_key: String,
    pub external_id: String,
    pub item_type: MediaItemType,

    pub confidence: f64,
    pub is_selected: bool,

    /// The provider's response mapped into the shared normalized shape.
    pub normalized: NormalizedMediaMetadata,
    /// Raw provider payload, kept for debugging/re-normalization.
    pub raw_payload: JsonValue,

    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Every `MetadataProvider` maps its response into this shape; storage, the
/// correction API, and confidence scoring only ever see this normalized
/// form, never provider-specific fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedMediaMetadata {
    pub title: String,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,
    pub genres: Vec<String>,
    pub cast: Vec<CastMember>,
    pub crew: Vec<CrewMember>,
    pub artwork_urls: Vec<NormalizedArtworkUrl>,
    /// Cross-references to other providers' IDs for the same title
    /// (e.g. a TMDB result's known IMDB/TVDB id).
    pub external_ids: Vec<ExternalIdRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CastMember {
    pub name: String,
    pub character: Option<String>,
    pub order: Option<i32>,
    pub profile_image_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMember {
    pub name: String,
    pub job: String,
    pub department: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedArtworkUrl {
    pub image_type: crate::enums::ArtworkType,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalIdRef {
    pub source_key: String,
    pub external_id: String,
}

/// `metadata_field_values` — one row per (item, field). This is what makes
/// per-field mix-and-match-across-providers and per-field locking possible.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataFieldValue {
    pub id: Uuid,
    pub media_item_id: Uuid,
    /// e.g. "title", "overview", "year", "genres", "cast".
    pub field_name: String,
    pub value: JsonValue,
    pub origin: FieldValueOrigin,
    /// `metadata_sources.key` this value came from, if `origin == Provider`.
    pub source_key: Option<String>,
    /// The specific candidate this value was applied from, if any.
    pub provider_match_id: Option<Uuid>,
    pub locked: bool,
    pub updated_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// `metadata_field_history` — audit trail of every field change, including
/// `RescanSkippedLocked` entries so it's visible *why* something didn't update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataFieldHistoryEntry {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub field_name: String,
    pub change_kind: FieldChangeKind,
    pub old_value: Option<JsonValue>,
    pub new_value: Option<JsonValue>,
    pub source_key: Option<String>,
    pub changed_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub changed_at: OffsetDateTime,
}
