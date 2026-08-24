//! Error type for the `media-analysis` crate.
//!
//! Note what this type is *not* used for: a failed/low-confidence
//! intro-credits-recap detection or trickplay generation is never an
//! `Err` — those are best-effort background jobs (PHASE1_DESIGN.md), so
//! their public functions return `Ok(None)`/an empty `Vec` instead. This
//! error type only covers genuinely exceptional conditions (a caller-level
//! plumbing problem, a storage-write failure) that should surface rather
//! than be silently swallowed.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum MediaAnalysisError {
    /// The `ffmpeg`/`fpcalc` binary itself could not be spawned (not
    /// found, no permission, etc). Distinct from a successfully-spawned
    /// process that exits non-zero.
    #[error("failed to launch `{binary}`: {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },

    /// `ffmpeg` ran but exited with a failure status while extracting an
    /// audio window.
    #[error("ffmpeg audio extraction exited with a failure status for `{path}`: {stderr}")]
    ExtractionFailed { path: PathBuf, stderr: String },

    /// `ffmpeg` ran but exited with a failure status while building a
    /// trickplay sprite sheet.
    #[error("ffmpeg trickplay sprite generation exited with a failure status for `{path}`: {stderr}")]
    SpriteGenerationFailed { path: PathBuf, stderr: String },

    /// `fpcalc` ran but exited with a failure status.
    #[error("fpcalc exited with a failure status for `{path}`: {stderr}")]
    FingerprintFailed { path: PathBuf, stderr: String },

    /// `fpcalc`'s stdout (requested as `-json`) wasn't the shape expected.
    #[error("failed to parse fpcalc JSON output for `{path}`: {source}")]
    ParseFingerprint {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error(transparent)]
    Probe(#[from] transcode::TranscodeError),

    #[error(transparent)]
    Storage(#[from] storage::StorageError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = MediaAnalysisError> = std::result::Result<T, E>;
