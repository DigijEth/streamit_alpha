//! Fingerprints an audio clip via the external `fpcalc` (Chromaprint CLI)
//! binary, shelled out to, per the locked PHASE1_DESIGN.md decision
//! ("Intro/credits/recap detection via audio fingerprinting, shelled out to
//! `fpcalc`... not a Rust-native fingerprinting implementation"). Mirrors
//! `transcode::binary`'s `FFMPEG_PATH`/`FFPROBE_PATH` resolution pattern for
//! `FPCALC_PATH`.

use std::env;
use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;

use crate::error::{MediaAnalysisError, Result};

const FPCALC_ENV_VAR: &str = "FPCALC_PATH";

/// Resolve the `fpcalc` binary path: `FPCALC_PATH` env var if set and
/// non-empty, else the literal `"fpcalc"` (resolved via `PATH` at spawn
/// time) — same pattern as `transcode::ffmpeg_path`/`ffprobe_path`.
pub fn fpcalc_path() -> String {
    match env::var(FPCALC_ENV_VAR) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => "fpcalc".to_string(),
    }
}

/// A Chromaprint raw fingerprint: one `u32` per ~1/8s chroma frame (exact
/// rate depends on Chromaprint's internal algorithm, which is why
/// [`Fingerprint::ms_per_item`] derives the per-item duration from fpcalc's
/// own reported `duration` rather than assuming a fixed constant).
#[derive(Debug, Clone, PartialEq)]
pub struct Fingerprint {
    pub duration_ms: i64,
    pub items: Vec<u32>,
}

impl Fingerprint {
    /// Milliseconds represented by each fingerprint item, derived from the
    /// clip's actual decoded duration divided by item count (`0.0` for an
    /// empty fingerprint — callers should treat that as "unusable").
    pub fn ms_per_item(&self) -> f64 {
        if self.items.is_empty() {
            0.0
        } else {
            self.duration_ms as f64 / self.items.len() as f64
        }
    }
}

/// fpcalc's `-json` output shape, requested with `-raw` so `fingerprint` is
/// the uncompressed per-frame integer array (needed for the cross-item
/// Hamming-distance comparisons in [`crate::correlate`]) rather than the
/// default base64-encoded compressed fingerprint meant for AcoustID lookups.
#[derive(Debug, Deserialize)]
struct RawFpcalcOutput {
    duration: f64,
    fingerprint: Vec<i64>,
}

/// Fingerprints `path` (expected to be a short, already-extracted audio
/// clip — see [`crate::audio::extract_audio_window`]) via `fpcalc -raw
/// -json`. `-length 600` is passed so fpcalc never truncates a clip shorter
/// than its own default 120s analysis window.
pub async fn fingerprint_file(path: &Path) -> Result<Fingerprint> {
    let fpcalc = fpcalc_path();

    let spawn_result = transcode::command(&fpcalc)
        .args(["-raw", "-json", "-length", "600"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .await;

    let output = match spawn_result {
        Ok(o) => o,
        Err(source) => {
            return Err(MediaAnalysisError::Spawn {
                binary: fpcalc,
                source,
            })
        }
    };

    if !output.status.success() {
        return Err(MediaAnalysisError::FingerprintFailed {
            path: path.to_path_buf(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    let raw: RawFpcalcOutput =
        serde_json::from_slice(&output.stdout).map_err(|source| MediaAnalysisError::ParseFingerprint {
            path: path.to_path_buf(),
            source,
        })?;

    Ok(Fingerprint {
        duration_ms: (raw.duration * 1000.0).round() as i64,
        // fpcalc's raw items are signed 32-bit ints that are really bit
        // patterns (Chromaprint subfingerprints) — reinterpret as u32 so
        // XOR/count_ones popcount comparisons in `correlate` are well-defined.
        items: raw.fingerprint.into_iter().map(|v| v as u32).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ms_per_item_derives_from_reported_duration() {
        let fp = Fingerprint {
            duration_ms: 12_000,
            items: vec![0; 96],
        };
        assert!((fp.ms_per_item() - 125.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ms_per_item_is_zero_for_empty_fingerprint() {
        let fp = Fingerprint {
            duration_ms: 12_000,
            items: vec![],
        };
        assert_eq!(fp.ms_per_item(), 0.0);
    }

    #[test]
    fn parses_fpcalc_json_shape() {
        let raw: RawFpcalcOutput =
            serde_json::from_str(r#"{"duration": 3.5, "fingerprint": [1, -1, 2147483647]}"#)
                .unwrap();
        assert_eq!(raw.duration, 3.5);
        assert_eq!(raw.fingerprint, vec![1, -1, 2147483647]);
    }
}
