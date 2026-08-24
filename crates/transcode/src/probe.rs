//! `probe()` — shells out to `ffprobe -print_format json -show_format
//! -show_streams` and parses the result into a clean [`MediaProbe`].
//!
//! This is a public entry point of the crate on purpose: `media-scanner`
//! calls it directly for every discovered file (per the dependency
//! direction in `PHASE1_DESIGN.md`: "`media-scanner` depends on ...
//! `transcode` (for `ffprobe`)").

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use crate::binary::ffprobe_path;
use crate::error::{Result, TranscodeError};

/// Clean, provider-agnostic technical summary of a media file, as reported
/// by `ffprobe`. Intentionally shaped close to `api_types::MediaFile`'s
/// technical fields so callers (`media-scanner`) can map it 1:1 into
/// storage, but this crate does not depend on `api-types` — it stays a
/// self-contained wrapper around the `ffprobe` subprocess.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaProbe {
    pub path: PathBuf,

    /// `format.format_name` from ffprobe, e.g. `"mov,mp4,m4a,3gp,3g2,mj2"`.
    /// Kept as the raw comma-separated token list; see
    /// [`MediaProbe::container_tokens`] to iterate the individual names.
    pub container: Option<String>,

    /// Codec of the primary (first) video stream, e.g. `"h264"`.
    pub video_codec: Option<String>,
    /// Codec of the primary (first) audio stream, e.g. `"aac"`.
    pub audio_codec: Option<String>,

    /// Width of the primary video stream, in pixels.
    pub width: Option<i32>,
    /// Height of the primary video stream, in pixels.
    pub height: Option<i32>,

    pub duration_ms: Option<i64>,
    pub bitrate_kbps: Option<i64>,

    /// Every audio stream in the file (the primary one is `audio_tracks[0]`
    /// when present), not just the one summarized in `audio_codec`.
    pub audio_tracks: Vec<AudioTrack>,
    pub subtitle_tracks: Vec<SubtitleTrack>,
}

impl MediaProbe {
    /// The individual tokens of `container`, e.g. `["mov", "mp4", "m4a", ...]`.
    pub fn container_tokens(&self) -> Vec<&str> {
        self.container
            .as_deref()
            .map(|c| c.split(',').map(str::trim).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    }

    /// Whether `ffprobe` found at least one video stream.
    pub fn has_video(&self) -> bool {
        self.video_codec.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    /// ffprobe stream index (unique within the file, not within audio streams).
    pub index: i32,
    pub codec: Option<String>,
    /// BCP-47/ISO 639-2 language tag from stream tags, e.g. `"eng"`.
    pub language: Option<String>,
    pub channels: Option<i32>,
    pub channel_layout: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub index: i32,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
}

/// Probe a media file with `ffprobe` and parse it into a [`MediaProbe`].
///
/// Locates the `ffprobe` binary via `FFPROBE_PATH`, falling back to
/// `"ffprobe"` on `PATH` (see [`crate::binary::ffprobe_path`]). Never links
/// libav in-process, per the locked Phase 1 decision.
pub async fn probe(path: impl AsRef<Path>) -> Result<MediaProbe> {
    let path = path.as_ref();
    let ffprobe = ffprobe_path();

    let output = crate::binary::command(&ffprobe)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|source| TranscodeError::Spawn {
            binary: ffprobe.clone(),
            source,
        })?;

    if !output.status.success() {
        return Err(TranscodeError::ProbeFailed {
            path: path.to_path_buf(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    let raw: RawFfprobeOutput = serde_json::from_slice(&output.stdout)?;
    Ok(raw.into_media_probe(path.to_path_buf()))
}

// --- ffprobe's raw JSON shape, private to this module ----------------------

#[derive(Debug, Deserialize)]
struct RawFfprobeOutput {
    #[serde(default)]
    streams: Vec<RawStream>,
    #[serde(default)]
    format: Option<RawFormat>,
}

#[derive(Debug, Deserialize)]
struct RawStream {
    index: i32,
    codec_name: Option<String>,
    codec_type: Option<String>,
    width: Option<i32>,
    height: Option<i32>,
    channels: Option<i32>,
    channel_layout: Option<String>,
    #[serde(default)]
    tags: RawTags,
    #[serde(default)]
    disposition: RawDisposition,
}

#[derive(Debug, Default, Deserialize)]
struct RawTags {
    language: Option<String>,
    title: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawDisposition {
    #[serde(default)]
    default: i32,
    #[serde(default)]
    forced: i32,
}

#[derive(Debug, Deserialize)]
struct RawFormat {
    format_name: Option<String>,
    /// ffprobe reports these as JSON strings (e.g. `"123.456000"`), not
    /// numbers.
    duration: Option<String>,
    bit_rate: Option<String>,
}

impl RawFfprobeOutput {
    fn into_media_probe(self, path: PathBuf) -> MediaProbe {
        let primary_video = self
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video"));

        let duration_ms = self
            .format
            .as_ref()
            .and_then(|f| f.duration.as_deref())
            .and_then(|d| d.parse::<f64>().ok())
            .map(|secs| (secs * 1000.0).round() as i64);

        let bitrate_kbps = self
            .format
            .as_ref()
            .and_then(|f| f.bit_rate.as_deref())
            .and_then(|b| b.parse::<i64>().ok())
            .map(|bps| bps / 1000);

        let audio_tracks: Vec<AudioTrack> = self
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("audio"))
            .map(|s| AudioTrack {
                index: s.index,
                codec: s.codec_name.clone(),
                language: s.tags.language.clone(),
                channels: s.channels,
                channel_layout: s.channel_layout.clone(),
                title: s.tags.title.clone(),
                is_default: s.disposition.default != 0,
            })
            .collect();

        let subtitle_tracks: Vec<SubtitleTrack> = self
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("subtitle"))
            .map(|s| SubtitleTrack {
                index: s.index,
                codec: s.codec_name.clone(),
                language: s.tags.language.clone(),
                title: s.tags.title.clone(),
                is_default: s.disposition.default != 0,
                is_forced: s.disposition.forced != 0,
            })
            .collect();

        MediaProbe {
            path,
            container: self.format.as_ref().and_then(|f| f.format_name.clone()),
            video_codec: primary_video.and_then(|s| s.codec_name.clone()),
            audio_codec: audio_tracks.first().and_then(|t| t.codec.clone()),
            width: primary_video.and_then(|s| s.width),
            height: primary_video.and_then(|s| s.height),
            duration_ms,
            bitrate_kbps,
            audio_tracks,
            subtitle_tracks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
    {
      "streams": [
        {
          "index": 0,
          "codec_name": "h264",
          "codec_type": "video",
          "width": 1920,
          "height": 1080,
          "tags": { "language": "eng" },
          "disposition": { "default": 1, "forced": 0 }
        },
        {
          "index": 1,
          "codec_name": "aac",
          "codec_type": "audio",
          "channels": 6,
          "channel_layout": "5.1",
          "tags": { "language": "eng", "title": "Surround" },
          "disposition": { "default": 1, "forced": 0 }
        },
        {
          "index": 2,
          "codec_name": "subrip",
          "codec_type": "subtitle",
          "tags": { "language": "spa" },
          "disposition": { "default": 0, "forced": 0 }
        }
      ],
      "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "5425.184000",
        "bit_rate": "8213476"
      }
    }
    "#;

    #[test]
    fn parses_full_sample() {
        let raw: RawFfprobeOutput = serde_json::from_str(SAMPLE).unwrap();
        let probe = raw.into_media_probe(PathBuf::from("/movies/example.mkv"));

        assert_eq!(probe.video_codec.as_deref(), Some("h264"));
        assert_eq!(probe.audio_codec.as_deref(), Some("aac"));
        assert_eq!(probe.width, Some(1920));
        assert_eq!(probe.height, Some(1080));
        assert_eq!(probe.duration_ms, Some(5_425_184));
        assert_eq!(probe.bitrate_kbps, Some(8213));
        assert_eq!(probe.audio_tracks.len(), 1);
        assert_eq!(probe.audio_tracks[0].channels, Some(6));
        assert_eq!(probe.subtitle_tracks.len(), 1);
        assert_eq!(probe.subtitle_tracks[0].language.as_deref(), Some("spa"));
        assert_eq!(
            probe.container_tokens(),
            vec!["mov", "mp4", "m4a", "3gp", "3g2", "mj2"]
        );
        assert!(probe.has_video());
    }

    #[test]
    fn handles_audio_only_file() {
        let raw: RawFfprobeOutput = serde_json::from_str(
            r#"{"streams":[{"index":0,"codec_name":"flac","codec_type":"audio","tags":{},"disposition":{}}],"format":{"format_name":"flac"}}"#,
        )
        .unwrap();
        let probe = raw.into_media_probe(PathBuf::from("/music/track.flac"));

        assert!(!probe.has_video());
        assert_eq!(probe.video_codec, None);
        assert_eq!(probe.audio_codec.as_deref(), Some("flac"));
        assert_eq!(probe.duration_ms, None);
    }

    #[tokio::test]
    async fn probe_reports_spawn_error_for_missing_binary() {
        unsafe {
            std::env::set_var("FFPROBE_PATH", "definitely-not-a-real-binary-xyz");
        }
        let err = probe("/tmp/whatever.mkv").await.unwrap_err();
        assert!(matches!(err, TranscodeError::Spawn { .. }));
        unsafe {
            std::env::remove_var("FFPROBE_PATH");
        }
    }
}
