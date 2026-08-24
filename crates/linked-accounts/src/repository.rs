//! Storage read/write helpers over `storage::LinkedAccountRepository` —
//! encrypts tokens before they ever reach a `sea_orm::ActiveModel` and
//! decrypts them on the way back out, so nothing outside [`crate::crypto`]
//! handles a plaintext token.

use time::OffsetDateTime;
use uuid::Uuid;

use api_types::enums::LinkedAccountService as ServiceKind;
use api_types::linked_account::LinkedAccount;
use storage::entities::linked_accounts;
use storage::{LinkedAccountRepository, LinkedAccountUpsert, StreamitStorage};

use crate::crypto::{decrypt_token, encrypt_token, EncryptionKey};
use crate::error::Result;
use crate::service::LinkedAccountTokens;

fn service_key(service: ServiceKind) -> &'static str {
    match service {
        ServiceKind::Youtube => "youtube",
        ServiceKind::Twitch => "twitch",
    }
}

fn parse_service(raw: &str) -> ServiceKind {
    match raw {
        "youtube" => ServiceKind::Youtube,
        "twitch" => ServiceKind::Twitch,
        // storage's CHECK (service IN ('youtube','twitch')) makes this
        // unreachable for any row that actually came out of the DB.
        other => unreachable!("linked_accounts.service CHECK violated: {other}"),
    }
}

/// Encrypts and persists the tokens from a fresh `oauth_exchange` (first
/// link, or re-link after unlink). `external_account_id`/`display_name`
/// come from a follow-up call to the provider's own API after the token
/// exchange (left to the `youtube`/`twitch` implementations — out of scope
/// here).
pub async fn store_linked_account(
    storage: &StreamitStorage,
    key: &EncryptionKey,
    user_id: Uuid,
    service: ServiceKind,
    external_account_id: &str,
    display_name: &str,
    tokens: &LinkedAccountTokens,
) -> Result<LinkedAccount> {
    let access_token_enc = encrypt_token(key, &tokens.access_token)?;
    let refresh_token_enc = encrypt_token(key, &tokens.refresh_token)?;

    let model = storage
        .upsert_linked_account(LinkedAccountUpsert {
            user_id,
            service: service_key(service).to_owned(),
            external_account_id: external_account_id.to_owned(),
            display_name: display_name.to_owned(),
            access_token_enc,
            refresh_token_enc,
            token_expires_at: tokens.expires_at,
            scopes: tokens.scopes.join(" "),
        })
        .await?;

    Ok(to_api_linked_account(model))
}

/// Decrypts the stored tokens for `(user_id, service)` — e.g. to call
/// `StreamingAccountService::refresh` once `token_expires_at` has passed, or
/// to authenticate a `search()` call.
pub async fn load_tokens(
    storage: &StreamitStorage,
    key: &EncryptionKey,
    user_id: Uuid,
    service: ServiceKind,
) -> Result<Option<LinkedAccountTokens>> {
    let Some(model) = storage
        .get_linked_account(user_id, service_key(service))
        .await?
    else {
        return Ok(None);
    };

    Ok(Some(LinkedAccountTokens {
        access_token: decrypt_token(key, &model.access_token_enc)?,
        refresh_token: decrypt_token(key, &model.refresh_token_enc)?,
        expires_at: model.token_expires_at,
        scopes: split_scopes(&model.scopes),
    }))
}

/// Persists a `StreamingAccountService::refresh` result over the existing
/// row's tokens. `refresh_token` may be empty (some providers only rotate
/// the access token) — pass through the previously stored refresh token in
/// that case rather than overwriting it with an empty one.
pub async fn store_refreshed_tokens(
    storage: &StreamitStorage,
    key: &EncryptionKey,
    user_id: Uuid,
    service: ServiceKind,
    tokens: &LinkedAccountTokens,
) -> Result<()> {
    let refresh_token = if tokens.refresh_token.is_empty() {
        load_tokens(storage, key, user_id, service)
            .await?
            .map(|t| t.refresh_token)
            .unwrap_or_default()
    } else {
        tokens.refresh_token.clone()
    };

    let access_token_enc = encrypt_token(key, &tokens.access_token)?;
    let refresh_token_enc = encrypt_token(key, &refresh_token)?;

    storage
        .update_tokens(
            user_id,
            service_key(service),
            access_token_enc,
            refresh_token_enc,
            tokens.expires_at,
        )
        .await?;
    Ok(())
}

/// `GET /linked-accounts` — every service linked by `user_id`. Never
/// includes token material, per `api_types::linked_account`.
pub async fn list_linked_accounts(
    storage: &StreamitStorage,
    user_id: Uuid,
) -> Result<Vec<LinkedAccount>> {
    Ok(storage
        .list_linked_accounts(user_id)
        .await?
        .into_iter()
        .map(to_api_linked_account)
        .collect())
}

/// `DELETE /linked-accounts/{service}`.
pub async fn unlink_account(
    storage: &StreamitStorage,
    user_id: Uuid,
    service: ServiceKind,
) -> Result<()> {
    storage
        .delete_linked_account(user_id, service_key(service))
        .await?;
    Ok(())
}

fn split_scopes(scopes: &str) -> Vec<String> {
    scopes.split_whitespace().map(str::to_owned).collect()
}

fn to_api_linked_account(model: linked_accounts::Model) -> LinkedAccount {
    let token_valid = model
        .token_expires_at
        .map(|exp| exp > OffsetDateTime::now_utc())
        .unwrap_or(true);

    LinkedAccount {
        user_id: model.user_id,
        service: parse_service(&model.service),
        external_account_id: model.external_account_id,
        display_name: model.display_name,
        scopes: split_scopes(&model.scopes),
        linked_at: model.linked_at,
        token_valid,
    }
}
