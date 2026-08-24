//! JWT session tokens (`jsonwebtoken`) and argon2 password hashing, per
//! `PHASE1_DESIGN.md`'s "Key third-party crates" and `/api/v1/auth` /
//! `/api/v1/setup` endpoints. Also the axum extractors (`AuthUser`,
//! `AdminUser`) every authenticated route handler pulls the caller's
//! identity from.
//!
//! # The auth model: zero-friction single-user by default, opt-in multi-user
//!
//! `setup::setup` still always creates exactly one initial ("bootstrap")
//! admin account — someone has to be the admin. What changed is how
//! requests are authenticated *around* that account, gated by the
//! [`MULTI_USER_ENABLED_KEY`] `app_settings` flag ([`multi_user_enabled`]):
//!
//! - **`auth.multi_user_enabled = false` (the default).** No login screen,
//!   no bearer token required at all. [`AuthUser`]/[`AdminUser`] both
//!   short-circuit to an implicit identity — the bootstrap admin, via
//!   [`implicit_admin_auth_user`] — for *every* request, ignoring any
//!   `Authorization` header entirely. This is intentional: with multi-user
//!   off there is only one meaningful identity on the box, so every request
//!   acts as that account.
//! - **`auth.multi_user_enabled = true`.** Real auth, exactly as before this
//!   change: a valid, non-expired JWT access token is required, parsed and
//!   validated the same way it always was.
//!
//! Per-account passwords are optional (`users.password_hash: Option<String>`
//! — `None` is a valid, "no password" state, not an error), default off for
//! any newly-created account. `POST /auth/select-profile` is the passwordless
//! path (issues tokens immediately for a `None`-password account); an
//! account *with* a password must go through the existing `POST /auth/login`
//! instead — `select-profile` deliberately never checks a password itself,
//! so verification logic lives in exactly one place (`login`, below).
//! `PATCH /me/password` is the self-service way any account turns its own
//! password on or off, no admin privilege required — see
//! `routes::me::patch_password`.

use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use plugin_api::AppState;
use storage::{SettingsRepository, UserRepository};

use crate::error::ApiError;

/// `app_settings` key gating the whole "real login required" auth model —
/// see this module's doc comment. Read/written via [`multi_user_enabled`]
/// and `routes::admin::{get_multi_user_setting, update_multi_user_setting}`
/// (the only endpoints allowed to change it, both `AdminUser`-gated so a
/// non-admin session — implicit or real — can never flip it off itself).
pub const MULTI_USER_ENABLED_KEY: &str = "auth.multi_user_enabled";

/// Reads `auth.multi_user_enabled` from `app_settings`. Unset (the default,
/// same as a fresh install) and any value that fails to parse as a JSON
/// bool both resolve to `false` — i.e. the safe, zero-login-friction default
/// per this module's doc comment, never an accidental lockout from a
/// malformed setting.
pub async fn multi_user_enabled(state: &AppState) -> Result<bool, ApiError> {
    Ok(state
        .storage
        .get(MULTI_USER_ENABLED_KEY)
        .await?
        .and_then(|row| serde_json::from_str::<bool>(&row.value).ok())
        .unwrap_or(false))
}

/// Resolves the implicit auth identity used by [`AuthUser`]/[`AdminUser`]
/// whenever `auth.multi_user_enabled` is off: always the single "bootstrap"
/// admin account `setup::setup` created (see
/// [`storage::UserRepository::get_bootstrap_admin`]), regardless of what (if
/// anything) the caller sent as a bearer token. `Err` only when no admin
/// exists yet at all, i.e. first-run setup hasn't completed — every other
/// route already requires an admin to exist for anything meaningful to do
/// anyway.
async fn implicit_admin_auth_user(state: &AppState) -> Result<AuthUser, ApiError> {
    let admin = state.storage.get_bootstrap_admin().await?.ok_or_else(|| {
        ApiError::Unauthorized(
            "no admin account exists yet — complete POST /setup first".to_string(),
        )
    })?;
    Ok(AuthUser {
        user_id: admin.id,
        is_admin: admin.is_admin,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// User id.
    pub sub: Uuid,
    pub is_admin: bool,
    /// `"access"` | `"refresh"` — a refresh token must never be accepted by
    /// a route expecting an access token, and vice versa.
    pub token_type: String,
    /// Unix timestamp, per `jsonwebtoken`'s expected `exp` shape.
    pub exp: i64,
}

pub const TOKEN_TYPE_ACCESS: &str = "access";
pub const TOKEN_TYPE_REFRESH: &str = "refresh";

/// Rejects an empty or whitespace-only username. Shared by
/// `routes::setup::setup` (bootstrap admin) and `routes::users::create_user`
/// (every subsequently-created account) so both paths enforce identical
/// username validation rather than duplicating the same inline check twice.
pub fn validate_username(username: &str) -> Result<(), ApiError> {
    if username.trim().is_empty() {
        return Err(ApiError::BadRequest("username must not be empty".to_string()));
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| ApiError::Internal(format!("password hashing error: {e}")))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> Result<bool, ApiError> {
    let parsed = PasswordHash::new(hash)
        .map_err(|e| ApiError::Internal(format!("stored password hash is invalid: {e}")))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: OffsetDateTime,
}

/// Issues a fresh access+refresh token pair for `user_id`.
pub fn issue_tokens(state: &AppState, user_id: Uuid, is_admin: bool) -> Result<TokenPair, ApiError> {
    let now = OffsetDateTime::now_utc();
    let access_exp = now + time::Duration::seconds(state.access_token_ttl_seconds);
    let refresh_exp = now + time::Duration::seconds(state.refresh_token_ttl_seconds);

    let access_token = encode_claims(state, user_id, is_admin, TOKEN_TYPE_ACCESS, access_exp)?;
    let refresh_token = encode_claims(state, user_id, is_admin, TOKEN_TYPE_REFRESH, refresh_exp)?;

    Ok(TokenPair {
        access_token,
        refresh_token,
        expires_at: access_exp,
    })
}

fn encode_claims(
    state: &AppState,
    user_id: Uuid,
    is_admin: bool,
    token_type: &str,
    exp: OffsetDateTime,
) -> Result<String, ApiError> {
    let claims = Claims {
        sub: user_id,
        is_admin,
        token_type: token_type.to_string(),
        exp: exp.unix_timestamp(),
    };
    Ok(encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(&state.jwt_secret),
    )?)
}

pub fn decode_claims(state: &AppState, token: &str) -> Result<Claims, ApiError> {
    let data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(&state.jwt_secret),
        &Validation::default(),
    )?;
    Ok(data.claims)
}

/// A successfully-authenticated caller. Pulled from a Bearer access token
/// when `auth.multi_user_enabled` is true; otherwise short-circuited to the
/// implicit bootstrap-admin identity with no token involved at all — see
/// this module's doc comment.
#[derive(Debug, Clone, Copy)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub is_admin: bool,
}

fn extract_bearer_token(parts: &Parts) -> Result<&str, ApiError> {
    let header = parts
        .headers
        .get(AUTHORIZATION)
        .ok_or_else(|| ApiError::Unauthorized("missing Authorization header".to_string()))?;
    let value = header
        .to_str()
        .map_err(|_| ApiError::Unauthorized("invalid Authorization header".to_string()))?;
    value
        .strip_prefix("Bearer ")
        .ok_or_else(|| ApiError::Unauthorized("expected a Bearer token".to_string()))
}

#[axum::async_trait]
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        // Device identification runs first, and unconditionally: it is what
        // registers a connecting client into the `devices` table (so the
        // admin Devices page has anything to list at all) and what refuses
        // one an administrator has revoked. It has to come before the
        // identity resolution below, not after, because revocation cuts off
        // the *device* regardless of which account it is acting as — and in
        // particular regardless of the zero-friction implicit-admin path,
        // which would otherwise readmit a revoked device with no token
        // required. A caller that sends no device headers (the browser
        // admin UI, `curl`) is unaffected — see `device_context`'s doc
        // comment.
        crate::device_context::identify(state, parts).await?;

        if !multi_user_enabled(state).await? {
            return implicit_admin_auth_user(state).await;
        }

        let token = extract_bearer_token(parts)?;
        let claims = decode_claims(state, token)?;
        if claims.token_type != TOKEN_TYPE_ACCESS {
            return Err(ApiError::Unauthorized(
                "expected an access token, got a refresh token".to_string(),
            ));
        }
        Ok(AuthUser {
            user_id: claims.sub,
            is_admin: claims.is_admin,
        })
    }
}

/// Same as [`AuthUser`], but additionally requires `is_admin = true` —
/// `/api/v1/users`, library CRUD, `/api/v1/admin`, etc. When
/// `auth.multi_user_enabled` is off this always succeeds (the implicit
/// bootstrap identity [`AuthUser`] resolves to is admin by construction —
/// [`storage::UserRepository::get_bootstrap_admin`] only ever returns an
/// admin row), which is exactly the "zero-friction default" intent: with no
/// real multi-user separation turned on, there is nothing to be forbidden
/// from.
#[derive(Debug, Clone, Copy)]
pub struct AdminUser(pub AuthUser);

#[axum::async_trait]
impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;
        if !user.is_admin {
            return Err(ApiError::Forbidden("admin privileges required".to_string()));
        }
        Ok(AdminUser(user))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::header::AUTHORIZATION;
    use axum::http::Request;

    use crate::test_support::test_app_state;

    use super::*;

    /// Password hashing round-trip: `hash_password` then `verify_password`
    /// with the *same* password must succeed, and the hash must not just be
    /// the plaintext password (argon2's PHC string format).
    #[test]
    fn hash_password_then_verify_succeeds_for_correct_password() {
        let password = "correct horse battery staple";
        let hash = hash_password(password).expect("hash_password should succeed");

        assert_ne!(hash, password, "hash must not equal the plaintext password");
        assert!(
            hash.starts_with("$argon2"),
            "expected an argon2 PHC hash string, got: {hash}"
        );
        assert!(
            verify_password(password, &hash).expect("verify_password should not error"),
            "verify_password should accept the correct password"
        );
    }

    /// `verify_password` must fail (return `Ok(false)`, not error) for a
    /// wrong password against a real hash.
    #[test]
    fn verify_password_fails_for_wrong_password() {
        let hash = hash_password("the-real-password").expect("hash_password should succeed");

        let ok = verify_password("not-the-real-password", &hash)
            .expect("verify_password should not error for a wrong password, just say no");
        assert!(!ok, "verify_password must reject an incorrect password");
    }

    /// Two hashes of the same password must differ (argon2 salts each hash
    /// independently), and both must still verify against the original
    /// password.
    #[test]
    fn hash_password_uses_a_fresh_salt_each_time() {
        let password = "same-password-hashed-twice";
        let hash1 = hash_password(password).expect("first hash");
        let hash2 = hash_password(password).expect("second hash");

        assert_ne!(hash1, hash2, "each hash_password call should use a fresh random salt");
        assert!(verify_password(password, &hash1).unwrap());
        assert!(verify_password(password, &hash2).unwrap());
    }

    /// `issue_tokens` -> `decode_claims` on the access token round-trips
    /// the user id and `is_admin` flag, and is tagged as an access token.
    #[tokio::test]
    async fn issue_tokens_access_token_carries_expected_claims() {
        let (state, _db_dir) = test_app_state().await;
        let user_id = Uuid::new_v4();

        let tokens = issue_tokens(&state, user_id, true).expect("issue_tokens should succeed");
        let claims = decode_claims(&state, &tokens.access_token).expect("access token should decode");

        assert_eq!(claims.sub, user_id);
        assert!(claims.is_admin);
        assert_eq!(claims.token_type, TOKEN_TYPE_ACCESS);
    }

    /// Same as above but for the refresh token half of the pair, and with
    /// `is_admin = false` to make sure the flag isn't hardcoded/flipped.
    #[tokio::test]
    async fn issue_tokens_refresh_token_carries_expected_claims() {
        let (state, _db_dir) = test_app_state().await;
        let user_id = Uuid::new_v4();

        let tokens = issue_tokens(&state, user_id, false).expect("issue_tokens should succeed");
        let claims = decode_claims(&state, &tokens.refresh_token).expect("refresh token should decode");

        assert_eq!(claims.sub, user_id);
        assert!(!claims.is_admin);
        assert_eq!(claims.token_type, TOKEN_TYPE_REFRESH);
    }

    /// A token whose `exp` is already in the past must be rejected by
    /// `decode_claims` — `jsonwebtoken`'s default `Validation` checks `exp`.
    #[tokio::test]
    async fn decode_claims_rejects_expired_token() {
        let (state, _db_dir) = test_app_state().await;

        let expired_claims = Claims {
            sub: Uuid::new_v4(),
            is_admin: false,
            token_type: TOKEN_TYPE_ACCESS.to_string(),
            exp: (OffsetDateTime::now_utc() - time::Duration::minutes(5)).unix_timestamp(),
        };
        let expired_token = encode(
            &Header::default(),
            &expired_claims,
            &EncodingKey::from_secret(&state.jwt_secret),
        )
        .expect("encode should succeed even for an already-expired exp");

        let result = decode_claims(&state, &expired_token);
        assert!(result.is_err(), "an expired token must not decode successfully");
    }

    /// Garbage input that isn't a JWT at all must be rejected, not panic.
    #[tokio::test]
    async fn decode_claims_rejects_malformed_token() {
        let (state, _db_dir) = test_app_state().await;

        let result = decode_claims(&state, "this.is-not-a-jwt");
        assert!(result.is_err(), "a malformed token string must be rejected");
    }

    /// A structurally-valid token signed with a *different* secret (i.e.
    /// its signature has been tampered with relative to what this server
    /// would have produced) must be rejected.
    #[tokio::test]
    async fn decode_claims_rejects_token_signed_with_wrong_secret() {
        let (state, _db_dir) = test_app_state().await;

        let claims = Claims {
            sub: Uuid::new_v4(),
            is_admin: true,
            token_type: TOKEN_TYPE_ACCESS.to_string(),
            exp: (OffsetDateTime::now_utc() + time::Duration::hours(1)).unix_timestamp(),
        };
        let token_from_attacker = encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(b"a-completely-different-secret"),
        )
        .expect("encode should succeed");

        let result = decode_claims(&state, &token_from_attacker);
        assert!(
            result.is_err(),
            "a token signed with the wrong secret must fail signature validation"
        );
    }

    /// Flipping a single character in an otherwise-valid token's signature
    /// segment must invalidate it — a direct tampering check distinct from
    /// "signed with a different secret altogether".
    #[tokio::test]
    async fn decode_claims_rejects_tampered_token() {
        let (state, _db_dir) = test_app_state().await;
        let tokens = issue_tokens(&state, Uuid::new_v4(), false).expect("issue_tokens should succeed");

        let mut parts: Vec<&str> = tokens.access_token.split('.').collect();
        assert_eq!(parts.len(), 3, "a JWT must have header.payload.signature");
        // Corrupt the signature segment by flipping its last character.
        let mut sig = parts[2].to_string();
        let last = sig.pop().expect("signature segment is non-empty");
        let flipped = if last == 'A' { 'B' } else { 'A' };
        sig.push(flipped);
        let owned_sig = sig;
        parts[2] = &owned_sig;
        let tampered = parts.join(".");

        let result = decode_claims(&state, &tampered);
        assert!(result.is_err(), "a tampered signature must be rejected");
    }

    fn bearer_parts(token: &str) -> Parts {
        Request::builder()
            .uri("/")
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .body(())
            .expect("build request")
            .into_parts()
            .0
    }

    fn no_header_parts() -> Parts {
        Request::builder()
            .uri("/")
            .body(())
            .expect("build request")
            .into_parts()
            .0
    }

    /// Flips `auth.multi_user_enabled` on — the tests below that exercise
    /// real bearer-token validation need this, since with it off (the
    /// default) `AuthUser`/`AdminUser` never even look at the token; see
    /// this module's doc comment.
    async fn enable_multi_user(state: &AppState) {
        state
            .storage
            .set(MULTI_USER_ENABLED_KEY, "true")
            .await
            .expect("enable multi_user_enabled setting");
    }

    // --- Real JWT path (auth.multi_user_enabled = true) ---------------

    /// With multi-user on, the `AuthUser` extractor accepts a valid access
    /// token and exposes the same user id / admin flag that were encoded
    /// into it.
    #[tokio::test]
    async fn auth_user_extractor_accepts_valid_access_token() {
        let (state, _db_dir) = test_app_state().await;
        enable_multi_user(&state).await;
        let user_id = Uuid::new_v4();
        let tokens = issue_tokens(&state, user_id, true).expect("issue_tokens should succeed");

        let mut parts = bearer_parts(&tokens.access_token);
        let auth_user = AuthUser::from_request_parts(&mut parts, &state)
            .await
            .expect("valid access token should extract");

        assert_eq!(auth_user.user_id, user_id);
        assert!(auth_user.is_admin);
    }

    /// A refresh token must never be accepted where an access token is
    /// expected, even though both are valid, correctly-signed,
    /// non-expired JWTs from this server.
    #[tokio::test]
    async fn auth_user_extractor_rejects_refresh_token() {
        let (state, _db_dir) = test_app_state().await;
        enable_multi_user(&state).await;
        let tokens = issue_tokens(&state, Uuid::new_v4(), false).expect("issue_tokens should succeed");

        let mut parts = bearer_parts(&tokens.refresh_token);
        let result = AuthUser::from_request_parts(&mut parts, &state).await;

        assert!(
            result.is_err(),
            "a refresh token must be rejected by the access-token extractor"
        );
    }

    /// Missing `Authorization` header entirely, with multi-user on (so the
    /// real token-required path is actually the one being exercised).
    #[tokio::test]
    async fn auth_user_extractor_rejects_missing_header_when_multi_user_enabled() {
        let (state, _db_dir) = test_app_state().await;
        enable_multi_user(&state).await;

        let mut parts = no_header_parts();
        let result = AuthUser::from_request_parts(&mut parts, &state).await;
        assert!(result.is_err(), "a missing Authorization header must be rejected");
    }

    /// `AdminUser` additionally requires `is_admin = true` — a valid,
    /// non-expired access token for a non-admin user must still be turned
    /// away here even though `AuthUser` alone would accept it.
    #[tokio::test]
    async fn admin_user_extractor_rejects_non_admin() {
        let (state, _db_dir) = test_app_state().await;
        enable_multi_user(&state).await;
        let tokens = issue_tokens(&state, Uuid::new_v4(), false).expect("issue_tokens should succeed");

        let mut parts = bearer_parts(&tokens.access_token);
        let result = AdminUser::from_request_parts(&mut parts, &state).await;

        assert!(result.is_err(), "a non-admin access token must be rejected by AdminUser");
    }

    // --- Implicit-auth bypass path (auth.multi_user_enabled = false, the
    // --- default) -------------------------------------------------------

    /// With multi-user left at its default (off) and a bootstrap admin
    /// already created, `AuthUser` must resolve to that admin with *no*
    /// `Authorization` header at all — the whole point of the
    /// zero-login-friction default.
    #[tokio::test]
    async fn auth_user_extractor_bypasses_to_bootstrap_admin_when_multi_user_disabled() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create bootstrap admin");

        let mut parts = no_header_parts();
        let auth_user = AuthUser::from_request_parts(&mut parts, &state)
            .await
            .expect("implicit auth should succeed once an admin exists");

        assert_eq!(auth_user.user_id, admin.id);
        assert!(auth_user.is_admin);
    }

    /// The bypass ignores any bearer token it's handed too — multi-user off
    /// means implicit auth *always* wins, regardless of what the caller
    /// sent.
    #[tokio::test]
    async fn auth_user_extractor_bypass_ignores_any_provided_token() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create bootstrap admin");
        // A token for a totally different (non-admin) random user id.
        let tokens =
            issue_tokens(&state, Uuid::new_v4(), false).expect("issue_tokens should succeed");

        let mut parts = bearer_parts(&tokens.access_token);
        let auth_user = AuthUser::from_request_parts(&mut parts, &state)
            .await
            .expect("implicit auth should still succeed");

        assert_eq!(
            auth_user.user_id, admin.id,
            "must resolve to the bootstrap admin, not the token's subject"
        );
        assert!(auth_user.is_admin);
    }

    /// With no admin account at all (setup hasn't run), the bypass must
    /// fail cleanly rather than panic or fabricate an identity.
    #[tokio::test]
    async fn auth_user_extractor_bypass_fails_without_any_admin() {
        let (state, _db_dir) = test_app_state().await;

        let mut parts = no_header_parts();
        let result = AuthUser::from_request_parts(&mut parts, &state).await;
        assert!(
            result.is_err(),
            "the bypass must not fabricate an identity when no admin exists yet"
        );
    }

    /// `AdminUser` also bypasses to the (necessarily admin) bootstrap
    /// account when multi-user is off — there is no non-admin identity the
    /// bypass could ever resolve to, so this must always succeed once an
    /// admin exists.
    #[tokio::test]
    async fn admin_user_extractor_bypasses_when_multi_user_disabled() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", None, true)
            .await
            .expect("create bootstrap admin");

        let mut parts = no_header_parts();
        let AdminUser(auth_user) = AdminUser::from_request_parts(&mut parts, &state)
            .await
            .expect("implicit admin auth should succeed");
        assert_eq!(auth_user.user_id, admin.id);
    }
}
