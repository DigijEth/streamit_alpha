use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, EntityTrait, QueryFilter, Set};
use serde_json::Value as JsonValue;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::{media_items, provider_matches};
use crate::error::{Result, StorageError};
use crate::repos::media_item::MediaItemRepository;
use crate::StreamitStorage;

#[async_trait]
pub trait MetadataCandidateRepository {
    /// Persists one candidate a provider's `search()`/`fetch()` returned.
    /// Called for every result, per the correction workflow: "persists
    /// every candidate to `provider_matches`".
    #[allow(clippy::too_many_arguments)]
    async fn add_candidate(
        &self,
        media_item_id: Uuid,
        source_key: &str,
        external_id: &str,
        item_type: &str,
        confidence: f64,
        normalized_payload: JsonValue,
        raw_payload: JsonValue,
    ) -> Result<provider_matches::Model>;

    async fn get_candidate(&self, id: Uuid) -> Result<Option<provider_matches::Model>>;

    /// The full candidate list the correction UI browses
    /// (`GET /items/{id}/matches`).
    async fn list_candidates(&self, media_item_id: Uuid) -> Result<Vec<provider_matches::Model>>;

    /// `POST /items/{id}/matches/{matchId}/select` — marks `match_id` as
    /// `is_selected`, unmarks any previously-selected candidate for the
    /// item, and flips `media_items.match_status` to `matched`. Does NOT
    /// itself apply fields — callers combine this with
    /// `MediaItemRepository::apply_provider_fields` so locks are respected
    /// in one place.
    async fn set_primary_match(&self, media_item_id: Uuid, match_id: Uuid) -> Result<()>;

    /// The computed review-queue view: `media_items` rows with
    /// `match_status IN ('unmatched', 'needs_review')`. Deliberately not a
    /// persisted queue table (see PHASE1_DESIGN.md decision #3).
    async fn list_needing_review(&self) -> Result<Vec<media_items::Model>>;
}

#[async_trait]
impl MetadataCandidateRepository for StreamitStorage {
    async fn add_candidate(
        &self,
        media_item_id: Uuid,
        source_key: &str,
        external_id: &str,
        item_type: &str,
        confidence: f64,
        normalized_payload: JsonValue,
        raw_payload: JsonValue,
    ) -> Result<provider_matches::Model> {
        let model = provider_matches::ActiveModel {
            id: Set(Uuid::new_v4()),
            media_item_id: Set(media_item_id),
            source_key: Set(source_key.to_owned()),
            external_id: Set(external_id.to_owned()),
            item_type: Set(item_type.to_owned()),
            confidence: Set(confidence),
            is_selected: Set(false),
            normalized_payload: Set(normalized_payload),
            raw_payload: Set(raw_payload),
            created_at: Set(OffsetDateTime::now_utc()),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn get_candidate(&self, id: Uuid) -> Result<Option<provider_matches::Model>> {
        Ok(provider_matches::Entity::find_by_id(id)
            .one(&self.conn)
            .await?)
    }

    async fn list_candidates(&self, media_item_id: Uuid) -> Result<Vec<provider_matches::Model>> {
        Ok(provider_matches::Entity::find()
            .filter(provider_matches::Column::MediaItemId.eq(media_item_id))
            .all(&self.conn)
            .await?)
    }

    async fn set_primary_match(&self, media_item_id: Uuid, match_id: Uuid) -> Result<()> {
        let target = self
            .get_candidate(match_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("provider_match {match_id}")))?;
        if target.media_item_id != media_item_id {
            return Err(StorageError::InvalidInput(format!(
                "match {match_id} does not belong to item {media_item_id}"
            )));
        }

        // Unselect any currently-selected candidate for this item.
        let others = provider_matches::Entity::find()
            .filter(
                Condition::all()
                    .add(provider_matches::Column::MediaItemId.eq(media_item_id))
                    .add(provider_matches::Column::IsSelected.eq(true)),
            )
            .all(&self.conn)
            .await?;
        for other in others {
            let mut active: provider_matches::ActiveModel = other.into();
            active.is_selected = Set(false);
            active.update(&self.conn).await?;
        }

        let mut active: provider_matches::ActiveModel = target.clone().into();
        active.is_selected = Set(true);
        active.update(&self.conn).await?;

        self.set_match_status(media_item_id, "matched", Some(target.confidence))
            .await?;

        Ok(())
    }

    async fn list_needing_review(&self) -> Result<Vec<media_items::Model>> {
        Ok(media_items::Entity::find()
            .filter(
                Condition::any()
                    .add(media_items::Column::MatchStatus.eq("unmatched"))
                    .add(media_items::Column::MatchStatus.eq("needs_review")),
            )
            .all(&self.conn)
            .await?)
    }
}
