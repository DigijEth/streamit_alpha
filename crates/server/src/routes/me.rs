//! `/api/v1/me/*` — the current user's watchlist, watch-state,
//! preferences, and recap stats.
//!
//! `watchlist` and `user_preferences` have SeaORM entities but no
//! dedicated repository trait in `storage` (same situation as `subtitles`
//! — see `routes::subtitles`'s doc comment) — queried/written directly via
//! `sea_orm` here.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::Json;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use time::OffsetDateTime;
use uuid::Uuid;

use api_types::{
    AddToWatchlistRequest, EmptyResponse, MostRewatchedEntry, PatchPasswordRequest, StatsResponse,
    UpdatePreferencesRequest, UpdateWatchStateRequest, UserPreferences, WatchState, WatchlistEntry,
};
use config::ServerMode;
use storage::entities::{user_preferences, watchlist};
use storage::{MediaFileRepository, MediaItemRepository, UserRepository, WatchStateRepository};

use plugin_api::AppState;

use crate::auth::{hash_password, AuthUser};
use crate::convert::{watch_state_to_api, watch_status_to_str};
use crate::error::ApiError;

// --- Self-service account -------------------------------------------------

/// `PATCH /me/password` — sets (`Some`) or clears (`None`) the password on
/// the *caller's own* account, and only the caller's own account: there is
/// no target-user-id parameter at all, `user.user_id` (from `AuthUser`) is
/// the only account this can ever touch. Requires plain `AuthUser`, not
/// `AdminUser` — this is exactly the "Dad can turn a password on for his
/// own account without needing admin rights" self-service capability, not
/// the existing admin-only `POST/DELETE /users` management surface.
///
/// Clearing (`None`) is refused when doing so would leave the server
/// actually running in `server.mode = "external"` (per
/// `AppState::effective_server_mode` — the safeguard checks the mode the
/// server actually bound in, not merely what's configured) with *no* admin
/// account left that has a password: that's exactly the fully-open,
/// unauthenticated-over-the-internet state `main.rs`'s startup-time
/// `resolve_effective_server_mode` safeguard exists to prevent, and this
/// endpoint is the one path that safeguard can't see (it only runs once,
/// before the listener binds). Local mode is never restricted — self-service
/// password clearing stays unconditional there, per the original design
/// intent.
pub async fn patch_password(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PatchPasswordRequest>,
) -> Result<Json<EmptyResponse>, ApiError> {
    match req.new_password {
        Some(new_password) => {
            if new_password.len() < 8 {
                return Err(ApiError::BadRequest(
                    "new_password must be at least 8 characters".to_string(),
                ));
            }
            let hash = hash_password(&new_password)?;
            state.storage.set_password_hash(user.user_id, Some(&hash)).await?;
        }
        None => {
            if state.effective_server_mode == ServerMode::External && user.is_admin {
                let target = state
                    .storage
                    .get_user(user.user_id)
                    .await?
                    .ok_or_else(|| ApiError::NotFound(format!("user {}", user.user_id)))?;
                if target.password_hash.is_some() && state.storage.admin_with_password_count().await? <= 1 {
                    return Err(ApiError::Conflict(
                        "cannot clear the password on the only admin account with a password \
                         while the server is running in external mode — external mode requires \
                         at least one admin with a password set"
                            .to_string(),
                    ));
                }
            }
            state.storage.set_password_hash(user.user_id, None).await?;
        }
    }
    Ok(Json(EmptyResponse {}))
}

// --- Watchlist -------------------------------------------------------

pub async fn list_watchlist(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<WatchlistEntry>>, ApiError> {
    let models = watchlist::Entity::find()
        .filter(watchlist::Column::UserId.eq(user.user_id))
        .all(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;
    Ok(Json(
        models
            .into_iter()
            .map(|m| WatchlistEntry {
                user_id: m.user_id,
                media_item_id: m.media_item_id,
                added_at: m.added_at,
            })
            .collect(),
    ))
}

pub async fn add_to_watchlist(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AddToWatchlistRequest>,
) -> Result<Json<WatchlistEntry>, ApiError> {
    let existing = watchlist::Entity::find_by_id((user.user_id, req.media_item_id))
        .one(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;

    let model = if let Some(existing) = existing {
        existing
    } else {
        watchlist::ActiveModel {
            user_id: Set(user.user_id),
            media_item_id: Set(req.media_item_id),
            added_at: Set(OffsetDateTime::now_utc()),
        }
        .insert(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?
    };

    Ok(Json(WatchlistEntry {
        user_id: model.user_id,
        media_item_id: model.media_item_id,
        added_at: model.added_at,
    }))
}

pub async fn remove_from_watchlist(
    user: AuthUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
) -> Result<Json<EmptyResponse>, ApiError> {
    watchlist::Entity::delete_by_id((user.user_id, item_id))
        .exec(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;
    Ok(Json(EmptyResponse {}))
}

// --- Watch state -------------------------------------------------------

pub async fn list_watch_state(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<WatchState>>, ApiError> {
    let models = state.storage.list_continue_watching(user.user_id).await?;
    Ok(Json(models.into_iter().map(watch_state_to_api).collect()))
}

pub async fn get_watch_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
) -> Result<Json<WatchState>, ApiError> {
    let model = state
        .storage
        .get_watch_state(user.user_id, item_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("watch state for item {item_id}")))?;
    Ok(Json(watch_state_to_api(model)))
}

pub async fn patch_watch_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
    Json(req): Json<UpdateWatchStateRequest>,
) -> Result<Json<WatchState>, ApiError> {
    if let Some(position_ms) = req.playback_position_ms {
        let duration_ms = state
            .storage
            .list_media_files_by_item(item_id)
            .await?
            .iter()
            .find(|f| f.is_primary)
            .and_then(|f| f.duration_ms);
        state
            .storage
            .record_heartbeat(user.user_id, item_id, position_ms, duration_ms)
            .await?;
    }
    if let Some(watched) = req.watched {
        state.storage.set_watched(user.user_id, item_id, watched).await?;
    }
    if let Some(status) = req.status {
        state
            .storage
            .set_status(user.user_id, item_id, watch_status_to_str(status))
            .await?;
    }

    let model = state
        .storage
        .get_watch_state(user.user_id, item_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("watch state for item {item_id}")))?;
    Ok(Json(watch_state_to_api(model)))
}

/// `DELETE /me/watch-state/{itemId}` — clears the row entirely (distinct
/// from marking watched), per `PHASE1_DESIGN.md`'s "One-tap remove from
/// Continue Watching".
pub async fn delete_watch_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
) -> Result<Json<EmptyResponse>, ApiError> {
    state.storage.delete_watch_state(user.user_id, item_id).await?;
    Ok(Json(EmptyResponse {}))
}

// --- Preferences -------------------------------------------------------

pub async fn get_preferences(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<UserPreferences>, ApiError> {
    let models = user_preferences::Entity::find()
        .filter(user_preferences::Column::UserId.eq(user.user_id))
        .all(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;

    let values: HashMap<String, JsonValue> = models.into_iter().map(|m| (m.key, m.value)).collect();
    Ok(Json(UserPreferences { values }))
}

pub async fn patch_preferences(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<UpdatePreferencesRequest>,
) -> Result<Json<UserPreferences>, ApiError> {
    for (key, value) in req.values {
        let existing = user_preferences::Entity::find_by_id((user.user_id, key.clone()))
            .one(&state.storage.conn)
            .await
            .map_err(storage::StorageError::from)?;

        let model = user_preferences::ActiveModel {
            user_id: Set(user.user_id),
            key: Set(key),
            value: Set(value),
        };

        if existing.is_some() {
            model.update(&state.storage.conn).await.map_err(storage::StorageError::from)?;
        } else {
            model.insert(&state.storage.conn).await.map_err(storage::StorageError::from)?;
        }
    }

    get_preferences(user, State(state)).await
}

// --- Stats -------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct StatsQuery {
    #[serde(default = "default_period")]
    pub period: String,
}

fn default_period() -> String {
    "all".to_string()
}

/// Computed on demand from `watch_state`, per `PHASE1_DESIGN.md`'s "Stats /
/// recap" note — no dedicated stats table. `watch_state` doesn't track an
/// accumulated watch-time column (only the current `playback_position_ms`
/// and `completed_count`), so `total_watch_time_ms` is approximated as the
/// sum of each item's last-known position — an undercount for anything
/// rewatched past its first completion, but the closest honest signal the
/// schema actually has.
pub async fn get_stats(
    user: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<StatsQuery>,
) -> Result<Json<StatsResponse>, ApiError> {
    use storage::entities::watch_state as ws_entity;

    let cutoff = period_cutoff(&q.period);

    let mut query = ws_entity::Entity::find().filter(ws_entity::Column::UserId.eq(user.user_id));
    if let Some(cutoff) = cutoff {
        query = query.filter(ws_entity::Column::LastPlayedAt.gte(cutoff));
    }
    let rows = query
        .all(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;

    let total_watch_time_ms: i64 = rows.iter().map(|r| r.playback_position_ms).sum();
    let titles_completed = rows.iter().filter(|r| r.watched).count() as i64;

    let mut most_rewatched: Vec<_> = rows.iter().filter(|r| r.completed_count > 1).collect();
    most_rewatched.sort_by(|a, b| b.completed_count.cmp(&a.completed_count));

    let mut entries = Vec::new();
    for row in most_rewatched.into_iter().take(5) {
        if let Some(item) = state.storage.get_item(row.media_item_id).await? {
            entries.push(MostRewatchedEntry {
                media_item_id: row.media_item_id,
                title: item.title,
                completed_count: row.completed_count,
            });
        }
    }

    Ok(Json(StatsResponse {
        period: q.period,
        total_watch_time_ms,
        titles_completed,
        most_rewatched: entries,
    }))
}

fn period_cutoff(period: &str) -> Option<OffsetDateTime> {
    let now = OffsetDateTime::now_utc();
    match period {
        "year" => Some(now - time::Duration::days(365)),
        "month" => Some(now - time::Duration::days(30)),
        "week" => Some(now - time::Duration::days(7)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::auth::verify_password;
    use crate::test_support::test_app_state;

    use super::*;

    /// Setting a new password on a previously-passwordless account works,
    /// and the stored hash actually verifies against the password that was
    /// set (not just "some hash got written").
    #[tokio::test]
    async fn patch_password_sets_a_password_on_a_passwordless_account() {
        let (state, _db_dir) = test_app_state().await;
        let user = state
            .storage
            .create_user("dad", None, false)
            .await
            .expect("create passwordless user");
        let caller = AuthUser {
            user_id: user.id,
            is_admin: false,
        };

        let Json(_) = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest {
                new_password: Some("a-new-password".to_string()),
            }),
        )
        .await
        .expect("patch_password(Some(..)) should succeed");

        let updated = state
            .storage
            .get_user(user.id)
            .await
            .expect("get_user")
            .expect("user still exists");
        let hash = updated.password_hash.expect("password_hash should now be set");
        assert!(verify_password("a-new-password", &hash).expect("verify_password"));
    }

    /// Clearing a password (`new_password: None`) on an account that had one
    /// set actually clears it back to `None`, not to an empty-string hash or
    /// anything else that would still gate login.
    #[tokio::test]
    async fn patch_password_clears_an_existing_password() {
        let (state, _db_dir) = test_app_state().await;
        let hash = crate::auth::hash_password("old-password").expect("hash_password");
        let user = state
            .storage
            .create_user("mom", Some(&hash), false)
            .await
            .expect("create password-protected user");
        let caller = AuthUser {
            user_id: user.id,
            is_admin: false,
        };

        let Json(_) = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest { new_password: None }),
        )
        .await
        .expect("patch_password(None) should succeed");

        let updated = state
            .storage
            .get_user(user.id)
            .await
            .expect("get_user")
            .expect("user still exists");
        assert_eq!(updated.password_hash, None, "the password must be fully cleared");
    }

    /// The self-service endpoint can only ever touch the *caller's own*
    /// account: patching password as user A must leave user B's password
    /// completely untouched, because there is no target-user parameter for
    /// it to (mis)use in the first place.
    #[tokio::test]
    async fn patch_password_only_affects_the_caller_own_account() {
        let (state, _db_dir) = test_app_state().await;
        let user_a = state
            .storage
            .create_user("alice", None, false)
            .await
            .expect("create alice");
        let bob_hash = crate::auth::hash_password("bobs-password").expect("hash_password");
        let user_b = state
            .storage
            .create_user("bob", Some(&bob_hash), false)
            .await
            .expect("create bob");

        let caller_a = AuthUser {
            user_id: user_a.id,
            is_admin: false,
        };
        let Json(_) = patch_password(
            caller_a,
            State(state.clone()),
            Json(PatchPasswordRequest {
                new_password: Some("alices-new-password".to_string()),
            }),
        )
        .await
        .expect("alice patching her own password should succeed");

        // Alice's account now has a password.
        let alice_after = state
            .storage
            .get_user(user_a.id)
            .await
            .expect("get_user")
            .expect("alice still exists");
        assert!(alice_after.password_hash.is_some());

        // Bob's account must be completely unaffected — still his original
        // password, unchanged.
        let bob_after = state
            .storage
            .get_user(user_b.id)
            .await
            .expect("get_user")
            .expect("bob still exists");
        assert_eq!(
            bob_after.password_hash.as_deref(),
            Some(bob_hash.as_str()),
            "bob's password hash must be byte-for-byte unchanged by alice's own PATCH /me/password"
        );
    }

    /// Clearing the password on the *only* admin-with-a-password while the
    /// server is actually running in external mode
    /// (`AppState::effective_server_mode`) must be refused — that's exactly
    /// the fully-open, unauthenticated-over-the-internet state the
    /// startup-time safeguard in `main.rs` exists to prevent, and this
    /// endpoint is the one path it can't see.
    #[tokio::test]
    async fn patch_password_rejects_clearing_the_only_external_mode_admin_password() {
        let (mut state, _db_dir) = test_app_state().await;
        state.effective_server_mode = config::ServerMode::External;
        let hash = crate::auth::hash_password("admin-password").expect("hash_password");
        let admin = state
            .storage
            .create_user("admin", Some(&hash), true)
            .await
            .expect("create the only admin");
        let caller = AuthUser {
            user_id: admin.id,
            is_admin: true,
        };

        let result = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest { new_password: None }),
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::Conflict(_))),
            "expected ApiError::Conflict clearing the only external-mode admin password, got: {result:?}"
        );
        let unchanged = state
            .storage
            .get_user(admin.id)
            .await
            .expect("get_user")
            .expect("admin still exists");
        assert!(
            unchanged.password_hash.is_some(),
            "a rejected clear must leave the password hash untouched"
        );
    }

    /// The same action — clearing the only admin's password — succeeds
    /// normally when the server is running in local mode, since the
    /// external-mode safeguard must never restrict local behavior.
    #[tokio::test]
    async fn patch_password_allows_clearing_the_only_admin_password_in_local_mode() {
        let (state, _db_dir) = test_app_state().await;
        assert_eq!(
            state.effective_server_mode,
            config::ServerMode::Local,
            "test_app_state should default to local mode"
        );
        let hash = crate::auth::hash_password("admin-password").expect("hash_password");
        let admin = state
            .storage
            .create_user("admin", Some(&hash), true)
            .await
            .expect("create the only admin");
        let caller = AuthUser {
            user_id: admin.id,
            is_admin: true,
        };

        let Json(_) = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest { new_password: None }),
        )
        .await
        .expect("clearing the only admin's password in local mode should succeed");

        let updated = state
            .storage
            .get_user(admin.id)
            .await
            .expect("get_user")
            .expect("admin still exists");
        assert_eq!(updated.password_hash, None, "the password must actually be cleared");
    }

    /// Clearing an admin's password in external mode is still fine as long
    /// as another admin with a password remains — the safeguard only ever
    /// blocks the *last* one.
    #[tokio::test]
    async fn patch_password_allows_clearing_a_non_last_external_mode_admin_password() {
        let (mut state, _db_dir) = test_app_state().await;
        state.effective_server_mode = config::ServerMode::External;
        let hash_a = crate::auth::hash_password("password-a").expect("hash_password");
        let admin_a = state
            .storage
            .create_user("admin-a", Some(&hash_a), true)
            .await
            .expect("create admin a");
        let hash_b = crate::auth::hash_password("password-b").expect("hash_password");
        state
            .storage
            .create_user("admin-b", Some(&hash_b), true)
            .await
            .expect("create admin b");
        let caller = AuthUser {
            user_id: admin_a.id,
            is_admin: true,
        };

        let Json(_) = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest { new_password: None }),
        )
        .await
        .expect("clearing a non-last external-mode admin password should succeed");

        let updated = state
            .storage
            .get_user(admin_a.id)
            .await
            .expect("get_user")
            .expect("admin a still exists");
        assert_eq!(updated.password_hash, None, "admin a's password must actually be cleared");
    }

    /// A too-short new password is rejected before anything is written —
    /// same 8-character minimum every other password-setting path in this
    /// codebase enforces (`setup`, `POST /users`).
    #[tokio::test]
    async fn patch_password_rejects_too_short_password() {
        let (state, _db_dir) = test_app_state().await;
        let user = state
            .storage
            .create_user("dad", None, false)
            .await
            .expect("create user");
        let caller = AuthUser {
            user_id: user.id,
            is_admin: false,
        };

        let result = patch_password(
            caller,
            State(state.clone()),
            Json(PatchPasswordRequest {
                new_password: Some("short".to_string()),
            }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::BadRequest(_))));
        let unchanged = state
            .storage
            .get_user(user.id)
            .await
            .expect("get_user")
            .expect("user still exists");
        assert_eq!(unchanged.password_hash, None, "a rejected patch must not write anything");
    }
}
