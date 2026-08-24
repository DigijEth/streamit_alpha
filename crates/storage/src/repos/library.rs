use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::{libraries, library_paths, library_provider_config};
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

#[async_trait]
pub trait LibraryRepository {
    async fn create_library(
        &self,
        name: &str,
        item_type: &str,
        paths: &[String],
    ) -> Result<libraries::Model>;
    async fn get_library(&self, id: Uuid) -> Result<Option<libraries::Model>>;
    async fn list_libraries(&self) -> Result<Vec<libraries::Model>>;
    async fn rename_library(&self, id: Uuid, name: &str) -> Result<libraries::Model>;
    async fn delete_library(&self, id: Uuid) -> Result<()>;

    async fn add_library_path(&self, library_id: Uuid, path: &str) -> Result<library_paths::Model>;
    async fn list_library_paths(&self, library_id: Uuid) -> Result<Vec<library_paths::Model>>;
    /// Removes a single `library_paths` row, scoped to `library_id` so a
    /// `path_id` belonging to another library can't be deleted through this
    /// library's endpoint. No-op (not an error) if no row matches, matching
    /// `delete_library`/`delete_subtitle`'s existing delete-by-id behavior.
    async fn remove_library_path(&self, library_id: Uuid, path_id: Uuid) -> Result<()>;

    /// Upserts a per-library provider priority override
    /// (`library_provider_config.priority`).
    async fn set_provider_priority(
        &self,
        library_id: Uuid,
        source_key: &str,
        priority: i32,
        enabled: bool,
    ) -> Result<library_provider_config::Model>;
    async fn list_provider_config(
        &self,
        library_id: Uuid,
    ) -> Result<Vec<library_provider_config::Model>>;
}

#[async_trait]
impl LibraryRepository for StreamitStorage {
    async fn create_library(
        &self,
        name: &str,
        item_type: &str,
        paths: &[String],
    ) -> Result<libraries::Model> {
        let now = OffsetDateTime::now_utc();
        let model = libraries::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(name.to_owned()),
            item_type: Set(item_type.to_owned()),
            created_at: Set(now),
            updated_at: Set(now),
        };
        let library = model.insert(&self.conn).await?;

        for path in paths {
            self.add_library_path(library.id, path).await?;
        }

        Ok(library)
    }

    async fn get_library(&self, id: Uuid) -> Result<Option<libraries::Model>> {
        Ok(libraries::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn list_libraries(&self) -> Result<Vec<libraries::Model>> {
        Ok(libraries::Entity::find().all(&self.conn).await?)
    }

    async fn rename_library(&self, id: Uuid, name: &str) -> Result<libraries::Model> {
        let existing = self
            .get_library(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("library {id}")))?;
        let mut active: libraries::ActiveModel = existing.into();
        active.name = Set(name.to_owned());
        active.updated_at = Set(OffsetDateTime::now_utc());
        Ok(active.update(&self.conn).await?)
    }

    async fn delete_library(&self, id: Uuid) -> Result<()> {
        libraries::Entity::delete_by_id(id).exec(&self.conn).await?;
        Ok(())
    }

    async fn add_library_path(&self, library_id: Uuid, path: &str) -> Result<library_paths::Model> {
        let model = library_paths::ActiveModel {
            id: Set(Uuid::new_v4()),
            library_id: Set(library_id),
            path: Set(path.to_owned()),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn list_library_paths(&self, library_id: Uuid) -> Result<Vec<library_paths::Model>> {
        use sea_orm::{ColumnTrait, QueryFilter};
        Ok(library_paths::Entity::find()
            .filter(library_paths::Column::LibraryId.eq(library_id))
            .all(&self.conn)
            .await?)
    }

    async fn remove_library_path(&self, library_id: Uuid, path_id: Uuid) -> Result<()> {
        use sea_orm::{ColumnTrait, QueryFilter};
        library_paths::Entity::delete_many()
            .filter(library_paths::Column::Id.eq(path_id))
            .filter(library_paths::Column::LibraryId.eq(library_id))
            .exec(&self.conn)
            .await?;
        Ok(())
    }

    async fn set_provider_priority(
        &self,
        library_id: Uuid,
        source_key: &str,
        priority: i32,
        enabled: bool,
    ) -> Result<library_provider_config::Model> {
        use sea_orm::{ColumnTrait, QueryFilter};
        let existing = library_provider_config::Entity::find()
            .filter(library_provider_config::Column::LibraryId.eq(library_id))
            .filter(library_provider_config::Column::SourceKey.eq(source_key))
            .one(&self.conn)
            .await?;

        if let Some(existing) = existing {
            let mut active: library_provider_config::ActiveModel = existing.into();
            active.priority = Set(priority);
            active.enabled = Set(enabled);
            Ok(active.update(&self.conn).await?)
        } else {
            let model = library_provider_config::ActiveModel {
                id: Set(Uuid::new_v4()),
                library_id: Set(library_id),
                source_key: Set(source_key.to_owned()),
                priority: Set(priority),
                enabled: Set(enabled),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn list_provider_config(
        &self,
        library_id: Uuid,
    ) -> Result<Vec<library_provider_config::Model>> {
        use sea_orm::{ColumnTrait, QueryFilter};
        Ok(library_provider_config::Entity::find()
            .filter(library_provider_config::Column::LibraryId.eq(library_id))
            .all(&self.conn)
            .await?)
    }
}
