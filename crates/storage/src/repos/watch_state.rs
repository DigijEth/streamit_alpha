use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::watch_state;
use crate::error::Result;
use crate::StreamitStorage;

/// Threshold (fraction of runtime) above which a play counts as "completed"
/// and increments `completed_count` — see PHASE1_DESIGN.md's Autoplay section.
pub const COMPLETION_THRESHOLD: f64 = 0.9;

#[async_trait]
pub trait WatchStateRepository {
    async fn get_watch_state(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
    ) -> Result<Option<watch_state::Model>>;

    async fn list_continue_watching(&self, user_id: Uuid) -> Result<Vec<watch_state::Model>>;

    /// Playback heartbeat: upserts position, marks `in_progress`, and — when
    /// `position_ms / duration_ms` crosses [`COMPLETION_THRESHOLD`] from a
    /// non-completed state — flips `watched = true`, stamps `watched_at`,
    /// and increments `completed_count` (the rewatch counter). Never called
    /// at all for an incognito session — no row is written, not merely hidden.
    async fn record_heartbeat(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        position_ms: i64,
        duration_ms: Option<i64>,
    ) -> Result<watch_state::Model>;

    /// Explicit watched/unwatched toggle, independent of playback position.
    async fn set_watched(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        watched: bool,
    ) -> Result<watch_state::Model>;

    async fn set_status(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        status: &str,
    ) -> Result<watch_state::Model>;

    /// `DELETE /me/watch-state/{itemId}` — clears the row entirely.
    async fn delete_watch_state(&self, user_id: Uuid, media_item_id: Uuid) -> Result<()>;

    /// `POST /items/{id}/watch-state/bulk` — bulk mark-season/show watched.
    async fn bulk_set_watched(
        &self,
        user_id: Uuid,
        media_item_ids: &[Uuid],
        watched: bool,
    ) -> Result<()>;
}

#[async_trait]
impl WatchStateRepository for StreamitStorage {
    async fn get_watch_state(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
    ) -> Result<Option<watch_state::Model>> {
        Ok(watch_state::Entity::find_by_id((user_id, media_item_id))
            .one(&self.conn)
            .await?)
    }

    async fn list_continue_watching(&self, user_id: Uuid) -> Result<Vec<watch_state::Model>> {
        Ok(watch_state::Entity::find()
            .filter(watch_state::Column::UserId.eq(user_id))
            .filter(watch_state::Column::Watched.eq(false))
            .all(&self.conn)
            .await?)
    }

    async fn record_heartbeat(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        position_ms: i64,
        duration_ms: Option<i64>,
    ) -> Result<watch_state::Model> {
        let now = OffsetDateTime::now_utc();
        let existing = self.get_watch_state(user_id, media_item_id).await?;

        let crosses_completion = duration_ms
            .filter(|d| *d > 0)
            .map(|d| position_ms as f64 / d as f64 >= COMPLETION_THRESHOLD)
            .unwrap_or(false);

        if let Some(existing) = existing {
            let was_watched = existing.watched;
            let mut completed_count = existing.completed_count;
            let mut watched = existing.watched;
            let mut watched_at = existing.watched_at;

            if crosses_completion && !was_watched {
                watched = true;
                watched_at = Some(now);
                completed_count += 1;
            }

            let mut active: watch_state::ActiveModel = existing.into();
            active.playback_position_ms = Set(position_ms);
            active.last_played_at = Set(Some(now));
            active.watched = Set(watched);
            active.watched_at = Set(watched_at);
            active.completed_count = Set(completed_count);
            active.status = Set("in_progress".to_owned());
            Ok(active.update(&self.conn).await?)
        } else {
            let model = watch_state::ActiveModel {
                user_id: Set(user_id),
                media_item_id: Set(media_item_id),
                playback_position_ms: Set(position_ms),
                watched: Set(crosses_completion),
                watched_at: Set(crosses_completion.then_some(now)),
                last_played_at: Set(Some(now)),
                completed_count: Set(if crosses_completion { 1 } else { 0 }),
                status: Set("in_progress".to_owned()),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn set_watched(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        watched: bool,
    ) -> Result<watch_state::Model> {
        let now = OffsetDateTime::now_utc();
        let existing = self.get_watch_state(user_id, media_item_id).await?;

        if let Some(existing) = existing {
            let completed_count = if watched && !existing.watched {
                existing.completed_count + 1
            } else {
                existing.completed_count
            };
            let mut active: watch_state::ActiveModel = existing.into();
            active.watched = Set(watched);
            active.watched_at = Set(watched.then_some(now));
            active.completed_count = Set(completed_count);
            active.status = Set(if watched {
                "completed".to_owned()
            } else {
                "in_progress".to_owned()
            });
            Ok(active.update(&self.conn).await?)
        } else {
            let model = watch_state::ActiveModel {
                user_id: Set(user_id),
                media_item_id: Set(media_item_id),
                playback_position_ms: Set(0),
                watched: Set(watched),
                watched_at: Set(watched.then_some(now)),
                last_played_at: Set(None),
                completed_count: Set(if watched { 1 } else { 0 }),
                status: Set(if watched {
                    "completed".to_owned()
                } else {
                    "in_progress".to_owned()
                }),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn set_status(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        status: &str,
    ) -> Result<watch_state::Model> {
        let existing = self.get_watch_state(user_id, media_item_id).await?;
        if let Some(existing) = existing {
            let mut active: watch_state::ActiveModel = existing.into();
            active.status = Set(status.to_owned());
            Ok(active.update(&self.conn).await?)
        } else {
            let model = watch_state::ActiveModel {
                user_id: Set(user_id),
                media_item_id: Set(media_item_id),
                playback_position_ms: Set(0),
                watched: Set(false),
                watched_at: Set(None),
                last_played_at: Set(None),
                completed_count: Set(0),
                status: Set(status.to_owned()),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn delete_watch_state(&self, user_id: Uuid, media_item_id: Uuid) -> Result<()> {
        watch_state::Entity::delete_by_id((user_id, media_item_id))
            .exec(&self.conn)
            .await?;
        Ok(())
    }

    async fn bulk_set_watched(
        &self,
        user_id: Uuid,
        media_item_ids: &[Uuid],
        watched: bool,
    ) -> Result<()> {
        // Each id is a distinct `(user_id, media_item_id)` row, so these are
        // independent read-then-write operations that don't race with each
        // other — safe to run concurrently instead of one round trip at a time.
        futures::future::try_join_all(
            media_item_ids
                .iter()
                .map(|&media_item_id| self.set_watched(user_id, media_item_id, watched)),
        )
        .await?;
        Ok(())
    }
}
