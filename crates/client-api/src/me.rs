//! `/api/v1/me/*` — the current user's watchlist, watch-state,
//! preferences, and recap stats.

use std::fmt::Display;

use api_types::{
    AddToWatchlistRequest, EmptyResponse, PatchPasswordRequest, StatsResponse,
    UpdatePreferencesRequest, UpdateWatchStateRequest, UserPreferences, WatchState, WatchlistEntry,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    // --- Self-service account ---------------------------------------------

    /// `PATCH /api/v1/me/password` — sets (`Some`) or clears (`None`) the
    /// password on the caller's own account. Requires only a plain
    /// authenticated session, never admin privileges.
    pub async fn patch_password(&self, req: &PatchPasswordRequest) -> ApiResult<EmptyResponse> {
        self.patch_json("/me/password", req).await
    }

    // --- Watchlist -------------------------------------------------------

    pub async fn list_watchlist(&self) -> ApiResult<Vec<WatchlistEntry>> {
        self.get_json("/me/watchlist").await
    }

    pub async fn add_to_watchlist(&self, req: &AddToWatchlistRequest) -> ApiResult<WatchlistEntry> {
        self.post_json("/me/watchlist", req).await
    }

    pub async fn remove_from_watchlist(&self, item_id: impl Display) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/me/watchlist/{item_id}")).await
    }

    // --- Watch state -------------------------------------------------------

    /// Powers Continue Watching — every row currently in progress for the
    /// current user.
    pub async fn list_watch_state(&self) -> ApiResult<Vec<WatchState>> {
        self.get_json("/me/watch-state").await
    }

    pub async fn get_watch_state(&self, item_id: impl Display) -> ApiResult<WatchState> {
        self.get_json(&format!("/me/watch-state/{item_id}")).await
    }

    pub async fn patch_watch_state(
        &self,
        item_id: impl Display,
        req: &UpdateWatchStateRequest,
    ) -> ApiResult<WatchState> {
        self.patch_json(&format!("/me/watch-state/{item_id}"), req).await
    }

    /// `DELETE /me/watch-state/{itemId}` — removes the row entirely (one-tap
    /// remove from Continue Watching), distinct from marking watched.
    pub async fn delete_watch_state(&self, item_id: impl Display) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/me/watch-state/{item_id}")).await
    }

    // --- Preferences -------------------------------------------------------

    pub async fn get_preferences(&self) -> ApiResult<UserPreferences> {
        self.get_json("/me/preferences").await
    }

    pub async fn patch_preferences(
        &self,
        req: &UpdatePreferencesRequest,
    ) -> ApiResult<UserPreferences> {
        self.patch_json("/me/preferences", req).await
    }

    // --- Stats -------------------------------------------------------

    /// `period`: `"year"` | `"month"` | `"week"` | `"all"` (server default).
    pub async fn get_stats(&self, period: Option<&str>) -> ApiResult<StatsResponse> {
        let query = [("period", period.map(str::to_string))];
        self.get_json_query("/me/stats", &query).await
    }
}
