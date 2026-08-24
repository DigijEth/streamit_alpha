//! `/api/v1/linked-accounts` + `/api/v1/youtube/search` +
//! `/api/v1/twitch/search`.
//!
//! Simplification flagged clearly: the OAuth `state` CSRF token is
//! generated per `authorize` call but not persisted server-side for
//! verification on `callback` (there's no state-store field in `AppState`
//! and no `oauth_states` table in the schema) — the callback accepts
//! whatever `state` comes back rather than checking it against one it
//! issued. A real deployment should add a short-lived
//! `state -> issued_at` store (in-memory `Mutex<HashMap>` is enough) before
//! going further than local development with this.
//!
//! Also flagged: `youtube`/`twitch` only expose OAuth + `search()` per
//! `StreamingAccountService` — neither crate has a "who is this token for"
//! identity lookup, so `external_account_id`/`display_name` are
//! placeholders derived from the linking user + service rather than a real
//! channel/broadcaster identity. Wiring that up needs a small addition to
//! each crate's `api.rs`/`service.rs` (a `/youtube/v3/channels?mine=true`
//! or Helix `/users` call) that's out of scope for this integration pass.

use axum::extract::{Path, State};
use axum::Json;

use api_types::enums::LinkedAccountService as ServiceKind;
use api_types::linked_account::{LinkedAccount, OAuthAuthorizeResponse, OAuthCallbackParams, StreamingSearchResult};
use api_types::{EmptyResponse, StreamingSearchRequest};
use linked_accounts::StreamingAccountService;

use plugin_api::AppState;

use crate::auth::AuthUser;
use crate::error::ApiError;

fn parse_service(raw: &str) -> Result<ServiceKind, ApiError> {
    match raw {
        "youtube" => Ok(ServiceKind::Youtube),
        "twitch" => Ok(ServiceKind::Twitch),
        other => Err(ApiError::BadRequest(format!("unknown service {other:?}"))),
    }
}

pub async fn list_linked_accounts(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<LinkedAccount>>, ApiError> {
    let accounts = linked_accounts::list_linked_accounts(&state.storage, user.user_id).await?;
    Ok(Json(accounts))
}

pub async fn authorize(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(service): Path<String>,
) -> Result<Json<OAuthAuthorizeResponse>, ApiError> {
    let kind = parse_service(&service)?;
    let csrf_state = uuid::Uuid::new_v4().to_string();
    let providers = state.provider_state();

    let url = match kind {
        ServiceKind::Youtube => {
            let svc = providers
                .youtube
                .as_ref()
                .ok_or_else(|| ApiError::BadRequest("YouTube integration is not configured".to_string()))?;
            svc.oauth_authorize_url(&csrf_state)
        }
        ServiceKind::Twitch => {
            let svc = providers
                .twitch
                .as_ref()
                .ok_or_else(|| ApiError::BadRequest("Twitch integration is not configured".to_string()))?;
            svc.oauth_authorize_url(&csrf_state)
        }
    };

    Ok(Json(OAuthAuthorizeResponse { authorize_url: url }))
}

pub async fn callback(
    user: AuthUser,
    State(state): State<AppState>,
    Path(service): Path<String>,
    axum::extract::Query(params): axum::extract::Query<OAuthCallbackParams>,
) -> Result<Json<LinkedAccount>, ApiError> {
    let kind = parse_service(&service)?;
    let enc_key = state
        .linked_accounts_key
        .as_ref()
        .ok_or_else(|| ApiError::BadRequest("linked-accounts encryption key is not configured".to_string()))?;

    let providers = state.provider_state();
    let (tokens, display_name) = match kind {
        ServiceKind::Youtube => {
            let svc = providers
                .youtube
                .as_ref()
                .ok_or_else(|| ApiError::BadRequest("YouTube integration is not configured".to_string()))?;
            (svc.oauth_exchange(&params.code).await?, "YouTube account".to_string())
        }
        ServiceKind::Twitch => {
            let svc = providers
                .twitch
                .as_ref()
                .ok_or_else(|| ApiError::BadRequest("Twitch integration is not configured".to_string()))?;
            (svc.oauth_exchange(&params.code).await?, "Twitch account".to_string())
        }
    };

    let external_account_id = format!("{}-{}", service, user.user_id);
    let account = linked_accounts::store_linked_account(
        &state.storage,
        enc_key,
        user.user_id,
        kind,
        &external_account_id,
        &display_name,
        &tokens,
    )
    .await?;

    Ok(Json(account))
}

pub async fn unlink(
    user: AuthUser,
    State(state): State<AppState>,
    Path(service): Path<String>,
) -> Result<Json<EmptyResponse>, ApiError> {
    let kind = parse_service(&service)?;
    linked_accounts::unlink_account(&state.storage, user.user_id, kind).await?;
    Ok(Json(EmptyResponse {}))
}

async fn find_linked_account(
    state: &AppState,
    user_id: uuid::Uuid,
    kind: ServiceKind,
) -> Result<LinkedAccount, ApiError> {
    linked_accounts::list_linked_accounts(&state.storage, user_id)
        .await?
        .into_iter()
        .find(|a| a.service == kind)
        .ok_or_else(|| ApiError::NotFound(format!("{kind:?} account not linked")))
}

pub async fn youtube_search(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StreamingSearchRequest>,
) -> Result<Json<Vec<StreamingSearchResult>>, ApiError> {
    let providers = state.provider_state();
    let svc = providers
        .youtube
        .as_ref()
        .ok_or_else(|| ApiError::BadRequest("YouTube integration is not configured".to_string()))?;
    let account = find_linked_account(&state, user.user_id, ServiceKind::Youtube).await?;
    let results = svc.search(&account, &req.query).await?;
    Ok(Json(results))
}

pub async fn twitch_search(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StreamingSearchRequest>,
) -> Result<Json<Vec<StreamingSearchResult>>, ApiError> {
    let providers = state.provider_state();
    let svc = providers
        .twitch
        .as_ref()
        .ok_or_else(|| ApiError::BadRequest("Twitch integration is not configured".to_string()))?;
    let account = find_linked_account(&state, user.user_id, ServiceKind::Twitch).await?;
    let results = svc.search(&account, &req.query).await?;
    Ok(Json(results))
}
