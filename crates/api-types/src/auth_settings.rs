//! `GET`/`PATCH /admin/auth/multi-user` — reads/toggles
//! `auth.multi_user_enabled` (see `crates/server/src/auth.rs`'s doc comment
//! for the full auth model this setting gates). Both admin-only, so a
//! non-admin session can never turn multi-user (i.e. real login enforcement)
//! back off once an admin has turned it on.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct MultiUserSettingResponse {
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct UpdateMultiUserSettingRequest {
    pub enabled: bool,
}
