//! `/api/v1/libraries` — CRUD, `POST /{id}/scan`.

use axum::extract::{Path, State};
use axum::Json;
use uuid::Uuid;

use api_types::{CreateLibraryRequest, EmptyResponse, Library, LibraryProviderConfig as ApiLibraryProviderConfig, LibraryPath as ApiLibraryPath, ScanTriggerResponse, UpdateLibraryRequest};
use media_scanner::mapping::{item_type_to_str, str_to_item_type};
use storage::LibraryRepository;

use plugin_api::AppState;

use crate::auth::AdminUser;
use crate::error::ApiError;

async fn to_api_library(state: &AppState, model: storage::entities::libraries::Model) -> Result<Library, ApiError> {
    let (paths, provider_config) = tokio::try_join!(
        state.storage.list_library_paths(model.id),
        state.storage.list_provider_config(model.id),
    )?;

    Ok(Library {
        id: model.id,
        name: model.name,
        item_type: str_to_item_type(&model.item_type).unwrap_or(api_types::MediaItemType::Movie),
        paths: paths
            .into_iter()
            .map(|p| ApiLibraryPath {
                id: p.id,
                library_id: p.library_id,
                path: p.path,
            })
            .collect(),
        provider_config: provider_config
            .into_iter()
            .map(|c| ApiLibraryProviderConfig {
                id: c.id,
                library_id: c.library_id,
                source_key: c.source_key,
                priority: c.priority,
                enabled: c.enabled,
            })
            .collect(),
        created_at: model.created_at,
        updated_at: model.updated_at,
    })
}

pub async fn create_library(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<CreateLibraryRequest>,
) -> Result<Json<Library>, ApiError> {
    let model = state
        .storage
        .create_library(&req.name, item_type_to_str(req.item_type), &req.paths)
        .await?;
    Ok(Json(to_api_library(&state, model).await?))
}

pub async fn list_libraries(State(state): State<AppState>) -> Result<Json<Vec<Library>>, ApiError> {
    let models = state.storage.list_libraries().await?;
    let mut out = Vec::with_capacity(models.len());
    for model in models {
        out.push(to_api_library(&state, model).await?);
    }
    Ok(Json(out))
}

pub async fn get_library(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Library>, ApiError> {
    let model = state
        .storage
        .get_library(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("library {id}")))?;
    Ok(Json(to_api_library(&state, model).await?))
}

pub async fn update_library(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateLibraryRequest>,
) -> Result<Json<Library>, ApiError> {
    let mut model = state
        .storage
        .get_library(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("library {id}")))?;

    if let Some(name) = req.name {
        model = state.storage.rename_library(id, &name).await?;
    }

    if let Some(paths) = req.paths {
        let existing = state.storage.list_library_paths(id).await?;
        let existing_set: std::collections::HashSet<_> = existing.iter().map(|p| p.path.clone()).collect();
        for path in &paths {
            if !existing_set.contains(path) {
                state.storage.add_library_path(id, path).await?;
            }
        }
    }

    if let Some(provider_config) = req.provider_config {
        for cfg in provider_config {
            state
                .storage
                .set_provider_priority(id, &cfg.source_key, cfg.priority, cfg.enabled)
                .await?;
        }
    }

    Ok(Json(to_api_library(&state, model).await?))
}

pub async fn delete_library(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<EmptyResponse>, ApiError> {
    state.storage.delete_library(id).await?;
    Ok(Json(EmptyResponse {}))
}

/// `DELETE /api/v1/libraries/{id}/paths/{path_id}` — removes a single
/// `library_paths` row. Mirrors `subtitles::delete_subtitle`: no existence
/// check, delete-by-id (here scoped to `id` as well so a `path_id` from a
/// different library can't be targeted), always `200 EmptyResponse`.
pub async fn remove_library_path(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path((id, path_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<EmptyResponse>, ApiError> {
    state.storage.remove_library_path(id, path_id).await?;
    Ok(Json(EmptyResponse {}))
}

/// Runs the scan synchronously (walk -> probe -> auto-match) and returns
/// once it's finished, carrying the `scan_jobs.id` it produced. A future
/// iteration could kick this off via `tokio::spawn` and report progress
/// over `/api/v1/events` instead of blocking the request — the SSE
/// endpoint is wired up (see `routes::events`) but this handler doesn't
/// yet push into it.
pub async fn scan_library(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ScanTriggerResponse>, ApiError> {
    let providers = state.provider_state();
    let summary = media_scanner::scan_library(&state.storage, &providers.metadata_registry, id).await?;
    Ok(Json(ScanTriggerResponse {
        scan_job_id: summary.scan_job_id,
        items_found: summary.files_found,
        error: summary.error,
    }))
}
