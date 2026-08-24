//! `devices` — the connected-device registry backing the admin Devices page
//! and the transport layer's certificate pinning.

use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::devices;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// What a client presents when it registers or re-announces itself.
/// `last_seen_ip` is filled in by the server from the connection, not by the
/// client — a client-supplied address would be worthless for the "where was
/// this device last used" column it feeds.
#[derive(Debug, Clone)]
pub struct DeviceRegistration {
    pub device_id: String,
    pub display_name: String,
    pub device_type: String,
    pub platform: String,
    pub cert_fingerprint: Option<String>,
    pub last_seen_ip: Option<String>,
}

#[async_trait]
pub trait DeviceRepository {
    /// Upserts by `device_id`. A first registration inserts with
    /// `revoked = false`; a repeat registration refreshes the descriptive
    /// fields, `cert_fingerprint`, `last_seen`, and `last_seen_ip`.
    ///
    /// It deliberately never clears `revoked`: otherwise revoking a device
    /// would be undone by that device simply reconnecting, which is the one
    /// thing revocation exists to prevent. Un-revoking is an explicit admin
    /// action ([`DeviceRepository::set_device_revoked`]).
    async fn register_device(&self, registration: DeviceRegistration) -> Result<devices::Model>;

    /// Newest-seen first — the order the admin list wants.
    async fn list_devices(&self) -> Result<Vec<devices::Model>>;

    async fn get_device(&self, id: Uuid) -> Result<Option<devices::Model>>;

    /// Lookup by the client-generated id, i.e. by what a connecting client
    /// presents rather than by the server-side handle.
    async fn get_device_by_device_id(&self, device_id: &str) -> Result<Option<devices::Model>>;

    /// Lookup by pinned certificate fingerprint — the transport layer's
    /// per-connection check. Returns the most recently seen match, since the
    /// column is intentionally non-unique (a device that regenerates its
    /// keypair can leave a stale revoked row behind).
    async fn get_device_by_fingerprint(
        &self,
        cert_fingerprint: &str,
    ) -> Result<Option<devices::Model>>;

    /// Stamps `last_seen` (and `last_seen_ip`, when given) for an already
    /// registered device. Errors with `NotFound` for an unknown `device_id`
    /// rather than inserting — a heartbeat is not a registration, and
    /// letting it create rows would let an unregistered client populate the
    /// admin list.
    async fn touch_device_last_seen(
        &self,
        device_id: &str,
        last_seen_ip: Option<&str>,
    ) -> Result<devices::Model>;

    /// Sets or clears the revoked flag by server-side id.
    async fn set_device_revoked(&self, id: Uuid, revoked: bool) -> Result<devices::Model>;

    /// Convenience for the admin `DELETE /admin/devices/{id}` route — a
    /// revoke, not a row deletion (see the entity's doc comment).
    async fn revoke_device(&self, id: Uuid) -> Result<devices::Model>;

    /// Really removes the row. Only for an admin explicitly forgetting a
    /// device; ordinary revocation must keep the row so a reconnect is
    /// recognised as the same, still-revoked device.
    async fn delete_device(&self, id: Uuid) -> Result<()>;
}

#[async_trait]
impl DeviceRepository for StreamitStorage {
    async fn register_device(&self, registration: DeviceRegistration) -> Result<devices::Model> {
        let now = OffsetDateTime::now_utc();

        if let Some(existing) = self.get_device_by_device_id(&registration.device_id).await? {
            let mut active: devices::ActiveModel = existing.into();
            active.display_name = Set(registration.display_name);
            active.device_type = Set(registration.device_type);
            active.platform = Set(registration.platform);
            active.cert_fingerprint = Set(registration.cert_fingerprint);
            active.last_seen = Set(now);
            if registration.last_seen_ip.is_some() {
                active.last_seen_ip = Set(registration.last_seen_ip);
            }
            // `revoked` and `first_seen` are deliberately left untouched.
            return Ok(active.update(&self.conn).await?);
        }

        let model = devices::ActiveModel {
            id: Set(Uuid::new_v4()),
            device_id: Set(registration.device_id),
            display_name: Set(registration.display_name),
            device_type: Set(registration.device_type),
            platform: Set(registration.platform),
            cert_fingerprint: Set(registration.cert_fingerprint),
            first_seen: Set(now),
            last_seen: Set(now),
            last_seen_ip: Set(registration.last_seen_ip),
            revoked: Set(false),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn list_devices(&self) -> Result<Vec<devices::Model>> {
        Ok(devices::Entity::find()
            .order_by_desc(devices::Column::LastSeen)
            .all(&self.conn)
            .await?)
    }

    async fn get_device(&self, id: Uuid) -> Result<Option<devices::Model>> {
        Ok(devices::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn get_device_by_device_id(&self, device_id: &str) -> Result<Option<devices::Model>> {
        Ok(devices::Entity::find()
            .filter(devices::Column::DeviceId.eq(device_id))
            .one(&self.conn)
            .await?)
    }

    async fn get_device_by_fingerprint(
        &self,
        cert_fingerprint: &str,
    ) -> Result<Option<devices::Model>> {
        Ok(devices::Entity::find()
            .filter(devices::Column::CertFingerprint.eq(cert_fingerprint))
            .order_by_desc(devices::Column::LastSeen)
            .one(&self.conn)
            .await?)
    }

    async fn touch_device_last_seen(
        &self,
        device_id: &str,
        last_seen_ip: Option<&str>,
    ) -> Result<devices::Model> {
        let existing = self
            .get_device_by_device_id(device_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("device {device_id}")))?;

        let mut active: devices::ActiveModel = existing.into();
        active.last_seen = Set(OffsetDateTime::now_utc());
        if let Some(ip) = last_seen_ip {
            active.last_seen_ip = Set(Some(ip.to_owned()));
        }
        Ok(active.update(&self.conn).await?)
    }

    async fn set_device_revoked(&self, id: Uuid, revoked: bool) -> Result<devices::Model> {
        let existing = self
            .get_device(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("device {id}")))?;
        let mut active: devices::ActiveModel = existing.into();
        active.revoked = Set(revoked);
        Ok(active.update(&self.conn).await?)
    }

    async fn revoke_device(&self, id: Uuid) -> Result<devices::Model> {
        self.set_device_revoked(id, true).await
    }

    async fn delete_device(&self, id: Uuid) -> Result<()> {
        devices::Entity::delete_by_id(id).exec(&self.conn).await?;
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

    fn registration(device_id: &str) -> DeviceRegistration {
        DeviceRegistration {
            device_id: device_id.to_string(),
            display_name: "Living Room PC".to_string(),
            device_type: "desktop".to_string(),
            platform: "windows".to_string(),
            cert_fingerprint: Some("aa:bb".to_string()),
            last_seen_ip: Some("192.168.1.20".to_string()),
        }
    }

    #[tokio::test]
    async fn register_inserts_once_and_updates_thereafter() {
        let storage = test_storage().await;

        let first = storage
            .register_device(registration("dev-1"))
            .await
            .expect("first registration");
        assert!(!first.revoked);

        let mut again = registration("dev-1");
        again.display_name = "Renamed PC".to_string();
        let second = storage.register_device(again).await.expect("re-registration");

        assert_eq!(second.id, first.id, "same device_id must not create a second row");
        assert_eq!(second.display_name, "Renamed PC");
        assert_eq!(
            second.first_seen, first.first_seen,
            "first_seen records the original registration, not the latest"
        );
        assert_eq!(storage.list_devices().await.expect("list").len(), 1);
    }

    /// The security-critical property: a revoked device reconnecting must
    /// stay revoked.
    #[tokio::test]
    async fn re_registration_does_not_clear_revoked() {
        let storage = test_storage().await;
        let device = storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");
        storage.revoke_device(device.id).await.expect("revoke");

        let after = storage
            .register_device(registration("dev-1"))
            .await
            .expect("re-register");
        assert!(after.revoked, "reconnecting must not silently un-revoke");
    }

    #[tokio::test]
    async fn lookups_by_device_id_and_fingerprint() {
        let storage = test_storage().await;
        let device = storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");

        assert_eq!(
            storage
                .get_device_by_device_id("dev-1")
                .await
                .expect("by device_id")
                .map(|d| d.id),
            Some(device.id)
        );
        assert_eq!(
            storage
                .get_device_by_fingerprint("aa:bb")
                .await
                .expect("by fingerprint")
                .map(|d| d.id),
            Some(device.id)
        );
        assert!(storage
            .get_device_by_fingerprint("no-such-fingerprint")
            .await
            .expect("by fingerprint")
            .is_none());
    }

    #[tokio::test]
    async fn touch_last_seen_updates_ip_and_errors_for_an_unknown_device() {
        let storage = test_storage().await;
        storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");

        let touched = storage
            .touch_device_last_seen("dev-1", Some("10.0.0.5"))
            .await
            .expect("touch");
        assert_eq!(touched.last_seen_ip.as_deref(), Some("10.0.0.5"));

        let err = storage
            .touch_device_last_seen("never-registered", None)
            .await
            .expect_err("a heartbeat must not register an unknown device");
        assert!(matches!(err, StorageError::NotFound(_)));
    }

    #[tokio::test]
    async fn revoke_keeps_the_row_and_can_be_undone() {
        let storage = test_storage().await;
        let device = storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");

        assert!(storage.revoke_device(device.id).await.expect("revoke").revoked);
        assert_eq!(
            storage.list_devices().await.expect("list").len(),
            1,
            "revocation keeps the row so the admin list still shows it"
        );
        assert!(!storage
            .set_device_revoked(device.id, false)
            .await
            .expect("un-revoke")
            .revoked);
    }
}
