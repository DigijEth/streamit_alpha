use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::linked_accounts;
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

/// Fields written when linking an account for the first time, or re-linking
/// after an unlink. Tokens arrive already encrypted — this crate never sees
/// a plaintext token, matching the `UserRepository::create_user` pattern of
/// never seeing a plaintext password.
#[derive(Debug, Clone)]
pub struct LinkedAccountUpsert {
    pub user_id: Uuid,
    /// CHECK (service IN ('youtube','twitch')).
    pub service: String,
    pub external_account_id: String,
    pub display_name: String,
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Vec<u8>,
    pub token_expires_at: Option<OffsetDateTime>,
    /// Space-separated OAuth scopes.
    pub scopes: String,
}

#[async_trait]
pub trait LinkedAccountRepository {
    async fn get_linked_account(
        &self,
        user_id: Uuid,
        service: &str,
    ) -> Result<Option<linked_accounts::Model>>;

    async fn list_linked_accounts(&self, user_id: Uuid) -> Result<Vec<linked_accounts::Model>>;

    /// Upserts on the `(user_id, service)` unique index — first link creates
    /// the row, re-linking (or a fresh `oauth_exchange`) overwrites it in
    /// place.
    async fn upsert_linked_account(
        &self,
        upsert: LinkedAccountUpsert,
    ) -> Result<linked_accounts::Model>;

    /// Persists a `StreamingAccountService::refresh` result — overwrites
    /// just the token columns, leaving identity fields untouched.
    async fn update_tokens(
        &self,
        user_id: Uuid,
        service: &str,
        access_token_enc: Vec<u8>,
        refresh_token_enc: Vec<u8>,
        token_expires_at: Option<OffsetDateTime>,
    ) -> Result<linked_accounts::Model>;

    /// `DELETE /linked-accounts/{service}`.
    async fn delete_linked_account(&self, user_id: Uuid, service: &str) -> Result<()>;
}

#[async_trait]
impl LinkedAccountRepository for StreamitStorage {
    async fn get_linked_account(
        &self,
        user_id: Uuid,
        service: &str,
    ) -> Result<Option<linked_accounts::Model>> {
        Ok(linked_accounts::Entity::find()
            .filter(linked_accounts::Column::UserId.eq(user_id))
            .filter(linked_accounts::Column::Service.eq(service))
            .one(&self.conn)
            .await?)
    }

    async fn list_linked_accounts(&self, user_id: Uuid) -> Result<Vec<linked_accounts::Model>> {
        Ok(linked_accounts::Entity::find()
            .filter(linked_accounts::Column::UserId.eq(user_id))
            .all(&self.conn)
            .await?)
    }

    async fn upsert_linked_account(
        &self,
        upsert: LinkedAccountUpsert,
    ) -> Result<linked_accounts::Model> {
        let existing = self
            .get_linked_account(upsert.user_id, &upsert.service)
            .await?;

        if let Some(existing) = existing {
            let mut active: linked_accounts::ActiveModel = existing.into();
            active.external_account_id = Set(upsert.external_account_id);
            active.display_name = Set(upsert.display_name);
            active.access_token_enc = Set(upsert.access_token_enc);
            active.refresh_token_enc = Set(upsert.refresh_token_enc);
            active.token_expires_at = Set(upsert.token_expires_at);
            active.scopes = Set(upsert.scopes);
            active.linked_at = Set(OffsetDateTime::now_utc());
            Ok(active.update(&self.conn).await?)
        } else {
            let model = linked_accounts::ActiveModel {
                id: Set(Uuid::new_v4()),
                user_id: Set(upsert.user_id),
                service: Set(upsert.service),
                external_account_id: Set(upsert.external_account_id),
                display_name: Set(upsert.display_name),
                access_token_enc: Set(upsert.access_token_enc),
                refresh_token_enc: Set(upsert.refresh_token_enc),
                token_expires_at: Set(upsert.token_expires_at),
                scopes: Set(upsert.scopes),
                linked_at: Set(OffsetDateTime::now_utc()),
            };
            Ok(model.insert(&self.conn).await?)
        }
    }

    async fn update_tokens(
        &self,
        user_id: Uuid,
        service: &str,
        access_token_enc: Vec<u8>,
        refresh_token_enc: Vec<u8>,
        token_expires_at: Option<OffsetDateTime>,
    ) -> Result<linked_accounts::Model> {
        let existing = self
            .get_linked_account(user_id, service)
            .await?
            .ok_or_else(|| {
                StorageError::NotFound(format!("linked_account {user_id}/{service}"))
            })?;
        let mut active: linked_accounts::ActiveModel = existing.into();
        active.access_token_enc = Set(access_token_enc);
        active.refresh_token_enc = Set(refresh_token_enc);
        active.token_expires_at = Set(token_expires_at);
        Ok(active.update(&self.conn).await?)
    }

    async fn delete_linked_account(&self, user_id: Uuid, service: &str) -> Result<()> {
        linked_accounts::Entity::delete_many()
            .filter(linked_accounts::Column::UserId.eq(user_id))
            .filter(linked_accounts::Column::Service.eq(service))
            .exec(&self.conn)
            .await?;
        Ok(())
    }
}
