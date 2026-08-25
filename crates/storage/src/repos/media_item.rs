use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::Value as JsonValue;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::{media_items, metadata_field_history, metadata_field_values};
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// Fields the scanner/matcher can seed or overwrite in one call. Mirrors the
/// denormalized display columns on `media_items`.
#[derive(Debug, Default, Clone)]
pub struct MediaItemSeed {
    pub title: String,
    pub sort_title: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,
    pub primary_poster_path: Option<String>,
    pub primary_backdrop_path: Option<String>,
}

#[async_trait]
pub trait MediaItemRepository {
    async fn get_item(&self, id: Uuid) -> Result<Option<media_items::Model>>;
    async fn list_items_by_library(&self, library_id: Uuid) -> Result<Vec<media_items::Model>>;
    async fn list_children(&self, parent_id: Uuid) -> Result<Vec<media_items::Model>>;

    /// Creates the item if no row exists for `(library_id, item_type,
    /// parent_id, title)` yet (the scanner's "found a file" step), else
    /// leaves the existing row's locked fields untouched and returns it.
    /// This is what step 1 of the correction workflow ("filename_parser
    /// seeds title/year, unlocked") calls.
    async fn upsert_from_scan(
        &self,
        library_id: Uuid,
        item_type: &str,
        parent_id: Option<Uuid>,
        index_number: Option<i32>,
        parent_index_number: Option<i32>,
        seed: MediaItemSeed,
    ) -> Result<media_items::Model>;

    /// Item-level convenience lock (`/items/{id}/lock`, `/unlock`).
    async fn set_locked(&self, id: Uuid, locked: bool) -> Result<()>;
    async fn set_missing(&self, id: Uuid, is_missing: bool) -> Result<()>;
    async fn set_match_status(&self, id: Uuid, status: &str, confidence: Option<f64>)
        -> Result<()>;

    /// `PATCH /items/{id}/fields/{field}` — direct field edit. Writes
    /// `metadata_field_values`, syncs the denormalized column on
    /// `media_items` if the field has one, and appends a
    /// `metadata_field_history` row. Locks by default.
    async fn apply_field_override(
        &self,
        media_item_id: Uuid,
        field_name: &str,
        value: JsonValue,
        lock: bool,
        updated_by: Option<Uuid>,
    ) -> Result<metadata_field_values::Model>;

    /// Applies every populated field from a normalized provider payload,
    /// skipping any field currently `locked = true` and logging
    /// `'rescan_skipped_locked'` for each one skipped.
    async fn apply_provider_fields(
        &self,
        media_item_id: Uuid,
        source_key: &str,
        provider_match_id: Uuid,
        fields: Vec<(String, JsonValue)>,
    ) -> Result<()>;

    async fn list_field_values(&self, media_item_id: Uuid)
        -> Result<Vec<metadata_field_values::Model>>;

    /// One named field for many items in a single query.
    ///
    /// A library listing needs each item's genres to group by them, and
    /// asking per item would be one round trip per row — a few hundred
    /// queries to render one screen. This asks once.
    async fn list_field_for_items(
        &self,
        media_item_ids: &[Uuid],
        field_name: &str,
    ) -> Result<Vec<metadata_field_values::Model>>;
    async fn get_field_value(
        &self,
        media_item_id: Uuid,
        field_name: &str,
    ) -> Result<Option<metadata_field_values::Model>>;
    async fn list_field_history(
        &self,
        media_item_id: Uuid,
    ) -> Result<Vec<metadata_field_history::Model>>;

    /// `GET /items/{id}/next` — next episode by `parent_id`/`index_number`
    /// ordering, falling back to next season.
    async fn next_item(&self, id: Uuid) -> Result<Option<media_items::Model>>;
}

#[async_trait]
impl MediaItemRepository for StreamitStorage {
    async fn get_item(&self, id: Uuid) -> Result<Option<media_items::Model>> {
        Ok(media_items::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn list_items_by_library(&self, library_id: Uuid) -> Result<Vec<media_items::Model>> {
        Ok(media_items::Entity::find()
            .filter(media_items::Column::LibraryId.eq(library_id))
            .all(&self.conn)
            .await?)
    }

    async fn list_children(&self, parent_id: Uuid) -> Result<Vec<media_items::Model>> {
        Ok(media_items::Entity::find()
            .filter(media_items::Column::ParentId.eq(parent_id))
            .order_by_asc(media_items::Column::IndexNumber)
            .all(&self.conn)
            .await?)
    }

    async fn upsert_from_scan(
        &self,
        library_id: Uuid,
        item_type: &str,
        parent_id: Option<Uuid>,
        index_number: Option<i32>,
        parent_index_number: Option<i32>,
        seed: MediaItemSeed,
    ) -> Result<media_items::Model> {
        let mut query = media_items::Entity::find()
            .filter(media_items::Column::LibraryId.eq(library_id))
            .filter(media_items::Column::ItemType.eq(item_type))
            .filter(media_items::Column::Title.eq(seed.title.clone()));
        query = match parent_id {
            Some(pid) => query.filter(media_items::Column::ParentId.eq(pid)),
            None => query.filter(media_items::Column::ParentId.is_null()),
        };

        if let Some(existing) = query.one(&self.conn).await? {
            return Ok(existing);
        }

        let now = OffsetDateTime::now_utc();
        let model = media_items::ActiveModel {
            id: Set(Uuid::new_v4()),
            library_id: Set(library_id),
            item_type: Set(item_type.to_owned()),
            parent_id: Set(parent_id),
            index_number: Set(index_number),
            parent_index_number: Set(parent_index_number),
            title: Set(seed.title),
            sort_title: Set(seed.sort_title),
            overview: Set(seed.overview),
            year: Set(seed.year),
            runtime_minutes: Set(seed.runtime_minutes),
            primary_poster_path: Set(seed.primary_poster_path),
            primary_backdrop_path: Set(seed.primary_backdrop_path),
            match_status: Set("unmatched".to_owned()),
            match_confidence: Set(None),
            locked: Set(false),
            is_missing: Set(false),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn set_locked(&self, id: Uuid, locked: bool) -> Result<()> {
        let existing = self
            .get_item(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("media_item {id}")))?;
        let mut active: media_items::ActiveModel = existing.into();
        active.locked = Set(locked);
        active.updated_at = Set(OffsetDateTime::now_utc());
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn set_missing(&self, id: Uuid, is_missing: bool) -> Result<()> {
        let existing = self
            .get_item(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("media_item {id}")))?;
        let mut active: media_items::ActiveModel = existing.into();
        active.is_missing = Set(is_missing);
        active.updated_at = Set(OffsetDateTime::now_utc());
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn set_match_status(
        &self,
        id: Uuid,
        status: &str,
        confidence: Option<f64>,
    ) -> Result<()> {
        let existing = self
            .get_item(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("media_item {id}")))?;
        let mut active: media_items::ActiveModel = existing.into();
        active.match_status = Set(status.to_owned());
        active.match_confidence = Set(confidence);
        active.updated_at = Set(OffsetDateTime::now_utc());
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn apply_field_override(
        &self,
        media_item_id: Uuid,
        field_name: &str,
        value: JsonValue,
        lock: bool,
        updated_by: Option<Uuid>,
    ) -> Result<metadata_field_values::Model> {
        let now = OffsetDateTime::now_utc();

        let existing = metadata_field_values::Entity::find()
            .filter(metadata_field_values::Column::MediaItemId.eq(media_item_id))
            .filter(metadata_field_values::Column::FieldName.eq(field_name))
            .one(&self.conn)
            .await?;

        let old_value = existing.as_ref().map(|m| m.value.clone());

        let saved = if let Some(existing) = existing {
            let mut active: metadata_field_values::ActiveModel = existing.into();
            active.value = Set(value.clone());
            active.origin = Set("manual".to_owned());
            active.source_key = Set(Some("user".to_owned()));
            active.provider_match_id = Set(None);
            active.locked = Set(lock);
            active.updated_by = Set(updated_by);
            active.updated_at = Set(now);
            active.update(&self.conn).await?
        } else {
            let model = metadata_field_values::ActiveModel {
                id: Set(Uuid::new_v4()),
                media_item_id: Set(media_item_id),
                field_name: Set(field_name.to_owned()),
                value: Set(value.clone()),
                origin: Set("manual".to_owned()),
                source_key: Set(Some("user".to_owned())),
                provider_match_id: Set(None),
                locked: Set(lock),
                updated_by: Set(updated_by),
                updated_at: Set(now),
            };
            model.insert(&self.conn).await?
        };

        let history = metadata_field_history::ActiveModel {
            id: Set(Uuid::new_v4()),
            media_item_id: Set(media_item_id),
            field_name: Set(field_name.to_owned()),
            change_kind: Set("manual_override".to_owned()),
            old_value: Set(old_value),
            new_value: Set(Some(value.clone())),
            source_key: Set(Some("user".to_owned())),
            changed_by: Set(updated_by),
            changed_at: Set(now),
        };
        history.insert(&self.conn).await?;

        sync_denormalized_field(self, media_item_id, field_name, &value).await?;

        Ok(saved)
    }

    async fn apply_provider_fields(
        &self,
        media_item_id: Uuid,
        source_key: &str,
        provider_match_id: Uuid,
        fields: Vec<(String, JsonValue)>,
    ) -> Result<()> {
        let now = OffsetDateTime::now_utc();

        for (field_name, value) in fields {
            let existing = metadata_field_values::Entity::find()
                .filter(metadata_field_values::Column::MediaItemId.eq(media_item_id))
                .filter(metadata_field_values::Column::FieldName.eq(field_name.clone()))
                .one(&self.conn)
                .await?;

            if let Some(existing) = existing {
                if existing.locked {
                    let history = metadata_field_history::ActiveModel {
                        id: Set(Uuid::new_v4()),
                        media_item_id: Set(media_item_id),
                        field_name: Set(field_name.clone()),
                        change_kind: Set("rescan_skipped_locked".to_owned()),
                        old_value: Set(Some(existing.value.clone())),
                        new_value: Set(Some(value.clone())),
                        source_key: Set(Some(source_key.to_owned())),
                        changed_by: Set(None),
                        changed_at: Set(now),
                    };
                    history.insert(&self.conn).await?;
                    continue;
                }

                let old_value = existing.value.clone();
                let mut active: metadata_field_values::ActiveModel = existing.into();
                active.value = Set(value.clone());
                active.origin = Set("provider".to_owned());
                active.source_key = Set(Some(source_key.to_owned()));
                active.provider_match_id = Set(Some(provider_match_id));
                active.updated_by = Set(None);
                active.updated_at = Set(now);
                active.update(&self.conn).await?;

                let history = metadata_field_history::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    media_item_id: Set(media_item_id),
                    field_name: Set(field_name.clone()),
                    change_kind: Set("updated".to_owned()),
                    old_value: Set(Some(old_value)),
                    new_value: Set(Some(value.clone())),
                    source_key: Set(Some(source_key.to_owned())),
                    changed_by: Set(None),
                    changed_at: Set(now),
                };
                history.insert(&self.conn).await?;
            } else {
                let model = metadata_field_values::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    media_item_id: Set(media_item_id),
                    field_name: Set(field_name.clone()),
                    value: Set(value.clone()),
                    origin: Set("provider".to_owned()),
                    source_key: Set(Some(source_key.to_owned())),
                    provider_match_id: Set(Some(provider_match_id)),
                    locked: Set(false),
                    updated_by: Set(None),
                    updated_at: Set(now),
                };
                model.insert(&self.conn).await?;

                let history = metadata_field_history::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    media_item_id: Set(media_item_id),
                    field_name: Set(field_name.clone()),
                    change_kind: Set("created".to_owned()),
                    old_value: Set(None),
                    new_value: Set(Some(value.clone())),
                    source_key: Set(Some(source_key.to_owned())),
                    changed_by: Set(None),
                    changed_at: Set(now),
                };
                history.insert(&self.conn).await?;
            }

            sync_denormalized_field(self, media_item_id, &field_name, &value).await?;
        }

        Ok(())
    }

    async fn list_field_values(
        &self,
        media_item_id: Uuid,
    ) -> Result<Vec<metadata_field_values::Model>> {
        Ok(metadata_field_values::Entity::find()
            .filter(metadata_field_values::Column::MediaItemId.eq(media_item_id))
            .all(&self.conn)
            .await?)
    }

    async fn list_field_for_items(
        &self,
        media_item_ids: &[Uuid],
        field_name: &str,
    ) -> Result<Vec<metadata_field_values::Model>> {
        if media_item_ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(metadata_field_values::Entity::find()
            .filter(metadata_field_values::Column::MediaItemId.is_in(media_item_ids.to_vec()))
            .filter(metadata_field_values::Column::FieldName.eq(field_name))
            .all(&self.conn)
            .await?)
    }

    async fn get_field_value(
        &self,
        media_item_id: Uuid,
        field_name: &str,
    ) -> Result<Option<metadata_field_values::Model>> {
        Ok(metadata_field_values::Entity::find()
            .filter(metadata_field_values::Column::MediaItemId.eq(media_item_id))
            .filter(metadata_field_values::Column::FieldName.eq(field_name))
            .one(&self.conn)
            .await?)
    }

    async fn list_field_history(
        &self,
        media_item_id: Uuid,
    ) -> Result<Vec<metadata_field_history::Model>> {
        Ok(metadata_field_history::Entity::find()
            .filter(metadata_field_history::Column::MediaItemId.eq(media_item_id))
            .order_by_desc(metadata_field_history::Column::ChangedAt)
            .all(&self.conn)
            .await?)
    }

    async fn next_item(&self, id: Uuid) -> Result<Option<media_items::Model>> {
        let Some(current) = self.get_item(id).await? else {
            return Ok(None);
        };
        let Some(season_id) = current.parent_id else {
            return Ok(None);
        };

        // Next episode within the same season.
        if let Some(index) = current.index_number {
            let next_in_season = media_items::Entity::find()
                .filter(media_items::Column::ParentId.eq(season_id))
                .filter(media_items::Column::IndexNumber.gt(index))
                .order_by_asc(media_items::Column::IndexNumber)
                .one(&self.conn)
                .await?;
            if next_in_season.is_some() {
                return Ok(next_in_season);
            }
        }

        // Fall back to the first episode of the next season under the same show.
        let Some(season) = self.get_item(season_id).await? else {
            return Ok(None);
        };
        let Some(show_id) = season.parent_id else {
            return Ok(None);
        };
        let Some(season_index) = season.index_number else {
            return Ok(None);
        };

        let next_season = media_items::Entity::find()
            .filter(media_items::Column::ParentId.eq(show_id))
            .filter(media_items::Column::ItemType.eq("season"))
            .filter(media_items::Column::IndexNumber.gt(season_index))
            .order_by_asc(media_items::Column::IndexNumber)
            .one(&self.conn)
            .await?;
        let Some(next_season) = next_season else {
            return Ok(None);
        };

        Ok(media_items::Entity::find()
            .filter(media_items::Column::ParentId.eq(next_season.id))
            .order_by_asc(media_items::Column::IndexNumber)
            .one(&self.conn)
            .await?)
    }
}

/// The denormalized display columns on `media_items` are kept in sync from
/// `metadata_field_values` for a small set of well-known field names; any
/// other `field_name` is a `metadata_field_values`-only value (e.g. cast,
/// genres) with no matching column.
async fn sync_denormalized_field(
    storage: &StreamitStorage,
    media_item_id: Uuid,
    field_name: &str,
    value: &JsonValue,
) -> Result<()> {
    let Some(existing) = storage.get_item(media_item_id).await? else {
        return Ok(());
    };
    let mut active: media_items::ActiveModel = existing.into();
    let mut touched = true;

    match field_name {
        "title" => active.title = Set(value.as_str().unwrap_or_default().to_owned()),
        "sort_title" => active.sort_title = Set(value.as_str().map(str::to_owned)),
        "overview" => active.overview = Set(value.as_str().map(str::to_owned)),
        "year" => active.year = Set(value.as_i64().map(|v| v as i32)),
        "runtime_minutes" => active.runtime_minutes = Set(value.as_i64().map(|v| v as i32)),
        "primary_poster_path" => {
            active.primary_poster_path = Set(value.as_str().map(str::to_owned))
        }
        "primary_backdrop_path" => {
            active.primary_backdrop_path = Set(value.as_str().map(str::to_owned))
        }
        _ => touched = false,
    }

    if touched {
        active.updated_at = Set(OffsetDateTime::now_utc());
        active.update(&storage.conn).await?;
    }

    Ok(())
}
