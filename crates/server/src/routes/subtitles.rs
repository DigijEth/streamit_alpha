//! `/api/v1/subtitles` — search/download/upload/delete per item.
//!
//! `storage` has no dedicated `SubtitleRepository` (only the `subtitles`
//! SeaORM entity + `subtitles::storage_bridge::downloaded_subtitle_active_model`
//! helper for building an insertable row from a download) — these handlers
//! query/write the entity directly via `sea_orm`, same as `me.rs`'s
//! watchlist/preferences handlers do for their un-repositoried tables.

use axum::extract::{Path, Query, State};
use axum::Json;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use api_types::{
    EmptyResponse, Subtitle as ApiSubtitle, SubtitleCandidate, SubtitleDownloadRequest,
    SubtitleQuery, SubtitleSearchRequest,
};
// Aliased: a bare `use storage::entities::subtitles;` would shadow the
// `subtitles` *crate* name for the rest of this file (this module is
// `server::routes::subtitles`, but `subtitles::downloaded_subtitle_active_model`
// below needs to resolve to the external crate, not this entity module).
use storage::entities::subtitles as subtitle_rows;
use storage::MediaItemRepository;

use plugin_api::AppState;

use crate::auth::{AdminUser, AuthUser};
use crate::error::ApiError;

fn to_api_subtitle(model: subtitle_rows::Model) -> ApiSubtitle {
    ApiSubtitle {
        id: model.id,
        media_item_id: model.media_item_id,
        media_file_id: model.media_file_id,
        origin: match model.origin.as_str() {
            "embedded" => api_types::SubtitleOrigin::Embedded,
            "downloaded" => api_types::SubtitleOrigin::Downloaded,
            _ => api_types::SubtitleOrigin::Sidecar,
        },
        language: model.language,
        path: model.path,
        sync_offset_ms: model.sync_offset_ms,
        provider_key: model.provider_key,
        provider_external_id: model.provider_external_id,
        is_default: model.is_default,
        is_forced: model.is_forced,
        created_at: model.created_at,
    }
}

pub async fn list_subtitles(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
) -> Result<Json<Vec<ApiSubtitle>>, ApiError> {
    let models = subtitle_rows::Entity::find()
        .filter(subtitle_rows::Column::MediaItemId.eq(item_id))
        .all(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;
    Ok(Json(models.into_iter().map(to_api_subtitle).collect()))
}

pub async fn search_subtitles(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
    Json(req): Json<SubtitleSearchRequest>,
) -> Result<Json<Vec<SubtitleCandidate>>, ApiError> {
    let item = state
        .storage
        .get_item(item_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("item {item_id}")))?;

    let query = SubtitleQuery {
        media_item_id: item_id,
        item_type: media_scanner::mapping::str_to_item_type(&item.item_type)
            .unwrap_or(api_types::MediaItemType::Movie),
        title: item.title.clone(),
        year: item.year,
        season_number: item.parent_index_number,
        episode_number: item.index_number,
        imdb_id: None,
        languages: req.language.clone().into_iter().collect(),
        file_name: None,
    };

    let providers = state.provider_state();
    let mut candidates = Vec::new();
    if let Some(provider_key) = &req.provider_key {
        candidates.extend(providers.subtitle_registry.search(provider_key, query).await?);
    } else {
        for (provider_key, outcome) in providers.subtitle_registry.search_all(query).await {
            match outcome {
                Ok(results) => candidates.extend(results),
                Err(err) => tracing::warn!(provider = provider_key, error = %err, "subtitle provider search failed"),
            }
        }
    }

    Ok(Json(candidates))
}

pub async fn download_subtitle(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
    Json(req): Json<SubtitleDownloadRequest>,
) -> Result<Json<ApiSubtitle>, ApiError> {
    // The download request only carries the fields needed to re-identify
    // the candidate (provider + external id + language) — the rest of
    // `SubtitleCandidate` isn't needed by any provider's `download()` impl
    // beyond `provider_key`/`provider_external_id`, so placeholders are
    // fine here.
    let candidate = SubtitleCandidate {
        provider_key: req.provider_key.clone(),
        provider_external_id: req.provider_external_id.clone(),
        language: req.language.clone(),
        is_forced: false,
        is_sdh: false,
        format: None,
        download_hash: None,
        release_name: None,
        download_count: None,
        rating: None,
    };

    let file = state.provider_state().subtitle_registry.download(&candidate).await?;
    let active = subtitles::downloaded_subtitle_active_model(&file, item_id, None);
    let model = active
        .insert(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;
    Ok(Json(to_api_subtitle(model)))
}

#[derive(Debug, Deserialize)]
pub struct UploadSubtitleQuery {
    pub language: String,
    #[serde(default)]
    pub is_forced: bool,
}

/// `POST /api/v1/subtitles/{itemId}/upload` — no dedicated request DTO in
/// `api-types` for this one (the design doc only names the endpoint, not
/// its shape), so this accepts the subtitle file as a raw request body
/// (`Content-Type` left to the caller — typically `text/plain` or
/// `application/x-subrip`) with `language`/`is_forced` as query params,
/// writes it under `AppState::subtitle_download_dir`, and records an
/// `origin = 'sidecar'` row (closest existing origin to "the user supplied
/// this file directly," as opposed to `embedded`/`downloaded`).
pub async fn upload_subtitle(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(item_id): Path<Uuid>,
    Query(q): Query<UploadSubtitleQuery>,
    body: axum::body::Bytes,
) -> Result<Json<ApiSubtitle>, ApiError> {
    if body.is_empty() {
        return Err(ApiError::BadRequest("empty subtitle upload body".to_string()));
    }

    tokio::fs::create_dir_all(&state.subtitle_download_dir)
        .await
        .map_err(|e| ApiError::Internal(format!("failed to create subtitle upload dir: {e}")))?;

    let file_id = Uuid::new_v4();
    let path = state
        .subtitle_download_dir
        .join(format!("{item_id}-{file_id}.srt"));
    tokio::fs::write(&path, &body)
        .await
        .map_err(|e| ApiError::Internal(format!("failed to write uploaded subtitle: {e}")))?;

    let model = subtitle_rows::ActiveModel {
        id: Set(Uuid::new_v4()),
        media_item_id: Set(item_id),
        media_file_id: Set(None),
        origin: Set("sidecar".to_string()),
        language: Set(q.language),
        path: Set(Some(path.to_string_lossy().into_owned())),
        sync_offset_ms: Set(0),
        provider_key: Set(None),
        provider_external_id: Set(None),
        is_default: Set(false),
        is_forced: Set(q.is_forced),
        created_at: Set(OffsetDateTime::now_utc()),
    }
    .insert(&state.storage.conn)
    .await
    .map_err(storage::StorageError::from)?;

    Ok(Json(to_api_subtitle(model)))
}

pub async fn delete_subtitle(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path((_item_id, subtitle_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<EmptyResponse>, ApiError> {
    subtitle_rows::Entity::delete_by_id(subtitle_id)
        .exec(&state.storage.conn)
        .await
        .map_err(storage::StorageError::from)?;
    Ok(Json(EmptyResponse {}))
}
