//! `/api/v1/admin/devices` — the connected-device list, revocation, and the
//! "connect a new device" panel's payload.
//!
//! Registration itself is *not* here: a device announces itself with the
//! `X-StreamIt-Device-*` headers on every request it makes, and
//! `crate::device_context` — consulted from the `AuthUser` extractor and
//! from the token-issuing `/auth` endpoints — is what turns that into a
//! `devices` row. That is also where revocation is *enforced*; this module
//! only sets the flag. See `device_context`'s doc comment for why the check
//! had to live on the request path rather than at a pairing step.
//!
//! `DELETE /admin/devices/{id}` revokes rather than deletes. Deleting the
//! row would make the very next reconnect from that device look like a
//! brand-new, un-revoked device — revocation has to be sticky to mean
//! anything (`storage::DeviceRepository::register_device` never clears the
//! flag), and keeping the row is also what lets the admin list show that the
//! device was cut off.

use axum::extract::{Path, State};
use axum::Json;
use uuid::Uuid;

use api_types::{
    DeviceListResponse, DevicePairingInfo, DeviceResponse, DeviceSummary, RevokeDeviceResponse,
    UpdateDeviceRequest,
};
use plugin_api::AppState;
use storage::entities::devices;
use storage::DeviceRepository;

use crate::auth::AdminUser;
use crate::error::ApiError;

/// `devices` row -> wire DTO. Every column is admin-visible: the fingerprint
/// in particular is shown verbatim so an admin can compare it against what
/// the client displays during pairing.
pub fn device_to_api(model: devices::Model) -> DeviceSummary {
    DeviceSummary {
        id: model.id,
        device_id: model.device_id,
        display_name: model.display_name,
        device_type: model.device_type,
        platform: model.platform,
        cert_fingerprint: model.cert_fingerprint,
        first_seen: model.first_seen,
        last_seen: model.last_seen,
        last_seen_ip: model.last_seen_ip,
        revoked: model.revoked,
    }
}

/// `GET /api/v1/admin/devices` — every device ever registered, most
/// recently seen first. Revoked devices are included (with `revoked: true`)
/// rather than filtered out: an admin needs to see what they cut off, and
/// needs a row to un-revoke.
pub async fn list_devices(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<DeviceListResponse>, ApiError> {
    let devices = state
        .storage
        .list_devices()
        .await?
        .into_iter()
        .map(device_to_api)
        .collect();
    Ok(Json(DeviceListResponse { devices }))
}

/// `DELETE /api/v1/admin/devices/{id}` — revoke. Returns the device in its
/// new state so the caller can re-render the row without a refetch.
pub async fn revoke_device(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RevokeDeviceResponse>, ApiError> {
    // `StorageError::NotFound` already maps to `ApiError::NotFound`, so an
    // unknown id comes back as a 404 rather than a silent success.
    let device = state.storage.revoke_device(id).await?;
    tracing::info!(
        device_id = %device.device_id,
        display_name = %device.display_name,
        "device revoked; it will be refused on its next request"
    );
    Ok(Json(RevokeDeviceResponse {
        device: device_to_api(device),
    }))
}

/// `PATCH /api/v1/admin/devices/{id}` — currently just the un-revoke path.
///
/// Restoring has to be an explicit admin action and cannot be folded into
/// the `DELETE` above or inferred from the device reconnecting: a reconnect
/// never clears the flag (that is the entire point of revocation), so
/// without this endpoint a revoked device would be cut off permanently with
/// no way back short of editing the database.
pub async fn update_device(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateDeviceRequest>,
) -> Result<Json<DeviceResponse>, ApiError> {
    // An empty patch reads back the device rather than erroring — the same
    // read-merge-write shape every other `PATCH` in this crate has, where
    // "change nothing" is a legal (if pointless) request.
    let device = match req.revoked {
        Some(revoked) => state.storage.set_device_revoked(id, revoked).await?,
        None => state
            .storage
            .get_device(id)
            .await?
            .ok_or_else(|| ApiError::NotFound(format!("device {id}")))?,
    };
    Ok(Json(DeviceResponse {
        device: device_to_api(device),
    }))
}

/// `GET /api/v1/admin/devices/pairing` — everything a *new* client needs to
/// reach this server, including the server's own certificate fingerprint.
///
/// Admin-gated like the rest of this surface: the fingerprint itself is
/// public information (it is transmitted in the clear during every
/// handshake), but the LAN addresses and the server name alongside it are
/// an operational description of the box, and the panel that shows them
/// lives behind the admin UI anyway.
pub async fn pairing_info(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<DevicePairingInfo>, ApiError> {
    Ok(Json(crate::pairing::build_pairing_info(&state).await?))
}

#[cfg(test)]
mod tests {
    use storage::DeviceRegistration;

    use crate::auth::AuthUser;
    use crate::test_support::test_app_state;

    use super::*;

    fn fake_admin() -> AdminUser {
        AdminUser(AuthUser {
            user_id: Uuid::new_v4(),
            is_admin: true,
        })
    }

    fn registration(device_id: &str) -> DeviceRegistration {
        DeviceRegistration {
            device_id: device_id.to_string(),
            display_name: "Living Room PC".to_string(),
            device_type: "desktop".to_string(),
            platform: "windows".to_string(),
            cert_fingerprint: Some("ab12cd34".to_string()),
            last_seen_ip: Some("192.168.1.20".to_string()),
        }
    }

    #[tokio::test]
    async fn list_is_empty_on_a_fresh_server() {
        let (state, _db_dir) = test_app_state().await;
        let Json(resp) = list_devices(fake_admin(), State(state)).await.expect("list");
        assert!(resp.devices.is_empty());
    }

    /// Revoking keeps the device listed — an admin has to be able to see
    /// what they cut off, and to un-revoke it later.
    #[tokio::test]
    async fn revoke_flags_the_device_but_keeps_it_listed() {
        let (state, _db_dir) = test_app_state().await;
        let device = state
            .storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");

        let Json(revoked) = revoke_device(fake_admin(), State(state.clone()), Path(device.id))
            .await
            .expect("revoke");
        assert!(revoked.device.revoked);
        assert_eq!(revoked.device.device_id, "dev-1");
        assert_eq!(revoked.device.cert_fingerprint.as_deref(), Some("ab12cd34"));

        let Json(listed) = list_devices(fake_admin(), State(state)).await.expect("list");
        assert_eq!(listed.devices.len(), 1);
        assert!(listed.devices[0].revoked);
    }

    /// Revoke then restore: the flag has to be reversible, or an
    /// accidental revoke would strand a device with no way back.
    #[tokio::test]
    async fn a_revoked_device_can_be_restored() {
        let (state, _db_dir) = test_app_state().await;
        let device = state
            .storage
            .register_device(registration("dev-1"))
            .await
            .expect("register");
        let _ = revoke_device(fake_admin(), State(state.clone()), Path(device.id))
            .await
            .expect("revoke");

        let Json(restored) = update_device(
            fake_admin(),
            State(state),
            Path(device.id),
            Json(UpdateDeviceRequest { revoked: Some(false) }),
        )
        .await
        .expect("restore");
        assert!(!restored.device.revoked);
    }

    #[tokio::test]
    async fn patching_an_unknown_device_is_a_404() {
        let (state, _db_dir) = test_app_state().await;
        let err = update_device(
            fake_admin(),
            State(state),
            Path(Uuid::new_v4()),
            Json(UpdateDeviceRequest { revoked: Some(false) }),
        )
        .await
        .expect_err("unknown id must 404");
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    /// The pairing panel must be answerable on a fresh server — the
    /// fingerprint is generated on demand if no identity exists yet — and
    /// must never offer the wildcard bind address as somewhere to connect.
    #[tokio::test]
    async fn pairing_info_describes_a_reachable_server() {
        let (mut state, _db_dir) = test_app_state().await;
        // Point the TLS identity at the throwaway directory: this call
        // generates one on demand if none exists, and it must not land in
        // whatever `data_dir` the default config names relative to the test
        // runner's working directory.
        state.config.storage_dirs.data_dir = _db_dir.path().to_string_lossy().to_string();

        let Json(info) = pairing_info(fake_admin(), State(state))
            .await
            .expect("pairing info");

        assert!(!info.server_name.is_empty());
        assert!(!info.base_urls.is_empty());
        assert!(
            info.base_urls.iter().all(|u| !u.contains("0.0.0.0")),
            "the wildcard bind address is not connectable: {:?}",
            info.base_urls
        );
        assert_eq!(info.discovery_service_type, crate::mdns::SERVICE_TYPE);
        // Colon-separated uppercase hex of a SHA-256: 32 bytes -> 95 chars.
        let fingerprint = info
            .server_fingerprint
            .expect("a fingerprint is generated on demand for a fresh server");
        assert_eq!(fingerprint.len(), 95, "{fingerprint}");
    }

    #[tokio::test]
    async fn revoking_an_unknown_device_is_a_404_not_a_silent_success() {
        let (state, _db_dir) = test_app_state().await;
        let err = revoke_device(fake_admin(), State(state), Path(Uuid::new_v4()))
            .await
            .expect_err("unknown id must 404");
        assert!(matches!(err, ApiError::NotFound(_)));
    }
}
