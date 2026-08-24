//! Direct-play vs. transcode decision.
//!
//! Called from the `streaming` crate's `POST /playback/sessions` handling
//! (see `PHASE1_DESIGN.md`'s HTTP API surface) once a client announces what
//! it can play natively.

use serde::{Deserialize, Serialize};

use crate::probe::MediaProbe;
use crate::profile::{AudioCodec, OutputContainer, TranscodeProfile, VideoCodec};

/// What a requesting client (browser, TV app, mobile app, ...) says it can
/// play natively. Built by the `streaming` crate from the client's
/// capability announcement on `POST /playback/sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    pub supported_video_codecs: Vec<VideoCodec>,
    pub supported_audio_codecs: Vec<AudioCodec>,
    /// Container/format tokens the client can play directly, e.g.
    /// `["mp4", "mov"]`, compared against [`MediaProbe::container_tokens`].
    pub supported_containers: Vec<String>,
    pub max_width: Option<i32>,
    pub max_height: Option<i32>,
    pub max_bitrate_kbps: Option<i64>,
}

impl ClientCapabilities {
    /// Convenience default for a browser with broad, modern codec support —
    /// a reasonable starting point for tests and quick local play.
    pub fn broadly_compatible() -> Self {
        ClientCapabilities {
            supported_video_codecs: vec![VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Vp9],
            supported_audio_codecs: vec![AudioCodec::Aac, AudioCodec::Opus, AudioCodec::Mp3],
            supported_containers: vec!["mp4".to_string(), "webm".to_string()],
            max_width: Some(3840),
            max_height: Some(2160),
            max_bitrate_kbps: Some(20_000),
        }
    }
}

/// Outcome of evaluating a file against a client's capabilities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DirectPlayDecision {
    /// Stream the source file byte-for-byte (HTTP range requests) — no
    /// `ffmpeg` process involved.
    DirectPlay,
    /// The source needs to go through `TranscodeJob` first, using this
    /// profile.
    Transcode(TranscodeProfile),
}

impl DirectPlayDecision {
    /// Decide whether `probe` can be streamed to a client with `caps`
    /// as-is, or needs transcoding — and if so, with which profile.
    pub fn evaluate(probe: &MediaProbe, caps: &ClientCapabilities) -> Self {
        if Self::is_directly_playable(probe, caps) {
            return DirectPlayDecision::DirectPlay;
        }

        DirectPlayDecision::Transcode(Self::pick_profile(probe, caps))
    }

    fn is_directly_playable(probe: &MediaProbe, caps: &ClientCapabilities) -> bool {
        let container_ok = probe
            .container_tokens()
            .iter()
            .any(|token| caps.supported_containers.iter().any(|c| c == token));
        if !container_ok {
            return false;
        }

        let video_ok = match probe.video_codec.as_deref().and_then(VideoCodec::from_ffprobe_name) {
            Some(codec) => caps.supported_video_codecs.contains(&codec),
            // No video stream (audio-only) or an unrecognized codec — treat
            // "no video at all" as fine, an unrecognized codec as not.
            None => probe.video_codec.is_none(),
        };
        if !video_ok {
            return false;
        }

        let audio_ok = match probe.audio_codec.as_deref().and_then(AudioCodec::from_ffprobe_name) {
            Some(codec) => caps.supported_audio_codecs.contains(&codec),
            None => probe.audio_codec.is_none(),
        };
        if !audio_ok {
            return false;
        }

        if let (Some(max_w), Some(w)) = (caps.max_width, probe.width) {
            if w > max_w {
                return false;
            }
        }
        if let (Some(max_h), Some(h)) = (caps.max_height, probe.height) {
            if h > max_h {
                return false;
            }
        }
        if let (Some(max_bitrate), Some(bitrate)) = (caps.max_bitrate_kbps, probe.bitrate_kbps) {
            if bitrate > max_bitrate {
                return false;
            }
        }

        true
    }

    /// Pick the best-fitting preset: the highest-resolution preset whose
    /// dimensions fit within both the source's own resolution (no point
    /// upscaling) and the client's stated max, using a codec pair the
    /// client actually supports (falling back to the universally-compatible
    /// H.264/AAC pair if the client's list is empty or exotic).
    fn pick_profile(probe: &MediaProbe, caps: &ClientCapabilities) -> TranscodeProfile {
        let video_codec = caps
            .supported_video_codecs
            .iter()
            .find(|c| **c != VideoCodec::Copy)
            .copied()
            .unwrap_or(VideoCodec::H264);
        let audio_codec = caps
            .supported_audio_codecs
            .iter()
            .find(|c| **c != AudioCodec::Copy)
            .copied()
            .unwrap_or(AudioCodec::Aac);

        let source_width = probe.width;
        let source_height = probe.height;

        let mut chosen = TranscodeProfile::presets()
            .into_iter()
            .find(|preset| fits(preset.max_width, caps.max_width, source_width) && fits(preset.max_height, caps.max_height, source_height))
            .unwrap_or_else(TranscodeProfile::preset_360p);

        chosen.video_codec = video_codec;
        chosen.audio_codec = audio_codec;
        chosen.container = OutputContainer::Hls;
        chosen
    }
}

/// Whether a preset's dimension is small enough to fit both an optional
/// client cap and an optional source dimension (upscaling never helps).
fn fits(preset_dim: Option<i32>, client_max: Option<i32>, source_dim: Option<i32>) -> bool {
    let Some(preset_dim) = preset_dim else {
        return true;
    };
    if let Some(client_max) = client_max {
        if preset_dim > client_max {
            return false;
        }
    }
    if let Some(source_dim) = source_dim {
        if preset_dim > source_dim {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_probe(container: &str, video: &str, audio: &str, width: i32, height: i32, bitrate_kbps: i64) -> MediaProbe {
        MediaProbe {
            path: PathBuf::from("/movies/x.mkv"),
            container: Some(container.to_string()),
            video_codec: Some(video.to_string()),
            audio_codec: Some(audio.to_string()),
            width: Some(width),
            height: Some(height),
            duration_ms: Some(3_600_000),
            bitrate_kbps: Some(bitrate_kbps),
            audio_tracks: vec![],
            subtitle_tracks: vec![],
        }
    }

    #[test]
    fn direct_play_when_fully_compatible() {
        let probe = sample_probe("mp4,m4a", "h264", "aac", 1920, 1080, 8000);
        let caps = ClientCapabilities::broadly_compatible();
        assert_eq!(DirectPlayDecision::evaluate(&probe, &caps), DirectPlayDecision::DirectPlay);
    }

    #[test]
    fn transcodes_when_codec_unsupported() {
        let probe = sample_probe("mp4", "hevc", "ac3", 1920, 1080, 8000);
        let caps = ClientCapabilities {
            supported_video_codecs: vec![VideoCodec::H264],
            supported_audio_codecs: vec![AudioCodec::Aac],
            supported_containers: vec!["mp4".to_string()],
            max_width: Some(1920),
            max_height: Some(1080),
            max_bitrate_kbps: Some(10_000),
        };
        match DirectPlayDecision::evaluate(&probe, &caps) {
            DirectPlayDecision::Transcode(profile) => {
                assert_eq!(profile.video_codec, VideoCodec::H264);
                assert_eq!(profile.audio_codec, AudioCodec::Aac);
            }
            DirectPlayDecision::DirectPlay => panic!("expected transcode"),
        }
    }

    #[test]
    fn transcodes_and_downscales_when_over_resolution_cap() {
        let probe = sample_probe("mp4", "h264", "aac", 3840, 2160, 15000);
        let caps = ClientCapabilities {
            supported_video_codecs: vec![VideoCodec::H264],
            supported_audio_codecs: vec![AudioCodec::Aac],
            supported_containers: vec!["mp4".to_string()],
            max_width: Some(1280),
            max_height: Some(720),
            max_bitrate_kbps: Some(20_000),
        };
        match DirectPlayDecision::evaluate(&probe, &caps) {
            DirectPlayDecision::Transcode(profile) => {
                assert_eq!(profile.max_width, Some(1280));
                assert_eq!(profile.max_height, Some(720));
            }
            DirectPlayDecision::DirectPlay => panic!("expected transcode"),
        }
    }

    /// The capability set StreamIt's own native desktop player announces
    /// (mirrors `api_types::ClientPlaybackCapabilities::native_desktop`,
    /// which is the wire-level source of truth; kept in sync by
    /// `native_desktop_caps_direct_play_common_containers` below covering
    /// the cases that actually matter).
    fn native_desktop_caps() -> ClientCapabilities {
        ClientCapabilities {
            supported_video_codecs: vec![VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Vp9, VideoCodec::Av1],
            supported_audio_codecs: vec![
                AudioCodec::Aac,
                AudioCodec::Ac3,
                AudioCodec::Eac3,
                AudioCodec::Opus,
                AudioCodec::Mp3,
                AudioCodec::Flac,
            ],
            supported_containers: [
                "mp4", "mov", "m4a", "m4v", "matroska", "mkv", "webm", "avi", "mpeg", "mpegts", "ts", "flv",
                "asf", "wmv", "3gp", "3g2", "ogg",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            max_width: None,
            max_height: None,
            max_bitrate_kbps: None,
        }
    }

    /// The whole point of client-announced capabilities: these all used to
    /// be force-transcoded because the server evaluated *every* client
    /// against the browser profile (`mp4`/`webm` containers only), burning
    /// server CPU re-encoding files the desktop player can decode as-is.
    #[test]
    fn native_desktop_caps_direct_play_common_containers() {
        let caps = native_desktop_caps();

        // MKV probes as "matroska,webm" — HEVC video + AC3 audio is the
        // classic case the browser profile rejected on all three counts.
        let mkv = sample_probe("matroska,webm", "hevc", "ac3", 3840, 2160, 40_000);
        assert_eq!(DirectPlayDecision::evaluate(&mkv, &caps), DirectPlayDecision::DirectPlay);

        let avi = sample_probe("avi", "h264", "mp3", 1920, 1080, 8_000);
        assert_eq!(DirectPlayDecision::evaluate(&avi, &caps), DirectPlayDecision::DirectPlay);

        let ts = sample_probe("mpegts", "h264", "aac", 1920, 1080, 12_000);
        assert_eq!(DirectPlayDecision::evaluate(&ts, &caps), DirectPlayDecision::DirectPlay);

        // No resolution/bitrate ceiling: a 4K high-bitrate source stays
        // direct-play rather than being downscaled to fit a browser cap.
        let uhd = sample_probe("mp4", "h264", "aac", 3840, 2160, 80_000);
        assert_eq!(DirectPlayDecision::evaluate(&uhd, &caps), DirectPlayDecision::DirectPlay);
    }

    /// The announcement must not become a blanket "direct-play everything":
    /// a genuinely undecodable codec still has to transcode.
    #[test]
    fn native_desktop_caps_still_transcode_unknown_codec() {
        let probe = sample_probe("matroska,webm", "vc1", "truehd", 1920, 1080, 20_000);
        assert!(matches!(
            DirectPlayDecision::evaluate(&probe, &native_desktop_caps()),
            DirectPlayDecision::Transcode(_)
        ));
    }

    /// Clients that announce nothing (the browser-hosted web admin UI,
    /// older builds) must keep the old conservative behavior exactly.
    #[test]
    fn browser_profile_still_transcodes_mkv() {
        let mkv = sample_probe("matroska,webm", "hevc", "ac3", 1920, 1080, 8_000);
        assert!(matches!(
            DirectPlayDecision::evaluate(&mkv, &ClientCapabilities::broadly_compatible()),
            DirectPlayDecision::Transcode(_)
        ));
    }

    #[test]
    fn never_upscales_past_source_resolution() {
        // Small 480x270 source, client can technically handle 4K — should
        // not pick the 1080p or 720p preset just because the client allows it.
        let probe = sample_probe("avi", "mpeg4", "mp3", 480, 270, 1000);
        let caps = ClientCapabilities::broadly_compatible();
        match DirectPlayDecision::evaluate(&probe, &caps) {
            DirectPlayDecision::Transcode(profile) => {
                assert_eq!(profile.name, "360p");
            }
            DirectPlayDecision::DirectPlay => panic!("expected transcode (avi unsupported container)"),
        }
    }
}
