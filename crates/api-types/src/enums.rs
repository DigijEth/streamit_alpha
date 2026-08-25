//! Enum-like values shared across DTOs. These mirror CHECK-constrained TEXT
//! columns in `storage` (see PHASE1_DESIGN.md "Data model").

use serde::{Deserialize, Serialize};

/// `media_items.item_type` — polymorphic base row for movie/show/season/episode,
/// plus `libraries.item_type`'s `Game` (Movie/Show/Game are the three
/// top-level library-content kinds; `Season`/`Episode` only ever apply under
/// a `Show`, never a `Game` — there's no season/episode structure for a ROM).
/// A `Game` library is creatable/configurable like any other (name + root
/// paths) as of the migration that widened `libraries.item_type`'s CHECK
/// constraint; actually scanning ROM files into `media_items` rows and
/// matching game metadata is deferred to a future emulation-focused phase,
/// so no `media_items` row will carry `Game` yet in practice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaItemType {
    Movie,
    Show,
    Season,
    Episode,
    Game,
}

/// `media_items.match_status` — drives the review-queue computed view
/// (`WHERE match_status IN ('unmatched','needs_review')`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchStatus {
    Unmatched,
    NeedsReview,
    Matched,
}

/// `watch_state.status` — user-settable, or inferred `Abandoned` after a
/// configurable idle period below completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchStatus {
    InProgress,
    Completed,
    Abandoned,
}

/// `skip_segments.segment_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipSegmentType {
    Intro,
    Credits,
    Recap,
}

/// `skip_segments.source` — auto-detection never overwrites a user-set segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipSegmentSource {
    AutoDetected,
    User,
}

/// `metadata_field_values.source` kind — whether a field's current value came
/// from a provider match or a direct manual edit. The provider identity
/// itself is the free-form `metadata_sources.key` (see [`crate::metadata::MetadataSourceKind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValueOrigin {
    Provider,
    Manual,
}

/// `metadata_field_history.change_kind` — includes the
/// `'rescan_skipped_locked'` audit entry called out in the design doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldChangeKind {
    Created,
    Updated,
    ManualOverride,
    Locked,
    Unlocked,
    RescanSkippedLocked,
}

/// `artwork.image_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkType {
    Poster,
    Backdrop,
    Thumb,
    Banner,
    Logo,
}

/// `subtitles.origin` — embedded/sidecar/downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleOrigin {
    Embedded,
    Sidecar,
    Downloaded,
}

/// `scan_jobs.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanJobStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

/// `scan_job_items.outcome` — per-item scan result, including the
/// `'skipped_locked'` field-write outcome from the correction workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanJobItemOutcome {
    Created,
    Updated,
    Unchanged,
    Matched,
    NeedsReview,
    SkippedLocked,
    Failed,
}

/// `media_files.stereo_format` — best-effort 3D stereo-packing
/// auto-detected from the release filename (see
/// `media_scanner::filename::detect_stereo_format`). `None`/`NULL` means
/// "not (detected as) 3D", so unlike the other CHECK-constrained columns
/// this crate mirrors as an enum, there's no "unknown"/default variant here
/// — the whole enum is wrapped in `Option` wherever it's used instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StereoFormat {
    /// Full side-by-side: each eye's frame is squeezed to half width, both
    /// packed side by side at the container's full resolution.
    Sbs,
    /// Half side-by-side: same layout as `Sbs`, but explicitly called out by
    /// the release name as half-resolution-per-eye — the common Scene/3D-rip
    /// naming convention (`.HSBS.`, `.Half-SBS.`, `.Half.SBS.`).
    Hsbs,
    /// Over-under: the eyes are stacked VERTICALLY — left on top, right
    /// beneath. Also called top-and-bottom. Cropping it like a side-by-side
    /// frame gives each eye half of both images, so it needs a variant of its
    /// own rather than reusing `Sbs`.
    Ou,
    /// Half over-under: same layout as `Ou`, called out by the release name as
    /// half-resolution-per-eye (`.HOU.`, `.Half-OU.`, `.Half.OU.`).
    Hou,
}

impl StereoFormat {
    /// True when the eyes are stacked vertically, so a player crops by height
    /// instead of by width.
    pub fn is_over_under(self) -> bool {
        matches!(self, StereoFormat::Ou | StereoFormat::Hou)
    }
}

/// `linked_accounts.service` — YouTube/Twitch account linking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkedAccountService {
    Youtube,
    Twitch,
}
