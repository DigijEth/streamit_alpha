//! Extracts a short audio clip from an episode's video file via `ffmpeg`,
//! shelled out to exactly like every other ffmpeg call in this workspace
//! (`transcode::ffmpeg_path`, per PHASE1_DESIGN.md's locked "never linked
//! in-process" decision). The clip is what [`crate::fingerprint`] hands to
//! `fpcalc`.
//!
//! Downsampled to mono/11025Hz because fingerprinting only needs enough
//! signal for Chromaprint to work with, not full-fidelity audio — this also
//! keeps the intermediate WAV files small for what's meant to be a cheap
//! background job.

use std::path::{Path, PathBuf};
use std::process::Stdio;


use transcode::ffmpeg_path;

use crate::error::{MediaAnalysisError, Result};

/// Which slice of an episode's audio to pull for fingerprinting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioWindow {
    /// The first `duration_secs` of the file — where an intro or a
    /// "previously on..." recap lives.
    FromStart { duration_secs: f64 },
    /// The last `duration_secs` of a file whose total duration is
    /// `total_duration_secs` — where the end-credits live.
    FromEnd {
        duration_secs: f64,
        total_duration_secs: f64,
    },
}

impl AudioWindow {
    /// Offset from the start of the file, in seconds, where this window begins.
    pub fn start_secs(&self) -> f64 {
        match *self {
            AudioWindow::FromStart { .. } => 0.0,
            AudioWindow::FromEnd {
                duration_secs,
                total_duration_secs,
            } => (total_duration_secs - duration_secs).max(0.0),
        }
    }

    pub fn duration_secs(&self) -> f64 {
        match *self {
            AudioWindow::FromStart { duration_secs }
            | AudioWindow::FromEnd { duration_secs, .. } => duration_secs,
        }
    }
}

/// Extracts a mono, 11025Hz WAV clip of `window` from `input`'s audio track
/// into `output` via `ffmpeg`. Located via `FFMPEG_PATH`, falling back to
/// `"ffmpeg"` on `PATH` — same resolution as every other `transcode`
/// ffmpeg invocation.
pub async fn extract_audio_window(input: &Path, output: &Path, window: AudioWindow) -> Result<()> {
    let ffmpeg = ffmpeg_path();

    let start = window.start_secs();
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-nostats".into()];
    if start > 0.0 {
        args.push("-ss".into());
        args.push(format!("{start:.3}"));
    }
    args.push("-i".into());
    args.push(input.to_string_lossy().into_owned());
    args.push("-t".into());
    args.push(format!("{:.3}", window.duration_secs()));
    // -vn: drop video entirely, we only want the audio track. Mono/11025Hz
    // is plenty for Chromaprint and keeps the intermediate file tiny.
    args.push("-vn".into());
    args.push("-ac".into());
    args.push("1".into());
    args.push("-ar".into());
    args.push("11025".into());
    args.push("-f".into());
    args.push("wav".into());
    args.push(output.to_string_lossy().into_owned());

    let result = transcode::command(&ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await;

    let output_result = match result {
        Ok(o) => o,
        Err(source) => {
            return Err(MediaAnalysisError::Spawn {
                binary: ffmpeg,
                source,
            })
        }
    };

    if !output_result.status.success() {
        return Err(MediaAnalysisError::ExtractionFailed {
            path: input.to_path_buf(),
            stderr: String::from_utf8_lossy(&output_result.stderr).into_owned(),
        });
    }

    Ok(())
}

/// Builds a scratch-file path for an extracted audio window under
/// `work_dir`, named so concurrent windows for the same episode (start vs.
/// end) never collide.
pub fn scratch_wav_path(work_dir: &Path, media_item_id: uuid::Uuid, label: &str) -> PathBuf {
    work_dir.join(format!("{media_item_id}-{label}.wav"))
}
