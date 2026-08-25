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

    /// A ROM file that genuinely could not be read. Failing to *identify* a
    /// ROM is never an error — an unidentified ROM is stored with its
    /// cleaned filename and `identified = false` — so this variant only
    /// carries an I/O failure on the file itself, which is the same failure
    /// [`ScannerError::Probe`] represents for video.
    #[error("failed to read `{path}` while identifying it as a ROM: {source}")]
    RomIdentify {
        path: PathBuf,
        #[source]
        source: rom_identify::Error,
    },

    /// ROM identification hashes the whole file and so runs on the blocking
    /// pool. This is the pool itself failing to return the result — a panic
    /// inside the identification pass, or a runtime shutting down mid-scan.
    #[error("identification of `{path}` did not complete: {source}")]
    BlockingTask {
        path: PathBuf,
        #[source]
        source: tokio::task::JoinError,
    },

    #[error("library {0} not found")]
    LibraryNotFound(Uuid),
}

pub type Result<T> = std::result::Result<T, ScannerError>;
