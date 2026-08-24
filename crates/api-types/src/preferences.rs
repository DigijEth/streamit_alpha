//! `user_preferences` — (user_id, key, value jsonb). Generic key/value
//! store so adding a new frontend preference later never needs a migration.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPreference {
    pub user_id: Uuid,
    pub key: String,
    pub value: JsonValue,
}

/// `GET/PATCH /me/preferences` — the whole preference set, keyed by name.
/// Known keys used by Phase 1 (informational, not exhaustive):
/// `home_row_order` (array of row ids), `hero_previews_enabled` (bool,
/// defaults false), `hide_watched_default` (bool).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserPreferences {
    pub values: std::collections::HashMap<String, JsonValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePreferencesRequest {
    pub values: std::collections::HashMap<String, JsonValue>,
}
