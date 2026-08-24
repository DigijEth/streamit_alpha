//! `/api/v1/users` — admin: create/list/delete viewing accounts.

use axum::extract::{Path, State};
use axum::Json;
use uuid::Uuid;

use api_types::{CreateUserRequest, EmptyResponse, User};
use storage::UserRepository;

use plugin_api::AppState;

use crate::auth::{hash_password, validate_username, AdminUser};
use crate::convert::user_to_api;
use crate::error::ApiError;

pub async fn create_user(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<CreateUserRequest>,
) -> Result<Json<User>, ApiError> {
    validate_username(&req.username)?;
    if state
        .storage
        .get_user_by_username(&req.username)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(format!(
            "username {:?} is already taken",
            req.username
        )));
    }
    if req.password.len() < 8 {
        return Err(ApiError::BadRequest("password must be at least 8 characters".to_string()));
    }

    let hash = hash_password(&req.password)?;
    let user = state
        .storage
        .create_user(&req.username, Some(&hash), req.is_admin)
        .await?;
    Ok(Json(user_to_api(user)))
}

pub async fn list_users(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<User>>, ApiError> {
    let users = state.storage.list_users().await?;
    Ok(Json(users.into_iter().map(user_to_api).collect()))
}

/// Refuses to delete an admin account if it's the *last* admin in the
/// system, regardless of `auth.multi_user_enabled` — deleting the only
/// admin would break the implicit-auth bypass every request falls back to
/// when multi-user is off (`UserRepository::get_bootstrap_admin` would
/// return `None`) and reopen unauthenticated `POST /setup` for anyone to
/// claim a fresh admin account. Deleting a non-last admin, or any non-admin
/// user, is unaffected.
pub async fn delete_user(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<EmptyResponse>, ApiError> {
    if let Some(target) = state.storage.get_user(id).await? {
        if target.is_admin && state.storage.admin_count().await? <= 1 {
            return Err(ApiError::Conflict(
                "cannot delete the only admin account".to_string(),
            ));
        }
    }
    state.storage.delete_user(id).await?;
    Ok(Json(EmptyResponse {}))
}

#[cfg(test)]
mod tests {
    use axum::extract::{Path, State};
    use axum::Json;

    use api_types::CreateUserRequest;
    use storage::UserRepository;

    use crate::auth::AuthUser;
    use crate::error::ApiError;
    use crate::test_support::test_app_state;

    use super::*;

    fn admin_caller(user_id: Uuid) -> AdminUser {
        AdminUser(AuthUser { user_id, is_admin: true })
    }

    /// Deleting the only admin account in the system must be refused — this
    /// is the last-admin-standing guard, and must hold even though the
    /// caller here already has admin privileges (it's a system-integrity
    /// check, not a permission check).
    #[tokio::test]
    async fn delete_user_refuses_to_delete_the_only_admin() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create sole admin");

        let result = delete_user(admin_caller(admin.id), State(state.clone()), Path(admin.id)).await;

        assert!(
            matches!(result, Err(ApiError::Conflict(_))),
            "expected ApiError::Conflict deleting the only admin, got: {result:?}"
        );
        let still_there = state
            .storage
            .get_user(admin.id)
            .await
            .expect("get_user")
            .expect("the only admin must not have been deleted");
        assert_eq!(still_there.id, admin.id);
    }

    /// Deleting an admin when at least one other admin remains must still
    /// succeed — the guard only ever blocks the *last* admin.
    #[tokio::test]
    async fn delete_user_allows_deleting_a_non_last_admin() {
        let (state, _db_dir) = test_app_state().await;
        let admin_a = state
            .storage
            .create_user("admin-a", Some("hash"), true)
            .await
            .expect("create admin a");
        let admin_b = state
            .storage
            .create_user("admin-b", Some("hash"), true)
            .await
            .expect("create admin b");

        let Json(_) = delete_user(admin_caller(admin_a.id), State(state.clone()), Path(admin_b.id))
            .await
            .expect("deleting a non-last admin should succeed");

        assert!(
            state.storage.get_user(admin_b.id).await.expect("get_user").is_none(),
            "admin b should actually be gone"
        );
        assert!(
            state.storage.get_user(admin_a.id).await.expect("get_user").is_some(),
            "admin a (the caller, still the only remaining admin) must be untouched"
        );
    }

    /// Deleting a non-admin user is completely unaffected by the last-admin
    /// guard, even when there's also only one admin in the system.
    #[tokio::test]
    async fn delete_user_allows_deleting_a_non_admin_user() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create sole admin");
        let regular = state
            .storage
            .create_user("kid", None, false)
            .await
            .expect("create non-admin user");

        let Json(_) = delete_user(admin_caller(admin.id), State(state.clone()), Path(regular.id))
            .await
            .expect("deleting a non-admin user should succeed");

        assert!(
            state.storage.get_user(regular.id).await.expect("get_user").is_none(),
            "the non-admin user should actually be gone"
        );
    }

    fn valid_create_request() -> CreateUserRequest {
        CreateUserRequest {
            username: "new-user".to_string(),
            password: "a-strong-password".to_string(),
            is_admin: false,
        }
    }

    /// An empty (or all-whitespace) username is rejected before any user row
    /// is created — the same validation `setup::setup` applies to the
    /// bootstrap admin, via the shared `auth::validate_username` helper.
    #[tokio::test]
    async fn create_user_rejects_empty_username() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create admin");

        let mut req = valid_create_request();
        req.username = "   ".to_string();
        let result = create_user(admin_caller(admin.id), State(state.clone()), Json(req)).await;

        assert!(
            matches!(result, Err(ApiError::BadRequest(_))),
            "expected ApiError::BadRequest for an empty username, got: {result:?}"
        );
        assert!(
            state
                .storage
                .get_user_by_username("   ")
                .await
                .expect("get_user_by_username")
                .is_none(),
            "a rejected create_user call must not create a row"
        );
    }

    /// A valid, non-empty username is accepted, sanity-checking the guard
    /// isn't overly strict.
    #[tokio::test]
    async fn create_user_accepts_valid_username() {
        let (state, _db_dir) = test_app_state().await;
        let admin = state
            .storage
            .create_user("admin", Some("hash"), true)
            .await
            .expect("create admin");

        let Json(created) = create_user(admin_caller(admin.id), State(state.clone()), Json(valid_create_request()))
            .await
            .expect("valid create_user call should succeed");

        assert_eq!(created.username, "new-user");
    }
}
