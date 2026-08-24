use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::playback_sessions;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// One row per playback session — the `streaming` crate's side of `POST
/// /playback/sessions` (see PHASE1_DESIGN.md's HTTP API surface and
/// "Incognito session" note: incognito only gates `WatchStateRepository`
/// writes, not this repository).
#[async_trait]
pub trait PlaybackSessionRepository {
    /// `decision` is `"direct_play"` or `"transcode"`;
    /// `transcode_profile_name` is `Some` only for the latter.
    async fn create_playback_session(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        media_file_id: Uuid,
        decision: &str,
        transcode_profile_name: Option<&str>,
        incognito: bool,
    ) -> Result<playback_sessions::Model>;

    async fn get_playback_session(&self, id: Uuid) -> Result<Option<playback_sessions::Model>>;

    /// `status = 'active'` sessions for a user, most recently started first.
    async fn list_active_playback_sessions(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<playback_sessions::Model>>;

    /// `status = 'active'` sessions whose `last_heartbeat_at` is older than
    /// `now - stale_after` — a client that crashed/lost connectivity
    /// without calling stop.
    async fn list_stale_playback_sessions(
        &self,
        stale_after: time::Duration,
    ) -> Result<Vec<playback_sessions::Model>>;

    /// Playback heartbeat: bumps `last_heartbeat_at` to now and updates the
    /// tracked position.
    async fn heartbeat_playback_session(
        &self,
        id: Uuid,
        position_ms: i64,
    ) -> Result<playback_sessions::Model>;

    /// Marks the session `stopped`, stamping `stopped_at`.
    async fn stop_playback_session(&self, id: Uuid) -> Result<playback_sessions::Model>;
}

#[async_trait]
impl PlaybackSessionRepository for StreamitStorage {
    async fn create_playback_session(
        &self,
        user_id: Uuid,
        media_item_id: Uuid,
        media_file_id: Uuid,
        decision: &str,
        transcode_profile_name: Option<&str>,
        incognito: bool,
    ) -> Result<playback_sessions::Model> {
        let now = OffsetDateTime::now_utc();
        let model = playback_sessions::ActiveModel {
            id: Set(Uuid::new_v4()),
            user_id: Set(user_id),
            media_item_id: Set(media_item_id),
            media_file_id: Set(media_file_id),
            decision: Set(decision.to_owned()),
            transcode_profile_name: Set(transcode_profile_name.map(str::to_owned)),
            incognito: Set(incognito),
            status: Set("active".to_owned()),
            position_ms: Set(0),
            started_at: Set(now),
            last_heartbeat_at: Set(now),
            stopped_at: Set(None),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn get_playback_session(&self, id: Uuid) -> Result<Option<playback_sessions::Model>> {
        Ok(playback_sessions::Entity::find_by_id(id)
            .one(&self.conn)
            .await?)
    }

    async fn list_active_playback_sessions(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<playback_sessions::Model>> {
        Ok(playback_sessions::Entity::find()
            .filter(playback_sessions::Column::UserId.eq(user_id))
            .filter(playback_sessions::Column::Status.eq("active"))
            .order_by_desc(playback_sessions::Column::StartedAt)
            .all(&self.conn)
            .await?)
    }

    async fn list_stale_playback_sessions(
        &self,
        stale_after: time::Duration,
    ) -> Result<Vec<playback_sessions::Model>> {
        let cutoff = OffsetDateTime::now_utc() - stale_after;
        Ok(playback_sessions::Entity::find()
            .filter(playback_sessions::Column::Status.eq("active"))
            .filter(playback_sessions::Column::LastHeartbeatAt.lt(cutoff))
            .all(&self.conn)
            .await?)
    }

    async fn heartbeat_playback_session(
        &self,
        id: Uuid,
        position_ms: i64,
    ) -> Result<playback_sessions::Model> {
        let existing = self
            .get_playback_session(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("playback_session {id}")))?;
        let mut active: playback_sessions::ActiveModel = existing.into();
        active.position_ms = Set(position_ms);
        active.last_heartbeat_at = Set(OffsetDateTime::now_utc());
        Ok(active.update(&self.conn).await?)
    }

    async fn stop_playback_session(&self, id: Uuid) -> Result<playback_sessions::Model> {
        let existing = self
            .get_playback_session(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("playback_session {id}")))?;
        let mut active: playback_sessions::ActiveModel = existing.into();
        active.status = Set("stopped".to_owned());
        active.stopped_at = Set(Some(OffsetDateTime::now_utc()));
        Ok(active.update(&self.conn).await?)
    }
}
