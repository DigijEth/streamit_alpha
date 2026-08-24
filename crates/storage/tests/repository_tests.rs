//! Unit tests for `crates/storage`'s repository trait implementations,
//! run against a real (temp-file) SQLite database via
//! `StreamitStorage::migrate`. Each test gets its own throwaway DB file
//! (same pattern `crates/integration-tests` uses for its SQLite run) so
//! tests can run in parallel without clobbering each other.
//!
//! Covers the invariants called out in `docs/PHASE1_DESIGN.md`'s "Data
//! model" and "Correction workflow" sections:
//!   - create a library/media_item, read it back
//!   - `metadata_field_values` upsert respects `locked = true` (a locked
//!     field is skipped, with a `'rescan_skipped_locked'` history row)
//!   - `metadata_field_history` gets a row on every field write (created /
//!     updated / manual_override / rescan_skipped_locked)
//!   - `watch_state` upsert semantics: `completed_count` increments only on
//!     a fresh->completed transition, `status` transitions as documented
//!   - only one `provider_matches.is_selected = true` row per item at a
//!     time (enforced by `MetadataCandidateRepository::set_primary_match`
//!     at the repository layer, not by a DB constraint — there is no
//!     `uq_provider_matches_selected`-style index in the migration DDL)

use serde_json::json;
use storage::{
    LibraryRepository, MediaItemRepository, MediaItemSeed, MetadataCandidateRepository,
    MetadataSourceRepository, SettingsRepository, StreamitStorage, UserRepository,
    WatchStateRepository,
};
use uuid::Uuid;

/// Connects to a brand-new temp-file SQLite database and runs migrations
/// (which also seeds the `"user"` / `"filename_parser"` internal
/// `metadata_sources` rows — see `StreamitStorage::migrate`'s doc comment).
/// Returns the storage handle plus the `TempDir` guard, which must be kept
/// alive for the duration of the test (dropping it deletes the DB file).
async fn setup() -> (StreamitStorage, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("create temp dir");
    let db_path = dir.path().join("storage-test.db");
    // Forward slashes regardless of host OS separator: this is parsed as a
    // URL by sqlx/sea-orm, not a native filesystem path (mirrors
    // integration-tests's `spawn_app`).
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let storage = StreamitStorage::connect(&database_url)
        .await
        .expect("connect to sqlite temp db");
    storage.migrate().await.expect("run migrations");
    (storage, dir)
}

/// Seeds one library plus one unmatched movie item via `upsert_from_scan`,
/// exactly like the scanner's "found a file" step (correction workflow
/// step 1).
async fn seed_movie(storage: &StreamitStorage, title: &str) -> (Uuid, Uuid) {
    let library = storage
        .create_library("Movies", "movie", &[])
        .await
        .expect("create library");

    let item = storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: title.to_string(),
                year: Some(1999),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie item");

    (library.id, item.id)
}

// ---------------------------------------------------------------------
// Library / media_item create + read-back
// ---------------------------------------------------------------------

#[tokio::test]
async fn create_library_and_media_item_roundtrip() {
    let (storage, _dir) = setup().await;

    let library = storage
        .create_library("Movies", "movie", &["/media/movies".to_string()])
        .await
        .expect("create library");
    assert_eq!(library.name, "Movies");
    assert_eq!(library.item_type, "movie");

    let fetched_library = storage
        .get_library(library.id)
        .await
        .expect("get_library")
        .expect("library exists");
    assert_eq!(fetched_library.id, library.id);
    assert_eq!(fetched_library.name, "Movies");

    let paths = storage
        .list_library_paths(library.id)
        .await
        .expect("list_library_paths");
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].path, "/media/movies");

    let item = storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "The Matrix".to_string(),
                year: Some(1999),
                overview: Some("A hacker discovers reality is a simulation.".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("upsert_from_scan");
    assert_eq!(item.title, "The Matrix");
    assert_eq!(item.match_status, "unmatched", "scanner seed starts unmatched");
    assert!(!item.locked);

    let fetched_item = storage
        .get_item(item.id)
        .await
        .expect("get_item")
        .expect("item exists");
    assert_eq!(fetched_item.id, item.id);
    assert_eq!(fetched_item.title, "The Matrix");
    assert_eq!(fetched_item.year, Some(1999));
    assert_eq!(fetched_item.library_id, library.id);

    let items = storage
        .list_items_by_library(library.id)
        .await
        .expect("list_items_by_library");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, item.id);

    // `upsert_from_scan` called again with the same (library, type, parent,
    // title) must return the existing row, not create a duplicate.
    let again = storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "The Matrix".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("re-upsert_from_scan");
    assert_eq!(again.id, item.id, "upsert_from_scan must be idempotent per (library, type, parent, title)");
    let items_after = storage
        .list_items_by_library(library.id)
        .await
        .expect("list_items_by_library after re-upsert");
    assert_eq!(items_after.len(), 1, "re-scanning the same item must not duplicate it");
}

/// `m20250104_000001_libraries_allow_game` widened `libraries.item_type`'s
/// CHECK constraint from `('movie','show')` to include `'game'` — a ROMs
/// library is creatable/configurable with paths like any other, even though
/// nothing scans it yet (ROM scanning is a future emulation-focused phase).
/// Also exercises that the SQLite table-rebuild the migration does for that
/// backend didn't break anything for pre-existing library rows/paths.
#[tokio::test]
async fn create_game_library_is_allowed_by_the_widened_check_constraint() {
    let (storage, _dir) = setup().await;

    let library = storage
        .create_library("Retro Games", "game", &["/media/roms".to_string()])
        .await
        .expect("create_library should accept 'game' after the CHECK-constraint migration");
    assert_eq!(library.name, "Retro Games");
    assert_eq!(library.item_type, "game");

    let fetched = storage
        .get_library(library.id)
        .await
        .expect("get_library")
        .expect("library exists");
    assert_eq!(fetched.item_type, "game");

    let paths = storage
        .list_library_paths(library.id)
        .await
        .expect("list_library_paths");
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].path, "/media/roms");
}

#[tokio::test]
async fn remove_library_path_deletes_only_the_targeted_row() {
    let (storage, _dir) = setup().await;

    let library = storage
        .create_library("Movies", "movie", &["/media/movies".to_string()])
        .await
        .expect("create library");
    let extra_path = storage
        .add_library_path(library.id, "/media/movies-2")
        .await
        .expect("add_library_path");

    let other_library = storage
        .create_library("TV", "show", &["/media/tv".to_string()])
        .await
        .expect("create other library");
    let other_path = storage
        .list_library_paths(other_library.id)
        .await
        .expect("list_library_paths (other)")
        .remove(0);

    let paths_before = storage
        .list_library_paths(library.id)
        .await
        .expect("list_library_paths before remove");
    assert_eq!(paths_before.len(), 2);

    // A path id that belongs to a *different* library must not be
    // removable through this library's id.
    storage
        .remove_library_path(library.id, other_path.id)
        .await
        .expect("remove_library_path (mismatched library) is a no-op, not an error");
    let paths_unaffected = storage
        .list_library_paths(library.id)
        .await
        .expect("list_library_paths after mismatched remove");
    assert_eq!(paths_unaffected.len(), 2, "path scoped to a different library must survive");
    let other_paths_unaffected = storage
        .list_library_paths(other_library.id)
        .await
        .expect("list_library_paths (other) after mismatched remove");
    assert_eq!(other_paths_unaffected.len(), 1, "other library's own path must survive too");

    storage
        .remove_library_path(library.id, extra_path.id)
        .await
        .expect("remove_library_path");

    let paths_after = storage
        .list_library_paths(library.id)
        .await
        .expect("list_library_paths after remove");
    assert_eq!(paths_after.len(), 1);
    assert_eq!(paths_after[0].path, "/media/movies");
}

// ---------------------------------------------------------------------
// metadata_field_values: locked fields are skipped on the next upsert
// ---------------------------------------------------------------------

#[tokio::test]
async fn locked_field_is_skipped_on_second_provider_upsert() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_id) = seed_movie(&storage, "The Matrix").await;

    storage
        .ensure_metadata_source("tmdb", "TMDB")
        .await
        .expect("seed tmdb metadata_sources row");

    let candidate = storage
        .add_candidate(
            item_id,
            "tmdb",
            "external-1",
            "movie",
            0.95,
            json!({}),
            json!({}),
        )
        .await
        .expect("add_candidate");

    // First provider apply: field doesn't exist yet, gets created unlocked.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("overview".to_string(), json!("Original provider overview."))],
        )
        .await
        .expect("apply_provider_fields (first)");

    let overview = storage
        .get_field_value(item_id, "overview")
        .await
        .expect("get_field_value")
        .expect("overview field exists");
    assert_eq!(overview.value, json!("Original provider overview."));
    assert!(!overview.locked);
    assert_eq!(overview.origin, "provider");

    // User manually edits + locks the field (locks by default per
    // PHASE1_DESIGN.md decision #6 — `apply_field_override`'s `lock` param
    // here is passed explicitly `true` to make the test's intent obvious).
    // `updated_by` is a real FK into `users`, so a real row must exist first.
    let user = storage
        .create_user("editor", Some("hash"), false)
        .await
        .expect("create user");
    storage
        .apply_field_override(
            item_id,
            "overview",
            json!("Manually corrected overview."),
            true,
            Some(user.id),
        )
        .await
        .expect("apply_field_override");

    let locked_overview = storage
        .get_field_value(item_id, "overview")
        .await
        .expect("get_field_value")
        .expect("overview field exists");
    assert!(locked_overview.locked);
    assert_eq!(locked_overview.value, json!("Manually corrected overview."));
    assert_eq!(locked_overview.origin, "manual");

    // A second provider apply (simulating a rescan) must skip the now-locked
    // field entirely: value/origin/source_key are untouched.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("overview".to_string(), json!("A rescan's new overview — must not apply."))],
        )
        .await
        .expect("apply_provider_fields (second, should skip locked field)");

    let still_locked = storage
        .get_field_value(item_id, "overview")
        .await
        .expect("get_field_value")
        .expect("overview field exists");
    assert_eq!(
        still_locked.value,
        json!("Manually corrected overview."),
        "locked field must survive a second provider upsert"
    );
    assert!(still_locked.locked);
    assert_eq!(still_locked.origin, "manual", "origin must not flip back to 'provider'");

    // An *unlocked* field, by contrast, legitimately updates on rescan.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("runtime_minutes".to_string(), json!(120))],
        )
        .await
        .expect("apply_provider_fields runtime_minutes (first)");
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("runtime_minutes".to_string(), json!(136))],
        )
        .await
        .expect("apply_provider_fields runtime_minutes (second, unlocked, should apply)");
    let runtime = storage
        .get_field_value(item_id, "runtime_minutes")
        .await
        .expect("get_field_value")
        .expect("runtime_minutes field exists");
    assert_eq!(runtime.value, json!(136), "unlocked field must update on rescan");
    assert!(!runtime.locked);
}

// ---------------------------------------------------------------------
// metadata_field_history: a row on every field change
// ---------------------------------------------------------------------

#[tokio::test]
async fn field_history_row_written_on_every_change_kind() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_id) = seed_movie(&storage, "The Matrix").await;

    storage
        .ensure_metadata_source("tmdb", "TMDB")
        .await
        .expect("seed tmdb metadata_sources row");
    let candidate = storage
        .add_candidate(item_id, "tmdb", "external-1", "movie", 0.95, json!({}), json!({}))
        .await
        .expect("add_candidate");

    assert!(
        storage.list_field_history(item_id).await.expect("list_field_history").is_empty(),
        "no history before any field write"
    );

    // 1. created — first provider write for a field with no existing row.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("overview".to_string(), json!("First overview."))],
        )
        .await
        .expect("apply_provider_fields (created)");
    let history_1 = storage.list_field_history(item_id).await.expect("list_field_history");
    assert_eq!(history_1.len(), 1);
    assert_eq!(history_1[0].field_name, "overview");
    assert_eq!(history_1[0].change_kind, "created");
    assert_eq!(history_1[0].old_value, None);
    assert_eq!(history_1[0].new_value, Some(json!("First overview.")));

    // 2. updated — second provider write, field exists and is unlocked.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("overview".to_string(), json!("Second overview."))],
        )
        .await
        .expect("apply_provider_fields (updated)");
    let history_2 = storage.list_field_history(item_id).await.expect("list_field_history");
    assert_eq!(history_2.len(), 2);
    let updated_entry = history_2
        .iter()
        .find(|h| h.change_kind == "updated")
        .expect("expected an 'updated' history entry");
    assert_eq!(updated_entry.old_value, Some(json!("First overview.")));
    assert_eq!(updated_entry.new_value, Some(json!("Second overview.")));

    // 3. manual_override — direct field edit, also locks the field.
    // `updated_by`/`changed_by` are real FKs into `users`, so a real row
    // must exist first.
    let user = storage
        .create_user("editor", Some("hash"), false)
        .await
        .expect("create user");
    storage
        .apply_field_override(item_id, "overview", json!("Manual overview."), true, Some(user.id))
        .await
        .expect("apply_field_override (manual_override)");
    let history_3 = storage.list_field_history(item_id).await.expect("list_field_history");
    assert_eq!(history_3.len(), 3);
    let manual_entry = history_3
        .iter()
        .find(|h| h.change_kind == "manual_override")
        .expect("expected a 'manual_override' history entry");
    assert_eq!(manual_entry.old_value, Some(json!("Second overview.")));
    assert_eq!(manual_entry.new_value, Some(json!("Manual overview.")));
    assert_eq!(manual_entry.changed_by, Some(user.id));
    assert_eq!(manual_entry.source_key.as_deref(), Some("user"));

    // 4. rescan_skipped_locked — a further provider write against the now
    //    locked field must be logged, not silently dropped.
    storage
        .apply_provider_fields(
            item_id,
            "tmdb",
            candidate.id,
            vec![("overview".to_string(), json!("Rescan overview — should be skipped."))],
        )
        .await
        .expect("apply_provider_fields (rescan_skipped_locked)");
    let history_4 = storage.list_field_history(item_id).await.expect("list_field_history");
    assert_eq!(history_4.len(), 4, "every field write must append exactly one history row");
    let skipped_entry = history_4
        .iter()
        .find(|h| h.change_kind == "rescan_skipped_locked")
        .expect("expected a 'rescan_skipped_locked' history entry");
    assert_eq!(skipped_entry.old_value, Some(json!("Manual overview.")));
    assert_eq!(
        skipped_entry.new_value,
        Some(json!("Rescan overview — should be skipped."))
    );
    assert_eq!(skipped_entry.source_key.as_deref(), Some("tmdb"));

    // list_field_history returns newest-first.
    assert_eq!(history_4[0].change_kind, "rescan_skipped_locked");
}

// ---------------------------------------------------------------------
// watch_state upsert semantics
// ---------------------------------------------------------------------

#[tokio::test]
async fn watch_state_heartbeat_completion_and_status_transitions() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_id) = seed_movie(&storage, "The Matrix").await;
    let user = storage
        .create_user("alice", Some("hash"), false)
        .await
        .expect("create user");

    assert!(
        storage
            .get_watch_state(user.id, item_id)
            .await
            .expect("get_watch_state")
            .is_none(),
        "no watch_state row before the first heartbeat"
    );

    // Heartbeat well below the completion threshold: creates a row,
    // not yet watched, completed_count stays 0.
    let hb1 = storage
        .record_heartbeat(user.id, item_id, 10_000, Some(120_000))
        .await
        .expect("record_heartbeat (below threshold)");
    assert_eq!(hb1.playback_position_ms, 10_000);
    assert!(!hb1.watched);
    assert_eq!(hb1.completed_count, 0);
    assert_eq!(hb1.status, "in_progress");
    assert!(hb1.watched_at.is_none());

    // A second heartbeat, still below threshold: updates position, no
    // completion side effects.
    let hb2 = storage
        .record_heartbeat(user.id, item_id, 60_000, Some(120_000))
        .await
        .expect("record_heartbeat (still below threshold)");
    assert_eq!(hb2.playback_position_ms, 60_000);
    assert!(!hb2.watched);
    assert_eq!(hb2.completed_count, 0);

    // Heartbeat crossing the 0.9 completion threshold (108_000 / 120_000 =
    // 0.9): flips watched, stamps watched_at, increments completed_count.
    let hb3 = storage
        .record_heartbeat(user.id, item_id, 115_000, Some(120_000))
        .await
        .expect("record_heartbeat (crosses threshold)");
    assert!(hb3.watched, "position/duration >= 0.9 must mark watched");
    assert_eq!(hb3.completed_count, 1);
    assert!(hb3.watched_at.is_some());
    assert_eq!(
        hb3.status, "in_progress",
        "record_heartbeat leaves status as in_progress even once watched flips \
         (only set_watched/set_status change 'status' to 'completed')"
    );

    // A further heartbeat that's already past threshold, while already
    // watched, must NOT increment completed_count again (only a fresh ->
    // completed transition counts as a "rewatch").
    let hb4 = storage
        .record_heartbeat(user.id, item_id, 118_000, Some(120_000))
        .await
        .expect("record_heartbeat (already watched, still past threshold)");
    assert_eq!(
        hb4.completed_count, 1,
        "completed_count must not increment again while still watched"
    );

    // Explicit set_watched(false) resets to a "fresh" state (simulating the
    // user marking it unwatched to rewatch) without touching completed_count
    // itself.
    let unwatched = storage
        .set_watched(user.id, item_id, false)
        .await
        .expect("set_watched(false)");
    assert!(!unwatched.watched);
    assert_eq!(unwatched.completed_count, 1, "unmarking watched must not change the rewatch counter");
    assert_eq!(unwatched.status, "in_progress");

    // Crossing the threshold again from this fresh state increments the
    // rewatch counter a second time.
    let hb5 = storage
        .record_heartbeat(user.id, item_id, 115_000, Some(120_000))
        .await
        .expect("record_heartbeat (rewatch crossing threshold)");
    assert!(hb5.watched);
    assert_eq!(hb5.completed_count, 2, "completed_count must increment again on a fresh->completed transition");

    // set_watched(true) on a fresh row (different item) exercises the
    // insert branch and its own status semantics independent of heartbeats.
    let (_lib2, item2) = seed_movie(&storage, "Inception").await;
    let direct_watched = storage
        .set_watched(user.id, item2, true)
        .await
        .expect("set_watched(true) on fresh row");
    assert!(direct_watched.watched);
    assert_eq!(direct_watched.completed_count, 1);
    assert_eq!(direct_watched.status, "completed", "set_watched(true) sets status = 'completed'");

    // delete_watch_state clears the row entirely (distinct from marking
    // unwatched) per PHASE1_DESIGN.md's "one-tap remove from Continue
    // Watching".
    storage
        .delete_watch_state(user.id, item2)
        .await
        .expect("delete_watch_state");
    assert!(
        storage
            .get_watch_state(user.id, item2)
            .await
            .expect("get_watch_state after delete")
            .is_none(),
        "delete_watch_state must remove the row, not just hide it"
    );
}

#[tokio::test]
async fn watch_state_set_status_transitions() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_id) = seed_movie(&storage, "The Matrix").await;
    let user = storage
        .create_user("bob", Some("hash"), false)
        .await
        .expect("create user");

    // set_status on a nonexistent row creates one directly in that status.
    let abandoned = storage
        .set_status(user.id, item_id, "abandoned")
        .await
        .expect("set_status (create)");
    assert_eq!(abandoned.status, "abandoned");
    assert!(!abandoned.watched);
    assert_eq!(abandoned.completed_count, 0);

    // set_status on an existing row updates it in place without touching
    // watched/completed_count.
    let resumed = storage
        .set_status(user.id, item_id, "in_progress")
        .await
        .expect("set_status (update)");
    assert_eq!(resumed.status, "in_progress");
    assert_eq!(resumed.completed_count, 0);
}

// ---------------------------------------------------------------------
// provider_matches: only one is_selected = true row per item at a time
// ---------------------------------------------------------------------

#[tokio::test]
async fn only_one_provider_match_selected_per_item() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_id) = seed_movie(&storage, "The Matrix").await;

    storage.ensure_metadata_source("tmdb", "TMDB").await.expect("seed tmdb");
    storage.ensure_metadata_source("tvdb", "TVDB").await.expect("seed tvdb");

    let candidate_a = storage
        .add_candidate(item_id, "tmdb", "ext-a", "movie", 0.9, json!({}), json!({}))
        .await
        .expect("add_candidate a");
    let candidate_b = storage
        .add_candidate(item_id, "tmdb", "ext-b", "movie", 0.95, json!({}), json!({}))
        .await
        .expect("add_candidate b");
    // A candidate from a *different* provider — the invariant holds across
    // providers too, not just within one: the repository layer unselects
    // every other candidate on the item regardless of source_key.
    let candidate_c = storage
        .add_candidate(item_id, "tvdb", "ext-c", "movie", 0.8, json!({}), json!({}))
        .await
        .expect("add_candidate c");

    // Select A.
    storage.set_primary_match(item_id, candidate_a.id).await.expect("select a");
    let after_a = storage.list_candidates(item_id).await.expect("list_candidates");
    let selected_after_a: Vec<_> = after_a.iter().filter(|c| c.is_selected).collect();
    assert_eq!(selected_after_a.len(), 1);
    assert_eq!(selected_after_a[0].id, candidate_a.id);
    let item_after_a = storage.get_item(item_id).await.expect("get_item").expect("item exists");
    assert_eq!(item_after_a.match_status, "matched");
    assert_eq!(item_after_a.match_confidence, Some(0.9));

    // Select B: A must be unselected, only B remains selected.
    storage.set_primary_match(item_id, candidate_b.id).await.expect("select b");
    let after_b = storage.list_candidates(item_id).await.expect("list_candidates");
    let selected_after_b: Vec<_> = after_b.iter().filter(|c| c.is_selected).collect();
    assert_eq!(selected_after_b.len(), 1, "selecting a new candidate must unselect the previous one");
    assert_eq!(selected_after_b[0].id, candidate_b.id);
    let a_after_b = after_b.iter().find(|c| c.id == candidate_a.id).unwrap();
    assert!(!a_after_b.is_selected, "previously selected candidate A must now be unselected");

    // Select C, from a different provider entirely: same invariant holds.
    storage.set_primary_match(item_id, candidate_c.id).await.expect("select c");
    let after_c = storage.list_candidates(item_id).await.expect("list_candidates");
    let selected_after_c: Vec<_> = after_c.iter().filter(|c| c.is_selected).collect();
    assert_eq!(selected_after_c.len(), 1, "at most one selected candidate per item, even across providers");
    assert_eq!(selected_after_c[0].id, candidate_c.id);
    assert_eq!(after_c.len(), 3, "all three candidates remain stored, only selection moves");
}

// ---------------------------------------------------------------------
// app_settings: generic key/value store (SettingsRepository)
// ---------------------------------------------------------------------

#[tokio::test]
async fn settings_set_get_roundtrip() {
    let (storage, _dir) = setup().await;

    assert!(
        storage.get("provider.tmdb.api_key").await.expect("get").is_none(),
        "unset key must read back as None"
    );

    let set = storage
        .set("provider.tmdb.api_key", "\"abc123\"")
        .await
        .expect("set");
    assert_eq!(set.key, "provider.tmdb.api_key");
    assert_eq!(set.value, "\"abc123\"");

    let fetched = storage
        .get("provider.tmdb.api_key")
        .await
        .expect("get")
        .expect("key exists after set");
    assert_eq!(fetched.key, set.key);
    assert_eq!(fetched.value, "\"abc123\"");
    assert_eq!(fetched.updated_at, set.updated_at);

    // Setting an existing key again updates the value in place rather than
    // creating a second row, and stamps a new `updated_at`.
    let updated = storage
        .set("provider.tmdb.api_key", "\"def456\"")
        .await
        .expect("set (update)");
    assert_eq!(updated.value, "\"def456\"");

    let refetched = storage
        .get("provider.tmdb.api_key")
        .await
        .expect("get")
        .expect("key still exists");
    assert_eq!(refetched.value, "\"def456\"", "second set must overwrite, not duplicate");

    let all = storage
        .get_all_with_prefix("provider.tmdb.")
        .await
        .expect("get_all_with_prefix");
    assert_eq!(all.len(), 1, "overwriting an existing key must not create a duplicate row");
}

#[tokio::test]
async fn settings_get_all_with_prefix_scopes_by_prefix() {
    let (storage, _dir) = setup().await;

    storage.set("provider.tmdb.api_key", "\"tmdb-key\"").await.expect("set tmdb key");
    storage
        .set("provider.omdb.api_key", "\"omdb-key\"")
        .await
        .expect("set omdb key");
    storage
        .set("provider.youtube.client_id", "\"yt-client\"")
        .await
        .expect("set youtube client id");
    storage.set("ui.theme", "\"dark\"").await.expect("set unrelated key");

    let provider_settings = storage
        .get_all_with_prefix("provider.")
        .await
        .expect("get_all_with_prefix(\"provider.\")");
    assert_eq!(provider_settings.len(), 3, "must match every provider.* key, and nothing else");
    let keys: Vec<&str> = provider_settings.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(
        keys,
        vec!["provider.omdb.api_key", "provider.tmdb.api_key", "provider.youtube.client_id"],
        "results must be ordered by key"
    );
    assert!(!keys.contains(&"ui.theme"), "prefix scan must not leak unrelated keys");

    let tmdb_only = storage
        .get_all_with_prefix("provider.tmdb.")
        .await
        .expect("get_all_with_prefix(\"provider.tmdb.\")");
    assert_eq!(tmdb_only.len(), 1);
    assert_eq!(tmdb_only[0].key, "provider.tmdb.api_key");
    assert_eq!(tmdb_only[0].value, "\"tmdb-key\"");

    let none = storage
        .get_all_with_prefix("provider.nonexistent.")
        .await
        .expect("get_all_with_prefix (no matches)");
    assert!(none.is_empty());
}

#[tokio::test]
async fn set_primary_match_rejects_mismatched_item() {
    let (storage, _dir) = setup().await;
    let (_library_id, item_a) = seed_movie(&storage, "The Matrix").await;
    let (_library_id_b, item_b) = seed_movie(&storage, "Inception").await;

    storage.ensure_metadata_source("tmdb", "TMDB").await.expect("seed tmdb");
    let candidate = storage
        .add_candidate(item_a, "tmdb", "ext-a", "movie", 0.9, json!({}), json!({}))
        .await
        .expect("add_candidate");

    let result = storage.set_primary_match(item_b, candidate.id).await;
    assert!(
        result.is_err(),
        "a candidate belonging to a different item must be rejected"
    );
}

// --- UserRepository: optional passwords ---------------------------------

/// `create_user(..., None, ...)` must persist a genuinely passwordless
/// account — the whole basis of the "select-profile with no password"
/// flow.
#[tokio::test]
async fn create_user_with_no_password_persists_null_password_hash() {
    let (storage, _dir) = setup().await;

    let user = storage
        .create_user("dad", None, false)
        .await
        .expect("create_user with no password should succeed");

    assert_eq!(user.password_hash, None);

    let fetched = storage
        .get_user(user.id)
        .await
        .expect("get_user")
        .expect("user should exist");
    assert_eq!(fetched.password_hash, None, "password_hash must round-trip as None");
}

/// `set_password_hash` must be able to both set a password on a previously
/// passwordless account and clear it back to `None` again — the self-service
/// "turn a password on/off" flow.
#[tokio::test]
async fn set_password_hash_can_set_then_clear() {
    let (storage, _dir) = setup().await;
    let user = storage
        .create_user("mom", None, false)
        .await
        .expect("create_user");
    assert_eq!(user.password_hash, None);

    storage
        .set_password_hash(user.id, Some("a-real-argon2-hash"))
        .await
        .expect("set_password_hash(Some(..)) should succeed");
    let with_password = storage
        .get_user(user.id)
        .await
        .expect("get_user")
        .expect("user should exist");
    assert_eq!(
        with_password.password_hash.as_deref(),
        Some("a-real-argon2-hash")
    );

    storage
        .set_password_hash(user.id, None)
        .await
        .expect("set_password_hash(None) should succeed");
    let cleared = storage
        .get_user(user.id)
        .await
        .expect("get_user")
        .expect("user should exist");
    assert_eq!(cleared.password_hash, None, "clearing the password must set it back to None");
}

/// `any_admin_with_password_exists` — the External-mode startup safeguard's
/// data source — must distinguish "an admin exists" from "an admin exists
/// *with a password*": a passwordless admin must not count.
#[tokio::test]
async fn any_admin_with_password_exists_ignores_passwordless_admins() {
    let (storage, _dir) = setup().await;

    storage
        .create_user("admin-no-password", None, true)
        .await
        .expect("create passwordless admin");
    assert!(
        !storage
            .any_admin_with_password_exists()
            .await
            .expect("any_admin_with_password_exists"),
        "a passwordless admin must not satisfy the external-mode safeguard"
    );
    assert!(
        storage.any_admin_exists().await.expect("any_admin_exists"),
        "any_admin_exists should still be true (it doesn't care about passwords)"
    );

    let admin_with_password = storage
        .create_user("admin-with-password", Some("hash"), true)
        .await
        .expect("create admin with password");
    assert!(
        storage
            .any_admin_with_password_exists()
            .await
            .expect("any_admin_with_password_exists"),
        "an admin with a password must satisfy the safeguard"
    );

    // And a non-admin with a password must never count either.
    storage
        .create_user("viewer-with-password", Some("hash"), false)
        .await
        .expect("create non-admin with password");
    let _ = admin_with_password; // keep the id alive/used for clarity above
}

/// `get_bootstrap_admin` resolves the longest-standing admin (lowest
/// `created_at`), not an arbitrary one, so the implicit-auth extractors
/// (`AuthUser`/`AdminUser` when `auth.multi_user_enabled` is off) always
/// resolve to the same identity even after later admins are added.
#[tokio::test]
async fn get_bootstrap_admin_returns_the_earliest_created_admin() {
    let (storage, _dir) = setup().await;

    let first_admin = storage
        .create_user("first-admin", Some("hash"), true)
        .await
        .expect("create first admin");
    // A non-admin created in between must never be picked.
    storage
        .create_user("just-a-viewer", None, false)
        .await
        .expect("create viewer");
    storage
        .create_user("second-admin", Some("hash"), true)
        .await
        .expect("create second admin");

    let bootstrap = storage
        .get_bootstrap_admin()
        .await
        .expect("get_bootstrap_admin")
        .expect("an admin exists");
    assert_eq!(bootstrap.id, first_admin.id, "must resolve the earliest-created admin");
}

/// A fresh database with no admin at all must resolve to `None`, not panic
/// or error — this is the "setup hasn't run yet" case the implicit-auth
/// extractors must reject cleanly.
#[tokio::test]
async fn get_bootstrap_admin_is_none_when_no_admin_exists() {
    let (storage, _dir) = setup().await;
    assert_eq!(storage.get_bootstrap_admin().await.expect("get_bootstrap_admin"), None);
}
