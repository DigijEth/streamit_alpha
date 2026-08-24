//! `artwork` — parallel structure to `metadata_field_values` but
//! image-specific (local cache path, dimensions, per-image-type selection + lock).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::ArtworkType;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artwork {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub image_type: ArtworkType,
    pub local_path: String,
    pub source_key: Option<String>,
    pub source_url: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub is_selected: bool,
    pub locked: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
