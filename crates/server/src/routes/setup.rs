//! `/api/v1/setup` — first-run wizard: create the first admin user.
//!
//! Storage-backend selection itself (`PHASE1_DESIGN.md`: "pick
//! SQLite/Postgres") is resolved by `config::AppConfig` (the
//! `database.url` layer, file/env) *before* the process starts listening —
//! `storage::StreamitStorage::connect` already dispatches SQLite vs.
//! Postgres at runtime off that URL's scheme, and migrations run
//! unconditionally on every boot (`StreamitStorage::migrate` is documented
//! "safe to call on every startup"). So by the time this handler runs, the
//! database is already connected and migrated; `SetupRequest`'s
//! `storage_backend`/`connection_string` fields are accepted for wizard-UI
//! symmetry with the design doc and checked for an obvious mismatch against
//! what's actually configured, but they cannot hot-swap the live
//! connection — an operator who wants a different backend sets
//! `STREAMIT_DATABASE__URL` (or the config file) and restarts. This
//! handler's actual job is just: is there an admin yet, and if not, create
//! one with the given credentials.

use axum::extract::State;
use axum::Json;

use api_types::{SetupRequest, SetupResponse, SetupStatusResponse, StorageBackend};
use storage::UserRepository;

use plugin_api::AppState;

use crate::auth::hash_password;
use crate::convert::user_to_api;
use crate::error::ApiError;

/// `GET /api/v1/setup/status` — the unauthenticated first-run probe. This
/// is the first call a fresh client makes against a newly-discovered
/// server, so it carries everything needed to decide which screen to show
/// *and* to label the server in a picker, in one round trip.
///
/// It reports two independent flags, not one: `needs_setup` is "no admin
/// account exists at all", `setup_completed` is "the wizard ran to the
/// end". They diverge whenever an operator creates the admin and then
/// abandons the wizard — a server with an admin but no name, no libraries,
/// and no streaming policy — and a client has to resume the wizard in that
/// state rather than drop the user into an unconfigured library list. The
/// payload is assembled by `routes::admin_settings::build_setup_status`,
/// shared with the admin settings surface so the two can never disagree.
pub async fn setup_status(
    State(state): State<AppState>,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    // The backend actually in effect — resolved the same way
    // `storage::StreamitStorage::connect`/sea_orm's own `Database::connect`
    // dispatch off `database.url`'s scheme (`postgres(ql):` vs. everything
    // else, which in practice is always `sqlite:`) — so the wizard can show
    // an honest "Running on: ..." instead of the no-op backend picker this
    // endpoint used to leave implied. See this module's doc comment: this
    // value is informational only, already fixed before the process started
    // listening.
    let url = &state.config.database.url;
    let storage_backend = if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        StorageBackend::Postgres
    } else {
        StorageBackend::Sqlite
    };

    Ok(Json(
        crate::routes::admin_settings::build_setup_status(&state, storage_backend).await?,
    ))
}

pub async fn setup(
    State(state): State<AppState>,
    Json(req): Json<SetupRequest>,
) -> Result<Json<SetupResponse>, ApiError> {
    if state.storage.any_admin_exists().await? {
        return Err(ApiError::Conflict(
            "server is already set up (an admin account exists)".to_string(),
        ));
    }

    let configured_is_sqlite = matches!(req.storage_backend, StorageBackend::Sqlite);
    let connection_looks_sqlite = req.connection_string.starts_with("sqlite:");
    if configured_is_sqlite != connection_looks_sqlite {
        tracing::warn!(
            "setup request's storage_backend/connection_string combination looks inconsistent; \
             the server's actual backend is whatever config/env selected at boot and cannot be \
             changed by this call"
        );
    }

    crate::auth::validate_username(&req.admin_username)?;
    if req.admin_password.len() < 8 {
        return Err(ApiError::BadRequest(
            "admin_password must be at least 8 characters".to_string(),
        ));
    }

    let hash = hash_password(&req.admin_password)?;
    let admin = state
        .storage
        .create_user(&req.admin_username, Some(&hash), true)
        .await?;

    Ok(Json(SetupResponse {
        admin: user_to_api(admin),
    }))
}

#[cfg(test)]
mod tests {
    use axum::extract::State;
    use axum::Json;

    use api_types::StorageBackend;

    use crate::error::ApiError;
    use crate::test_support::test_app_state;

    use super::*;

    fn valid_setup_request() -> SetupRequest {
        SetupRequest {
            storage_backend: StorageBackend::Sqlite,
            connection_string: "sqlite://test.db?mode=rwc".to_string(),
            admin_username: "admin".to_string(),
            admin_password: "a-strong-password".to_string(),
        }
    }

    /// A fresh, migrated database with no admin yet must report
    /// `needs_setup: true` — this is the first-run gate the setup wizard
    /// checks before showing itself.
    #[tokio::test]
    async fn setup_status_reports_needs_setup_on_fresh_database() {
        let (state, _db_dir) = test_app_state().await;

        let Json(status) = setup_status(State(state)).await.expect("setup_status should succeed");
        assert!(status.needs_setup);
        assert!(
            !status.setup_completed,
            "a fresh server has not run the wizard either"
        );
    }

    /// `setup_status` also reports which backend is actually in effect
    /// (resolved from `config.database.url`, not from anything the wizard
    /// submits) so the frontend can show an honest read-only "Running on:
    /// ..." instead of a picker that can't do anything.
    #[tokio::test]
    async fn setup_status_reports_configured_storage_backend() {
        let (mut state, _db_dir) = test_app_state().await;
        state.config.database.url = "postgres://user:pass@localhost/streamit".to_string();

        let Json(status) = setup_status(State(state)).await.expect("setup_status should succeed");
        assert_eq!(status.storage_backend, StorageBackend::Postgres);
    }

    /// Running the wizard once on a fresh database creates the admin
    /// account and immediately flips `needs_setup` to `false`.
    #[tokio::test]
    async fn setup_creates_first_admin_and_flips_needs_setup() {
        let (state, _db_dir) = test_app_state().await;

        let Json(response) = setup(State(state.clone()), Json(valid_setup_request()))
            .await
            .expect("first setup call should succeed");
        assert_eq!(response.admin.username, "admin");
        assert!(response.admin.is_admin);

        let Json(status) = setup_status(State(state))
            .await
            .expect("setup_status should succeed");
        assert!(!status.needs_setup);
        assert!(
            !status.setup_completed,
            "creating the admin is only the wizard's first step — `setup.completed` is set by              its last one, so a client must still be told to resume it"
        );
    }

    /// The core first-run gating behavior: once an admin exists, a second
    /// `POST /setup` call must be refused with a conflict, not silently
    /// create a second admin or overwrite the first one.
    #[tokio::test]
    async fn setup_refuses_to_run_twice() {
        let (state, _db_dir) = test_app_state().await;

        let _ = setup(State(state.clone()), Json(valid_setup_request()))
            .await
            .expect("first setup call should succeed");

        let mut second_request = valid_setup_request();
        second_request.admin_username = "second-admin".to_string();
        let result = setup(State(state.clone()), Json(second_request)).await;

        match result {
            Err(ApiError::Conflict(_)) => {}
            other => panic!("expected ApiError::Conflict on second setup call, got: {other:?}"),
        }

        // And the original admin must be the only one, unchanged.
        let users = state.storage.list_users().await.expect("list_users");
        assert_eq!(users.len(), 1, "a refused second setup must not create another user");
        assert_eq!(users[0].username, "admin");
    }

    /// `admin_password` shorter than 8 characters is rejected before any
    /// user row is created.
    #[tokio::test]
    async fn setup_rejects_short_password() {
        let (state, _db_dir) = test_app_state().await;

        let mut req = valid_setup_request();
        req.admin_password = "short".to_string();
        let result = setup(State(state.clone()), Json(req)).await;

        assert!(
            matches!(&result, Err(ApiError::BadRequest(_))),
            "expected ApiError::BadRequest for a too-short password, got: {result:?}"
        );
        assert!(
            !state.storage.any_admin_exists().await.expect("any_admin_exists"),
            "a rejected setup call must not create an admin"
        );
    }

    /// `admin_username` that's empty (or all whitespace) is rejected before
    /// any user row is created.
    #[tokio::test]
    async fn setup_rejects_empty_username() {
        let (state, _db_dir) = test_app_state().await;

        let mut req = valid_setup_request();
        req.admin_username = "   ".to_string();
        let result = setup(State(state.clone()), Json(req)).await;

        assert!(
            matches!(&result, Err(ApiError::BadRequest(_))),
            "expected ApiError::BadRequest for an empty username, got: {result:?}"
        );
        assert!(
            !state.storage.any_admin_exists().await.expect("any_admin_exists"),
            "a rejected setup call must not create an admin"
        );
    }
}
