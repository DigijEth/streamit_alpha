//! `media_files` — 1:many off `media_items`, technical probe data. Added for
//! the media-scanner crate's scan pipeline: it walks the filesystem, calls
//! `transcode::probe()` on every discovered file, and needs somewhere to
//! persist those technical fields keyed by path. `transcode::MediaProbe`
//! itself is never referenced here — `storage` does not depend on
//! `transcode` (see PHASE1_DESIGN.md's dependency direction: it's
//! `media-scanner` that depends on both) — callers map probe output into
//! [`MediaFileSeed`] instead.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::media_files;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// Technical fields the scanner populates on a `media_files` row from
/// `transcode::probe()` output plus filesystem metadata. Mirrors the
/// nullable technical columns on `media_files` (see `MediaItemSeed` for the
/// equivalent on `media_items`).
#[derive(Debug, Default, Clone)]
pub struct MediaFileSeed {
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub bitrate_bps: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: Option<i64>,
    /// Best-effort 3D stereo-format auto-detected from the release filename
    /// (`"sbs"` / `"hsbs"`), or `None` when no known naming convention
    /// matched — same "no match found is not an error" philosophy as the
    /// rest of this seed's probe-derived fields. Not filled in from
    /// `transcode::probe()`: there's no reliable stream-level signal for
    /// stereo packing, so this comes from `media_scanner::filename::detect_stereo_format`
    /// instead.
    pub stereo_format: Option<String>,
    pub file_modified_at: Option<OffsetDateTime>,
}

#[async_trait]
pub trait MediaFileRepository {
    async fn get_media_file(&self, id: Uuid) -> Result<Option<media_files::Model>>;

    /// Looks up a `media_files` row by its exact path, regardless of which
    /// item it's attached to. The scan pipeline uses this to tell "this file
    /// was already scanned, update it in place" from "this is new".
    async fn get_media_file_by_path(&self, path: &str) -> Result<Option<media_files::Model>>;

    async fn list_media_files_by_item(&self, media_item_id: Uuid) -> Result<Vec<media_files::Model>>;

    /// Creates or updates the `media_files` row for `path` (matched by exact
    /// path, since there's no unique DB constraint on it — multiple
    /// `media_items` could theoretically share a path only in a corrupt
    /// scan, which this still tolerates by just taking the first match).
    /// Re-parents an existing row to `media_item_id` if a rescan resolves it
    /// to a different item (e.g. a corrected match). `is_primary` follows
    /// PHASE1_DESIGN.md decision #4: Phase 1 UI treats the primary file as
    /// the only one that matters, but the schema already supports more.
    async fn upsert_media_file(
        &self,
        media_item_id: Uuid,
        path: &str,
        is_primary: bool,
        seed: MediaFileSeed,
    ) -> Result<media_files::Model>;

    async fn delete_media_file(&self, id: Uuid) -> Result<()>;

    /// Direct correction of `stereo_format`, following the same precedent as
    /// every other `media_files` technical column (`codec`, `width`/`height`,
    /// ...): there is no per-field lock for these today (that machinery —
    /// `metadata_field_values` — is `media_items` metadata only), so this is
    /// a plain overwrite rather than a locked correction. As with those other
    /// technical fields, a later rescan's [`upsert_media_file`] will
    /// overwrite it again with the freshly auto-detected value.
    ///
    /// [`upsert_media_file`]: MediaFileRepository::upsert_media_file
    async fn set_stereo_format(
        &self,
        id: Uuid,
        stereo_format: Option<String>,
    ) -> Result<media_files::Model>;
}

#[async_trait]
impl MediaFileRepository for StreamitStorage {
    async fn get_media_file(&self, id: Uuid) -> Result<Option<media_files::Model>> {
        Ok(media_files::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn get_media_file_by_path(&self, path: &str) -> Result<Option<media_files::Model>> {
        Ok(media_files::Entity::find()
            .filter(media_files::Column::Path.eq(path))
            .one(&self.conn)
            .await?)
    }

    async fn list_media_files_by_item(&self, media_item_id: Uuid) -> Result<Vec<media_files::Model>> {
        Ok(media_files::Entity::find()
            .filter(media_files::Column::MediaItemId.eq(media_item_id))
            .all(&self.conn)
            .await?)
    }

    async fn upsert_media_file(
        &self,
        media_item_id: Uuid,
        path: &str,
        is_primary: bool,
        seed: MediaFileSeed,
    ) -> Result<media_files::Model> {
        let now = OffsetDateTime::now_utc();

        if let Some(existing) = self.get_media_file_by_path(path).await? {
            let mut active: media_files::ActiveModel = existing.into();
            active.media_item_id = Set(media_item_id);
            active.is_primary = Set(is_primary);
            active.container = Set(seed.container);
            active.video_codec = Set(seed.video_codec);
            active.audio_codec = Set(seed.audio_codec);
            active.width = Set(seed.width);
            active.height = Set(seed.height);
            active.bitrate_bps = Set(seed.bitrate_bps);
            active.duration_ms = Set(seed.duration_ms);
            active.size_bytes = Set(seed.size_bytes);
            active.stereo_format = Set(seed.stereo_format);
            active.file_modified_at = Set(seed.file_modified_at);
            active.updated_at = Set(now);
            Ok(active.update(&self.conn).await?)
        } else {
            let model = media_files::ActiveModel {
                id: Set(Uuid::new_v4()),
                media_item_id: Set(media_item_id),
                path: Set(path.to_owned()),
                is_primary: Set(is_primary),
                container: Set(seed.container),
                video_codec: Set(seed.video_codec),
                audio_codec: Set(seed.audio_codec),
                width: Set(seed.width),
                height: Set(seed.height),
                bitrate_bps: Set(seed.bitrate_bps),
                duration_ms: Set(seed.duration_ms),
                size_bytes: Set(seed.size_bytes),
                stereo_format: Set(seed.stereo_format),
                file_modified_at: Set(seed.file_modified_at),
                created_at: Set(now),
                updated_at: Set(now),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn delete_media_file(&self, id: Uuid) -> Result<()> {
        media_files::Entity::delete_by_id(id).exec(&self.conn).await?;
        Ok(())
    }

    async fn set_stereo_format(
        &self,
        id: Uuid,
        stereo_format: Option<String>,
    ) -> Result<media_files::Model> {
        let existing = self
            .get_media_file(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("media_file {id}")))?;
        let mut active: media_files::ActiveModel = existing.into();
        active.stereo_format = Set(stereo_format);
        active.updated_at = Set(OffsetDateTime::now_utc());
        Ok(active.update(&self.conn).await?)
    }
}
