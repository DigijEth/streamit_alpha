//! Runtime detection of which hardware video encoders this machine can
//! actually use.
//!
//! Exists because "Auto" in the server's streaming settings has to mean
//! *"pick the best encoder for this machine"* — not "guess a backend and
//! hope", and not "silently give up and encode in software". Both of those
//! are wrong in opposite directions: naming an encoder the box doesn't have
//! makes ffmpeg fail the whole transcode, while defaulting to software
//! throws away the hardware the user turned the setting on to use.
//!
//! So we ask ffmpeg itself. `ffmpeg -hide_banner -encoders` lists every
//! encoder the binary was actually built with, which is authoritative for
//! "would this `-c:v` name be accepted". Note the real limitation, stated
//! plainly rather than papered over: that list reflects **build-time**
//! support, not whether the GPU/driver is present and working right now.
//! An ffmpeg built with NVENC on a machine with no NVIDIA card still lists
//! `h264_nvenc`. Catching that needs an actual encode attempt, so
//! [`probe_encoder`] does exactly that — a sub-second encode of two
//! synthetic frames to a null sink — and only encoders that survive it are
//! offered. Detection runs once per process and is cached.

use std::collections::HashSet;
use std::process::Stdio;

use tokio::sync::OnceCell;

use crate::binary::ffmpeg_path;
use crate::profile::{HwAccel, VideoCodec};

/// Preference order per platform, best first.
///
/// Windows: NVENC (NVIDIA) and QSV (Intel) are both mature and clearly beat
/// AMF, which is last only because it has historically been the fussiest of
/// the three about driver versions.
///
/// Linux: the vendor-specific encoders first, then VAAPI as the broad
/// cross-vendor fallback, then V4L2 M2M for ARM SBCs (Raspberry Pi and
/// friends) — relevant since an ARM64 Linux server build is on the roadmap.
///
/// macOS: VideoToolbox is the only one that exists.
fn preference_order() -> &'static [HwAccel] {
    #[cfg(target_os = "windows")]
    {
        &[HwAccel::Nvenc, HwAccel::Qsv, HwAccel::Amf]
    }
    #[cfg(target_os = "macos")]
    {
        &[HwAccel::VideoToolbox]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[HwAccel::Nvenc, HwAccel::Qsv, HwAccel::Vaapi, HwAccel::V4l2m2m]
    }
}

static DETECTED: OnceCell<Vec<HwAccel>> = OnceCell::const_new();

/// Every hardware backend this machine can really encode with, best first.
/// Empty means software encoding is the only option. Cached after the first
/// call — the probes below cost a few hundred milliseconds and the answer
/// cannot change without the process restarting anyway.
pub async fn available_hw_encoders() -> &'static [HwAccel] {
    DETECTED.get_or_init(detect).await.as_slice()
}

/// The best hardware encoder available for `codec`, or `None` when there is
/// none and software encoding should be used. This is what the settings
/// page's "Auto" resolves to.
pub async fn best_hw_encoder_for(codec: VideoCodec) -> Option<HwAccel> {
    available_hw_encoders()
        .await
        .iter()
        .copied()
        .find(|hw| hw.encoder_for(codec).is_some())
}

async fn detect() -> Vec<HwAccel> {
    let built_in = match list_built_in_encoders().await {
        Some(set) => set,
        None => {
            tracing::warn!("couldn't list ffmpeg encoders; assuming software-only encoding");
            return Vec::new();
        }
    };

    let mut usable = Vec::new();
    for hw in preference_order() {
        // H.264 is the probe codec on purpose: every one of these backends
        // supports it if it supports anything, so it is the cheapest single
        // question that distinguishes "this backend works" from "this
        // backend was compiled in but has no hardware behind it".
        let Some(encoder) = hw.encoder_for(VideoCodec::H264) else {
            continue;
        };
        if !built_in.contains(encoder) {
            continue;
        }
        if probe_encoder(encoder).await {
            usable.push(*hw);
        } else {
            tracing::debug!(encoder, "hardware encoder is built in but not usable on this machine");
        }
    }

    if usable.is_empty() {
        tracing::info!("no usable hardware video encoder detected; transcodes will use software encoding");
    } else {
        tracing::info!(?usable, "detected usable hardware video encoders");
    }
    usable
}

/// Encoder names from `ffmpeg -encoders`. `None` if ffmpeg could not be run
/// at all (missing binary, permissions) — deliberately distinct from "ran
/// and found none", which is an empty set.
async fn list_built_in_encoders() -> Option<HashSet<String>> {
    let output = crate::binary::command(&ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-encoders"])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;

    Some(parse_encoder_names(&String::from_utf8_lossy(&output.stdout)))
}

/// Pulls the encoder-name column out of `ffmpeg -encoders` output. Lines
/// look like ` V....D h264_nvenc  NVIDIA NVENC H.264 encoder`: a flags
/// blob, the name, then a human description.
fn parse_encoder_names(stdout: &str) -> HashSet<String> {
    stdout
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(str::to_string)
        .collect()
}

/// Whether `encoder` can actually encode on this machine right now, by
/// encoding two frames of generated test video and throwing them away.
/// This is the step that catches "compiled in, but no GPU/driver here",
/// which the encoder list alone cannot.
async fn probe_encoder(encoder: &str) -> bool {
    let null_sink = if cfg!(target_os = "windows") { "NUL" } else { "/dev/null" };

    crate::binary::command(&ffmpeg_path())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=256x144:rate=25",
            "-frames:v",
            "2",
            "-c:v",
            encoder,
            "-f",
            "null",
            null_sink,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_list_parsing_picks_the_name_column() {
        let sample = concat!(
            " V....D h264_nvenc           NVIDIA NVENC H.264 encoder\n",
            " V....D h264_qsv             H.264 (Intel Quick Sync Video)\n",
            " A....D aac                  AAC (Advanced Audio Coding)\n",
        );
        let names = parse_encoder_names(sample);
        assert!(names.contains("h264_nvenc"));
        assert!(names.contains("h264_qsv"));
        assert!(names.contains("aac"));
        assert!(!names.contains("h264_amf"));
    }

    /// Preference order must only contain backends that actually have an
    /// H.264 encoder, since that is the codec `detect` probes with — a
    /// backend without one would be silently skipped forever.
    #[test]
    fn every_preferred_backend_can_encode_h264() {
        for hw in preference_order() {
            assert!(
                hw.encoder_for(VideoCodec::H264).is_some(),
                "{hw:?} is in the preference order but has no H.264 encoder"
            );
        }
    }
}
