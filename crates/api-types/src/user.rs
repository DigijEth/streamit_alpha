//! `users` — id, username, `is_admin`. Password hashes never leave the
//! server; this DTO is what's returned from `/users` and `/auth`.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub is_admin: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub is_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResponse {
    pub user: User,
    pub access_token: String,
    pub refresh_token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

/// `GET /auth/profiles` — one entry per selectable account. Deliberately
/// minimal: no `password_hash`, no other sensitive field. This endpoint is
/// unauthenticated, so this DTO is the *only* thing about an account a
/// caller can learn before authenticating.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicProfile {
    pub id: Uuid,
    pub username: String,
    /// Whether selecting this profile requires a password — `true` means
    /// `POST /auth/select-profile` will reject it and `POST /auth/login`
    /// must be used instead; `false` means `select-profile` will issue
    /// tokens immediately.
    pub requires_password: bool,
}

/// `POST /auth/select-profile` — passwordless profile selection. Rejected
/// (see `PublicProfile::requires_password`) if the target account has a
/// password set; use `LoginRequest` via `POST /auth/login` for that case
/// instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectProfileRequest {
    pub user_id: Uuid,
}

/// `PATCH /me/password` — self-service: sets (`Some`) or clears (`None`) the
/// password on the *caller's own* account. Requires only `AuthUser`
/// (any authenticated caller), never admin privileges — see
/// `routes::me::patch_password`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchPasswordRequest {
    pub new_password: Option<String>,
}

/// First-run wizard: `POST /setup`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupRequest {
    pub storage_backend: StorageBackend,
    /// Connection string / file path for the chosen backend.
    pub connection_string: String,
    pub admin_username: String,
    pub admin_password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackend {
    Sqlite,
    Postgres,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupResponse {
    pub admin: User,
}
