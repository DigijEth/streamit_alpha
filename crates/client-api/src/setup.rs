//! `/api/v1/setup` — first-run wizard.

use api_types::{SetupRequest, SetupResponse, SetupStatusResponse};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /setup/status` — the unauthenticated first-run probe. One
    /// round trip tells a freshly-connected client everything it needs to
    /// pick a screen: whether an admin exists at all (`needs_setup`),
    /// whether the wizard ran to the end (`setup_completed` — those two
    /// diverge when an operator creates the admin and abandons the wizard,
    /// and the client has to resume it in that state), plus the server's
    /// display name and version for the server picker.
    ///
    /// `storage_backend` is resolved server-side from `config.database.url`
    /// and is informational only — it is already fixed before the process
    /// starts listening and the wizard cannot change it (same caveat as
    /// [`Self::setup`]'s doc comment).
    pub async fn setup_status(&self) -> ApiResult<SetupStatusResponse> {
        self.get_json("/setup/status").await
    }

    pub async fn setup(&self, req: &SetupRequest) -> ApiResult<SetupResponse> {
        self.post_json("/setup", req).await
    }
}
