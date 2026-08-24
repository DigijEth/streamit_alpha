//! `trickplay_sprites` — scrub-bar preview thumbnail sheet layout metadata
//! (PHASE1_DESIGN.md "Trickplay scrub thumbnails"). One row per
//! `media_files` row; the sprite sheet image itself lives on disk under the
//! configurable trickplay cache dir, this table just records where it is
//! and how to slice it.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

use crate::entities::trickplay_sprites;
use crate::error::Result;
use crate::StreamitStorage;

#[async_trait]
pub trait TrickplaySpriteRepository {
    async fn get_trickplay_sprite(
        &self,
        media_file_id: Uuid,
    ) -> Result<Option<trickplay_sprites::Model>>;

    /// Best-effort generation write: replaces any existing sheet for this
    /// `media_file_id` (regeneration on rescan is expected to just
    /// overwrite — there's no user-correction concept for trickplay like
    /// there is for `skip_segments`).
    #[allow(clippy::too_many_arguments)]
    async fn upsert_trickplay_sprite(
        &self,
        media_file_id: Uuid,
        interval_ms: i64,
        sprite_sheet_path: &str,
        tile_width: i32,
        tile_height: i32,
        tile_count: i32,
    ) -> Result<trickplay_sprites::Model>;

    async fn delete_trickplay_sprite(&self, media_file_id: Uuid) -> Result<()>;
}

#[async_trait]
impl TrickplaySpriteRepository for StreamitStorage {
    async fn get_trickplay_sprite(
        &self,
        media_file_id: Uuid,
    ) -> Result<Option<trickplay_sprites::Model>> {
        Ok(trickplay_sprites::Entity::find()
            .filter(trickplay_sprites::Column::MediaFileId.eq(media_file_id))
            .one(&self.conn)
            .await?)
    }

    async fn upsert_trickplay_sprite(
        &self,
        media_file_id: Uuid,
        interval_ms: i64,
        sprite_sheet_path: &str,
        tile_width: i32,
        tile_height: i32,
        tile_count: i32,
    ) -> Result<trickplay_sprites::Model> {
        let existing = self.get_trickplay_sprite(media_file_id).await?;

        if let Some(existing) = existing {
            let mut active: trickplay_sprites::ActiveModel = existing.into();
            active.interval_ms = Set(interval_ms);
            active.sprite_sheet_path = Set(sprite_sheet_path.to_owned());
            active.tile_width = Set(tile_width);
            active.tile_height = Set(tile_height);
            active.tile_count = Set(tile_count);
            return Ok(active.update(&self.conn).await?);
        }

        let model = trickplay_sprites::ActiveModel {
            id: Set(Uuid::new_v4()),
            media_file_id: Set(media_file_id),
            interval_ms: Set(interval_ms),
            sprite_sheet_path: Set(sprite_sheet_path.to_owned()),
            tile_width: Set(tile_width),
            tile_height: Set(tile_height),
            tile_count: Set(tile_count),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn delete_trickplay_sprite(&self, media_file_id: Uuid) -> Result<()> {
        trickplay_sprites::Entity::delete_many()
            .filter(trickplay_sprites::Column::MediaFileId.eq(media_file_id))
            .exec(&self.conn)
            .await?;
        Ok(())
    }
}
