//! Transcode profiles: codec/bitrate/resolution presets used both to build
//! the `ffmpeg` command line ([`TranscodeJob::spawn`](crate::job::TranscodeJob::spawn))
//! and as the payload of [`DirectPlayDecision::Transcode`](crate::decision::DirectPlayDecision::Transcode).

use serde::{Deserialize, Serialize};


/// A hardware video-encoding backend for the transcode path.
///
/// Mirrors `api_types::HardwareAccelMethod` (the wire/settings enum) but is
/// defined here rather than imported: `transcode` deliberately doesn't
/// depend on `api-types` — the server maps between them, exactly as it does
/// for client capability announcements.
///
/// Only the *encode* side is selected explicitly. Decode-side acceleration
/// is requested as `-hwaccel auto` and left to ffmpeg to resolve, because
/// the correct decode backend is a function of the machine, the driver and
/// the specific input codec, and naming one that the box can't actually
/// provide makes ffmpeg fail outright where `auto` would simply fall back
/// to software.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HwAccel {
    Nvenc,
    Qsv,
    Vaapi,
    Amf,
    VideoToolbox,
    V4l2m2m,
}

impl HwAccel {
    /// The `ffmpeg -c:v` encoder for `codec` on this backend, or `None`
    /// when this backend has no encoder for that codec — in which case the
    /// caller must fall back to the software encoder rather than emit a
    /// name ffmpeg will reject.
    pub fn encoder_for(self, codec: VideoCodec) -> Option<&'static str> {
        Some(match (self, codec) {
            (HwAccel::Nvenc, VideoCodec::H264) => "h264_nvenc",
            (HwAccel::Nvenc, VideoCodec::Hevc) => "hevc_nvenc",
            (HwAccel::Nvenc, VideoCodec::Av1) => "av1_nvenc",
            (HwAccel::Qsv, VideoCodec::H264) => "h264_qsv",
            (HwAccel::Qsv, VideoCodec::Hevc) => "hevc_qsv",
            (HwAccel::Qsv, VideoCodec::Av1) => "av1_qsv",
            (HwAccel::Vaapi, VideoCodec::H264) => "h264_vaapi",
            (HwAccel::Vaapi, VideoCodec::Hevc) => "hevc_vaapi",
            (HwAccel::Vaapi, VideoCodec::Vp9) => "vp9_vaapi",
            (HwAccel::Vaapi, VideoCodec::Av1) => "av1_vaapi",
            (HwAccel::Amf, VideoCodec::H264) => "h264_amf",
            (HwAccel::Amf, VideoCodec::Hevc) => "hevc_amf",
            (HwAccel::Amf, VideoCodec::Av1) => "av1_amf",
            (HwAccel::VideoToolbox, VideoCodec::H264) => "h264_videotoolbox",
            (HwAccel::VideoToolbox, VideoCodec::Hevc) => "hevc_videotoolbox",
            (HwAccel::V4l2m2m, VideoCodec::H264) => "h264_v4l2m2m",
            (HwAccel::V4l2m2m, VideoCodec::Hevc) => "hevc_v4l2m2m",
            _ => return None,
        })
    }
}

/// A video codec, in both its `ffprobe`-reported name and its `ffmpeg`
/// encoder name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    Hevc,
    Vp9,
    Av1,
    /// `-c:v copy` — no re-encode, only used for remuxing.
    Copy,
}

impl VideoCodec {
    /// The name `ffprobe` reports in `codec_name` for this codec.
    pub fn ffprobe_name(self) -> &'static str {
        match self {
            VideoCodec::H264 => "h264",
            VideoCodec::Hevc => "hevc",
            VideoCodec::Vp9 => "vp9",
            VideoCodec::Av1 => "av1",
            VideoCodec::Copy => "copy",
        }
    }

    /// The `ffmpeg -c:v` encoder name to produce this codec.
    pub fn ffmpeg_encoder(self) -> &'static str {
        match self {
            VideoCodec::H264 => "libx264",
            VideoCodec::Hevc => "libx265",
            VideoCodec::Vp9 => "libvpx-vp9",
            VideoCodec::Av1 => "libaom-av1",
            VideoCodec::Copy => "copy",
        }
    }

    /// Parse an `ffprobe codec_name` string (e.g. from [`MediaProbe::video_codec`](crate::probe::MediaProbe::video_codec)).
    /// `hevc` and `h265` both map to [`VideoCodec::Hevc`] since both spellings
    /// show up in the wild.
    pub fn from_ffprobe_name(name: &str) -> Option<Self> {
        match name {
            "h264" | "avc" => Some(VideoCodec::H264),
            "hevc" | "h265" => Some(VideoCodec::Hevc),
            "vp9" => Some(VideoCodec::Vp9),
            "av1" => Some(VideoCodec::Av1),
            _ => None,
        }
    }
}

/// An audio codec, in both its `ffprobe`-reported name and its `ffmpeg`
/// encoder name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Aac,
    Ac3,
    Eac3,
    Opus,
    Mp3,
    Flac,
    /// `-c:a copy` — no re-encode, only used for remuxing.
    Copy,
}

impl AudioCodec {
    pub fn ffprobe_name(self) -> &'static str {
        match self {
            AudioCodec::Aac => "aac",
            AudioCodec::Ac3 => "ac3",
            AudioCodec::Eac3 => "eac3",
            AudioCodec::Opus => "opus",
            AudioCodec::Mp3 => "mp3",
            AudioCodec::Flac => "flac",
            AudioCodec::Copy => "copy",
        }
    }

    pub fn ffmpeg_encoder(self) -> &'static str {
        match self {
            AudioCodec::Aac => "aac",
            AudioCodec::Ac3 => "ac3",
            AudioCodec::Eac3 => "eac3",
            AudioCodec::Opus => "libopus",
            AudioCodec::Mp3 => "libmp3lame",
            AudioCodec::Flac => "flac",
            AudioCodec::Copy => "copy",
        }
    }

    pub fn from_ffprobe_name(name: &str) -> Option<Self> {
        match name {
            "aac" => Some(AudioCodec::Aac),
            "ac3" => Some(AudioCodec::Ac3),
            "eac3" => Some(AudioCodec::Eac3),
            "opus" => Some(AudioCodec::Opus),
            "mp3" | "mp3float" => Some(AudioCodec::Mp3),
            "flac" => Some(AudioCodec::Flac),
            _ => None,
        }
    }
}

/// Output container/delivery format for a transcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputContainer {
    /// HLS (`.m3u8` + `.ts`/`.m4s` segments) — the on-demand transcode
    /// delivery format per `PHASE1_DESIGN.md`'s "Transcode/HLS cache" note.
    Hls,
    Mp4,
}

/// A named codec/bitrate/resolution preset used to drive an `ffmpeg`
/// transcode. Cheap to clone; typically constructed via one of the
/// [`TranscodeProfile::preset_*`](TranscodeProfile::preset_1080p) helpers or [`TranscodeProfile::direct_copy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscodeProfile {
    pub name: String,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub container: OutputContainer,

    /// Target width; `None` means "keep source width" (only sensible
    /// alongside `video_codec: Copy`, or paired with a `max_height` that
    /// drives scaling via aspect-preserving `-vf scale`).
    pub max_width: Option<i32>,
    pub max_height: Option<i32>,

    pub video_bitrate_kbps: Option<i64>,
    pub audio_bitrate_kbps: Option<i64>,
    pub audio_channels: Option<i32>,

    /// Hardware encoder to use, when the server's streaming settings ask
    /// for one. `None` means software encoding. Set by the server from
    /// `StreamingSettings::hardware_acceleration_*`; if the chosen backend
    /// has no encoder for `video_codec`, `build_args` silently falls back
    /// to software rather than emitting an encoder name ffmpeg rejects.
    #[serde(default)]
    pub hw_accel: Option<HwAccel>,
}

impl TranscodeProfile {
    /// A profile that remuxes without re-encoding either stream — used when
    /// only the container needs to change (e.g. packaging into HLS) and both
    /// codecs are already client-compatible.
    pub fn direct_copy(container: OutputContainer) -> Self {
        TranscodeProfile {
            name: "direct-copy".to_string(),
            video_codec: VideoCodec::Copy,
            audio_codec: AudioCodec::Copy,
            container,
            max_width: None,
            max_height: None,
            video_bitrate_kbps: None,
            audio_bitrate_kbps: None,
            audio_channels: None,
            hw_accel: None,
        }
    }

    pub fn preset_1080p() -> Self {
        TranscodeProfile {
            name: "1080p".to_string(),
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            container: OutputContainer::Hls,
            max_width: Some(1920),
            max_height: Some(1080),
            video_bitrate_kbps: Some(8000),
            audio_bitrate_kbps: Some(192),
            audio_channels: Some(2),
            hw_accel: None,
        }
    }

    pub fn preset_720p() -> Self {
        TranscodeProfile {
            name: "720p".to_string(),
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            container: OutputContainer::Hls,
            max_width: Some(1280),
            max_height: Some(720),
            video_bitrate_kbps: Some(4000),
            audio_bitrate_kbps: Some(160),
            audio_channels: Some(2),
            hw_accel: None,
        }
    }

    pub fn preset_480p() -> Self {
        TranscodeProfile {
            name: "480p".to_string(),
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            container: OutputContainer::Hls,
            max_width: Some(854),
            max_height: Some(480),
            video_bitrate_kbps: Some(1500),
            audio_bitrate_kbps: Some(128),
            audio_channels: Some(2),
            hw_accel: None,
        }
    }

    pub fn preset_360p() -> Self {
        TranscodeProfile {
            name: "360p".to_string(),
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            container: OutputContainer::Hls,
            max_width: Some(640),
            max_height: Some(360),
            video_bitrate_kbps: Some(800),
            audio_bitrate_kbps: Some(96),
            audio_channels: Some(2),
            hw_accel: None,
        }
    }

    /// The built-in resolution ladder, ordered highest-to-lowest quality.
    pub fn presets() -> Vec<TranscodeProfile> {
        vec![
            Self::preset_1080p(),
            Self::preset_720p(),
            Self::preset_480p(),
            Self::preset_360p(),
        ]
    }
}
