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

use crate::game::GameFacts;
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

/// Applies the game-only facts a provider returned from
/// [`crate::provider::MetadataProvider::game_facts`] to `media_item_id`,
/// through the same `apply_provider_fields` path — and therefore the same
/// lock-skip and history-write rules — as every other field.
///
/// Split from [`apply_metadata_to_storage`] rather than folded into it
/// because the facts arrive from a separate call: a caller that only wants
/// the descriptive record should not be forced to spend a second request
/// per item on player counts it is not going to show. Applying nothing
/// (`facts.is_empty()`) is a no-op, not an empty write, so a source with no
/// player data cannot clear a value another source supplied.
pub async fn apply_game_facts_to_storage<S>(
    storage: &S,
    media_item_id: Uuid,
    source_key: &str,
    provider_match_id: Uuid,
    facts: &GameFacts,
) -> Result<()>
where
    S: MediaItemRepository + Sync,
{
    let fields = populated_game_fields(facts);
    if fields.is_empty() {
        return Ok(());
    }
    storage
        .apply_provider_fields(media_item_id, source_key, provider_match_id, fields)
        .await
}

/// The `(field_name, JSON value)` pairs a [`GameFacts`] contributes. Same
/// "omit rather than write empty" rule as [`populated_fields`], for the same
/// reason.
fn populated_game_fields(facts: &GameFacts) -> Vec<(String, serde_json::Value)> {
    let mut fields = Vec::new();
    if let Some(players) = facts.players {
        fields.push(("players".to_string(), json!(players)));
    }
    if !facts.game_modes.is_empty() {
        fields.push(("game_modes".to_string(), json!(facts.game_modes)));
    }
    fields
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
    if !metadata.ratings.is_empty() {
        // Stored whole rather than as one column per critic: which sources a
        // title has depends on the provider that matched it, and OMDb alone
        // can return Rotten Tomatoes, IMDb and Metacritic together.
        fields.push(("ratings".to_string(), json!(metadata.ratings)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_facts_contribute_only_what_the_source_actually_answered() {
        let fields = populated_game_fields(&GameFacts {
            players: Some(4),
            game_modes: vec!["Single player".to_string(), "Co-operative".to_string()],
        });
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0], ("players".to_string(), json!(4)));
        assert_eq!(
            fields[1],
            (
                "game_modes".to_string(),
                json!(["Single player", "Co-operative"])
            )
        );
    }

    #[test]
    fn empty_game_facts_write_no_fields_so_they_cannot_clear_an_existing_value() {
        assert!(populated_game_fields(&GameFacts::default()).is_empty());
        assert!(populated_game_fields(&GameFacts {
            players: None,
            game_modes: vec![],
        })
        .is_empty());
    }

    #[test]
    fn a_known_single_player_count_is_written_rather_than_omitted() {
        let fields = populated_game_fields(&GameFacts {
            players: Some(1),
            game_modes: vec![],
        });
        assert_eq!(fields, [("players".to_string(), json!(1))]);
    }
}
