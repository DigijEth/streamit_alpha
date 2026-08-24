//! `app_settings` — generic global key/value application settings (see
//! `entities::app_settings`'s doc comment). Deliberately narrow and
//! unopinionated about the keyspace: this crate only provides the
//! get/set/prefix-scan primitives. Keys like `"provider.tmdb.api_key"` are
//! a convention owned by whatever calls this trait, not baked in here.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::entities::app_settings;
use crate::error::Result;
use crate::StreamitStorage;

/// Formats "now" as an RFC 3339 string for `app_settings.updated_at`'s plain
/// TEXT column (the table intentionally has no `timestamp_with_time_zone`
/// column — see the migration's doc comment).
fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("OffsetDateTime::now_utc() always formats as RFC 3339")
}

#[async_trait]
pub trait SettingsRepository {
    /// Reads a single setting by its exact key. `None` if unset.
    async fn get(&self, key: &str) -> Result<Option<app_settings::Model>>;

    /// Upserts `key`'s value (already JSON-encoded by the caller — this
    /// store doesn't parse or validate it) and stamps `updated_at` to now.
    async fn set(&self, key: &str, value: &str) -> Result<app_settings::Model>;

    /// Every setting whose key starts with `prefix`, ordered by key — e.g.
    /// `"provider."` to read back every provider credential at once, or
    /// `"provider.tmdb."` for just one provider's settings.
    async fn get_all_with_prefix(&self, prefix: &str) -> Result<Vec<app_settings::Model>>;
}

#[async_trait]
impl SettingsRepository for StreamitStorage {
    async fn get(&self, key: &str) -> Result<Option<app_settings::Model>> {
        Ok(app_settings::Entity::find_by_id(key.to_owned())
            .one(&self.conn)
            .await?)
    }

    async fn set(&self, key: &str, value: &str) -> Result<app_settings::Model> {
        let now = now_rfc3339();

        if let Some(existing) = self.get(key).await? {
            let mut active: app_settings::ActiveModel = existing.into();
            active.value = Set(value.to_owned());
            active.updated_at = Set(now);
            return Ok(active.update(&self.conn).await?);
        }

        let model = app_settings::ActiveModel {
            key: Set(key.to_owned()),
            value: Set(value.to_owned()),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn get_all_with_prefix(&self, prefix: &str) -> Result<Vec<app_settings::Model>> {
        Ok(app_settings::Entity::find()
            .filter(app_settings::Column::Key.starts_with(prefix))
            .order_by_asc(app_settings::Column::Key)
            .all(&self.conn)
            .await?)
    }
}
