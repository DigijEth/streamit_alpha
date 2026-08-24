//! `media_files` — 1:many off `media_items`, technical probe data. Supports
//! multiple quality versions per item (Phase 1 UI only surfaces the primary
//! one, but the schema/DTO does not restrict it).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::StereoFormat;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaFile {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub path: String,
    pub is_primary: bool,

    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub bitrate_bps: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: Option<i64>,

    /// Best-effort 3D stereo-format auto-detected from the release filename
    /// at scan time. `None` means "not (detected as) 3D".
    pub stereo_format: Option<StereoFormat>,

    #[serde(with = "time::serde::rfc3339::option")]
    pub file_modified_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}
