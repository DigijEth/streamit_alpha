//! Request/response shapes implied by the HTTP API surface that aren't a
//! 1:1 mirror of a single table (the correction workflow endpoints, mostly).

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::enums::{MediaItemType, StereoFormat};
use crate::metadata::ProviderMatch;

/// `POST /items/{id}/matches/search` — manual provider search (ephemeral;
/// results get persisted as a `user`-created `provider_matches` row before
/// following the same select flow).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualMatchSearchRequest {
    pub source_key: String,
    pub query: String,
    pub year: Option<i32>,
    pub item_type: MediaItemType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualMatchSearchResponse {
    pub candidates: Vec<ProviderMatch>,
}

/// `POST /items/{id}/matches/{matchId}/select` — re-applies that candidate's
/// fields, respecting existing per-field locks. No body needed; the path
/// carries both ids.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SelectMatchRequest {}

/// `PATCH /items/{id}/fields/{field}` — direct field edit. Locks by default
/// unless `lock` is explicitly set to `false`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchFieldRequest {
    pub value: JsonValue,
    #[serde(default = "default_true")]
    pub lock: bool,
}

fn default_true() -> bool {
    true
}

/// `PATCH /items/{id}/files/{fileId}/stereo-format` — direct correction of a
/// `media_files` row's auto-detected stereo format. Unlike
/// `PatchFieldRequest`, there's no `lock` flag: `media_files` technical
/// columns (codec, resolution, ...) have no per-field lock today, so this is
/// a plain overwrite that a later rescan's auto-detection can still replace
/// — same precedent as every other technical column on `media_files`.
/// `stereo_format: None` clears it back to "not 3D".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchStereoFormatRequest {
    pub stereo_format: Option<StereoFormat>,
}

/// `/items/{id}/lock` and `/items/{id}/unlock` — item-level convenience
/// lock. No body; the path + verb carry the intent.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LockItemRequest {}

/// Generic ack/empty response for endpoints that don't return a resource
/// (e.g. `DELETE /me/watch-state/{itemId}`, `DELETE /linked-accounts/{service}`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmptyResponse {}

/// A single row in the computed review-queue view
/// (`GET /review-queue`, `WHERE match_status IN ('unmatched','needs_review')`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewQueueEntry {
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub item_type: MediaItemType,
    pub title: String,
    pub year: Option<i32>,
    pub match_status: crate::enums::MatchStatus,
    pub top_candidate_confidence: Option<f64>,
}

/// Generic problem-details style error body for the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub message: String,
}
