//! `skip_segments` — intro/credits/recap markers for the Skip Intro / Skip
//! Recap / next-episode-at-credits player buttons (PHASE1_DESIGN.md
//! "Streaming-service playback features").
//!
//! The one rule this repository enforces itself, per the design doc
//! ("auto-detection never overwrites a user-set segment on re-analysis" —
//! the same corrections-always-win pattern used for metadata): a
//! `source='user'` row is never clobbered by [`SkipSegmentRepository::upsert_auto_detected`].
//! Only [`SkipSegmentRepository::set_user_segment`] can replace a user row,
//! and it always wins outright.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

use crate::entities::skip_segments;
use crate::error::Result;
use crate::StreamitStorage;

#[async_trait]
pub trait SkipSegmentRepository {
    async fn list_skip_segments(&self, media_item_id: Uuid) -> Result<Vec<skip_segments::Model>>;

    async fn get_skip_segment(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
    ) -> Result<Option<skip_segments::Model>>;

    /// Best-effort auto-detection write (`source='auto_detected'`). If a
    /// `source='user'` row already exists for `(media_item_id,
    /// segment_type)`, this is a no-op and returns the untouched existing
    /// row — auto-detection never overwrites a manual correction. Returns
    /// `Ok(None)` only if the caller passed no segment (see
    /// `media-analysis`, which skips writing entirely on a low-confidence
    /// or failed detection rather than calling this at all).
    async fn upsert_auto_detected(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
        start_ms: i64,
        end_ms: i64,
        confidence: f64,
    ) -> Result<skip_segments::Model>;

    /// `PATCH /items/{id}/skip-segments` manual fallback — always wins,
    /// `source='user'`, no confidence score (not a guess).
    async fn set_user_segment(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<skip_segments::Model>;

    async fn delete_skip_segment(&self, media_item_id: Uuid, segment_type: &str) -> Result<()>;
}

#[async_trait]
impl SkipSegmentRepository for StreamitStorage {
    async fn list_skip_segments(&self, media_item_id: Uuid) -> Result<Vec<skip_segments::Model>> {
        Ok(skip_segments::Entity::find()
            .filter(skip_segments::Column::MediaItemId.eq(media_item_id))
            .all(&self.conn)
            .await?)
    }

    async fn get_skip_segment(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
    ) -> Result<Option<skip_segments::Model>> {
        Ok(skip_segments::Entity::find()
            .filter(skip_segments::Column::MediaItemId.eq(media_item_id))
            .filter(skip_segments::Column::SegmentType.eq(segment_type))
            .one(&self.conn)
            .await?)
    }

    async fn upsert_auto_detected(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
        start_ms: i64,
        end_ms: i64,
        confidence: f64,
    ) -> Result<skip_segments::Model> {
        let existing = self.get_skip_segment(media_item_id, segment_type).await?;

        if let Some(existing) = existing {
            if existing.source == "user" {
                // Corrections always win over auto-detection — leave it.
                return Ok(existing);
            }
            let mut active: skip_segments::ActiveModel = existing.into();
            active.start_ms = Set(start_ms);
            active.end_ms = Set(end_ms);
            active.source = Set("auto_detected".to_owned());
            active.confidence = Set(Some(confidence));
            return Ok(active.update(&self.conn).await?);
        }

        let model = skip_segments::ActiveModel {
            id: Set(Uuid::new_v4()),
            media_item_id: Set(media_item_id),
            segment_type: Set(segment_type.to_owned()),
            start_ms: Set(start_ms),
            end_ms: Set(end_ms),
            source: Set("auto_detected".to_owned()),
            confidence: Set(Some(confidence)),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn set_user_segment(
        &self,
        media_item_id: Uuid,
        segment_type: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<skip_segments::Model> {
        let existing = self.get_skip_segment(media_item_id, segment_type).await?;

        if let Some(existing) = existing {
            let mut active: skip_segments::ActiveModel = existing.into();
            active.start_ms = Set(start_ms);
            active.end_ms = Set(end_ms);
            active.source = Set("user".to_owned());
            active.confidence = Set(None);
            return Ok(active.update(&self.conn).await?);
        }

        let model = skip_segments::ActiveModel {
            id: Set(Uuid::new_v4()),
            media_item_id: Set(media_item_id),
            segment_type: Set(segment_type.to_owned()),
            start_ms: Set(start_ms),
            end_ms: Set(end_ms),
            source: Set("user".to_owned()),
            confidence: Set(None),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn delete_skip_segment(&self, media_item_id: Uuid, segment_type: &str) -> Result<()> {
        skip_segments::Entity::delete_many()
            .filter(skip_segments::Column::MediaItemId.eq(media_item_id))
            .filter(skip_segments::Column::SegmentType.eq(segment_type))
            .exec(&self.conn)
            .await?;
        Ok(())
    }
}
