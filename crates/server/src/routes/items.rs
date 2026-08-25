//! `/api/v1/items` — browse/detail, plus every `/items/{id}/...` sub-route:
//! matches, fields, history, lock/unlock, skip-segments, next,
//! random-episode, trickplay, watch-state/bulk.

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use api_types::{
    BulkWatchStateRequest, BulkWatchStateResponse, ManualMatchSearchRequest,
    ManualMatchSearchResponse, MediaFile, MediaItem, MediaItemDetail, MetadataFieldHistoryEntry,
    MetadataFieldValue, NextItemResponse, Page, PatchFieldRequest, PatchStereoFormatRequest,
    ProviderMatch, RandomEpisodeResponse, SetSkipSegmentRequest, SkipSegment, SkipSegmentsResponse,
    TrickplayResponse, TrickplaySprite,
};
use media_scanner::mapping::item_type_to_str;
use metadata::SearchQuery;
use storage::entities::media_items;
use storage::{
    MediaFileRepository, MediaItemRepository, MetadataCandidateRepository, SkipSegmentRepository,
    TrickplaySpriteRepository, WatchStateRepository,
};

use plugin_api::AppState;

use crate::auth::{AdminUser, AuthUser};
use crate::convert::{
    field_history_to_api, field_value_to_api, media_file_to_api, media_item_to_api,
    media_item_to_summary, provider_match_to_api, skip_segment_to_api, skip_segment_type_to_str,
    stereo_format_to_str,
};
use crate::error::ApiError;

#[derive(Debug, Deserialize)]
pub struct ListItemsQuery {
    pub library_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

pub async fn list_items(
    _user: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ListItemsQuery>,
) -> Result<Json<Page<api_types::MediaItemSummary>>, ApiError> {
    let items = if let Some(parent_id) = q.parent_id {
        state.storage.list_children(parent_id).await?
    } else if let Some(library_id) = q.library_id {
        let mut all = state.storage.list_items_by_library(library_id).await?;
        all.retain(|i| i.parent_id.is_none());
        all
    } else {
        return Err(ApiError::BadRequest(
            "library_id or parent_id query parameter is required".to_string(),
        ));
    };

    let page = q.page.unwrap_or(1).max(1);
    let page_size = q.page_size.unwrap_or(50).clamp(1, 200);
    let total = items.len() as u64;
    let start = ((page - 1) as usize) * (page_size as usize);
    let paged: Vec<_> = items.into_iter().skip(start).take(page_size as usize).collect();

    // Genres for the page in one query, so a client can group a library by
    // genre without asking per row.
    let ids: Vec<Uuid> = paged.iter().map(|item| item.id).collect();
    let genre_rows = state.storage.list_field_for_items(&ids, "genres").await?;
    let mut genres_by_item: std::collections::HashMap<Uuid, Vec<String>> =
        std::collections::HashMap::new();
    for row in genre_rows {
        if let Ok(genres) = serde_json::from_value::<Vec<String>>(row.value.clone()) {
            genres_by_item.insert(row.media_item_id, genres);
        }
    }

    Ok(Json(Page {
        items: paged
            .into_iter()
            .map(|item| {
                let genres = genres_by_item.get(&item.id).cloned().unwrap_or_default();
                let mut summary = media_item_to_summary(item);
                summary.genres = genres;
                summary
            })
            .collect(),
        total,
        page,
        page_size,
    }))
}

pub async fn get_item(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<MediaItemDetail>, ApiError> {
    let item = state
        .storage
        .get_item(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("item {id}")))?;
    let (files, children, field_values) = tokio::try_join!(
        state.storage.list_media_files_by_item(id),
        state.storage.list_children(id),
        state.storage.list_field_values(id),
    )?;

    // Genres and ratings have no column of their own — they live in
    // `metadata_field_values` with every other provider-supplied field. They
    // are read out here because nothing else exposed them, which left the
    // library with no way to group by genre and no scores to show.
    let mut genres: Vec<String> = Vec::new();
    let mut ratings: Vec<api_types::Rating> = Vec::new();
    for value in &field_values {
        match value.field_name.as_str() {
            "genres" => {
                genres = serde_json::from_value(value.value.clone()).unwrap_or_default();
            }
            "ratings" => {
                ratings = serde_json::from_value(value.value.clone()).unwrap_or_default();
            }
            _ => {}
        }
    }

    let mut api_files = Vec::with_capacity(files.len());
    for file in files {
        api_files.push(media_file_to_api(file)?);
    }

    Ok(Json(MediaItemDetail {
        item: media_item_to_api(item),
        files: api_files,
        children: children.into_iter().map(media_item_to_summary).collect(),
        genres,
        ratings,
    }))
}

pub async fn list_matches(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ProviderMatch>>, ApiError> {
    let models = state.storage.list_candidates(id).await?;
    let mut out = Vec::with_capacity(models.len());
    for model in models {
        out.push(provider_match_to_api(model)?);
    }
    Ok(Json(out))
}

/// `POST /items/{id}/matches/search` — live query against a specific
/// provider, persisted as ordinary `provider_matches` rows (same shape a
/// scan's auto-match would have written) so the follow-up `select` call
/// works identically either way.
pub async fn manual_search(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ManualMatchSearchRequest>,
) -> Result<Json<ManualMatchSearchResponse>, ApiError> {
    let providers = state.provider_state();
    let provider = providers.metadata_registry.get(&req.source_key).ok_or_else(|| {
        ApiError::BadRequest(format!("unknown metadata provider {:?}", req.source_key))
    })?;

    let query = SearchQuery::new(req.query.clone(), req.item_type).with_year(req.year);
    let results = provider.search(&query).await?;

    let mut candidates = Vec::with_capacity(results.len());
    for candidate in results {
        let score = metadata::score_candidate(&query, &candidate);
        let payload = serde_json::to_value(&candidate).unwrap_or(serde_json::Value::Null);
        let stored = state
            .storage
            .add_candidate(
                id,
                &candidate.source_key,
                &candidate.external_id,
                item_type_to_str(candidate.item_type),
                score,
                payload.clone(),
                payload,
            )
            .await?;
        candidates.push(provider_match_to_api(stored)?);
    }

    Ok(Json(ManualMatchSearchResponse { candidates }))
}

/// `POST /items/{id}/matches/{matchId}/select` — re-applies that
/// candidate's fields (respecting existing per-field locks — delegated to
/// `MediaItemRepository::apply_provider_fields` via
/// `metadata::apply_metadata_to_storage`), then marks it the item's
/// selected match.
pub async fn select_match(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path((item_id, match_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<MediaItem>, ApiError> {
    let candidate = state
        .storage
        .get_candidate(match_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("match {match_id}")))?;
    if candidate.media_item_id != item_id {
        return Err(ApiError::BadRequest(format!(
            "match {match_id} does not belong to item {item_id}"
        )));
    }

    let normalized = crate::convert::decode_stored_normalized(&candidate)?;
    metadata::apply_metadata_to_storage(&state.storage, item_id, match_id, &normalized).await?;
    state.storage.set_primary_match(item_id, match_id).await?;

    let item = state
        .storage
        .get_item(item_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("item {item_id}")))?;
    Ok(Json(media_item_to_api(item)))
}

pub async fn patch_field(
    admin: AdminUser,
    State(state): State<AppState>,
    Path((item_id, field)): Path<(Uuid, String)>,
    Json(req): Json<PatchFieldRequest>,
) -> Result<Json<MetadataFieldValue>, ApiError> {
    let model = state
        .storage
        .apply_field_override(item_id, &field, req.value, req.lock, Some(admin.0.user_id))
        .await?;
    Ok(Json(field_value_to_api(model)))
}

/// `PATCH /items/{id}/files/{fileId}/stereo-format` — direct correction of
/// the scanner's best-effort 3D stereo-format auto-detection. `media_files`
/// technical columns (codec, resolution, ...) have no per-field lock or
/// correction endpoint today — `metadata_field_values`' locking is
/// `media_items` metadata only — so, following that precedent, this is a
/// plain overwrite rather than a locked correction: a later rescan's
/// auto-detection will overwrite it again, same as it would for any other
/// technical column.
pub async fn patch_stereo_format(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path((item_id, file_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PatchStereoFormatRequest>,
) -> Result<Json<MediaFile>, ApiError> {
    let existing = state
        .storage
        .get_media_file(file_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("media_file {file_id}")))?;
    if existing.media_item_id != item_id {
        return Err(ApiError::BadRequest(format!(
            "media_file {file_id} does not belong to item {item_id}"
        )));
    }

    let stereo_format = req.stereo_format.map(stereo_format_to_str).map(str::to_owned);
    let model = state.storage.set_stereo_format(file_id, stereo_format).await?;
    Ok(Json(media_file_to_api(model)?))
}

pub async fn list_history(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<MetadataFieldHistoryEntry>>, ApiError> {
    let models = state.storage.list_field_history(id).await?;
    Ok(Json(models.into_iter().map(field_history_to_api).collect()))
}

pub async fn lock_item(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<api_types::EmptyResponse>, ApiError> {
    state.storage.set_locked(id, true).await?;
    Ok(Json(api_types::EmptyResponse {}))
}

pub async fn unlock_item(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<api_types::EmptyResponse>, ApiError> {
    state.storage.set_locked(id, false).await?;
    Ok(Json(api_types::EmptyResponse {}))
}

pub async fn get_skip_segments(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<SkipSegmentsResponse>, ApiError> {
    let models = state.storage.list_skip_segments(id).await?;
    let mut segments = Vec::with_capacity(models.len());
    for model in models {
        segments.push(skip_segment_to_api(model)?);
    }
    Ok(Json(SkipSegmentsResponse { segments }))
}

pub async fn set_skip_segment(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<SetSkipSegmentRequest>,
) -> Result<Json<SkipSegment>, ApiError> {
    let model = state
        .storage
        .set_user_segment(
            id,
            skip_segment_type_to_str(req.segment_type),
            req.start_ms,
            req.end_ms,
        )
        .await?;
    Ok(Json(skip_segment_to_api(model)?))
}

pub async fn next_item(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<NextItemResponse>, ApiError> {
    match state.storage.next_item(id).await? {
        Some(item) => Ok(Json(NextItemResponse {
            next_item: Some(media_item_to_summary(item)),
            reason: None,
        })),
        None => Ok(Json(NextItemResponse {
            next_item: None,
            reason: Some("no next episode".to_string()),
        })),
    }
}

/// Walks a show/season/episode item down to its leaf episodes — the shared
/// resolution `random_episode` and `bulk_watch_state` both need ("every
/// episode under a season (or show)").
async fn collect_episodes(
    state: &AppState,
    id: Uuid,
) -> Result<Vec<media_items::Model>, ApiError> {
    let item = state
        .storage
        .get_item(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("item {id}")))?;

    let mut episodes = Vec::new();
    match item.item_type.as_str() {
        "episode" => episodes.push(item),
        "season" => {
            let children = state.storage.list_children(id).await?;
            episodes.extend(children.into_iter().filter(|c| c.item_type == "episode"));
        }
        "show" => {
            let seasons = state.storage.list_children(id).await?;
            let per_season_children = futures::future::try_join_all(
                seasons
                    .into_iter()
                    .filter(|c| c.item_type == "season")
                    .map(|season| state.storage.list_children(season.id)),
            )
            .await?;
            for children in per_season_children {
                episodes.extend(children.into_iter().filter(|c| c.item_type == "episode"));
            }
        }
        _ => {}
    }
    Ok(episodes)
}

pub async fn random_episode(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RandomEpisodeResponse>, ApiError> {
    let episodes = collect_episodes(&state, id).await?;
    if episodes.is_empty() {
        return Ok(Json(RandomEpisodeResponse { item: None }));
    }

    let watch_states = futures::future::try_join_all(
        episodes
            .iter()
            .map(|episode| state.storage.get_watch_state(user.user_id, episode.id)),
    )
    .await?;
    let unwatched: Vec<_> = episodes
        .iter()
        .zip(watch_states)
        .filter(|(_, w)| !w.as_ref().map(|w| w.watched).unwrap_or(false))
        .map(|(episode, _)| episode.clone())
        .collect();

    let pool = if unwatched.is_empty() { &episodes } else { &unwatched };
    let index = (rand::random::<u32>() as usize) % pool.len();
    let chosen = pool[index].clone();

    Ok(Json(RandomEpisodeResponse {
        item: Some(media_item_to_summary(chosen)),
    }))
}

pub async fn trickplay(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<TrickplayResponse>, ApiError> {
    let files = state.storage.list_media_files_by_item(id).await?;
    let primary = files.iter().find(|f| f.is_primary).or_else(|| files.first());
    let Some(primary) = primary else {
        return Ok(Json(TrickplayResponse { sprite: None }));
    };

    let sprite = state.storage.get_trickplay_sprite(primary.id).await?;
    Ok(Json(TrickplayResponse {
        sprite: sprite.map(|s| TrickplaySprite {
            id: s.id,
            media_file_id: s.media_file_id,
            interval_ms: s.interval_ms,
            sprite_sheet_path: s.sprite_sheet_path,
            tile_width: s.tile_width,
            tile_height: s.tile_height,
            tile_count: s.tile_count,
        }),
    }))
}

pub async fn bulk_watch_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<BulkWatchStateRequest>,
) -> Result<Json<BulkWatchStateResponse>, ApiError> {
    let episodes = collect_episodes(&state, id).await?;
    let ids: Vec<Uuid> = episodes.iter().map(|e| e.id).collect();
    state.storage.bulk_set_watched(user.user_id, &ids, req.watched).await?;
    Ok(Json(BulkWatchStateResponse { updated_item_ids: ids }))
}
