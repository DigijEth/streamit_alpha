//! Crate-local error type for the scan pipeline.

use std::path::PathBuf;

use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ScannerError {
    #[error(transparent)]
    Storage(#[from] storage::StorageError),

    /// A provider's `search()` failing is handled inline (logged, that
    /// provider's candidates just don't contribute) — this variant is for
    /// the rarer case of a `metadata`-crate error surfacing somewhere that
    /// can't be shrugged off the same way.
    #[error(transparent)]
    Metadata(#[from] metadata::MetadataError),

    #[error("failed to probe `{path}`: {source}")]
    Probe {
        path: PathBuf,
        #[source]
        source: transcode::TranscodeError,
    },

    #[error("library {0} not found")]
    LibraryNotFound(Uuid),
}

pub type Result<T> = std::result::Result<T, ScannerError>;
