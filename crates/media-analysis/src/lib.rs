//! Intro/credits/recap detection (Chromaprint fingerprinting via `fpcalc`)
//! and trickplay scrub-bar thumbnail generation, per PHASE1_DESIGN.md's
//! "Streaming-service playback features".
//!
//! Both features are **best-effort background jobs**: a failed or
//! low-confidence detection/generation leaves the item with no
//! `skip_segments`/`trickplay_sprites` row rather than surfacing an error
//! that would block a scan or a caller's job queue. Genuine plumbing
//! failures (a storage write erroring, a scratch directory that can't be
//! created) still propagate as `Err` — see [`error::MediaAnalysisError`]'s
//! doc comment for exactly where that line is drawn.
//!
//! Like `transcode`, this crate never links `ffmpeg`/libav in-process — it
//! shells out to `ffmpeg` (via `transcode::ffmpeg_path`) and to the
//! external `fpcalc` (Chromaprint CLI) binary, per the locked
//! PHASE1_DESIGN.md decisions.
//!
//! - [`audio`] / [`fingerprint`] — extract an episode's audio window with
//!   `ffmpeg`, fingerprint it with `fpcalc`.
//! - [`correlate`] — cross-correlates two fingerprints to find a repeated
//!   segment (the shared primitive behind intro/credits/recap detection).
//! - [`skip_segments`] — orchestrates the above across a season's episodes
//!   and writes results to `skip_segments` via `storage`.
//! - [`trickplay`] — generates a tiled sprite sheet via `ffmpeg` and
//!   records its layout in `trickplay_sprites` via `storage`.

mod audio;
mod correlate;
mod error;
mod fingerprint;
mod skip_segments;
mod trickplay;

pub use audio::{extract_audio_window, scratch_wav_path, AudioWindow};
pub use correlate::{find_repeated_segment, PairwiseMatch};
pub use error::{MediaAnalysisError, Result};
pub use fingerprint::{fingerprint_file, fpcalc_path, Fingerprint};
pub use skip_segments::{analyze_season, analyze_season_by_id, EpisodeInput, SkipAnalysisOutcome};
pub use trickplay::{
    generate_and_record_trickplay, generate_trickplay_sheet, TrickplayConfig, TrickplaySheet,
};
