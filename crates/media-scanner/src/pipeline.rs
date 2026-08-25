//! The scan pipeline: walks a library's configured paths, parses each
//! discovered file's name per PHASE1_DESIGN.md decision #9, creates/updates
//! `media_items` + `media_files` via `storage` (probing technical fields
//! through `transcode::probe()`), then runs steps 1-2 of the "Correction
//! workflow (end to end)" section: auto-match against every enabled
//! provider in the given [`ProviderRegistry`], applying/queuing per the
//! centralized confidence thresholds, and logs every outcome to
//! `scan_jobs`/`scan_job_items`.
//!
//! A game library takes a second path through the same scaffolding. It walks
//! [`crate::walker::ROM_EXTENSIONS`] instead of the video list, replaces
//! `transcode::probe()` with `rom-identify` (see [`crate::rom`]), and writes
//! a third row per file — `rom_files`, the game
//! identity. Everything around that is shared, auto-match included: the same
//! accessibility checks, the same provider selection and confidence
//! thresholds, the same `scan_jobs`/`scan_job_items` bookkeeping, the same
//! one-file-failing-does-not-abort-the-scan rule. See `scan_one_rom`.

use std::path::Path;
use std::sync::Arc;

use api_types::MediaItemType;
use time::OffsetDateTime;
use uuid::Uuid;

use metadata::{
    apply_game_facts_to_storage, apply_metadata_to_storage, classify_confidence, score_candidate,
    MatchDecision, MetadataProvider, NormalizedMediaMetadata, ProviderRegistry, SearchQuery,
};
use storage::entities::{library_paths, library_provider_config, media_files, media_items};
use storage::{
    LibraryRepository, MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed,
    MetadataCandidateRepository, RomIdentitySeed, RomRepository, ScanJobRepository,
};

use crate::error::{Result, ScannerError};
use crate::filename::{detect_stereo_format, parse_filename, ParsedFilename};
use crate::mapping::{item_type_to_str, region_to_str, rom_system_to_str, stereo_format_to_str};
use crate::rom::{identify_rom, RomIdentification};
use crate::walker::{
    check_path_accessible, discover_rom_files, discover_video_files, PathAccessError,
    ROM_EXTENSIONS, VIDEO_EXTENSIONS,
};

/// `libraries.item_type` for a ROM library. The scan pipeline branches on
/// this in two places — which extensions to walk for, and whether a file is
/// identified or probed — so it is named once here.
const GAME_LIBRARY: &str = "game";

/// Everything the scan pipeline needs from storage, bundled as one trait so
/// call sites take a single generic bound instead of five. Blanket-
/// implemented for anything implementing all five narrow repository
/// traits — in practice, `storage::StreamitStorage`.
pub trait ScannerStorage:
    LibraryRepository
    + MediaItemRepository
    + MediaFileRepository
    + MetadataCandidateRepository
    + RomRepository
    + ScanJobRepository
    + Sync
{
}

impl<T> ScannerStorage for T where
    T: LibraryRepository
        + MediaItemRepository
        + MediaFileRepository
        + MetadataCandidateRepository
        + RomRepository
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
    let is_game_library = library.item_type == GAME_LIBRARY;
    let mut files = Vec::new();
    let mut path_issues: Vec<(String, PathAccessError)> = Vec::new();
    for library_path in &paths {
        let root = Path::new(&library_path.path);
        match check_path_accessible(root) {
            Ok(()) if is_game_library => files.extend(discover_rom_files(root)),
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
        let outcome = if is_game_library {
            scan_one_rom(storage, registry, library_id, file, job.id).await
        } else {
            scan_one_file(storage, registry, library_id, &library.item_type, file, job.id).await
        };
        match outcome {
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
        let extensions = if is_game_library {
            ROM_EXTENSIONS
        } else {
            VIDEO_EXTENSIONS
        };
        summary.error = build_scan_error_message(&paths, &path_issues, extensions);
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
///    with a recognized extension under any of them. `extensions` is the
///    allowlist the walk actually used ([`crate::walker::VIDEO_EXTENSIONS`]
///    or [`crate::walker::ROM_EXTENSIONS`]), so the message names what the
///    library type was really looking for rather than a list that would send
///    the user chasing the wrong file kind.
fn build_scan_error_message(
    paths: &[library_paths::Model],
    path_issues: &[(String, PathAccessError)],
    extensions: &[&str],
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
         no files with a recognized extension ({}). Confirm the media files actually live \
         under this path and use one of the supported extensions.",
        extensions.join(", ")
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
        let item = &resolved.match_item;
        let item_type = crate::mapping::str_to_item_type(&item.item_type);
        let query = item_type
            .map(|item_type| SearchQuery::new(item.title.clone(), item_type).with_year(item.year));
        match run_auto_match(storage, registry, library_id, item, query).await? {
            AutoMatchOutcome::Matched { .. } => {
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

/// Scan one ROM file: identify it, then persist the identity across the
/// `media_items` / `media_files` / `rom_files` trio.
///
/// Auto-match runs the same way it does for a movie, against whichever
/// providers support `MediaItemType::Game`. What differs is the query: a ROM
/// carries a console-assigned serial or disc id, a system and a region, and
/// those are the keys a game provider searches on (see `game_search_query`).
/// A library with no game provider configured simply matches nothing, and
/// the identification the file itself supplied still stands.
///
/// Identification failing is not a scan failure. `identify_rom` reports an
/// error only when the file genuinely cannot be read — the same failure any
/// scanned file can have — and a file it reads but cannot name comes back
/// with `identified = false`, its cleaned filename as the title, and a note
/// saying why. That row is written like any other.
async fn scan_one_rom<S>(
    storage: &S,
    registry: &ProviderRegistry,
    library_id: Uuid,
    file: &Path,
    scan_job_id: Uuid,
) -> Result<FileOutcome>
where
    S: ScannerStorage,
{
    let path_str = file.to_string_lossy().into_owned();
    let fs_meta = tokio::fs::metadata(file).await.ok();
    let size_bytes = fs_meta.as_ref().map(|meta| meta.len() as i64);
    let modified_at = fs_meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .map(OffsetDateTime::from);

    let existing = storage.get_media_file_by_path(&path_str).await?;
    let already_known = existing.is_some();

    // Reuse of a stored identity is conditional on three things, not one:
    // the file is unchanged, an identity row exists, and the item it hangs
    // off still exists. Any of the three missing means re-reading the file,
    // which is always recoverable, where trusting a half-written row is not.
    let mut reused: Option<(media_items::Model, Uuid)> = None;
    if let Some(existing) = &existing {
        if !rom_needs_reidentifying(existing, size_bytes, modified_at)
            && storage.get_rom_file(existing.id).await?.is_some()
        {
            if let Some(item) = storage.get_item(existing.media_item_id).await? {
                reused = Some((item, existing.id));
            }
        }
    }

    let identity_reused = reused.is_some();
    let (item, media_file_id, note) = match reused {
        Some((item, media_file_id)) => (item, media_file_id, None),
        None => {
            // `identify_rom` hashes the file in full and is synchronous. A
            // 40 GiB dual-layer image would hold an async worker thread for
            // the length of that read, so it runs on the blocking pool.
            let identify_path = file.to_path_buf();
            let identification = tokio::task::spawn_blocking(move || identify_rom(&identify_path))
                .await
                .map_err(|source| ScannerError::BlockingTask {
                    path: file.to_path_buf(),
                    source,
                })?
                .map_err(|source| ScannerError::RomIdentify {
                    path: file.to_path_buf(),
                    source,
                })?;

            let item = storage
                .upsert_from_scan(
                    library_id,
                    GAME_LIBRARY,
                    None,
                    None,
                    None,
                    MediaItemSeed {
                        title: identification.title.clone(),
                        ..Default::default()
                    },
                )
                .await?;

            // The video-shaped columns stay NULL: a ROM has no codec, no
            // resolution and no duration, and `transcode::probe()` is never
            // called for one. `size_bytes` and `file_modified_at` are
            // written because they are what byte-range serving and the
            // staleness check both read.
            let media_file = storage
                .upsert_media_file(
                    item.id,
                    &path_str,
                    true,
                    MediaFileSeed {
                        size_bytes,
                        file_modified_at: modified_at,
                        ..Default::default()
                    },
                )
                .await?;

            // Re-identification rewrites the identity row wholesale, so the
            // fields identification cannot see have to be carried across
            // explicitly. Without this, touching a matched ROM's mtime would
            // clear the player count a provider supplied and never restore
            // it — the auto-match block below is skipped for an item that is
            // already matched, so nothing would write it back.
            let previous = storage.get_rom_file(media_file.id).await?;
            storage
                .upsert_rom_file(
                    media_file.id,
                    rom_identity_seed(&identification, previous.as_ref()),
                )
                .await?;

            let note = identification.note.clone();
            (item, media_file.id, note)
        }
    };

    // Auto-match runs off the *stored* identity rather than the freshly
    // computed one, so a ROM whose bytes were skipped as unchanged but whose
    // match never landed — a provider that was down, an API key added
    // afterwards — still gets retried on the next scan. Skipping hashing and
    // skipping matching are separate decisions; only the first is expensive.
    let mut matched = false;
    let mut needs_review = false;
    let mut match_outcome: Option<&'static str> = None;

    if item.match_status != "matched" {
        let query = storage
            .get_rom_file(media_file_id)
            .await?
            .map(|identity| game_search_query(&item, &identity));
        match run_auto_match(storage, registry, library_id, &item, query).await? {
            AutoMatchOutcome::Matched { players } => {
                matched = true;
                match_outcome = Some("matched");
                record_players(storage, media_file_id, players).await?;
            }
            AutoMatchOutcome::NeedsReview => {
                needs_review = true;
                match_outcome = Some("needs_review");
            }
            AutoMatchOutcome::Unmatched => {}
        }
    }

    // A file whose identity was reused reports `'unchanged'` rather than
    // `'updated'`, so a scan log distinguishes "re-read and rewritten" from
    // "left exactly as it was". A match landing this time still wins the
    // slot, same as on the video path.
    let file_outcome = if identity_reused {
        "unchanged"
    } else if already_known {
        "updated"
    } else {
        "created"
    };
    storage
        .add_scan_job_item(
            scan_job_id,
            Some(item.id),
            &path_str,
            match_outcome.unwrap_or(file_outcome),
            note,
        )
        .await?;

    Ok(FileOutcome {
        created: !already_known,
        matched,
        needs_review,
    })
}

/// The lookup keys a game provider searches on, drawn from the stored
/// identity rather than the `media_items` row.
///
/// `metadata::game::GameSystem::parse` and `GameRegion::parse` both accept
/// the exact text `media_scanner::mapping` writes into those columns
/// (`"PlayStation"`, `"Game Boy Color"`, `"USA"`, ...), so the strings pass
/// straight through with no second mapping table to keep in step.
fn game_search_query(
    item: &media_items::Model,
    identity: &storage::entities::rom_files::Model,
) -> SearchQuery {
    SearchQuery::new(item.title.clone(), MediaItemType::Game)
        .with_year(item.year)
        .with_game_id(identity.game_id.clone())
        .with_system(Some(identity.system.clone()))
        .with_region(identity.region.clone())
}

/// Mirrors a matched game's player count onto `rom_files.players`.
///
/// The authoritative, lockable copy is the `metadata_field_values` row
/// `metadata::apply_game_facts_to_storage` already wrote; this is the
/// denormalized column the ROM API reads, exactly as `media_items.title`
/// mirrors the field value of the same name. A `None` count is left alone
/// rather than written, so a provider with no player data cannot clear one
/// another source supplied.
async fn record_players<S>(storage: &S, media_file_id: Uuid, players: Option<i32>) -> Result<()>
where
    S: RomRepository + Sync,
{
    let Some(players) = players else {
        return Ok(());
    };
    let Some(identity) = storage.get_rom_file(media_file_id).await? else {
        return Ok(());
    };
    storage
        .upsert_rom_file(
            media_file_id,
            RomIdentitySeed {
                system: identity.system,
                game_id: identity.game_id,
                region: identity.region,
                content_hash: identity.content_hash,
                identified: identity.identified,
                internal_title: identity.internal_title,
                identify_note: identity.identify_note,
                players: Some(players),
                release_year: identity.release_year,
            },
        )
        .await?;
    Ok(())
}

/// Whether a rescan has to read this ROM again.
///
/// **Staleness rule: a ROM is re-identified only when its recorded size or
/// its recorded modification time no longer matches the file on disk, or
/// when no identity was ever recorded for it.** Everything else — a rescan
/// of an untouched library, a scan re-run after a crash — reuses the stored
/// identity untouched.
///
/// This is not an optimisation that can be dropped. `content_hash` is a
/// SHA-256 over every byte of the file, so re-identifying a library of disc
/// images means re-reading tens or hundreds of gigabytes; a nightly rescan
/// that did that would keep a disk saturated for hours to arrive at the
/// values it already had.
///
/// Modification times are compared to the second. The stored value has been
/// through a `timestamptz` column on either SQLite or Postgres and back,
/// and the filesystem's own resolution varies by an order of magnitude
/// between NTFS, ext4 and FAT, so sub-second equality would report spurious
/// changes on some deployments and not others. Second resolution is stable
/// across all of them. The residual risk — a file rewritten to the same
/// byte length within the same second as its previous write — is the same
/// one every mtime-based staleness check carries, and it is what a manual
/// rescan after touching the file is for.
///
/// A missing size or modification time (an unreadable `stat`) counts as
/// stale: without both values there is nothing to compare, and re-reading a
/// file is the recoverable answer where trusting a stale row is not.
fn rom_needs_reidentifying(
    existing: &media_files::Model,
    size_bytes: Option<i64>,
    modified_at: Option<OffsetDateTime>,
) -> bool {
    let (Some(size_bytes), Some(modified_at)) = (size_bytes, modified_at) else {
        return true;
    };
    let (Some(stored_size), Some(stored_modified)) = (existing.size_bytes, existing.file_modified_at)
    else {
        return true;
    };
    stored_size != size_bytes || stored_modified.unix_timestamp() != modified_at.unix_timestamp()
}

/// Builds the identity row for a freshly identified ROM.
///
/// `previous` is the row being replaced, where there is one. Identification
/// reads the file's own headers, which carry neither a player count nor a
/// release year, so those two fields are copied forward from the row rather
/// than reset — they belong to auto-match, which runs on its own schedule.
fn rom_identity_seed(
    identification: &RomIdentification,
    previous: Option<&storage::entities::rom_files::Model>,
) -> RomIdentitySeed {
    RomIdentitySeed {
        system: rom_system_to_str(&identification.system),
        game_id: identification.game_id.clone(),
        region: identification.region.map(region_to_str),
        content_hash: identification.content_hash.clone(),
        identified: identification.identified,
        internal_title: identification.internal_title.clone(),
        identify_note: identification.note.clone(),
        players: previous.and_then(|row| row.players),
        release_year: previous.and_then(|row| row.release_year),
    }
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
            episode_title,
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
                // The filename's own episode name where it has one: a
                // library that already knows an episode is called "The Face
                // of the Enemy" should say so, rather than showing a
                // placeholder until a metadata match happens to land.
                title: episode_title
                    .clone()
                    .unwrap_or_else(|| format!("Episode {episode}")),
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
    Matched {
        /// Player count from the winning provider's `game_facts`, for the
        /// ROM path to mirror onto `rom_files.players`. Always `None` for a
        /// film/TV match — `MetadataProvider::game_facts` defaults to
        /// "nothing to add", so a provider that knows nothing about games
        /// never has to be asked whether it does.
        players: Option<i32>,
    },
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
///
/// `query` is built by the caller rather than here: a ROM carries lookup
/// keys a `media_items` row has nowhere to hold — the console-assigned
/// serial or disc id, the system, the region — and those are what a game
/// provider searches on (see `metadata::game`). Passing `None` is how a
/// caller says the item's type isn't one this pipeline can search for, and
/// yields `Unmatched` without a provider round trip.
async fn run_auto_match<S>(
    storage: &S,
    registry: &ProviderRegistry,
    library_id: Uuid,
    item: &media_items::Model,
    query: Option<SearchQuery>,
) -> Result<AutoMatchOutcome>
where
    S: MediaItemRepository + MetadataCandidateRepository + LibraryRepository + Sync,
{
    let Some(query) = query else {
        return Ok(AutoMatchOutcome::Unmatched);
    };
    let item_type = query.item_type;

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
            let players =
                apply_game_facts(storage, registry, item.id, match_id, &best_metadata).await;
            Ok(AutoMatchOutcome::Matched { players })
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

/// Fetches and applies the game-only facts the winning provider holds, and
/// returns the player count so the ROM path can mirror it onto
/// `rom_files.players`.
///
/// A second request per matched item, so it is only worth making when the
/// answer can be non-empty: `MetadataProvider::game_facts` defaults to
/// `GameFacts::default()`, and asking a film/TV provider for one would be a
/// round trip whose result is known in advance. Hence the item-type gate.
///
/// Every failure here is swallowed after logging. The descriptive record has
/// already been applied at this point; losing a player count is not a reason
/// to fail a scanned item, and the provider is one HTTP call away from being
/// asked again on the next scan.
async fn apply_game_facts<S>(
    storage: &S,
    registry: &ProviderRegistry,
    media_item_id: Uuid,
    provider_match_id: Uuid,
    metadata: &NormalizedMediaMetadata,
) -> Option<i32>
where
    S: MediaItemRepository + Sync,
{
    if metadata.item_type != MediaItemType::Game {
        return None;
    }

    let provider = registry.get(&metadata.source_key)?;
    let facts = match provider.game_facts(&metadata.external_id).await {
        Ok(facts) => facts,
        Err(err) => {
            tracing::warn!(
                provider = metadata.source_key,
                item_id = %media_item_id,
                error = %err,
                "game facts lookup failed; the descriptive match still stands"
            );
            return None;
        }
    };

    if let Err(err) = apply_game_facts_to_storage(
        storage,
        media_item_id,
        &metadata.source_key,
        provider_match_id,
        &facts,
    )
    .await
    {
        tracing::warn!(
            item_id = %media_item_id,
            error = %err,
            "game facts could not be written; the descriptive match still stands"
        );
    }

    facts.players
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
            .map(OffsetDateTime::from),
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

        let query = SearchQuery::new(item.title.clone(), MediaItemType::Movie);
        run_auto_match(&storage, &registry, library.id, &item, Some(query))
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

        let query = SearchQuery::new(item.title.clone(), MediaItemType::Movie);
        run_auto_match(&storage, &registry, library.id, &item, Some(query))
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
            error.contains("no files with a recognized extension"),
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
            VIDEO_EXTENSIONS,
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
            VIDEO_EXTENSIONS,
        )
        .expect("access-denied case must produce an error");

        let empty = build_scan_error_message(&[path_model("C:\\empty")], &[], VIDEO_EXTENSIONS)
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
            empty.contains("no files with a recognized extension"),
            "{empty:?}"
        );
        assert!(
            empty.contains("mkv"),
            "the message names the extensions actually walked: {empty:?}"
        );
    }

    #[test]
    fn build_scan_error_message_reports_no_configured_paths() {
        let error = build_scan_error_message(&[], &[], VIDEO_EXTENSIONS)
            .expect("no-paths case must produce an error");
        assert!(error.contains("no configured paths"), "{error:?}");
    }

    /// A ROM library that found nothing has to be told about ROM
    /// extensions. Handing a user the video list would send them looking for
    /// the wrong problem entirely.
    #[test]
    fn an_empty_game_library_is_told_about_rom_extensions_not_video_ones() {
        let library_id = Uuid::new_v4();
        let path = library_paths::Model {
            id: Uuid::new_v4(),
            library_id,
            path: "C:\\roms".to_string(),
        };

        let message = build_scan_error_message(&[path], &[], ROM_EXTENSIONS)
            .expect("accessible-but-empty case must produce an error");
        assert!(message.contains("sfc"), "{message:?}");
        assert!(message.contains("iso"), "{message:?}");
        assert!(!message.contains("mkv"), "{message:?}");
    }
}
