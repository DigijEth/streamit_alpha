//! Conversions from `storage` SeaORM models (loose `String`-typed
//! CHECK-constrained columns) to `api_types` wire DTOs (real enums). Kept
//! in one place so every route handler shares the same mapping instead of
//! re-deriving it ad hoc.

use api_types::{
    CastMember, CrewMember, ExternalIdRef, FieldChangeKind, FieldValueOrigin, MatchStatus,
    MediaFile, MediaItem, MediaItemSummary, MetadataFieldHistoryEntry, MetadataFieldValue,
    NormalizedArtworkUrl, NormalizedMediaMetadata as ApiNormalizedMetadata, ProviderMatch,
    ScanJobStatus, SkipSegment, SkipSegmentSource, SkipSegmentType, StereoFormat, User, WatchState,
    WatchStatus,
};
use storage::entities::{
    media_files, media_items, metadata_field_history, metadata_field_values, provider_matches,
    scan_jobs, skip_segments, users, watch_state,
};

use crate::error::ApiError;

/// Kept for symmetry with [`str_to_match_status`] (used by every read
/// path) — no write path currently needs the reverse direction since
/// `media_items.match_status` is only ever set via the string literals
/// `storage`'s repositories already use internally (`"matched"`,
/// `"needs_review"`, ...), not by round-tripping through this enum.
#[allow(dead_code)]
pub fn match_status_to_str(status: MatchStatus) -> &'static str {
    match status {
        MatchStatus::Unmatched => "unmatched",
        MatchStatus::NeedsReview => "needs_review",
        MatchStatus::Matched => "matched",
    }
}

pub fn str_to_match_status(value: &str) -> MatchStatus {
    match value {
        "needs_review" => MatchStatus::NeedsReview,
        "matched" => MatchStatus::Matched,
        _ => MatchStatus::Unmatched,
    }
}

pub fn watch_status_to_str(status: WatchStatus) -> &'static str {
    match status {
        WatchStatus::InProgress => "in_progress",
        WatchStatus::Completed => "completed",
        WatchStatus::Abandoned => "abandoned",
    }
}

pub fn str_to_watch_status(value: &str) -> WatchStatus {
    match value {
        "completed" => WatchStatus::Completed,
        "abandoned" => WatchStatus::Abandoned,
        _ => WatchStatus::InProgress,
    }
}

pub fn skip_segment_type_to_str(t: SkipSegmentType) -> &'static str {
    match t {
        SkipSegmentType::Intro => "intro",
        SkipSegmentType::Credits => "credits",
        SkipSegmentType::Recap => "recap",
    }
}

pub fn str_to_skip_segment_type(value: &str) -> Result<SkipSegmentType, ApiError> {
    match value {
        "intro" => Ok(SkipSegmentType::Intro),
        "credits" => Ok(SkipSegmentType::Credits),
        "recap" => Ok(SkipSegmentType::Recap),
        other => Err(ApiError::BadRequest(format!("unknown segment_type {other:?}"))),
    }
}

fn str_to_skip_segment_source(value: &str) -> SkipSegmentSource {
    match value {
        "user" => SkipSegmentSource::User,
        _ => SkipSegmentSource::AutoDetected,
    }
}

/// Thin `Result`-wrapping shim around `media_scanner::mapping::str_to_stereo_format`
/// (the same crate `str_to_item_type` is already reused from elsewhere in
/// this file) — a stored value outside `('sbs','hsbs')` should be
/// unreachable given the column's CHECK constraint, so unlike
/// `str_to_item_type`'s silent fallback this treats it as a genuine
/// (corrupt-data) internal error rather than guessing a variant.
fn str_to_stereo_format(value: &str) -> Result<StereoFormat, ApiError> {
    media_scanner::mapping::str_to_stereo_format(value)
        .ok_or_else(|| ApiError::Internal(format!("corrupt media_files.stereo_format {value:?}")))
}

pub use media_scanner::mapping::stereo_format_to_str;

fn str_to_field_origin(value: &str) -> FieldValueOrigin {
    match value {
        "manual" => FieldValueOrigin::Manual,
        _ => FieldValueOrigin::Provider,
    }
}

fn str_to_change_kind(value: &str) -> FieldChangeKind {
    match value {
        "updated" => FieldChangeKind::Updated,
        "manual_override" => FieldChangeKind::ManualOverride,
        "locked" => FieldChangeKind::Locked,
        "unlocked" => FieldChangeKind::Unlocked,
        "rescan_skipped_locked" => FieldChangeKind::RescanSkippedLocked,
        _ => FieldChangeKind::Created,
    }
}

#[allow(dead_code)]
pub fn str_to_scan_job_status(value: &str) -> ScanJobStatus {
    match value {
        "running" => ScanJobStatus::Running,
        "completed" => ScanJobStatus::Completed,
        "failed" => ScanJobStatus::Failed,
        _ => ScanJobStatus::Pending,
    }
}

pub fn media_item_to_api(model: media_items::Model) -> MediaItem {
    let item_type = media_scanner::mapping::str_to_item_type(&model.item_type).unwrap_or(api_types::MediaItemType::Movie);
    MediaItem {
        id: model.id,
        library_id: model.library_id,
        item_type,
        parent_id: model.parent_id,
        index_number: model.index_number,
        parent_index_number: model.parent_index_number,
        title: model.title,
        sort_title: model.sort_title,
        overview: model.overview,
        year: model.year,
        runtime_minutes: model.runtime_minutes,
        primary_poster_path: model.primary_poster_path,
        primary_backdrop_path: model.primary_backdrop_path,
        match_status: str_to_match_status(&model.match_status),
        match_confidence: model.match_confidence,
        locked: model.locked,
        is_missing: model.is_missing,
        created_at: model.created_at,
        updated_at: model.updated_at,
    }
}

pub fn media_item_to_summary(model: media_items::Model) -> MediaItemSummary {
    let item_type = media_scanner::mapping::str_to_item_type(&model.item_type).unwrap_or(api_types::MediaItemType::Movie);
    MediaItemSummary {
        id: model.id,
        item_type,
        parent_id: model.parent_id,
        index_number: model.index_number,
        parent_index_number: model.parent_index_number,
        title: model.title,
        year: model.year,
        primary_poster_path: model.primary_poster_path,
        match_status: str_to_match_status(&model.match_status),
        // Filled in by the listing handler, which reads genres for a whole
        // page in one query rather than one per row.
        genres: Vec::new(),
    }
}

pub fn media_file_to_api(model: media_files::Model) -> Result<MediaFile, ApiError> {
    let stereo_format = model.stereo_format.as_deref().map(str_to_stereo_format).transpose()?;
    Ok(MediaFile {
        id: model.id,
        media_item_id: model.media_item_id,
        path: model.path,
        is_primary: model.is_primary,
        container: model.container,
        video_codec: model.video_codec,
        audio_codec: model.audio_codec,
        width: model.width,
        height: model.height,
        bitrate_bps: model.bitrate_bps,
        duration_ms: model.duration_ms,
        size_bytes: model.size_bytes,
        stereo_format,
        file_modified_at: model.file_modified_at,
        created_at: model.created_at,
        updated_at: model.updated_at,
    })
}

pub fn field_value_to_api(model: metadata_field_values::Model) -> MetadataFieldValue {
    MetadataFieldValue {
        id: model.id,
        media_item_id: model.media_item_id,
        field_name: model.field_name,
        value: model.value,
        origin: str_to_field_origin(&model.origin),
        source_key: model.source_key,
        provider_match_id: model.provider_match_id,
        locked: model.locked,
        updated_by: model.updated_by,
        updated_at: model.updated_at,
    }
}

pub fn field_history_to_api(model: metadata_field_history::Model) -> MetadataFieldHistoryEntry {
    MetadataFieldHistoryEntry {
        id: model.id,
        media_item_id: model.media_item_id,
        field_name: model.field_name,
        change_kind: str_to_change_kind(&model.change_kind),
        old_value: model.old_value,
        new_value: model.new_value,
        source_key: model.source_key,
        changed_by: model.changed_by,
        changed_at: model.changed_at,
    }
}

pub fn skip_segment_to_api(model: skip_segments::Model) -> Result<SkipSegment, ApiError> {
    Ok(SkipSegment {
        id: model.id,
        media_item_id: model.media_item_id,
        segment_type: str_to_skip_segment_type(&model.segment_type)?,
        start_ms: model.start_ms,
        end_ms: model.end_ms,
        source: str_to_skip_segment_source(&model.source),
        confidence: model.confidence,
    })
}

pub fn user_to_api(model: users::Model) -> User {
    User {
        id: model.id,
        username: model.username,
        is_admin: model.is_admin,
        created_at: model.created_at,
    }
}

pub fn watch_state_to_api(model: watch_state::Model) -> WatchState {
    WatchState {
        user_id: model.user_id,
        media_item_id: model.media_item_id,
        playback_position_ms: model.playback_position_ms,
        watched: model.watched,
        watched_at: model.watched_at,
        last_played_at: model.last_played_at,
        completed_count: model.completed_count,
        status: str_to_watch_status(&model.status),
    }
}

/// The `metadata` crate's provider-facing `NormalizedMediaMetadata` (what's
/// actually serialized into `provider_matches.normalized_payload` — see
/// `media_scanner::pipeline::run_auto_match`) mapped into the wire shape
/// `api_types::NormalizedMediaMetadata`. The two are deliberately different
/// types (see both crates' doc comments); this is the seam between them for
/// anything read back out of storage for the correction UI.
pub fn metadata_normalized_to_api(m: metadata::NormalizedMediaMetadata) -> ApiNormalizedMetadata {
    let cast = m
        .cast()
        .map(|p| CastMember {
            name: p.name.clone(),
            character: match &p.role {
                metadata::PersonRole::Cast { character, .. } => character.clone(),
                _ => None,
            },
            order: match &p.role {
                metadata::PersonRole::Cast { order, .. } => *order,
                _ => None,
            },
            profile_image_url: p.profile_image_url.clone(),
        })
        .collect();
    let crew = m
        .crew()
        .map(|p| CrewMember {
            name: p.name.clone(),
            job: match &p.role {
                metadata::PersonRole::Crew { job, .. } => job.clone(),
                _ => String::new(),
            },
            department: match &p.role {
                metadata::PersonRole::Crew { department, .. } => department.clone(),
                _ => None,
            },
        })
        .collect();
    let artwork_urls = m
        .artwork
        .iter()
        .map(|a| NormalizedArtworkUrl {
            image_type: a.image_type,
            url: a.url.clone(),
            width: a.width,
            height: a.height,
        })
        .collect();
    let external_ids = m
        .external_ids
        .iter()
        .map(|e| ExternalIdRef {
            source_key: e.source_key.clone(),
            external_id: e.external_id.clone(),
        })
        .collect();

    ApiNormalizedMetadata {
        title: m.title,
        overview: m.overview,
        year: m.year,
        runtime_minutes: m.runtime_minutes,
        genres: m.genres,
        cast,
        crew,
        artwork_urls,
        external_ids,
    }
}

/// Deserializes `provider_matches.normalized_payload` back into the
/// `metadata` crate's shape — the form [`metadata::apply_metadata_to_storage`]
/// and [`metadata_normalized_to_api`] both expect.
pub fn decode_stored_normalized(
    model: &provider_matches::Model,
) -> Result<metadata::NormalizedMediaMetadata, ApiError> {
    serde_json::from_value(model.normalized_payload.clone())
        .map_err(|e| ApiError::Internal(format!("corrupt provider_matches.normalized_payload: {e}")))
}

pub fn provider_match_to_api(model: provider_matches::Model) -> Result<ProviderMatch, ApiError> {
    let decoded = decode_stored_normalized(&model)?;
    Ok(ProviderMatch {
        id: model.id,
        media_item_id: model.media_item_id,
        source_key: model.source_key,
        external_id: model.external_id,
        item_type: media_scanner::mapping::str_to_item_type(&model.item_type)
            .unwrap_or(api_types::MediaItemType::Movie),
        confidence: model.confidence,
        is_selected: model.is_selected,
        normalized: metadata_normalized_to_api(decoded),
        raw_payload: model.raw_payload,
        created_at: model.created_at,
    })
}

/// Ready for a `GET /libraries/{id}/scans` (scan job history) endpoint —
/// `api_types::ScanJob` and `storage::ScanJobRepository::list_scan_jobs`
/// both already exist, but the design doc's API surface only names
/// `POST /libraries/{id}/scan`, so no route calls this yet.
#[allow(dead_code)]
pub fn scan_job_to_api(model: scan_jobs::Model) -> api_types::ScanJob {
    api_types::ScanJob {
        id: model.id,
        library_id: model.library_id,
        status: str_to_scan_job_status(&model.status),
        items_found: model.items_found,
        items_created: model.items_created,
        items_updated: model.items_updated,
        items_failed: model.items_failed,
        started_at: model.started_at,
        finished_at: model.finished_at,
        error: model.error,
    }
}
