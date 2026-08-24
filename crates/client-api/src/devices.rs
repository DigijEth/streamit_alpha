//! `/api/v1/admin/devices` — connected-device list and revocation
//! (`crates/server/src/routes/devices.rs`). Admin-gated.

use std::fmt::Display;

use api_types::{
    DeviceListResponse, DevicePairingInfo, DeviceResponse, RevokeDeviceResponse,
    UpdateDeviceRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /api/v1/admin/devices` — every registered device, most recently
    /// seen first. Revoked devices are included (`revoked: true`) rather
    /// than filtered out, so the caller can show what was cut off and offer
    /// to restore it.
    pub async fn list_devices(&self) -> ApiResult<DeviceListResponse> {
        self.get_json("/admin/devices").await
    }

    /// `DELETE /api/v1/admin/devices/{id}` — revoke.
    ///
    /// Despite the verb this is *not* a deletion: the row survives so a
    /// reconnect from that device is recognised as the same, still-revoked
    /// device rather than readmitted as a new one. The response carries the
    /// device in its new state, so the row can be re-rendered without a
    /// refetch. `id` is the server-side handle from
    /// [`api_types::DeviceSummary::id`], never the client-generated
    /// `device_id`. Taken as `impl Display` (matching `delete_user` and the
    /// rest of this crate) so `client-api` needs no `uuid` dependency of its
    /// own.
    pub async fn revoke_device(&self, id: impl Display) -> ApiResult<RevokeDeviceResponse> {
        self.delete_json(&format!("/admin/devices/{id}")).await
    }

    /// `PATCH /api/v1/admin/devices/{id}` — the un-revoke path.
    ///
    /// Separate from [`Self::revoke_device`] rather than folded into it:
    /// revocation is one-way from the device's side (reconnecting never
    /// clears it), so readmitting one is an explicit administrator
    /// decision, and the two deserve to be distinguishable at the call
    /// site.
    pub async fn set_device_revoked(
        &self,
        id: impl Display,
        revoked: bool,
    ) -> ApiResult<DeviceResponse> {
        self.patch_json(
            &format!("/admin/devices/{id}"),
            &UpdateDeviceRequest { revoked: Some(revoked) },
        )
        .await
    }

    /// `GET /api/v1/admin/devices/pairing` — the server name, the addresses
    /// a new client can be pointed at, and this server's own certificate
    /// fingerprint for an optional out-of-band comparison during first
    /// pair. See [`DevicePairingInfo`] for why that comparison is optional.
    pub async fn device_pairing_info(&self) -> ApiResult<DevicePairingInfo> {
        self.get_json("/admin/devices/pairing").await
    }
}
