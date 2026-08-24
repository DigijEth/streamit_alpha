//! `/api/v1/auth` — profile listing/login/logout/refresh. See
//! `crate::auth`'s doc comment for the overall auth model this module is
//! one half of (the other half being `crate::auth`'s extractors and
//! `routes::me::patch_password`'s self-service password toggle).

use axum::extract::State;
use axum::Json;

use api_types::{
    EmptyResponse, LoginRequest, LoginResponse, PublicProfile, RefreshRequest, SelectProfileRequest,
};
use storage::UserRepository;

use plugin_api::AppState;

use crate::auth::{
    decode_claims, issue_tokens, multi_user_enabled, verify_password, AuthUser, TOKEN_TYPE_REFRESH,
};
use crate::convert::user_to_api;
use crate::device_context::ClientDeviceGate;
use crate::error::ApiError;

/// `GET /api/v1/auth/profiles` — **unauthenticated** on purpose (there is
/// nothing to authenticate yet at this point in the flow, same as
/// `GET /setup/status`). Never returns `password_hash` or anything else
/// sensitive — just enough for a profile-picker UI: id, display name, and
/// whether selecting this profile will require a password.
///
/// Only meaningful when `auth.multi_user_enabled` is true, in which case it
/// lists every account. When multi-user is off (the default), it reports
/// just the single implicit (bootstrap admin) account — the frontend isn't
/// expected to call this at all in that mode (there's no login/profile
/// screen to populate), but it stays honest and non-empty rather than
/// returning nothing, in case a caller does hit it anyway.
pub async fn list_profiles(State(state): State<AppState>) -> Result<Json<Vec<PublicProfile>>, ApiError> {
    let users = if multi_user_enabled(&state).await? {
        state.storage.list_users().await?
    } else {
        state
            .storage
            .get_bootstrap_admin()
            .await?
            .into_iter()
            .collect()
    };

    Ok(Json(
        users
            .into_iter()
            .map(|u| PublicProfile {
                id: u.id,
                username: u.username,
                requires_password: u.password_hash.is_some(),
            })
            .collect(),
    ))
}

/// `POST /api/v1/auth/select-profile` — passwordless profile selection:
/// issues tokens immediately for an account with no password set. Never
/// verifies a password itself — an account that *has* one is rejected here
/// and must go through [`login`] instead, so password-checking logic lives
/// in exactly one place.
///
/// `_device` is the revoked-device gate: these three token-issuing
/// endpoints are unauthenticated, so `AuthUser` (which carries the check
/// everywhere else) never runs on them. Without it a revoked device could
/// still log in, walk away with a valid refresh token, and only be turned
/// away on the *next* request — leaving it able to mint fresh access tokens
/// indefinitely. See `device_context::ClientDeviceGate`.
pub async fn select_profile(
    _device: ClientDeviceGate,
    State(state): State<AppState>,
    Json(req): Json<SelectProfileRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let user = state
        .storage
        .get_user(req.user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("user {}", req.user_id)))?;

    if user.password_hash.is_some() {
        return Err(ApiError::Forbidden(
            "this account has a password set; use POST /auth/login instead".to_string(),
        ));
    }

    let tokens = issue_tokens(&state, user.id, user.is_admin)?;

    Ok(Json(LoginResponse {
        user: user_to_api(user),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at,
    }))
}

/// `_device`: see [`select_profile`]'s note on the revoked-device gate.
pub async fn login(
    _device: ClientDeviceGate,
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let user = state
        .storage
        .get_user_by_username(&req.username)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("invalid username or password".to_string()))?;

    let Some(password_hash) = user.password_hash.as_deref() else {
        return Err(ApiError::Unauthorized(
            "this account has no password set; use POST /auth/select-profile instead".to_string(),
        ));
    };
    if !verify_password(&req.password, password_hash)? {
        return Err(ApiError::Unauthorized("invalid username or password".to_string()));
    }

    let tokens = issue_tokens(&state, user.id, user.is_admin)?;

    Ok(Json(LoginResponse {
        user: user_to_api(user),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at,
    }))
}

/// Stateless JWTs — there's no server-side session row to tear down.
/// Requiring a valid access token here still gives the client a clean
/// "yes, that token was valid" signal before it discards it locally.
pub async fn logout(_user: AuthUser) -> Json<EmptyResponse> {
    Json(EmptyResponse {})
}

/// `_device`: see [`select_profile`]'s note on the revoked-device gate —
/// this endpoint in particular, since a refresh token outlives an access
/// token by a wide margin.
pub async fn refresh(
    _device: ClientDeviceGate,
    State(state): State<AppState>,
    Json(req): Json<RefreshRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let claims = decode_claims(&state, &req.refresh_token)?;
    if claims.token_type != TOKEN_TYPE_REFRESH {
        return Err(ApiError::Unauthorized(
            "expected a refresh token, got an access token".to_string(),
        ));
    }

    let user = state
        .storage
        .get_user(claims.sub)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("user no longer exists".to_string()))?;

    let tokens = issue_tokens(&state, user.id, user.is_admin)?;

    Ok(Json(LoginResponse {
        user: user_to_api(user),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use storage::SettingsRepository;

    use crate::error::ApiError;
    use crate::test_support::test_app_state;

    use super::*;

    /// The "this caller sent no `X-StreamIt-Device-*` headers" gate value —
    /// what every one of these handler-level tests is exercising, since
    /// they call the handlers directly rather than through the extractor.
    /// The gate's real behavior (registering a device, refusing a revoked
    /// one) is tested in `crate::device_context`, against the extractor
    /// path that actually builds it.
    fn no_device() -> ClientDeviceGate {
        ClientDeviceGate(None)
    }

    /// The gate is a `FromRequestParts` extractor, so the check itself runs
    /// before the handler body — a revoked device is turned away without
    /// `login` ever being entered, and therefore without a token ever being
    /// minted. Exercised here through the extractor rather than by calling
    /// `login`, because the extractor *is* the enforcement point.
    #[tokio::test]
    async fn a_revoked_device_cannot_reach_the_token_issuing_handlers() {
        use axum::extract::FromRequestParts;
        use axum::http::Request;
        use storage::{DeviceRegistration, DeviceRepository};

        let (state, _db_dir) = test_app_state().await;
        let device = state
            .storage
            .register_device(DeviceRegistration {
                device_id: "dev-1".to_string(),
                display_name: "Living Room PC".to_string(),
                device_type: "desktop".to_string(),
                platform: "windows".to_string(),
                cert_fingerprint: None,
                last_seen_ip: None,
            })
            .await
            .expect("register");
        state.storage.revoke_device(device.id).await.expect("revoke");

        let (mut parts, _) = Request::builder()
            .uri("/auth/login")
            .header(api_types::DEVICE_ID_HEADER, "dev-1")
            .body(())
            .expect("build request")
            .into_parts();

        let result = ClientDeviceGate::from_request_parts(&mut parts, &state).await;
        assert!(
            matches!(result, Err(ApiError::Forbidden(_))),
            "a revoked device must not be able to obtain a fresh token pair"
        );
    }

    /// A passwordless account (`password_hash: None`) can be selected via
    /// `select_profile` with no password check at all, and immediately gets
    /// a usable token pair back.
    #[tokio::test]
    async fn select_profile_issues_tokens_for_passwordless_account() {
        let (state, _db_dir) = test_app_state().await;
        let user = state
            .storage
            .create_user("dad", None, false)
            .await
            .expect("create passwordless user");

        let Json(response) = select_profile(
            no_device(),
            State(state.clone()),
            Json(SelectProfileRequest { user_id: user.id }),
        )
        .await
        .expect("select_profile should succeed for a passwordless account");

        assert_eq!(response.user.id, user.id);
        assert!(!response.access_token.is_empty());
        assert!(!response.refresh_token.is_empty());
    }

    /// An account that *has* a password must be rejected by
    /// `select_profile` — it must not verify (or even look at) a password
    /// itself, only steer the caller to `login`.
    #[tokio::test]
    async fn select_profile_rejects_password_protected_account() {
        let (state, _db_dir) = test_app_state().await;
        let hash = crate::auth::hash_password("a-real-password").expect("hash_password");
        let user = state
            .storage
            .create_user("mom", Some(&hash), false)
            .await
            .expect("create password-protected user");

        let result = select_profile(
            no_device(),
            State(state.clone()),
            Json(SelectProfileRequest { user_id: user.id }),
        )
        .await;

        match result {
            Err(ApiError::Forbidden(_)) => {}
            other => panic!("expected ApiError::Forbidden, got: {other:?}"),
        }
    }

    /// The same password-protected account must still be selectable the
    /// normal way, through `login` with the correct password — proving
    /// `select_profile`'s rejection above didn't lock the account out of
    /// authenticating entirely, just out of the passwordless shortcut.
    #[tokio::test]
    async fn login_still_works_for_the_account_select_profile_rejected() {
        let (state, _db_dir) = test_app_state().await;
        let hash = crate::auth::hash_password("a-real-password").expect("hash_password");
        let user = state
            .storage
            .create_user("mom", Some(&hash), false)
            .await
            .expect("create password-protected user");

        let Json(response) = login(
            no_device(),
            State(state.clone()),
            Json(LoginRequest {
                username: "mom".to_string(),
                password: "a-real-password".to_string(),
            }),
        )
        .await
        .expect("login should succeed with the correct password");
        assert_eq!(response.user.id, user.id);
    }

    /// A passwordless account must be rejected by `login` (there is no
    /// password to check), steering the caller to `select_profile` instead
    /// — the mirror image of `select_profile_rejects_password_protected_account`.
    #[tokio::test]
    async fn login_rejects_passwordless_account() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .create_user("dad", None, false)
            .await
            .expect("create passwordless user");

        let result = login(
            no_device(),
            State(state.clone()),
            Json(LoginRequest {
                username: "dad".to_string(),
                password: "anything".to_string(),
            }),
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::Unauthorized(_))),
            "login must reject a passwordless account rather than treat any password as valid"
        );
    }

    /// `select_profile` against a nonexistent user id is a plain 404, not a
    /// leak of "password required" vs. "no such user".
    #[tokio::test]
    async fn select_profile_rejects_unknown_user_id() {
        let (state, _db_dir) = test_app_state().await;
        let result = select_profile(
            no_device(),
            State(state.clone()),
            Json(SelectProfileRequest {
                user_id: uuid::Uuid::new_v4(),
            }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::NotFound(_))));
    }

    /// `list_profiles`, with multi-user off (the default), reports just the
    /// single bootstrap admin — never every account that might exist.
    #[tokio::test]
    async fn list_profiles_reports_only_bootstrap_admin_when_multi_user_disabled() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create admin");
        state
            .storage
            .create_user("kid", None, false)
            .await
            .expect("create second, non-admin account");

        let Json(profiles) = list_profiles(State(state.clone()))
            .await
            .expect("list_profiles should succeed");

        assert_eq!(profiles.len(), 1, "must report only the bootstrap admin, not every account");
        assert_eq!(profiles[0].id, admin.id);
        assert!(profiles[0].requires_password);
    }

    /// With multi-user *on*, `list_profiles` reports every account, and
    /// `requires_password` accurately reflects each one's password state —
    /// never the hash itself (`PublicProfile` has no such field at all).
    #[tokio::test]
    async fn list_profiles_reports_every_account_when_multi_user_enabled() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .set(crate::auth::MULTI_USER_ENABLED_KEY, "true")
            .await
            .expect("enable multi_user_enabled");
        state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create admin");
        state
            .storage
            .create_user("kid", None, false)
            .await
            .expect("create passwordless kid account");

        let Json(profiles) = list_profiles(State(state.clone()))
            .await
            .expect("list_profiles should succeed");

        assert_eq!(profiles.len(), 2);
        let kid = profiles
            .iter()
            .find(|p| p.username == "kid")
            .expect("kid profile present");
        assert!(!kid.requires_password);
        let admin = profiles
            .iter()
            .find(|p| p.username == "admin")
            .expect("admin profile present");
        assert!(admin.requires_password);
    }
}
