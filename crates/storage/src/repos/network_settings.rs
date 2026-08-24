//! Typed access to the listener/remote-access overrides stored in
//! `app_settings` under the `network.*` namespace.
//!
//! Unlike [`crate::StreamingSettingsRepository`], this repo hands back
//! `Option`s rather than resolved defaults, and that difference is
//! load-bearing. A streaming setting has exactly one source of truth (the
//! database) so "unset" and "the default" are the same answer. A network
//! setting has *two*: `config::ServerConfig`'s `port`/`mode`, resolved from
//! the file/env layer before the process ever starts listening, and these
//! rows. "Unset" here must therefore mean "defer to config", not "8080" —
//! collapsing the two would silently override an operator's
//! `STREAMIT_SERVER__PORT` with a default nobody chose. Resolution against
//! config happens exactly once, in
//! `server::routes::network_settings::resolve_network_settings`, which both
//! the admin route and startup read through.
//!
//! Decoding is lenient in the same way and for the same reason as the
//! streaming repo: a hand-edited or version-skewed value decodes as absent
//! (and therefore falls back to config) rather than failing the read. A
//! malformed row must never be able to stop the server from working out
//! what port to bind.

use async_trait::async_trait;
use serde::de::DeserializeOwned;

use crate::error::{Result, StorageError};
use crate::repos::settings::SettingsRepository;
use crate::StreamitStorage;

/// The literal `app_settings` keys backing [`NetworkOverrides`]. These
/// strings appear nowhere else in the codebase.
pub mod keys {
    /// Shared prefix — one `get_all_with_prefix` reads the whole group.
    pub const PREFIX: &str = "network.";

    /// JSON bool. Requests external (TLS + UPnP) binding on next start.
    pub const REMOTE_ACCESS_ENABLED: &str = "network.remote_access_enabled";
    /// JSON number (u16), 1–65535.
    pub const PORT: &str = "network.port";
    /// JSON string; `""` means "no public hostname", which is distinct from
    /// the key being absent (absent = fall back to
    /// `config.server.public_hostname`).
    pub const PUBLIC_HOSTNAME: &str = "network.public_hostname";
}

/// The `network.*` rows as they actually exist. `None` on a field means the
/// key is absent (or unparseable) and the config layer's value stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkOverrides {
    pub remote_access_enabled: Option<bool>,
    pub port: Option<u16>,
    pub public_hostname: Option<String>,
}

#[async_trait]
pub trait NetworkSettingsRepository {
    /// Reads every `network.*` override. Never fails on bad stored data —
    /// only on a database error.
    async fn get_network_overrides(&self) -> Result<NetworkOverrides>;

    /// Writes only the fields that are `Some`, leaving the others' rows
    /// untouched. This is the one repo where a partial write is the right
    /// primitive rather than read-merge-write: the merge that matters here
    /// is against *config*, not against the previous row, and it belongs in
    /// the layer that can see both.
    async fn set_network_overrides(&self, overrides: &NetworkOverrides) -> Result<()>;
}

fn decode<T: DeserializeOwned>(
    values: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<T> {
    values
        .get(key)
        .and_then(|raw| serde_json::from_str::<T>(raw).ok())
}

#[async_trait]
impl NetworkSettingsRepository for StreamitStorage {
    async fn get_network_overrides(&self) -> Result<NetworkOverrides> {
        let values: std::collections::HashMap<String, String> = self
            .get_all_with_prefix(keys::PREFIX)
            .await?
            .into_iter()
            .map(|row| (row.key, row.value))
            .collect();

        Ok(NetworkOverrides {
            remote_access_enabled: decode(&values, keys::REMOTE_ACCESS_ENABLED),
            // A stored `0` is meaningless as a listen port and would make
            // the server bind an arbitrary ephemeral port that no client
            // could ever be told about — treat it as absent.
            port: decode::<u16>(&values, keys::PORT).filter(|p| *p != 0),
            public_hostname: decode(&values, keys::PUBLIC_HOSTNAME),
        })
    }

    async fn set_network_overrides(&self, overrides: &NetworkOverrides) -> Result<()> {
        if let Some(enabled) = overrides.remote_access_enabled {
            self.set(keys::REMOTE_ACCESS_ENABLED, &encode(enabled)?).await?;
        }
        if let Some(port) = overrides.port {
            if port == 0 {
                return Err(StorageError::InvalidInput(
                    "network.port must be between 1 and 65535".to_string(),
                ));
            }
            self.set(keys::PORT, &encode(port)?).await?;
        }
        if let Some(hostname) = &overrides.public_hostname {
            self.set(keys::PUBLIC_HOSTNAME, &encode(hostname)?).await?;
        }
        Ok(())
    }
}

fn encode<T: serde::Serialize>(value: T) -> Result<String> {
    serde_json::to_string(&value)
        .map_err(|e| StorageError::InvalidInput(format!("failed to encode network setting: {e}")))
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

    /// The whole point of this repo returning `Option`s: a fresh database
    /// must report "nothing stored" so the caller defers to config, rather
    /// than reporting a default port that would silently shadow
    /// `STREAMIT_SERVER__PORT`.
    #[tokio::test]
    async fn a_fresh_database_reports_no_overrides_at_all() {
        let storage = test_storage().await;
        let overrides = storage.get_network_overrides().await.expect("get");
        assert_eq!(overrides, NetworkOverrides::default());
    }

    #[tokio::test]
    async fn a_partial_write_leaves_unnamed_fields_absent() {
        let storage = test_storage().await;

        storage
            .set_network_overrides(&NetworkOverrides {
                port: Some(9000),
                ..Default::default()
            })
            .await
            .expect("set");

        let overrides = storage.get_network_overrides().await.expect("get");
        assert_eq!(overrides.port, Some(9000));
        assert_eq!(
            overrides.remote_access_enabled, None,
            "a field the patch didn't name must stay absent, not become false"
        );
        assert_eq!(overrides.public_hostname, None);
    }

    #[tokio::test]
    async fn every_field_round_trips() {
        let storage = test_storage().await;

        let written = NetworkOverrides {
            remote_access_enabled: Some(true),
            port: Some(4433),
            public_hostname: Some("myhouse.duckdns.org".to_string()),
        };
        storage.set_network_overrides(&written).await.expect("set");

        assert_eq!(storage.get_network_overrides().await.expect("get"), written);
    }

    /// An empty `public_hostname` is a real, storable value ("the operator
    /// cleared it") and must not decode as absent — otherwise clearing the
    /// field in the UI would silently resurrect the config-file value.
    #[tokio::test]
    async fn an_empty_public_hostname_is_stored_not_treated_as_absent() {
        let storage = test_storage().await;

        storage
            .set_network_overrides(&NetworkOverrides {
                public_hostname: Some(String::new()),
                ..Default::default()
            })
            .await
            .expect("set");

        assert_eq!(
            storage.get_network_overrides().await.expect("get").public_hostname,
            Some(String::new())
        );
    }

    /// A hand-edited/corrupt row must degrade to "absent" (config wins),
    /// not fail the read and take the listener's port resolution with it.
    #[tokio::test]
    async fn an_unparseable_value_reads_as_absent() {
        let storage = test_storage().await;

        storage.set(keys::PORT, "\"not a port\"").await.expect("write a bad value");
        storage.set(keys::REMOTE_ACCESS_ENABLED, "true").await.expect("write a good neighbour");

        let overrides = storage.get_network_overrides().await.expect("get");
        assert_eq!(overrides.port, None);
        assert_eq!(
            overrides.remote_access_enabled,
            Some(true),
            "a malformed neighbour must not swallow a valid value"
        );
    }

    /// A stored `0` would bind an ephemeral port nobody could connect to —
    /// rejected on write, and ignored on read if it got in some other way.
    #[tokio::test]
    async fn port_zero_is_refused_on_write_and_ignored_on_read() {
        let storage = test_storage().await;

        let err = storage
            .set_network_overrides(&NetworkOverrides {
                port: Some(0),
                ..Default::default()
            })
            .await
            .expect_err("port 0 must be refused");
        assert!(matches!(err, StorageError::InvalidInput(_)));

        storage.set(keys::PORT, "0").await.expect("smuggle a zero in directly");
        assert_eq!(storage.get_network_overrides().await.expect("get").port, None);
    }
}
