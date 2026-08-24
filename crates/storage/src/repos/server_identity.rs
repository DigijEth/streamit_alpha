//! Typed access to the server's own identity and first-run state, stored in
//! `app_settings` under `server.*` / `setup.*`. Same rationale as
//! [`crate::repos::streaming_settings`]: the literal keys and their JSON
//! encoding live here and nowhere else.
//!
//! Why `setup.completed` is a stored flag rather than something derived:
//! `UserRepository::any_admin_exists` already answers "can anybody log in
//! yet", but that flips the moment the wizard's *first* step succeeds. An
//! operator who creates the admin and then closes the browser has a server
//! with an admin and no libraries, no name, and no streaming policy — and a
//! client connecting to it must be able to tell that apart from a finished
//! install so it can offer to resume the wizard. Only the wizard's last step
//! sets this.

use api_types::DEFAULT_SERVER_NAME;
use async_trait::async_trait;

use crate::error::{Result, StorageError};
use crate::repos::settings::SettingsRepository;
use crate::StreamitStorage;

/// The literal `app_settings` keys this module owns.
pub mod keys {
    /// JSON string — human label broadcast over mDNS for LAN discovery.
    /// Unset means `api_types::DEFAULT_SERVER_NAME`.
    pub const SERVER_NAME: &str = "server.name";
    /// JSON bool — set by the final step of the first-run wizard. Unset
    /// means `false`.
    pub const SETUP_COMPLETED: &str = "setup.completed";
}

#[async_trait]
pub trait ServerIdentityRepository {
    /// The instance's display name, or [`DEFAULT_SERVER_NAME`] when unset or
    /// unparseable. Never errors on bad stored data — an unnamed server must
    /// still be discoverable.
    async fn get_server_name(&self) -> Result<String>;

    /// Rejects an empty/whitespace-only name: mDNS advertises this string
    /// as the service instance name, and a blank one produces a server that
    /// shows up in every client's picker as an unlabelled row.
    async fn set_server_name(&self, name: &str) -> Result<()>;

    /// Whether the first-run wizard ran to completion. Unset or unparseable
    /// resolves to `false` — the safe answer, since offering the wizard
    /// again is recoverable while skipping it leaves the server
    /// unconfigured.
    async fn is_setup_completed(&self) -> Result<bool>;

    async fn set_setup_completed(&self, completed: bool) -> Result<()>;
}

#[async_trait]
impl ServerIdentityRepository for StreamitStorage {
    async fn get_server_name(&self) -> Result<String> {
        Ok(self
            .get(keys::SERVER_NAME)
            .await?
            .and_then(|row| serde_json::from_str::<String>(&row.value).ok())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SERVER_NAME.to_string()))
    }

    async fn set_server_name(&self, name: &str) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidInput(
                "server name must not be empty".to_string(),
            ));
        }
        let encoded = serde_json::to_string(trimmed)
            .map_err(|e| StorageError::InvalidInput(format!("failed to encode server name: {e}")))?;
        self.set(keys::SERVER_NAME, &encoded).await?;
        Ok(())
    }

    async fn is_setup_completed(&self) -> Result<bool> {
        Ok(self
            .get(keys::SETUP_COMPLETED)
            .await?
            .and_then(|row| serde_json::from_str::<bool>(&row.value).ok())
            .unwrap_or(false))
    }

    async fn set_setup_completed(&self, completed: bool) -> Result<()> {
        let encoded = serde_json::to_string(&completed).map_err(|e| {
            StorageError::InvalidInput(format!("failed to encode setup.completed: {e}"))
        })?;
        self.set(keys::SETUP_COMPLETED, &encoded).await?;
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

    #[tokio::test]
    async fn defaults_on_a_fresh_database() {
        let storage = test_storage().await;
        assert_eq!(
            storage.get_server_name().await.expect("get_server_name"),
            DEFAULT_SERVER_NAME
        );
        assert!(!storage.is_setup_completed().await.expect("is_setup_completed"));
    }

    #[tokio::test]
    async fn server_name_round_trips_and_is_trimmed() {
        let storage = test_storage().await;
        storage
            .set_server_name("  Living Room Server  ")
            .await
            .expect("set_server_name");
        assert_eq!(
            storage.get_server_name().await.expect("get_server_name"),
            "Living Room Server"
        );
    }

    /// An empty name would advertise an unlabelled row in every client's
    /// discovery picker, so it's rejected at the repo rather than left for
    /// each caller to remember.
    #[tokio::test]
    async fn empty_server_name_is_rejected() {
        let storage = test_storage().await;
        let err = storage
            .set_server_name("   ")
            .await
            .expect_err("blank name must be rejected");
        assert!(matches!(err, StorageError::InvalidInput(_)));
        assert_eq!(
            storage.get_server_name().await.expect("get_server_name"),
            DEFAULT_SERVER_NAME,
            "a rejected write must not have changed anything"
        );
    }

    #[tokio::test]
    async fn setup_completed_round_trips_both_ways() {
        let storage = test_storage().await;
        storage.set_setup_completed(true).await.expect("set true");
        assert!(storage.is_setup_completed().await.expect("get"));
        storage.set_setup_completed(false).await.expect("set false");
        assert!(!storage.is_setup_completed().await.expect("get"));
    }
}
