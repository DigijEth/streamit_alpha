//! Error type for the `transcode` crate.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum TranscodeError {
    /// The `ffmpeg`/`ffprobe` binary itself could not be spawned (not found,
    /// no permission, etc). Distinct from a successfully-spawned process
    /// that exits non-zero.
    #[error("failed to launch `{binary}` (checked FFMPEG_PATH/FFPROBE_PATH env vars, then PATH): {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },

    /// `ffprobe` ran but exited with a failure status (e.g. unreadable/
    /// corrupt file, unsupported container).
    #[error("ffprobe exited with a failure status for `{path}`: {stderr}")]
    ProbeFailed { path: PathBuf, stderr: String },

    /// `ffprobe`'s stdout wasn't the JSON shape we expected.
    #[error("failed to parse ffprobe JSON output: {0}")]
    ParseOutput(#[from] serde_json::Error),

    /// `ffmpeg` ran but exited with a failure status.
    #[error("ffmpeg exited with a failure status (code {code:?}): {stderr}")]
    TranscodeFailed {
        code: Option<i32>,
        stderr: String,
    },

    /// Any other I/O failure talking to a spawned child process (piping
    /// stdout/stderr, waiting, killing).
    #[error("io error communicating with transcode subprocess: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = TranscodeError> = std::result::Result<T, E>;
