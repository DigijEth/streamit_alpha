use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::users;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

#[async_trait]
pub trait UserRepository {
    /// `password_hash` must already be an argon2 hash — this trait never
    /// sees a plaintext password. `None` creates a passwordless account
    /// (selectable via `POST /auth/select-profile` with no password check).
    async fn create_user(
        &self,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<users::Model>;
    async fn get_user(&self, id: Uuid) -> Result<Option<users::Model>>;
    async fn get_user_by_username(&self, username: &str) -> Result<Option<users::Model>>;
    async fn list_users(&self) -> Result<Vec<users::Model>>;
    async fn delete_user(&self, id: Uuid) -> Result<()>;
    /// Sets (`Some`) or clears (`None`) a user's password hash.
    async fn set_password_hash(&self, id: Uuid, password_hash: Option<&str>) -> Result<()>;
    /// `true` once at least one admin exists — gates the first-run setup wizard.
    async fn any_admin_exists(&self) -> Result<bool>;
    /// `true` once at least one admin account has a non-null `password_hash`
    /// — the `server.mode = "external"` startup safeguard (see
    /// `crates/server/src/main.rs`'s `resolve_effective_server_mode`) checks
    /// this before ever binding externally, so an admin-with-no-password
    /// server can never be exposed beyond the LAN.
    async fn any_admin_with_password_exists(&self) -> Result<bool>;
    /// Total number of admin accounts (regardless of password state) — used
    /// by `routes::users::delete_user` to refuse deleting the last remaining
    /// admin, since doing so would break the `auth.multi_user_enabled =
    /// false` implicit-auth bypass (`UserRepository::get_bootstrap_admin`
    /// would return `None`) and reopen unauthenticated `POST /setup`.
    async fn admin_count(&self) -> Result<u64>;
    /// Number of admin accounts that currently have a non-null
    /// `password_hash` — used by `routes::me::patch_password` to refuse
    /// clearing the password on the *only* such account while the server is
    /// actually running in `server.mode = "external"`.
    async fn admin_with_password_count(&self) -> Result<u64>;
    /// The longest-standing admin account (lowest `created_at`) — the
    /// "bootstrap" admin `setup::setup` creates. Used by the `AuthUser`/
    /// `AdminUser` extractors to resolve an implicit identity when
    /// `auth.multi_user_enabled` is off, so every unauthenticated request
    /// consistently resolves to the *same* account rather than an arbitrary
    /// one if more admins were added later.
    async fn get_bootstrap_admin(&self) -> Result<Option<users::Model>>;
}

#[async_trait]
impl UserRepository for StreamitStorage {
    async fn create_user(
        &self,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<users::Model> {
        let model = users::ActiveModel {
            id: Set(Uuid::new_v4()),
            username: Set(username.to_owned()),
            password_hash: Set(password_hash.map(|h| h.to_owned())),
            is_admin: Set(is_admin),
            created_at: Set(OffsetDateTime::now_utc()),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn get_user(&self, id: Uuid) -> Result<Option<users::Model>> {
        Ok(users::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn get_user_by_username(&self, username: &str) -> Result<Option<users::Model>> {
        Ok(users::Entity::find()
            .filter(users::Column::Username.eq(username))
            .one(&self.conn)
            .await?)
    }

    async fn list_users(&self) -> Result<Vec<users::Model>> {
        Ok(users::Entity::find().all(&self.conn).await?)
    }

    async fn delete_user(&self, id: Uuid) -> Result<()> {
        users::Entity::delete_by_id(id).exec(&self.conn).await?;
        Ok(())
    }

    async fn set_password_hash(&self, id: Uuid, password_hash: Option<&str>) -> Result<()> {
        let existing = self
            .get_user(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("user {id}")))?;
        let mut active: users::ActiveModel = existing.into();
        active.password_hash = Set(password_hash.map(|h| h.to_owned()));
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn any_admin_exists(&self) -> Result<bool> {
        let count = users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .count(&self.conn)
            .await?;
        Ok(count > 0)
    }

    async fn any_admin_with_password_exists(&self) -> Result<bool> {
        let count = users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .filter(users::Column::PasswordHash.is_not_null())
            .count(&self.conn)
            .await?;
        Ok(count > 0)
    }

    async fn admin_count(&self) -> Result<u64> {
        let count = users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .count(&self.conn)
            .await?;
        Ok(count)
    }

    async fn admin_with_password_count(&self) -> Result<u64> {
        let count = users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .filter(users::Column::PasswordHash.is_not_null())
            .count(&self.conn)
            .await?;
        Ok(count)
    }

    async fn get_bootstrap_admin(&self) -> Result<Option<users::Model>> {
        Ok(users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .order_by_asc(users::Column::CreatedAt)
            .one(&self.conn)
            .await?)
    }
}
