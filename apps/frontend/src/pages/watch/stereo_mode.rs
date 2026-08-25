//! SBS/HSBS-aware playback: the small on-screen "3D: SBS"/"3D: HSBS" badge,
//! the Passthrough/2D (left eye) mode toggle, and persisting the user's last
//! choice to `localStorage` so it doesn't reset every time they play
//! something new. Split out of `mod.rs` for the same reason `skip_segments`
//! and `up_next` are: the pure bits (labels, the CSS custom-property math
//! for the crop) are unit-testable without a browser, and the persistence +
//! presentational component read more clearly on their own.
//!
//! **Passthrough** (default) does nothing to the `<video>` element at all —
//! the packed stereo frame plays exactly as decoded, correct for a
//! 3D-capable display set to the matching input mode. **2D (left eye)**
//! crops to the left half of the frame via a pure CSS transform (no
//! canvas/WebGL): a fixed-aspect wrapper `div` with `overflow: hidden`
//! around the unmodified `<video>`, which is stretched to double width and
//! pinned to the wrapper's left edge with `transform: scaleX(2)` +
//! `transform-origin: left`, so only the left 50% (one eye) ever renders
//! inside the clipped box. See `stereo_wrap_style` for the aspect-ratio math
//! that keeps that crop undistorted.

use api_types::StereoFormat;
use dioxus::prelude::*;

use serde::{Deserialize, Serialize};

/// How the player renders a packed-stereo (SBS/HSBS) file. Persisted
/// per-browser (see [`load`]/[`save`]) — a preference about the *viewer's
/// display*, not about any one piece of media, so it deliberately isn't
/// scoped per-item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StereoPlaybackMode {
    /// No transformation — the raw packed frame plays as decoded. Correct
    /// when the physical display is itself 3D-capable and set to the
    /// matching input mode.
    #[default]
    Passthrough,
    /// Cropped to the left eye's half of the frame and scaled to fill, for
    /// watching normally on a display with no 3D mode of its own.
    LeftEye,
}

impl StereoPlaybackMode {
    pub fn label(self) -> &'static str {
        match self {
            StereoPlaybackMode::Passthrough => "Passthrough",
            StereoPlaybackMode::LeftEye => "2D (left eye)",
        }
    }
}

/// Persisted "last-chosen mode"
/// preference, just persisted to a small JSON file under the same per-user
/// config directory `server_config`'s desktop backend already uses (there's
/// no browser `localStorage` on a native window). Missing/corrupt storage
/// falls back to `Passthrough`, same as the web backend.
#[cfg(not(target_arch = "wasm32"))]
fn desktop_storage_path() -> Option<std::path::PathBuf> {
    let mut dir = dirs::config_dir()?;
    dir.push("StreamIt");
    Some(dir.join("stereo_mode.json"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load() -> StereoPlaybackMode {
    desktop_storage_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save(mode: StereoPlaybackMode) {
    let Some(path) = desktop_storage_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&mode) {
        let _ = std::fs::write(path, text);
    }
}

/// Text for the small on-screen badge — shown only while `stereo_format` is
/// `Some` on the file that's actually playing.
pub fn badge_label(format: StereoFormat) -> &'static str {
    match format {
        StereoFormat::Sbs => "3D: SBS",
        StereoFormat::Hsbs => "3D: HSBS",
        StereoFormat::Ou => "3D: OU",
        StereoFormat::Hou => "3D: HOU",
    }
}

/// The inline `style` for the `.watch-video-stereo-wrap` div: sets the
/// `--stereo-eye-aspect` custom property the left-eye crop's `aspect-ratio`
/// is keyed off (see `styles.css`), from the *playing file's* full packed
/// frame `width`/`height` when both are known and even (so halving the
/// width stays an integer).
///
/// The math: a packed SBS/HSBS frame is `width x height` holding both eyes
/// side by side, so one eye alone is `(width / 2) x height`. Sizing the
/// wrapper to exactly that aspect ratio, then stretching the *unmodified*
/// `width x height` video to fill a box twice that wrapper's width (100%
/// height) before clipping, makes the horizontal and vertical stretch
/// factors match — the crop that box's clipped left half exposes is the
/// left eye rendered undistorted, not just "the left half of the pixels".
/// Falls back to a generic 16:9 per-eye aspect (styles.css's default) when
/// dimensions weren't probed, which is still a CSS `overflow: hidden` crop
/// either way — just one that may letterbox slightly rather than fill
/// exactly.
pub fn stereo_wrap_style(width: Option<i32>, height: Option<i32>) -> String {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 && w % 2 == 0 => {
            format!("--stereo-eye-aspect: {} / {};", w / 2, h)
        }
        _ => String::new(),
    }
}

/// The badge + Passthrough/2D (left eye) toggle, overlaid on the player.
/// `mod.rs` only mounts this at all when the playing file's
/// `stereo_format` is `Some` — normal 2D content never sees it.
#[component]
pub fn StereoModeControls(
    format: StereoFormat,
    mode: StereoPlaybackMode,
    on_change: EventHandler<StereoPlaybackMode>,
) -> Element {
    rsx! {
        div { class: "watch-stereo-controls",
            span { class: "watch-stereo-badge badge", {badge_label(format)} }
            div { class: "watch-stereo-mode-picker",
                button {
                    r#type: "button",
                    class: if mode == StereoPlaybackMode::Passthrough { "watch-stereo-mode-button active" } else { "watch-stereo-mode-button" },
                    onclick: move |_| on_change.call(StereoPlaybackMode::Passthrough),
                    {StereoPlaybackMode::Passthrough.label()}
                }
                button {
                    r#type: "button",
                    class: if mode == StereoPlaybackMode::LeftEye { "watch-stereo-mode-button active" } else { "watch-stereo-mode-button" },
                    onclick: move |_| on_change.call(StereoPlaybackMode::LeftEye),
                    {StereoPlaybackMode::LeftEye.label()}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_label_distinguishes_sbs_and_hsbs() {
        assert_eq!(badge_label(StereoFormat::Sbs), "3D: SBS");
        assert_eq!(badge_label(StereoFormat::Hsbs), "3D: HSBS");
    }

    #[test]
    fn stereo_wrap_style_halves_even_width() {
        assert_eq!(stereo_wrap_style(Some(3840), Some(1080)), "--stereo-eye-aspect: 1920 / 1080;");
    }

    #[test]
    fn stereo_wrap_style_falls_back_on_odd_width() {
        assert_eq!(stereo_wrap_style(Some(3841), Some(1080)), "");
    }

    #[test]
    fn stereo_wrap_style_falls_back_on_missing_dimensions() {
        assert_eq!(stereo_wrap_style(None, Some(1080)), "");
        assert_eq!(stereo_wrap_style(Some(3840), None), "");
    }

    #[test]
    fn default_mode_is_passthrough() {
        assert_eq!(StereoPlaybackMode::default(), StereoPlaybackMode::Passthrough);
    }
}
