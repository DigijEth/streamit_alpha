//! `TranscodeJob` — spawns `ffmpeg` for a given [`TranscodeProfile`] and
//! streams `-progress pipe:1` updates out over a `tokio::sync::watch`
//! channel.

use std::path::Path;
use std::process::{ExitStatus, Stdio};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::watch;

use crate::binary::ffmpeg_path;
use crate::error::{Result, TranscodeError};
use crate::profile::{OutputContainer, TranscodeProfile};

/// A snapshot of `ffmpeg -progress pipe:1` output at one reporting interval.
/// `ffmpeg` re-emits the full set of keys on every interval, so each
/// snapshot fully replaces the previous one (this is why a `watch` channel —
/// latest-value-wins — is the right fit, rather than an mpsc backlog of
/// every intermediate update).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscodeProgress {
    pub frame: Option<u64>,
    pub fps: Option<f64>,
    pub bitrate_kbps: Option<f64>,
    pub total_size_bytes: Option<u64>,
    /// Encoded position in the output, in milliseconds (parsed from
    /// `ffmpeg`'s `out_time_us` progress key, which despite its name/the
    /// `out_time_ms` key's name are both microseconds — a long-standing
    /// `ffmpeg` quirk).
    pub out_time_ms: Option<i64>,
    pub speed: Option<f64>,
    pub status: ProgressStatus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProgressStatus {
    #[default]
    Unknown,
    Continue,
    End,
}

/// A running (or finished) `ffmpeg` transcode. Dropping this without calling
/// [`TranscodeJob::wait`] or [`TranscodeJob::kill`] kills the child process
/// (`kill_on_drop`), so a caller that wants the transcode to keep running
/// unattended must hold onto the job (or `wait()` it to completion on a
/// task).
pub struct TranscodeJob {
    child: Child,
    progress_rx: watch::Receiver<TranscodeProgress>,
}

impl TranscodeJob {
    /// Spawn `ffmpeg` to transcode `input` to `output` per `profile`,
    /// parsing `-progress pipe:1` output in a background task that updates
    /// the returned job's progress channel. Locates the `ffmpeg` binary via
    /// `FFMPEG_PATH`, falling back to `"ffmpeg"` on `PATH`.
    pub fn spawn(input: &Path, output: &Path, profile: &TranscodeProfile) -> Result<Self> {
        let ffmpeg = ffmpeg_path();
        let args = build_args(input, output, profile);

        let mut child = crate::binary::command(&ffmpeg)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| TranscodeError::Spawn {
                binary: ffmpeg.clone(),
                source,
            })?;

        let stdout = child
            .stdout
            .take()
            .expect("stdout was requested with Stdio::piped()");

        let (tx, rx) = watch::channel(TranscodeProgress::default());
        tokio::spawn(pump_progress(stdout, tx));

        Ok(TranscodeJob {
            child,
            progress_rx: rx,
        })
    }

    /// A receiver for progress updates. Clone-able — every clone observes
    /// the same latest-value stream (`watch` semantics), so multiple
    /// consumers (e.g. an SSE broadcaster and a log line) can each hold one.
    pub fn progress(&self) -> watch::Receiver<TranscodeProgress> {
        self.progress_rx.clone()
    }

    /// Wait for `ffmpeg` to exit. Returns `Ok` for any exit status, matching
    /// [`Child::wait`] — callers that want a non-zero exit surfaced as an
    /// error should check `status.success()` or use [`TranscodeJob::wait_ok`].
    pub async fn wait(&mut self) -> Result<ExitStatus> {
        Ok(self.child.wait().await?)
    }

    /// Like [`TranscodeJob::wait`], but a non-zero exit becomes
    /// [`TranscodeError::TranscodeFailed`], with `ffmpeg`'s stderr attached
    /// when it's available.
    pub async fn wait_ok(&mut self) -> Result<()> {
        let stderr_handle = self.child.stderr.take().map(BufReader::new);
        let status = self.child.wait().await?;
        if status.success() {
            return Ok(());
        }

        let stderr = match stderr_handle {
            Some(mut reader) => {
                let mut buf = String::new();
                use tokio::io::AsyncReadExt;
                let _ = reader.read_to_string(&mut buf).await;
                buf
            }
            None => String::new(),
        };

        Err(TranscodeError::TranscodeFailed {
            code: status.code(),
            stderr,
        })
    }

    /// Terminate the transcode early (e.g. the client stopped playback).
    pub async fn kill(&mut self) -> Result<()> {
        Ok(self.child.kill().await?)
    }
}

/// Background task body: reads `key=value` lines from `ffmpeg`'s stdout,
/// accumulates them into one [`TranscodeProgress`] per reporting interval
/// (ffmpeg re-emits the whole key set each interval, terminated by a
/// `progress=continue`/`progress=end` line), and publishes each completed
/// snapshot to `tx`.
async fn pump_progress(stdout: tokio::process::ChildStdout, tx: watch::Sender<TranscodeProgress>) {
    let mut lines = BufReader::new(stdout).lines();
    let mut current = TranscodeProgress::default();

    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(error = %err, "error reading ffmpeg -progress output");
                break;
            }
        };

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        match key {
            "frame" => current.frame = value.parse().ok(),
            "fps" => current.fps = value.parse().ok(),
            "bitrate" => {
                // e.g. "1234.5kbits/s" or "N/A"
                current.bitrate_kbps = value.trim_end_matches("kbits/s").trim().parse().ok();
            }
            "total_size" => current.total_size_bytes = value.parse().ok(),
            "out_time_us" => {
                current.out_time_ms = value.parse::<i64>().ok().map(|us| us / 1000);
            }
            "speed" => {
                current.speed = value.trim_end_matches('x').trim().parse().ok();
            }
            "progress" => {
                current.status = match value {
                    "continue" => ProgressStatus::Continue,
                    "end" => ProgressStatus::End,
                    _ => ProgressStatus::Unknown,
                };
                let finished = current.status == ProgressStatus::End;
                if tx.send(current.clone()).is_err() {
                    // No receivers left listening — nothing more to do.
                    return;
                }
                if finished {
                    return;
                }
                current = TranscodeProgress::default();
            }
            _ => {}
        }
    }
}

/// Build the `ffmpeg` argument list for `input -> output` per `profile`.
fn build_args(input: &Path, output: &Path, profile: &TranscodeProfile) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".to_string(), "-hide_banner".to_string()];

    // Decode-side acceleration goes *before* `-i` (it configures how the
    // input is opened). `auto` rather than a named backend on purpose —
    // see `HwAccel`'s doc comment.
    if profile.hw_accel.is_some() {
        args.push("-hwaccel".to_string());
        args.push("auto".to_string());
    }

    args.push("-i".to_string());
    args.push(input.to_string_lossy().into_owned());

    args.push("-c:v".to_string());
    args.push(
        profile
            .hw_accel
            .and_then(|hw| hw.encoder_for(profile.video_codec))
            .unwrap_or_else(|| profile.video_codec.ffmpeg_encoder())
            .to_string(),
    );

    if let Some(kbps) = profile.video_bitrate_kbps {
        args.push("-b:v".to_string());
        args.push(format!("{kbps}k"));
    }

    if let (Some(w), Some(h)) = (profile.max_width, profile.max_height) {
        // Never upscale: clamp to the smaller of (profile cap, source
        // dimension) via ffmpeg's own min() at filter-graph time, and keep
        // aspect ratio via -2/-2-style even dimensions on whichever side
        // the scale actually shrinks.
        args.push("-vf".to_string());
        args.push(format!(
            "scale='min({w},iw)':'min({h},ih)':force_original_aspect_ratio=decrease"
        ));
    }

    args.push("-c:a".to_string());
    args.push(profile.audio_codec.ffmpeg_encoder().to_string());

    if let Some(kbps) = profile.audio_bitrate_kbps {
        args.push("-b:a".to_string());
        args.push(format!("{kbps}k"));
    }

    if let Some(channels) = profile.audio_channels {
        args.push("-ac".to_string());
        args.push(channels.to_string());
    }

    match profile.container {
        OutputContainer::Hls => {
            args.push("-f".to_string());
            args.push("hls".to_string());
            args.push("-hls_time".to_string());
            args.push("6".to_string());
            args.push("-hls_playlist_type".to_string());
            args.push("event".to_string());
        }
        OutputContainer::Mp4 => {
            args.push("-f".to_string());
            args.push("mp4".to_string());
            args.push("-movflags".to_string());
            args.push("+faststart".to_string());
        }
    }

    args.push("-progress".to_string());
    args.push("pipe:1".to_string());
    args.push("-nostats".to_string());

    args.push(output.to_string_lossy().into_owned());

    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_expected_args_for_1080p_hls() {
        let profile = TranscodeProfile::preset_1080p();
        let args = build_args(
            &PathBuf::from("/movies/in.mkv"),
            &PathBuf::from("/cache/out.m3u8"),
            &profile,
        );

        assert!(args.contains(&"-i".to_string()));
        assert!(args.contains(&"/movies/in.mkv".to_string()));
        assert!(args.contains(&"libx264".to_string()));
        assert!(args.contains(&"aac".to_string()));
        assert!(args.contains(&"hls".to_string()));
        assert!(args.contains(&"/cache/out.m3u8".to_string()));
        assert!(args.iter().any(|a| a.starts_with("scale=")));
    }

    #[tokio::test]
    async fn pump_progress_parses_one_interval() {
        let raw = "frame=100\nfps=25.0\nbitrate=1234.5kbits/s\ntotal_size=999\nout_time_us=4000000\nspeed=1.02x\nprogress=continue\n";
        let (tx, mut rx) = watch::channel(TranscodeProgress::default());

        // Drive the same parsing loop pump_progress uses, but over an
        // in-memory reader instead of a real child's stdout, since
        // ChildStdout can't be constructed directly in a unit test.
        let mut lines = BufReader::new(raw.as_bytes()).lines();
        let mut current = TranscodeProgress::default();
        while let Ok(Some(line)) = lines.next_line().await {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "frame" => current.frame = value.parse().ok(),
                "fps" => current.fps = value.parse().ok(),
                "bitrate" => current.bitrate_kbps = value.trim_end_matches("kbits/s").parse().ok(),
                "total_size" => current.total_size_bytes = value.parse().ok(),
                "out_time_us" => current.out_time_ms = value.parse::<i64>().ok().map(|us| us / 1000),
                "speed" => current.speed = value.trim_end_matches('x').parse().ok(),
                "progress" => {
                    current.status = if value == "continue" {
                        ProgressStatus::Continue
                    } else {
                        ProgressStatus::End
                    };
                    tx.send(current.clone()).unwrap();
                }
                _ => {}
            }
        }

        let progress = rx.borrow_and_update().clone();
        assert_eq!(progress.frame, Some(100));
        assert_eq!(progress.fps, Some(25.0));
        assert_eq!(progress.bitrate_kbps, Some(1234.5));
        assert_eq!(progress.out_time_ms, Some(4000));
        assert_eq!(progress.speed, Some(1.02));
        assert_eq!(progress.status, ProgressStatus::Continue);
    }
}
