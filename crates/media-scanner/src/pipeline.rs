//! The scan pipeline: walks a library's configured paths, parses each
//! discovered file's name per PHASE1_DESIGN.md decision #9, creates/updates
//! `media_items` + `media_files` via `storage` (probing technical fields
//! through `transcode::probe()`), then runs steps 1-2 of the "Correction
//! workflow (end to end)" section: auto-match against every enabled
//! provider in the given [`ProviderRegistry`], applying/queuing per the
//! centralized confidence thresholds, and logs every outcome to
//! `scan_jobs`/`scan_job_items`.

use std::path::Path;
use std::sync::Arc;

use api_types::MediaItemType;
use time::OffsetDateTime;
use uuid::Uuid;

use metadata::{
    apply_metadata_to_storage, classify_confidence, score_candidate, MatchDecision,
    MetadataProvider, NormalizedMediaMetadata, ProviderRegistry, SearchQuery,
};
use storage::entities::{library_paths, library_provider_config, media_items};
use storage::{
    LibraryRepository, MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed,
    MetadataCandidateRepository, ScanJobRepository,
};

use crate::error::{Result, ScannerError};
use crate::filename::{detect_stereo_format, parse_filename, ParsedFilename};
use crate::mapping::{item_type_to_str, stereo_format_to_str};
use crate::walker::{check_path_accessible, discover_video_files, PathAccessError};

/// Everything the scan pipeline needs from storage, bundled as one trait so
/// call sites take a single generic bound instead of five. Blanket-
/// implemented for anything implementing all five narrow repository
/// traits — in practice, `storage::StreamitStorage`.
pub trait ScannerStorage:
    LibraryRepository
    + MediaItemRepository
    + MediaFileRepository
    + MetadataCandidateRepository
    + ScanJobRepository
    + Sync
{
}

impl<T> ScannerStorage for T where
    T: LibraryRepository
        + MediaItemRepository
        + MediaFileRepository
        + MetadataCandidateRepository
        + ScanJobRepository
        + Sync
{
}

/// Aggregate result of one [`scan_library`] call, mirroring the counters
/// tracked on `scan_jobs`.
#[derive(Debug, Clone)]
pub struct ScanSummary {
    pub scan_job_id: Uuid,
    pub files_found: i32,
    pub items_created: i32,
    pub items_updated: i32,
    pub items_failed: i32,
    pub items_matched: i32,
    pub items_needs_review: i32,
    /// Set (and mirrored onto `scan_jobs.error`) when `files_found == 0` —
    /// distinguishing "a configured path doesn't exist", "a configured path
    /// couldn't be read (permission denied/other access error)", and "every
    /// configured path was readable but held no matching video files" so a
    /// zero-item scan isn't silently indistinguishable from success. `None`
    /// whenever at least one file was found, same as a scan with no issues
    /// at all. See [`build_scan_error_message`].
    pub error: Option<String>,
}

/// Scans every configured path of `library_id`: walk -> parse filename ->
/// upsert `media_items`/`media_files` (probing via `transcode::probe`) ->
/// auto-match via `registry` -> log to `scan_jobs`/`scan_job_items`.
///
/// One file failing (unreadable, unprobeable, a storage error on that one
/// row) does not abort the scan — it's logged as `'failed'` on
/// `scan_job_items` and counted in `items_failed`, same as every other
/// per-item outcome in the correction workflow.
pub async fn scan_library<S>(
    storage: &S,
    registry: &ProviderRegistry,
    library_id: Uuid,
) -> Result<ScanSummary>
where
    S: ScannerStorage,
{
    let library = storage
        .get_library(library_id)
        .await?
        .ok_or(ScannerError::LibraryNotFound(library_id))?;
    let paths = storage.list_library_paths(library_id).await?;

    let job = storage.start_scan_job(library_id).await?;

    // Checked up front (rather than just letting `discover_video_files`
    // silently skip an unreadable root, per its own doc comment) so a
    // zero-item scan can explain *why*: which configured path(s), if any,
    // don't exist or couldn't be read, vs. every path being fine but simply
    // holding no matching files. See `build_scan_error_message`.
    let mut files = Vec::new();
    let mut path_issues: Vec<(String, PathAccessError)> = Vec::new();
    for library_path in &paths {
        let root = Path::new(&library_path.path);
        match check_path_accessible(root) {
            Ok(()) => files.extend(discover_video_files(root)),
            Err(issue) => path_issues.push((library_path.path.clone(), issue)),
        }
    }

    let mut summary = ScanSummary {
        scan_job_id: job.id,
        files_found: files.len() as i32,
        items_created: 0,
        items_updated: 0,
        items_failed: 0,
        items_matched: 0,
        items_needs_review: 0,
        error: None,
    };

    for file in &files {
        let path_str = file.to_string_lossy().into_owned();
        match scan_one_file(storage, registry, library_id, &library.item_type, file, job.id).await
        {
            Ok(outcome) => {
                if outcome.created {
                    summary.items_created += 1;
                } else {
                    summary.items_updated += 1;
                }
                if outcome.matched {
                    summary.items_matched += 1;
                }
                if outcome.needs_review {
                    summary.items_needs_review += 1;
                }
            }
            Err(err) => {
                tracing::warn!(path = %path_str, error = %err, "scan failed for file");
                summary.items_failed += 1;
                // Best-effort: a failure to *log* the failure shouldn't abort the scan.
                let _ = storage
                    .add_scan_job_item(job.id, None, &path_str, "failed", Some(err.to_string()))
                    .await;
            }
        }
    }

    storage
        .increment_scan_counters(
            job.id,
            summary.files_found,
            summary.items_created,
            summary.items_updated,
            summary.items_failed,
        )
        .await?;

    if summary.files_found == 0 {
        summary.error = build_scan_error_message(&paths, &path_issues);
    }
    storage.finish_scan_job(job.id, summary.error.clone()).await?;

    Ok(summary)
}

/// Explains a zero-item scan (`files_found == 0`) rather than leaving
/// `scan_jobs.error` blank, per the correction workflow's diagnosability
/// requirement — this is exactly what made "I added a library and nothing
/// showed up" hard to debug before: a `completed` status, `items_found = 0`,
/// and no error at all. Distinguishes, in priority order (first match
/// wins — a library with several paths in different states reports the most
/// actionable one rather than every one at once):
///
/// 1. No paths configured at all.
/// 2. At least one configured path doesn't exist
///    ([`PathAccessError::NotFound`]).
/// 3. At least one configured path exists but couldn't be read
///    ([`PathAccessError::AccessDenied`]) — includes actionable guidance
///    about the Windows-Service-vs-interactive-user account context, since
///    that's the single most common real-world cause (see this function's
///    message text).
/// 4. Every configured path was readable; there just weren't any files
///    with a recognized video extension under any of them.
fn build_scan_error_message(
    paths: &[library_paths::Model],
    path_issues: &[(String, PathAccessError)],
) -> Option<String> {
    if paths.is_empty() {
        return Some(
            "no items found: this library has no configured paths to scan. Add at least one \
             root path to the library, then scan again."
                .to_string(),
        );
    }

    if let Some((path, _)) = path_issues
        .iter()
        .find(|(_, issue)| matches!(issue, PathAccessError::NotFound))
    {
        return Some(format!(
            "no items found: library path \"{path}\" does not exist. Check that the path is \
             spelled correctly and that the drive or network share it's on is currently \
             available, then scan again."
        ));
    }

    if let Some((path, PathAccessError::AccessDenied { detail })) = path_issues
        .iter()
        .find(|(_, issue)| matches!(issue, PathAccessError::AccessDenied { .. }))
    {
        return Some(format!(
            "no items found: permission denied reading library path \"{path}\" ({detail}). \
             This commonly happens when StreamIt is running as a Windows Service under a \
             different account than your interactive Windows user, and the path is under a \
             personal user profile or a cloud-sync folder (e.g. OneDrive) that only resolves \
             correctly in an interactive session. Check which account the StreamIt service is \
             running as and that it has access to this path, or switch StreamIt to interactive \
             tray-launch mode instead."
        ));
    }

    let scanned_paths = paths
        .iter()
        .map(|p| p.path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "no items found: the configured path(s) ({scanned_paths}) are accessible but contain \
         no files with a recognized video extension ({}). Confirm the media files actually live \
         under this path and use one of the supported extensions.",
        crate::walker::VIDEO_EXTENSIONS.join(", ")
    ))
}

struct FileOutcome {
    /// `true` if this file's `media_files` row didn't exist before this
    /// scan (a brand-new file), `false` if an existing row was updated.
    created: bool,
    matched: bool,
    needs_review: bool,
}

async fn scan_one_file<S>(
    storage: &S,
    registry: &ProviderRegistry,
    library_id: Uuid,
    library_item_type: &str,
    file: &Path,
    scan_job_id: Uuid,
) -> Result<FileOutcome>
where
    S: ScannerStorage,
{
    let path_str = file.to_string_lossy().into_owned();
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let parsed = parse_filename(stem);

    let already_known = storage.get_media_file_by_path(&path_str).await?.is_some();

    let resolved = resolve_media_items(storage, library_id, library_item_type, &parsed).await?;

    let probe = transcode::probe(file)
        .await
        .map_err(|source| ScannerError::Probe {
            path: file.to_path_buf(),
            source,
        })?;
    let fs_meta = tokio::fs::metadata(file).await.ok();
    let stereo_format = detect_stereo_format(stem).map(stereo_format_to_str).map(str::to_owned);
    let seed = build_media_file_seed(&probe, fs_meta.as_ref(), stereo_format);
    storage
        .upsert_media_file(resolved.file_item.id, &path_str, true, seed)
        .await?;

    let mut matched = false;
    let mut needs_review = false;
    let mut match_outcome: Option<&'static str> = None;

    // Only re-run auto-match for an item that isn't already matched — per
    // the correction workflow, rescans re-run step 2 "for changed/new/
    // unmatched items", not ones already resolved. This also means a TV
    // show's later episodes see `match_status == "matched"` (set by the
    // first episode's file) and skip straight past, instead of re-querying
    // providers and re-persisting duplicate candidates per episode.
    if resolved.match_item.match_status != "matched" {
        match run_auto_match(storage, registry, library_id, &resolved.match_item).await? {
            AutoMatchOutcome::Matched => {
                matched = true;
                match_outcome = Some("matched");
            }
            AutoMatchOutcome::NeedsReview => {
                needs_review = true;
                match_outcome = Some("needs_review");
            }
            AutoMatchOutcome::Unmatched => {}
        }
    }

    let file_outcome_str = if already_known { "updated" } else { "created" };
    storage
        .add_scan_job_item(
            scan_job_id,
            Some(resolved.file_item.id),
            &path_str,
            match_outcome.unwrap_or(file_outcome_str),
            None,
        )
        .await?;

    Ok(FileOutcome {
        created: !already_known,
        matched,
        needs_review,
    })
}

/// The `media_items` row(s) resolved for one discovered file: the item its
/// `media_files` row attaches to (`file_item` — an episode for TV, the item
/// itself for a movie/standalone-show fallback), and the item auto-match
/// should run against (`match_item` — the show for TV, since providers only
/// support movie/show search; same item as `file_item` for movies).
struct Resolved {
    file_item: media_items::Model,
    match_item: media_items::Model,
}

async fn resolve_media_items<S>(
    storage: &S,
    library_id: Uuid,
    library_item_type: &str,
    parsed: &ParsedFilename,
) -> Result<Resolved>
where
    S: MediaItemRepository,
{
    if library_item_type == "show" {
        resolve_show(storage, library_id, parsed).await
    } else {
        resolve_movie(storage, library_id, parsed).await
    }
}

async fn resolve_movie<S>(storage: &S, library_id: Uuid, parsed: &ParsedFilename) -> Result<Resolved>
where
    S: MediaItemRepository,
{
    let (title, year) = match parsed {
        ParsedFilename::Movie { title, year } => (title.clone(), *year),
        ParsedFilename::Episode { title, .. } => (title.clone(), None),
        ParsedFilename::Unknown { title } => (title.clone(), None),
    };
    let seed = MediaItemSeed {
        title,
        year,
        ..Default::default()
    };
    let movie = storage
        .upsert_from_scan(library_id, "movie", None, None, None, seed)
        .await?;
    Ok(Resolved {
        file_item: movie.clone(),
        match_item: movie,
    })
}

async fn resolve_show<S>(storage: &S, library_id: Uuid, parsed: &ParsedFilename) -> Result<Resolved>
where
    S: MediaItemRepository,
{
    match parsed {
        ParsedFilename::Episode {
            title,
            season,
            episode,
        } => {
            let show_seed = MediaItemSeed {
                title: title.clone(),
                ..Default::default()
            };
            let show = storage
                .upsert_from_scan(library_id, "show", None, None, None, show_seed)
                .await?;

            let season_seed = MediaItemSeed {
                title: format!("Season {season}"),
                ..Default::default()
            };
            let season_item = storage
                .upsert_from_scan(
                    library_id,
                    "season",
                    Some(show.id),
                    Some(*season),
                    None,
                    season_seed,
                )
                .await?;

            let episode_seed = MediaItemSeed {
                title: format!("Episode {episode}"),
                ..Default::default()
            };
            let episode_item = storage
                .upsert_from_scan(
                    library_id,
                    "episode",
                    Some(season_item.id),
                    Some(*episode),
                    Some(*season),
                    episode_seed,
                )
                .await?;

            Ok(Resolved {
                file_item: episode_item,
                match_item: show,
            })
        }
        ParsedFilename::Movie { .. } | ParsedFilename::Unknown { .. } => {
            // Ambiguous for a TV library: no season/episode markers found.
            // Fall back to the whole stem as a standalone show-level item
            // rather than guessing at a season/episode structure it can't
            // support — per PHASE1_DESIGN.md decision #9's "falls back to
            // provider search on ambiguous filenames rather than failing
            // closed".
            let seed = MediaItemSeed {
                title: parsed.title().to_string(),
                ..Default::default()
            };
            let show = storage
                .upsert_from_scan(library_id, "show", None, None, None, seed)
                .await?;
            Ok(Resolved {
                file_item: show.clone(),
                match_item: show,
            })
        }
    }
}

enum AutoMatchOutcome {
    Matched,
    NeedsReview,
    Unmatched,
}

/// Resolves the ordered, filtered provider list auto-match should query for
/// `library_id`: an explicit `library_provider_config` row set (per-library
/// override, "Lower priority number = tried first" —
/// `api_types::LibraryProviderConfig::priority`'s doc comment) is honored —
/// disabled rows dropped, the rest sorted ascending by priority — mapped
/// through the registry and filtered again to providers that actually
/// support `item_type` and are still globally enabled (i.e. present in
/// `registry` at all; a provider a library's config names but that's been
/// globally disabled/removed simply isn't queried, same as before this
/// per-library filtering existed).
///
/// A library with **no** `library_provider_config` rows at all — created
/// before this filtering existed, or never explicitly configured — falls
/// back to every globally-enabled provider supporting `item_type`, in the
/// registry's default (registration) order: exactly `search_all`'s old
/// unconditional behavior, so such a library doesn't silently lose every
/// provider the moment this filtering shipped.
fn select_providers_for_library(
    registry: &ProviderRegistry,
    item_type: MediaItemType,
    provider_config: &[library_provider_config::Model],
) -> Vec<Arc<dyn MetadataProvider>> {
    if provider_config.is_empty() {
        return registry.supporting(item_type).cloned().collect();
    }

    let mut enabled: Vec<&library_provider_config::Model> =
        provider_config.iter().filter(|cfg| cfg.enabled).collect();
    enabled.sort_by_key(|cfg| cfg.priority);

    enabled
        .into_iter()
        .filter_map(|cfg| registry.get(&cfg.source_key))
        .filter(|provider| provider.supports(item_type))
        .cloned()
        .collect()
}

/// Correction workflow step 2: "Auto-match calls every enabled provider's
/// `search()`, persists every candidate to `provider_matches`, ranks by
/// centralized confidence. `>=0.85` auto-applies (writes fields, respecting
/// locks); `>=0.5` queues for review without touching fields; below stays
/// unmatched." "Every enabled provider" is scoped to `library_id`'s own
/// `library_provider_config` via [`select_providers_for_library`] — see that
/// function's doc comment for the exact filtering/ordering and no-rows
/// fallback.
async fn run_auto_match<S>(
    storage: &S,
    registry: &ProviderRegistry,
    library_id: Uuid,
    item: &media_items::Model,
) -> Result<AutoMatchOutcome>
where
    S: MediaItemRepository + MetadataCandidateRepository + LibraryRepository + Sync,
{
    let Some(item_type) = crate::mapping::str_to_item_type(&item.item_type) else {
        return Ok(AutoMatchOutcome::Unmatched);
    };

    let query = SearchQuery::new(item.title.clone(), item_type).with_year(item.year);
    let provider_config = storage.list_provider_config(library_id).await?;
    let selected_providers = select_providers_for_library(registry, item_type, &provider_config);
    let results = ProviderRegistry::search_selected(&query, &selected_providers).await;

    let mut best: Option<(f64, Uuid, NormalizedMediaMetadata)> = None;

    for (provider_key, outcome) in results {
        let candidates = match outcome {
            Ok(candidates) => candidates,
            Err(err) => {
                tracing::warn!(
                    provider = provider_key,
                    item_id = %item.id,
                    error = %err,
                    "provider search failed during auto-match; continuing with remaining providers"
                );
                continue;
            }
        };

        for candidate in candidates {
            let score = score_candidate(&query, &candidate);

            // `MetadataProvider::search` only returns the normalized shape
            // (see `NormalizedMediaMetadata`'s doc comment) — this layer
            // never sees the provider's raw response, so the normalized
            // payload is stored in both `normalized_payload` and
            // `raw_payload`. Still useful for the correction UI's candidate
            // browser; just not a true "raw" snapshot for Phase 1.
            let payload = serde_json::to_value(&candidate).unwrap_or(serde_json::Value::Null);
            let stored = storage
                .add_candidate(
                    item.id,
                    &candidate.source_key,
                    &candidate.external_id,
                    item_type_to_str(candidate.item_type),
                    score,
                    payload.clone(),
                    payload,
                )
                .await?;

            let is_better = best
                .as_ref()
                .map(|(best_score, ..)| score > *best_score)
                .unwrap_or(true);
            if is_better {
                best = Some((score, stored.id, candidate));
            }
        }
    }

    let Some((score, match_id, best_metadata)) = best else {
        return Ok(AutoMatchOutcome::Unmatched);
    };

    match classify_confidence(score) {
        MatchDecision::AutoApply => {
            apply_metadata_to_storage(storage, item.id, match_id, &best_metadata).await?;
            storage.set_primary_match(item.id, match_id).await?;
            Ok(AutoMatchOutcome::Matched)
        }
        MatchDecision::NeedsReview => {
            storage
                .set_match_status(item.id, "needs_review", Some(score))
                .await?;
            Ok(AutoMatchOutcome::NeedsReview)
        }
        MatchDecision::Unmatched => Ok(AutoMatchOutcome::Unmatched),
    }
}

fn build_media_file_seed(
    probe: &transcode::MediaProbe,
    fs_meta: Option<&std::fs::Metadata>,
    stereo_format: Option<String>,
) -> MediaFileSeed {
    MediaFileSeed {
        container: probe.container.clone(),
        video_codec: probe.video_codec.clone(),
        audio_codec: probe.audio_codec.clone(),
        width: probe.width,
        height: probe.height,
        bitrate_bps: probe.bitrate_kbps.map(|kbps| kbps * 1000),
        duration_ms: probe.duration_ms,
        size_bytes: fs_meta.map(|m| m.len() as i64),
        stereo_format,
        file_modified_at: fs_meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| OffsetDateTime::try_from(t).ok()),
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use storage::{MetadataCandidateRepository, MetadataSourceRepository, StreamitStorage};

    use super::*;

    async fn test_storage() -> StreamitStorage {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("connect to in-memory sqlite");
        storage.migrate().await.expect("run migrations");
        storage
    }

    /// `library_provider_config.source_key` and `provider_matches.source_key`
    /// are both FKs into `metadata_sources` (see `storage::StreamitStorage`'s
    /// `INTERNAL_METADATA_SOURCES` doc comment: every `MetadataProvider` key
    /// a registry builder registers must have its row ensured, exactly like
    /// `plugin_api::providers::build_metadata_registry` does for every real
    /// provider) — so a stub provider used in these tests needs its row
    /// seeded too, or writing `library_provider_config`/`provider_matches`
    /// rows for it fails the FK constraint.
    async fn seed_metadata_sources(storage: &StreamitStorage, keys: &[&str]) {
        for key in keys {
            storage
                .ensure_metadata_source(key, key)
                .await
                .unwrap_or_else(|e| panic!("seed metadata_sources row for {key}: {e}"));
        }
    }

    /// A minimal [`MetadataProvider`] that always returns one canned,
    /// distinguishable candidate — good enough to prove *which* providers
    /// `run_auto_match` actually queried (via the `source_key`s that show up
    /// in persisted `provider_matches` rows), without any real network call.
    struct StubProvider {
        key: &'static str,
    }

    #[async_trait]
    impl MetadataProvider for StubProvider {
        fn key(&self) -> &'static str {
            self.key
        }

        fn supports(&self, item_type: MediaItemType) -> bool {
            item_type == MediaItemType::Movie
        }

        async fn search(&self, _query: &SearchQuery) -> metadata::Result<Vec<NormalizedMediaMetadata>> {
            Ok(vec![NormalizedMediaMetadata {
                source_key: self.key.to_string(),
                external_id: format!("{}-ext-id", self.key),
                item_type: MediaItemType::Movie,
                title: "Stub Movie".to_string(),
                original_title: None,
                overview: None,
                year: Some(2000),
                runtime_minutes: None,
                genres: vec![],
                people: vec![],
                artwork: vec![],
                external_ids: vec![],
            }])
        }

        async fn fetch(
            &self,
            _external_id: &str,
            _item_type: MediaItemType,
        ) -> metadata::Result<NormalizedMediaMetadata> {
            unimplemented!("not exercised by these tests")
        }
    }

    fn stub_registry(keys: &[&'static str]) -> ProviderRegistry {
        let mut registry = ProviderRegistry::new();
        for key in keys {
            registry.register(Arc::new(StubProvider { key }));
        }
        registry
    }

    fn provider_keys(providers: &[Arc<dyn MetadataProvider>]) -> Vec<&'static str> {
        providers.iter().map(|p| p.key()).collect()
    }

    // --- select_providers_for_library ----------------------------------

    #[test]
    fn select_providers_for_library_uses_explicit_config_in_priority_order() {
        let registry = stub_registry(&["alpha", "beta", "gamma"]);
        let library_id = Uuid::new_v4();
        // Deliberately out of both alphabetical and registration order, and
        // "gamma" disabled — the selection must follow `priority` (lower =
        // tried first, per `api_types::LibraryProviderConfig::priority`'s
        // doc comment), not registration order, and must drop disabled rows
        // entirely rather than just deprioritizing them.
        let config = vec![
            library_provider_config::Model {
                id: Uuid::new_v4(),
                library_id,
                source_key: "beta".to_string(),
                priority: 1,
                enabled: true,
            },
            library_provider_config::Model {
                id: Uuid::new_v4(),
                library_id,
                source_key: "alpha".to_string(),
                priority: 2,
                enabled: true,
            },
            library_provider_config::Model {
                id: Uuid::new_v4(),
                library_id,
                source_key: "gamma".to_string(),
                priority: 0,
                enabled: false,
            },
        ];

        let selected = select_providers_for_library(&registry, MediaItemType::Movie, &config);

        assert_eq!(provider_keys(&selected), vec!["beta", "alpha"]);
    }

    #[test]
    fn select_providers_for_library_falls_back_to_every_globally_enabled_provider_when_no_config() {
        let registry = stub_registry(&["alpha", "beta", "gamma"]);

        let selected = select_providers_for_library(&registry, MediaItemType::Movie, &[]);

        // No `library_provider_config` rows at all (a library created
        // before this filtering existed, or never explicitly configured)
        // must not silently lose every provider — it falls back to
        // everything the registry has, in registration order.
        assert_eq!(provider_keys(&selected), vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn select_providers_for_library_ignores_a_config_row_for_a_provider_not_in_the_registry() {
        let registry = stub_registry(&["alpha"]);
        let library_id = Uuid::new_v4();
        let config = vec![library_provider_config::Model {
            id: Uuid::new_v4(),
            library_id,
            source_key: "not-registered".to_string(),
            priority: 0,
            enabled: true,
        }];

        let selected = select_providers_for_library(&registry, MediaItemType::Movie, &config);

        assert!(selected.is_empty());
    }

    // --- run_auto_match end-to-end: does the filtering actually apply ---

    #[tokio::test]
    async fn run_auto_match_only_queries_a_librarys_configured_providers_in_priority_order() {
        let storage = test_storage().await;
        seed_metadata_sources(&storage, &["alpha", "beta", "gamma"]).await;
        let registry = stub_registry(&["alpha", "beta", "gamma"]);
        let library = storage
            .create_library("Movies", "movie", &[])
            .await
            .expect("create library");
        // Only "beta" is configured for this library — "alpha"/"gamma" must
        // never be queried even though the registry has them registered.
        storage
            .set_provider_priority(library.id, "beta", 0, true)
            .await
            .expect("configure beta");

        let item = storage
            .upsert_from_scan(
                library.id,
                "movie",
                None,
                None,
                None,
                MediaItemSeed {
                    title: "Stub Movie".to_string(),
                    ..Default::default()
                },
            )
            .await
            .expect("seed movie item");

        run_auto_match(&storage, &registry, library.id, &item)
            .await
            .expect("auto-match should succeed");

        let candidates = storage.list_candidates(item.id).await.expect("list candidates");
        let queried_keys: std::collections::HashSet<&str> =
            candidates.iter().map(|c| c.source_key.as_str()).collect();
        assert_eq!(
            queried_keys,
            std::collections::HashSet::from(["beta"]),
            "only the library's configured provider should have been queried"
        );
    }

    #[tokio::test]
    async fn run_auto_match_falls_back_to_every_globally_enabled_provider_with_no_library_config() {
        let storage = test_storage().await;
        seed_metadata_sources(&storage, &["alpha", "beta", "gamma"]).await;
        let registry = stub_registry(&["alpha", "beta", "gamma"]);
        let library = storage
            .create_library("Movies", "movie", &[])
            .await
            .expect("create library");
        // No `set_provider_priority` calls at all for this library.

        let item = storage
            .upsert_from_scan(
                library.id,
                "movie",
                None,
                None,
                None,
                MediaItemSeed {
                    title: "Stub Movie".to_string(),
                    ..Default::default()
                },
            )
            .await
            .expect("seed movie item");

        run_auto_match(&storage, &registry, library.id, &item)
            .await
            .expect("auto-match should succeed");

        let candidates = storage.list_candidates(item.id).await.expect("list candidates");
        let queried_keys: std::collections::HashSet<&str> =
            candidates.iter().map(|c| c.source_key.as_str()).collect();
        assert_eq!(
            queried_keys,
            std::collections::HashSet::from(["alpha", "beta", "gamma"]),
            "with no library_provider_config rows, every globally-enabled provider must still be queried"
        );
    }

    // --- scan_library: a 0-item scan must explain why -------------------

    #[tokio::test]
    async fn scan_library_against_a_nonexistent_path_reports_a_clear_not_found_error() {
        let storage = test_storage().await;
        let registry = ProviderRegistry::new();
        let library = storage
            .create_library(
                "Movies",
                "movie",
                &["Z:\\definitely\\does\\not\\exist\\streamit-test".to_string()],
            )
            .await
            .expect("create library");

        let summary = scan_library(&storage, &registry, library.id)
            .await
            .expect("scan should complete, not error out, even with a bad path");

        assert_eq!(summary.files_found, 0);
        let error = summary.error.expect("a 0-item scan against a missing path must explain why");
        assert!(error.contains("does not exist"), "error was: {error:?}");

        // Must also be persisted on the `scan_jobs` row itself, not just the
        // in-process summary — that's the whole point (admin UI/API reads
        // `scan_jobs`, not this return value, once a real GET route exists).
        let job = storage
            .get_scan_job(summary.scan_job_id)
            .await
            .expect("query scan job")
            .expect("scan job row exists");
        assert_eq!(job.error, Some(error));
    }

    #[tokio::test]
    async fn scan_library_against_an_empty_real_path_reports_a_distinct_no_media_error() {
        let storage = test_storage().await;
        let registry = ProviderRegistry::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let library = storage
            .create_library("Movies", "movie", &[dir.path().to_string_lossy().into_owned()])
            .await
            .expect("create library");

        let summary = scan_library(&storage, &registry, library.id)
            .await
            .expect("scan should complete");

        assert_eq!(summary.files_found, 0);
        let error = summary
            .error
            .expect("a 0-item scan against an empty-but-real path must explain why");
        assert!(
            error.contains("no files with a recognized video extension"),
            "error was: {error:?}"
        );
        // Distinct wording from the nonexistent-path case — this path *is*
        // accessible, it's just empty.
        assert!(!error.contains("does not exist"), "error was: {error:?}");
    }

    #[tokio::test]
    async fn scan_library_with_files_present_reports_no_error() {
        // Sanity check on the other side of the same condition: a scan that
        // actually finds something must never carry an error, even though
        // this particular file will fail to probe (no real ffmpeg-decodable
        // media, so `items_failed` picks up the failure) — 0 items *found*
        // is the condition that matters here, not 0 items successfully
        // ingested.
        let storage = test_storage().await;
        let registry = ProviderRegistry::new();
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("movie.mkv"), b"not a real video file").unwrap();
        let library = storage
            .create_library("Movies", "movie", &[dir.path().to_string_lossy().into_owned()])
            .await
            .expect("create library");

        let summary = scan_library(&storage, &registry, library.id)
            .await
            .expect("scan should complete even when the one file fails to probe");

        assert_eq!(summary.files_found, 1);
        assert!(summary.error.is_none(), "a scan that found a file must not report an error");
    }

    // --- build_scan_error_message: the three outcomes are distinct ------

    #[test]
    fn build_scan_error_message_distinguishes_not_found_access_denied_and_empty() {
        let library_id = Uuid::new_v4();
        let path_model = |path: &str| library_paths::Model {
            id: Uuid::new_v4(),
            library_id,
            path: path.to_string(),
        };

        let not_found = build_scan_error_message(
            &[path_model("C:\\missing")],
            &[("C:\\missing".to_string(), PathAccessError::NotFound)],
        )
        .expect("not-found case must produce an error");

        let access_denied = build_scan_error_message(
            &[path_model("C:\\locked")],
            &[(
                "C:\\locked".to_string(),
                PathAccessError::AccessDenied {
                    detail: "access is denied".to_string(),
                },
            )],
        )
        .expect("access-denied case must produce an error");

        let empty = build_scan_error_message(&[path_model("C:\\empty")], &[])
            .expect("accessible-but-empty case must produce an error");

        // All three are non-empty, and pairwise distinct.
        assert_ne!(not_found, access_denied);
        assert_ne!(not_found, empty);
        assert_ne!(access_denied, empty);

        assert!(not_found.contains("does not exist"), "{not_found:?}");
        assert!(access_denied.contains("permission denied"), "{access_denied:?}");
        // The permission-denied case must carry the actionable
        // Windows-service-account / interactive-mode guidance the task
        // called for specifically.
        assert!(access_denied.contains("Windows Service"), "{access_denied:?}");
        assert!(access_denied.contains("interactive tray-launch mode"), "{access_denied:?}");
        assert!(
            empty.contains("no files with a recognized video extension"),
            "{empty:?}"
        );
    }

    #[test]
    fn build_scan_error_message_reports_no_configured_paths() {
        let error = build_scan_error_message(&[], &[]).expect("no-paths case must produce an error");
        assert!(error.contains("no configured paths"), "{error:?}");
    }
}
