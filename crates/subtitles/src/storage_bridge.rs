//! Conversion from a freshly-downloaded [`SubtitleFile`] into a storage
//! `subtitles` row, using `storage`'s real entity types directly (per the
//! `subtitles` -> `storage` dependency in PHASE1_DESIGN.md's cargo
//! workspace layout).
//!
//! NOTE: the `subtitles` table (`storage::entities::subtitles`) currently
//! has no `is_sdh` / `format` / `download_hash` columns — only `is_forced`
//! made it into that table's schema. Those three fields still round-trip
//! through [`SubtitleCandidate`]/[`SubtitleFile`] in this crate (needed to
//! pick the right candidate and to de-duplicate downloads), but persisting
//! them would need a storage migration adding those columns; that's outside
//! this crate's scope, so this conversion only carries over what the table
//! actually has today. Actual DB writes (via a future `SubtitleRepository`)
//! are also out of scope here — this just builds the row.

use api_types::SubtitleFile;
use sea_orm::Set;
use storage::entities::subtitles::ActiveModel;
use time::OffsetDateTime;
use uuid::Uuid;

/// Builds an insertable `subtitles` row for a file that was just downloaded
/// via a [`crate::SubtitleProvider`], for `origin = 'downloaded'`.
pub fn downloaded_subtitle_active_model(
    file: &SubtitleFile,
    media_item_id: Uuid,
    media_file_id: Option<Uuid>,
) -> ActiveModel {
    ActiveModel {
        id: Set(Uuid::new_v4()),
        media_item_id: Set(media_item_id),
        media_file_id: Set(media_file_id),
        origin: Set("downloaded".to_owned()),
        language: Set(file.language.clone()),
        path: Set(Some(file.file_path.clone())),
        sync_offset_ms: Set(0),
        provider_key: Set(Some(file.provider_key.clone())),
        provider_external_id: Set(Some(file.provider_external_id.clone())),
        is_default: Set(false),
        is_forced: Set(file.is_forced),
        created_at: Set(OffsetDateTime::now_utc()),
    }
}
