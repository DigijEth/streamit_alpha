//! `ffmpeg`/`ffprobe` subprocess wrapper, profiles, progress parsing, and
//! the direct-play-vs-transcode decision.
//!
//! Per the locked decision in `docs/PHASE1_DESIGN.md` ("FFmpeg/ffprobe:
//! shelled out to as external subprocesses, never linked in-process —
//! `ffmpeg-next`/libav bindings rejected"), every operation in this crate
//! shells out to the external `ffmpeg`/`ffprobe` binaries via
//! `tokio::process::Command`. Nothing in this crate links libav*.
//!
//! Binaries are located via the `FFMPEG_PATH`/`FFPROBE_PATH` env vars,
//! falling back to `"ffmpeg"`/`"ffprobe"` resolved on `PATH` (see
//! [`binary`]).
//!
//! Four pieces, matching the crate's role in the workspace
//! (`media-scanner` depends on this crate for `probe`; `streaming` depends
//! on it for the rest):
//!
//! - [`probe()`] — the clean public entry point `media-scanner` calls for
//!   every discovered file, returning a [`MediaProbe`].
//! - [`TranscodeProfile`] — codec/bitrate/resolution presets.
//! - [`TranscodeJob`] — spawns `ffmpeg` for a profile and streams
//!   `-progress pipe:1` updates over a `watch` channel.
//! - [`DirectPlayDecision`] — given a probe and a client's capabilities,
//!   decide whether to stream the source as-is or transcode it (and with
//!   which profile).

mod binary;
mod decision;
mod error;
mod hwdetect;
mod job;
mod probe;
mod profile;

pub use binary::{command, ffmpeg_path, ffprobe_path};
pub use decision::{ClientCapabilities, DirectPlayDecision};
pub use error::{Result, TranscodeError};
pub use job::{ProgressStatus, TranscodeJob, TranscodeProgress};
pub use probe::{probe, AudioTrack, MediaProbe, SubtitleTrack};
pub use hwdetect::{available_hw_encoders, best_hw_encoder_for};
pub use profile::{AudioCodec, HwAccel, OutputContainer, TranscodeProfile, VideoCodec};
