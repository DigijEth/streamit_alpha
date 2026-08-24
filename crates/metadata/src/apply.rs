//! The generic "apply a `NormalizedMediaMetadata` to storage" function from
//! PHASE1_DESIGN.md's "Metadata plugin contract": "Applying a match to
//! storage is one generic function: walk the populated fields, upsert into
//! `metadata_field_values`, skip anything `locked = true`, write history.
//! No per-provider branches in that path."
//!
//! This function itself never branches on `metadata.source_key` — it only
//! reads whichever fields are populated and hands them to
//! [`storage::MediaItemRepository::apply_provider_fields`], which already
//! owns the lock-skip / history-write logic in one place. Locking to a
//! concrete provider shape here would be exactly the per-provider branch
//! the design doc rules out.

use serde_json::json;
use uuid::Uuid;

use api_types::ArtworkType;
use storage::{MediaItemRepository, Result};

use crate::types::NormalizedMediaMetadata;

/// Applies every populated field of `metadata` to `media_item_id`, sourced
/// from `provider_match_id`. Delegates entirely to
/// `MediaItemRepository::apply_provider_fields`, which is what actually
/// skips `locked = true` fields and writes `metadata_field_history`
/// (including `'rescan_skipped_locked'` entries) — this function's only job
/// is turning the normalized shape into the `(field_name, value)` list that
/// repository call expects.
pub async fn apply_metadata_to_storage<S>(
    storage: &S,
    media_item_id: Uuid,
    provider_match_id: Uuid,
    metadata: &NormalizedMediaMetadata,
) -> Result<()>
where
    S: MediaItemRepository + Sync,
{
    let fields = populated_fields(metadata);
    storage
        .apply_provider_fields(media_item_id, &metadata.source_key, provider_match_id, fields)
        .await
}

/// Walks `metadata`'s populated fields into the `(field_name, JSON value)`
/// pairs `apply_provider_fields` writes one `metadata_field_values` row
/// per. Fields left empty by the provider (e.g. no genres returned) are
/// simply omitted rather than written as null/empty, so they don't
/// overwrite a value another provider or a manual edit already supplied.
fn populated_fields(metadata: &NormalizedMediaMetadata) -> Vec<(String, serde_json::Value)> {
    let mut fields = Vec::new();

    fields.push(("title".to_string(), json!(metadata.title)));

    if let Some(overview) = &metadata.overview {
        fields.push(("overview".to_string(), json!(overview)));
    }
    if let Some(year) = metadata.year {
        fields.push(("year".to_string(), json!(year)));
    }
    if let Some(runtime_minutes) = metadata.runtime_minutes {
        fields.push(("runtime_minutes".to_string(), json!(runtime_minutes)));
    }
    if !metadata.genres.is_empty() {
        fields.push(("genres".to_string(), json!(metadata.genres)));
    }

    let cast: Vec<_> = metadata.cast().collect();
    if !cast.is_empty() {
        fields.push(("cast".to_string(), json!(cast)));
    }
    let crew: Vec<_> = metadata.crew().collect();
    if !crew.is_empty() {
        fields.push(("crew".to_string(), json!(crew)));
    }

    if !metadata.external_ids.is_empty() {
        fields.push(("external_ids".to_string(), json!(metadata.external_ids)));
    }

    if let Some(poster) = metadata.artwork_of(ArtworkType::Poster).next() {
        fields.push(("primary_poster_path".to_string(), json!(poster.url)));
    }
    if let Some(backdrop) = metadata.artwork_of(ArtworkType::Backdrop).next() {
        fields.push(("primary_backdrop_path".to_string(), json!(backdrop.url)));
    }

    fields
}
