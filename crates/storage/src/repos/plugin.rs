//! `plugins` — the installed-app registry backing the admin
//! "Apps / Plugins" page.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::plugins;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// What a plugin declares about itself at install/startup.
///
/// `enabled` and `settings` are *initial* values only — see
/// [`PluginRepository::upsert_plugin`] for why a re-registration never
/// overwrites them.
#[derive(Debug, Clone)]
pub struct PluginRegistration {
    pub plugin_key: String,
    pub display_name: String,
    /// `api_types::PluginKind::as_storage_str`'s spelling. Stored as free
    /// text so an unknown category can't fail an install.
    pub kind: String,
    pub enabled: bool,
    /// JSON document, opaque to the server.
    pub settings: String,
}

#[async_trait]
pub trait PluginRepository {
    /// Registers a plugin, or refreshes an already-registered one's
    /// `display_name`/`kind`.
    ///
    /// A repeat call deliberately does **not** touch `enabled` or
    /// `settings`: registration happens on every server start, so
    /// overwriting them there would reset the admin's choices — a plugin
    /// disabled on the Apps page would silently come back on the next
    /// restart. Those two are changed only through
    /// [`PluginRepository::set_plugin_enabled`] /
    /// [`PluginRepository::set_plugin_settings`].
    async fn upsert_plugin(&self, registration: PluginRegistration) -> Result<plugins::Model>;

    /// Ordered by `display_name` — a stable, human-meaningful list order.
    async fn list_plugins(&self) -> Result<Vec<plugins::Model>>;

    async fn get_plugin(&self, plugin_key: &str) -> Result<Option<plugins::Model>>;

    /// `NotFound` for an unregistered key rather than creating a row: the
    /// admin UI can only toggle plugins that actually exist, and an
    /// autovivified row would be a plugin with no code behind it.
    async fn set_plugin_enabled(&self, plugin_key: &str, enabled: bool) -> Result<plugins::Model>;

    /// Replaces the whole settings document (the server has no schema for
    /// it and therefore no basis on which to merge). `settings` must be
    /// valid JSON — validated here so a malformed blob can't be stored and
    /// then break every later read of the list.
    async fn set_plugin_settings(
        &self,
        plugin_key: &str,
        settings: &str,
    ) -> Result<plugins::Model>;

    async fn delete_plugin(&self, plugin_key: &str) -> Result<()>;
}

#[async_trait]
impl PluginRepository for StreamitStorage {
    async fn upsert_plugin(&self, registration: PluginRegistration) -> Result<plugins::Model> {
        let now = OffsetDateTime::now_utc();

        if let Some(existing) = self.get_plugin(&registration.plugin_key).await? {
            let mut active: plugins::ActiveModel = existing.into();
            active.display_name = Set(registration.display_name);
            active.kind = Set(registration.kind);
            active.updated_at = Set(now);
            // `enabled`/`settings` intentionally untouched — see the trait
            // method's doc comment.
            return Ok(active.update(&self.conn).await?);
        }

        serde_json::from_str::<serde_json::Value>(&registration.settings).map_err(|e| {
            StorageError::InvalidInput(format!(
                "plugin {} settings must be valid JSON: {e}",
                registration.plugin_key
            ))
        })?;

        let model = plugins::ActiveModel {
            id: Set(Uuid::new_v4()),
            plugin_key: Set(registration.plugin_key),
            display_name: Set(registration.display_name),
            kind: Set(registration.kind),
            enabled: Set(registration.enabled),
            settings: Set(registration.settings),
            installed_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn list_plugins(&self) -> Result<Vec<plugins::Model>> {
        Ok(plugins::Entity::find()
            .order_by_asc(plugins::Column::DisplayName)
            .all(&self.conn)
            .await?)
    }

    async fn get_plugin(&self, plugin_key: &str) -> Result<Option<plugins::Model>> {
        Ok(plugins::Entity::find()
            .filter(plugins::Column::PluginKey.eq(plugin_key))
            .one(&self.conn)
            .await?)
    }

    async fn set_plugin_enabled(&self, plugin_key: &str, enabled: bool) -> Result<plugins::Model> {
        let existing = self
            .get_plugin(plugin_key)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("plugin {plugin_key}")))?;
        let mut active: plugins::ActiveModel = existing.into();
        active.enabled = Set(enabled);
        active.updated_at = Set(OffsetDateTime::now_utc());
        Ok(active.update(&self.conn).await?)
    }

    async fn set_plugin_settings(
        &self,
        plugin_key: &str,
        settings: &str,
    ) -> Result<plugins::Model> {
        serde_json::from_str::<serde_json::Value>(settings).map_err(|e| {
            StorageError::InvalidInput(format!("plugin {plugin_key} settings must be valid JSON: {e}"))
        })?;

        let existing = self
            .get_plugin(plugin_key)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("plugin {plugin_key}")))?;
        let mut active: plugins::ActiveModel = existing.into();
        active.settings = Set(settings.to_owned());
        active.updated_at = Set(OffsetDateTime::now_utc());
        Ok(active.update(&self.conn).await?)
    }

    async fn delete_plugin(&self, plugin_key: &str) -> Result<()> {
        plugins::Entity::delete_many()
            .filter(plugins::Column::PluginKey.eq(plugin_key))
            .exec(&self.conn)
            .await?;
        Ok(())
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

    fn registration(key: &str) -> PluginRegistration {
        PluginRegistration {
            plugin_key: key.to_string(),
            display_name: "Trakt Scrobbler".to_string(),
            kind: "scrobbler".to_string(),
            enabled: true,
            settings: "{}".to_string(),
        }
    }

    /// The restart-safety property: re-registering on every server start
    /// must not undo what the admin chose on the Apps page.
    #[tokio::test]
    async fn re_registration_preserves_enabled_and_settings() {
        let storage = test_storage().await;
        storage.upsert_plugin(registration("trakt")).await.expect("install");

        storage
            .set_plugin_enabled("trakt", false)
            .await
            .expect("admin disables it");
        storage
            .set_plugin_settings("trakt", r#"{"username":"me"}"#)
            .await
            .expect("admin configures it");

        let mut again = registration("trakt");
        again.display_name = "Trakt".to_string();
        let after = storage.upsert_plugin(again).await.expect("restart re-register");

        assert_eq!(after.display_name, "Trakt", "metadata does refresh");
        assert!(!after.enabled, "a restart must not re-enable a disabled plugin");
        assert_eq!(after.settings, r#"{"username":"me"}"#);
        assert_eq!(storage.list_plugins().await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn toggling_an_unknown_plugin_errors_instead_of_creating_one() {
        let storage = test_storage().await;
        let err = storage
            .set_plugin_enabled("not-installed", true)
            .await
            .expect_err("must not autovivify a plugin with no code behind it");
        assert!(matches!(err, StorageError::NotFound(_)));
    }

    #[tokio::test]
    async fn malformed_settings_are_rejected() {
        let storage = test_storage().await;
        storage.upsert_plugin(registration("trakt")).await.expect("install");

        let err = storage
            .set_plugin_settings("trakt", "{not json")
            .await
            .expect_err("invalid JSON must be rejected at write time");
        assert!(matches!(err, StorageError::InvalidInput(_)));
        assert_eq!(
            storage.get_plugin("trakt").await.expect("get").unwrap().settings,
            "{}",
            "a rejected write must leave the stored document untouched"
        );
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let storage = test_storage().await;
        storage.upsert_plugin(registration("trakt")).await.expect("install");
        storage.delete_plugin("trakt").await.expect("delete");
        assert!(storage.get_plugin("trakt").await.expect("get").is_none());
    }
}
