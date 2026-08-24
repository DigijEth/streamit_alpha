use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

use crate::entities::metadata_sources;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

#[async_trait]
pub trait MetadataSourceRepository {
    /// Idempotent: inserts a `metadata_sources` row for `key` if one
    /// doesn't already exist, else leaves the existing row untouched (so
    /// e.g. an admin's `enabled = false` override survives repeated calls
    /// across restarts). `provider_matches.source_key`,
    /// `metadata_field_values.source_key`, and
    /// `library_provider_config.source_key` are all FKs into this table —
    /// per PHASE1_DESIGN.md's "pluggable provider system" decision, this
    /// must be called once for every `MetadataProvider` key a deployment
    /// actually registers (not a hardcoded list baked into `storage`),
    /// since providers are pluggable at the registry, one layer up from
    /// this crate. `crates/server/src/main.rs` calls this for every
    /// registered provider at startup; anything that builds its own
    /// `ProviderRegistry` (e.g. an integration test with a stub provider)
    /// needs to do the same before writing a `provider_matches`/
    /// `metadata_field_values` row under that provider's key.
    async fn ensure_metadata_source(
        &self,
        key: &str,
        display_name: &str,
    ) -> Result<metadata_sources::Model>;

    /// Same as [`Self::ensure_metadata_source`] (idempotent — an existing
    /// row, including an admin's later override, is always left untouched),
    /// except a *newly inserted* row's `enabled` column is set to
    /// `default_enabled` instead of unconditionally `true`. For a provider
    /// that must not be silently active until an operator opts in (e.g.
    /// TUIMDB — see `metadata::providers::tuimdb`'s module doc comment for
    /// why), the caller passes `false`; every other provider keeps calling
    /// [`Self::ensure_metadata_source`], which is exactly this with
    /// `default_enabled: true`.
    async fn ensure_metadata_source_with_default_enabled(
        &self,
        key: &str,
        display_name: &str,
        default_enabled: bool,
    ) -> Result<metadata_sources::Model>;

    async fn list_metadata_sources(&self) -> Result<Vec<metadata_sources::Model>>;

    /// Flips `metadata_sources.enabled` for an existing `key` — the global
    /// provider on/off switch [`crate::MetadataSourceRepository`]'s callers
    /// (`plugin_api::providers::build_metadata_registry`'s enabled-filter)
    /// consult on every registry rebuild. `NotFound` if `key` has no row yet
    /// (it must have been seeded via [`Self::ensure_metadata_source`] first,
    /// which every registered `MetadataProvider` always is at server
    /// startup/reload — this is the real admin-facing counterpart to
    /// hand-editing that row directly, per `PATCH
    /// /admin/providers/{providerKey}/enabled`).
    async fn set_metadata_source_enabled(
        &self,
        key: &str,
        enabled: bool,
    ) -> Result<metadata_sources::Model>;
}

#[async_trait]
impl MetadataSourceRepository for StreamitStorage {
    async fn ensure_metadata_source(
        &self,
        key: &str,
        display_name: &str,
    ) -> Result<metadata_sources::Model> {
        self.ensure_metadata_source_with_default_enabled(key, display_name, true).await
    }

    async fn ensure_metadata_source_with_default_enabled(
        &self,
        key: &str,
        display_name: &str,
        default_enabled: bool,
    ) -> Result<metadata_sources::Model> {
        if let Some(existing) = metadata_sources::Entity::find()
            .filter(metadata_sources::Column::Key.eq(key))
            .one(&self.conn)
            .await?
        {
            return Ok(existing);
        }

        let model = metadata_sources::ActiveModel {
            id: Set(Uuid::new_v4()),
            key: Set(key.to_owned()),
            display_name: Set(display_name.to_owned()),
            enabled: Set(default_enabled),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn list_metadata_sources(&self) -> Result<Vec<metadata_sources::Model>> {
        Ok(metadata_sources::Entity::find().all(&self.conn).await?)
    }

    async fn set_metadata_source_enabled(
        &self,
        key: &str,
        enabled: bool,
    ) -> Result<metadata_sources::Model> {
        let existing = metadata_sources::Entity::find()
            .filter(metadata_sources::Column::Key.eq(key))
            .one(&self.conn)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("metadata_sources {key}")))?;
        let mut active: metadata_sources::ActiveModel = existing.into();
        active.enabled = Set(enabled);
        Ok(active.update(&self.conn).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_storage() -> StreamitStorage {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("connect to in-memory sqlite");
        storage.migrate().await.expect("run migrations");
        storage
    }

    #[tokio::test]
    async fn set_metadata_source_enabled_round_trips_on_and_off() {
        let storage = test_storage().await;
        storage
            .ensure_metadata_source("tmdb", "TMDB")
            .await
            .expect("seed tmdb row");

        let disabled = storage
            .set_metadata_source_enabled("tmdb", false)
            .await
            .expect("disable tmdb");
        assert!(!disabled.enabled);
        let listed = storage.list_metadata_sources().await.unwrap();
        assert!(listed.iter().any(|s| s.key == "tmdb" && !s.enabled));

        let enabled = storage
            .set_metadata_source_enabled("tmdb", true)
            .await
            .expect("re-enable tmdb");
        assert!(enabled.enabled);
        let listed = storage.list_metadata_sources().await.unwrap();
        assert!(listed.iter().any(|s| s.key == "tmdb" && s.enabled));
    }

    #[tokio::test]
    async fn set_metadata_source_enabled_errors_for_an_unknown_key() {
        let storage = test_storage().await;

        let err = storage
            .set_metadata_source_enabled("not-a-real-provider", true)
            .await
            .expect_err("unknown key must error, not silently insert a row");
        assert!(matches!(err, StorageError::NotFound(_)));
    }
}
