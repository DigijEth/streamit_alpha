//! `/api/v1/review-queue` — computed view of unmatched/needs_review items
//! (`PHASE1_DESIGN.md` decision #3: not a persisted queue table).

use axum::extract::State;
use axum::Json;

use api_types::ReviewQueueEntry;
use media_scanner::mapping::str_to_item_type;
use storage::MetadataCandidateRepository;

use plugin_api::AppState;

use crate::auth::AuthUser;
use crate::convert::str_to_match_status;
use crate::error::ApiError;

pub async fn list_review_queue(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ReviewQueueEntry>>, ApiError> {
    let items = state.storage.list_needing_review().await?;
    let entries = items
        .into_iter()
        .map(|item| ReviewQueueEntry {
            media_item_id: item.id,
            library_id: item.library_id,
            item_type: str_to_item_type(&item.item_type).unwrap_or(api_types::MediaItemType::Movie),
            title: item.title,
            year: item.year,
            match_status: str_to_match_status(&item.match_status),
            top_candidate_confidence: item.match_confidence,
        })
        .collect();
    Ok(Json(entries))
}
