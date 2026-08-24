//! Trickplay scrub-bar preview thumbnails: extracts frames from a media
//! file at a fixed interval via `ffmpeg` and tiles them into one sprite
//! sheet image (`-vf "fps=1/interval,scale=...,tile=COLSxROWS"`), then
//! records the sheet's layout in `trickplay_sprites` so the player can map
//! a seek-bar position to the right tile without the server doing
//! per-request image work (PHASE1_DESIGN.md "Trickplay scrub thumbnails").
//!
//! Best-effort, same as [`crate::skip_segments`]: any failure (missing
//! `ffmpeg`, a source file `ffmpeg` can't decode) is logged and yields
//! `Ok(None)`, never an `Err` that would block the caller's job queue.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use uuid::Uuid;

use storage::{StreamitStorage, TrickplaySpriteRepository};
use transcode::ffmpeg_path;

use crate::error::Result;

/// Tuning for one sprite sheet generation pass. `Default` gives a
/// reasonable scrub-bar preview: a thumbnail every 10s, 160x90 tiles, 10
/// columns wide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrickplayConfig {
    pub interval_ms: i64,
    pub tile_width: i32,
    pub tile_height: i32,
    pub columns: i32,
}

impl Default for TrickplayConfig {
    fn default() -> Self {
        Self {
            interval_ms: 10_000,
            tile_width: 160,
            tile_height: 90,
            columns: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrickplaySheet {
    pub sprite_sheet_path: PathBuf,
    pub tile_width: i32,
    pub tile_height: i32,
    pub tile_count: i32,
}

/// Generates a tiled sprite sheet for `input` (a `duration_ms`-long media
/// file) into `cache_dir`, via one `ffmpeg` invocation. `cache_dir` is
/// created if missing. Returns `Ok(None)` (not an error) if there's nothing
/// sensible to generate (zero/negative duration) or if `ffmpeg` fails —
/// this is best-effort background work, same contract as
/// [`crate::skip_segments::analyze_season`].
pub async fn generate_trickplay_sheet(
    input: &Path,
    cache_dir: &Path,
    media_file_id: Uuid,
    duration_ms: i64,
    config: &TrickplayConfig,
) -> Result<Option<TrickplaySheet>> {
    if duration_ms <= 0 || config.interval_ms <= 0 || config.columns <= 0 {
        return Ok(None);
    }

    let tile_count = ((duration_ms as f64 / config.interval_ms as f64).ceil() as i32).max(1);
    let rows = ((tile_count as f64) / (config.columns as f64)).ceil().max(1.0) as i32;

    tokio::fs::create_dir_all(cache_dir).await?;
    let output_path = cache_dir.join(format!("{media_file_id}.jpg"));

    let ffmpeg = ffmpeg_path();
    // fps=1/N means "one output frame every N seconds" — ffmpeg's fps
    // filter, not a real frame rate.
    let fps = 1000.0 / config.interval_ms as f64;
    let vf = format!(
        "fps={fps},scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,tile={cols}x{rows}",
        fps = fps,
        w = config.tile_width,
        h = config.tile_height,
        cols = config.columns,
        rows = rows,
    );

    let spawn_result = transcode::command(&ffmpeg)
        .args(["-y", "-hide_banner", "-nostats"])
        .arg("-i")
        .arg(input)
        .args(["-vf", &vf, "-frames:v", "1", "-q:v", "4"])
        .arg(&output_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await;

    let output = match spawn_result {
        Ok(o) => o,
        Err(err) => {
            tracing::warn!(path = %input.display(), error = %err, "failed to launch ffmpeg for trickplay generation, best-effort skip");
            return Ok(None);
        }
    };

    if !output.status.success() {
        tracing::warn!(
            path = %input.display(),
            stderr = %String::from_utf8_lossy(&output.stderr),
            "ffmpeg trickplay sprite generation failed, best-effort skip"
        );
        return Ok(None);
    }

    Ok(Some(TrickplaySheet {
        sprite_sheet_path: output_path,
        tile_width: config.tile_width,
        tile_height: config.tile_height,
        tile_count,
    }))
}

/// Generates a sprite sheet for `media_file_id` and records it in
/// `trickplay_sprites`. `input`/`duration_ms` describe the source media
/// file. Returns `Ok(None)` for the same best-effort reasons as
/// [`generate_trickplay_sheet`] — the caller (a post-scan job queue) should
/// treat `None` as "try again next time", not as a failure.
pub async fn generate_and_record_trickplay(
    storage: &StreamitStorage,
    media_file_id: Uuid,
    input: &Path,
    duration_ms: i64,
    cache_dir: &Path,
    config: &TrickplayConfig,
) -> Result<Option<storage::entities::trickplay_sprites::Model>> {
    let Some(sheet) = generate_trickplay_sheet(input, cache_dir, media_file_id, duration_ms, config).await? else {
        return Ok(None);
    };

    let row = storage
        .upsert_trickplay_sprite(
            media_file_id,
            config.interval_ms,
            &sheet.sprite_sheet_path.to_string_lossy(),
            sheet.tile_width,
            sheet.tile_height,
            sheet.tile_count,
        )
        .await?;

    Ok(Some(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn returns_none_for_nonpositive_duration() {
        let result = generate_trickplay_sheet(
            Path::new("/nonexistent.mkv"),
            Path::new("/tmp/trickplay-test"),
            Uuid::new_v4(),
            0,
            &TrickplayConfig::default(),
        )
        .await
        .unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn returns_none_when_ffmpeg_binary_missing() {
        unsafe {
            std::env::set_var("FFMPEG_PATH", "definitely-not-a-real-binary-xyz");
        }
        let dir = std::env::temp_dir().join(format!("trickplay-test-{}", Uuid::new_v4()));
        let result = generate_trickplay_sheet(
            Path::new("/nonexistent.mkv"),
            &dir,
            Uuid::new_v4(),
            60_000,
            &TrickplayConfig::default(),
        )
        .await
        .unwrap();
        assert!(result.is_none());
        unsafe {
            std::env::remove_var("FFMPEG_PATH");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
