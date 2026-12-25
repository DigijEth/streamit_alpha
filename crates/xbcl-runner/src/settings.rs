//! The video test player's settings, and how they are saved.
//!
//! One small text file (`xbcl-video.ini`) next to the program, one `key=value` per line. Unknown
//! keys are ignored and missing keys get their defaults, so older and newer versions can share
//! a file. This module has no Windows code in it, so it is tested everywhere.

use std::path::{Path, PathBuf};

/// How the window scales the 640x480 picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// Hard pixels (nearest).
    Sharp,
    /// Smoothed (bilinear/halftone).
    Smooth,
}

/// What the video debugger shows instead of the normal picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugView {
    Normal,
    /// First texture only (no lighting or combiners).
    Textures,
    /// Vertex colour only (no textures).
    VertexColors,
    /// The whole render target at full size, unfiltered.
    RawSurface,
}

/// Settings for the (future) hardware renderer. Saved now so the tabs are real; nothing reads
/// them yet because the renderer is still the CPU one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorSettings {
    pub use_vulkan: bool,
    pub prefer_this_gpu: bool,
    pub upscaler: bool,
}

impl Default for VendorSettings {
    fn default() -> Self {
        Self { use_vulkan: false, prefer_this_gpu: true, upscaler: false }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoSettings {
    /// Window size as a multiple of 640x480 (1.0, 1.5, 2.0).
    pub window_scale: f32,
    pub filter: Filter,
    /// Keep the picture 4:3 (black bars) instead of stretching to the window.
    pub keep_aspect: bool,
    /// 0 = unlimited.
    pub fps_limit: u32,
    pub show_fps: bool,
    pub debug_view: DebugView,
    pub amd: VendorSettings,
    pub nvidia: VendorSettings,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { window_scale: 1.0, filter: Filter::Smooth, keep_aspect: true, fps_limit: 60, show_fps: true, debug_view: DebugView::Normal, amd: VendorSettings::default(), nvidia: VendorSettings::default() }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl VideoSettings {
    /// Where the file lives: beside the running program.
    pub fn default_path() -> PathBuf {
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("xbcl-video.ini"))).unwrap_or_else(|| PathBuf::from("xbcl-video.ini"))
    }

    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "window_scale" => {
                    if let Ok(x) = v.parse::<f32>() {
                        s.window_scale = x.clamp(0.5, 4.0);
                    }
                }
                "filter" => s.filter = if v == "sharp" { Filter::Sharp } else { Filter::Smooth },
                "keep_aspect" => s.keep_aspect = parse_bool(v).unwrap_or(s.keep_aspect),
                "fps_limit" => s.fps_limit = v.parse().unwrap_or(s.fps_limit),
                "show_fps" => s.show_fps = parse_bool(v).unwrap_or(s.show_fps),
                "debug_view" => {
                    s.debug_view = match v {
                        "textures" => DebugView::Textures,
                        "vertex_colors" => DebugView::VertexColors,
                        "raw_surface" => DebugView::RawSurface,
                        _ => DebugView::Normal,
                    }
                }
                "amd.use_vulkan" => s.amd.use_vulkan = parse_bool(v).unwrap_or(false),
                "amd.prefer_this_gpu" => s.amd.prefer_this_gpu = parse_bool(v).unwrap_or(true),
                "amd.upscaler" => s.amd.upscaler = parse_bool(v).unwrap_or(false),
                "nvidia.use_vulkan" => s.nvidia.use_vulkan = parse_bool(v).unwrap_or(false),
                "nvidia.prefer_this_gpu" => s.nvidia.prefer_this_gpu = parse_bool(v).unwrap_or(true),
                "nvidia.upscaler" => s.nvidia.upscaler = parse_bool(v).unwrap_or(false),
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let b = |x: bool| if x { "1" } else { "0" };
        format!(
            "window_scale={}\nfilter={}\nkeep_aspect={}\nfps_limit={}\nshow_fps={}\ndebug_view={}\namd.use_vulkan={}\namd.prefer_this_gpu={}\namd.upscaler={}\nnvidia.use_vulkan={}\nnvidia.prefer_this_gpu={}\nnvidia.upscaler={}\n",
            self.window_scale,
            if self.filter == Filter::Sharp { "sharp" } else { "smooth" },
            b(self.keep_aspect),
            self.fps_limit,
            b(self.show_fps),
            match self.debug_view {
                DebugView::Normal => "normal",
                DebugView::Textures => "textures",
                DebugView::VertexColors => "vertex_colors",
                DebugView::RawSurface => "raw_surface",
            },
            b(self.amd.use_vulkan),
            b(self.amd.prefer_this_gpu),
            b(self.amd.upscaler),
            b(self.nvidia.use_vulkan),
            b(self.nvidia.prefer_this_gpu),
            b(self.nvidia.upscaler),
        )
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_through_text() {
        let mut s = VideoSettings::default();
        s.window_scale = 2.0;
        s.filter = Filter::Sharp;
        s.keep_aspect = false;
        s.fps_limit = 0;
        s.debug_view = DebugView::Textures;
        s.nvidia.use_vulkan = true;
        assert_eq!(VideoSettings::parse(&s.to_text()), s);
    }

    #[test]
    fn missing_and_unknown_keys_fall_back_to_defaults() {
        let s = VideoSettings::parse("mystery=1\nfps_limit=30\n");
        assert_eq!(s.fps_limit, 30);
        assert_eq!(s.window_scale, VideoSettings::default().window_scale);
        assert_eq!(VideoSettings::parse(""), VideoSettings::default());
    }

    #[test]
    fn silly_values_are_clamped_or_ignored() {
        assert_eq!(VideoSettings::parse("window_scale=99\n").window_scale, 4.0);
        assert!(VideoSettings::parse("show_fps=maybe\n").show_fps);
    }
}
