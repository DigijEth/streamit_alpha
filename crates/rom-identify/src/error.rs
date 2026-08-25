//! Failures that stop identification from running at all.
//!
//! Note what is deliberately absent: "this file is not a game we recognise".
//! That is an ordinary outcome, not an error, and it is carried by
//! [`crate::disc::DiscIdentity::Unidentified`]. A ROM the server cannot name
//! still has to appear in the library and still has to stream, so the only
//! things that reach this type are conditions where the caller genuinely
//! could not be served: the file would not open, or the read failed.
//!
//! Malformed disc structure is likewise not an error at the crate's top-level
//! entry points. It is surfaced as an [`Error::Iso9660`] only by the low-level
//! [`crate::iso9660`] API, whose callers asked for the structure specifically;
//! [`crate::identify_disc`] converts it into an unidentified result.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The file could not be opened or its metadata could not be read. Carries
    /// the path because a scan walks thousands of files and "permission
    /// denied" without a name is not actionable.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A read against an already-open source failed. Separate from
    /// [`Error::Io`] because the reader-based entry points work over anything
    /// `Read + Seek` and have no path to report; [`crate::identify_disc`]
    /// upgrades this to [`Error::Io`] once it can attach one.
    #[error("read failed: {0}")]
    Read(#[source] std::io::Error),

    /// The ISO 9660 structures were present but inconsistent — a volume
    /// descriptor with the wrong signature, a directory record claiming more
    /// bytes than its sector holds, an image cut short mid-structure.
    #[error("ISO 9660: {detail}")]
    Iso9660 { detail: String },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn iso(detail: impl Into<String>) -> Self {
        Error::Iso9660 {
            detail: detail.into(),
        }
    }
}

/// Convenience alias; every fallible entry point in this crate uses it.
pub type Result<T> = std::result::Result<T, Error>;
