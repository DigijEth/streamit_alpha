//! The video test player's settings, and how they are saved.
//!
//! One small text file (`xbcl-video.ini`) next to the program, one `key=value` per line. Unknown
//! keys are ignored and missing keys get their defaults, so older and newer versions can share
//! a file. The same `key=value` form is what the debug hook accepts (see [`crate::control`]), via
//! [`VideoSettings::set`]. This module has no Windows code in it, so it is tested everywhere.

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

/// The folder the settings, log and command files live in: beside the real program. (When the
/// launcher runs a temporary copy of itself to dodge an address clash, it sets `XBCL_HOME` so the
/// copy still uses the original folder.)
pub fn home_dir() -> PathBuf {
    std::env::var_os("XBCL_HOME").map(PathBuf::from).or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))).unwrap_or_default()
}

/// Which handheld the AMD tab tunes for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handheld {
    /// Work it out from the machine.
    Auto,
    RogAlly,
    RogAllyX,
    SteamDeck,
}

/// A handheld's power plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMode {
    Silent,
    Performance,
    Turbo,
    /// Use the watt limit below.
    Manual,
}

/// Settings for the (future) hardware renderer on a graphics vendor's tab. Saved now so the tabs
/// are real; nothing reads them yet because the renderer is still the CPU one.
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

/// The handheld section of the AMD tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandheldSettings {
    pub device: Handheld,
    pub power: PowerMode,
    /// Sustained power limit for `PowerMode::Manual`.
    pub tdp_watts: u32,
}

impl Default for HandheldSettings {
    fn default() -> Self {
        Self { device: Handheld::Auto, power: PowerMode::Performance, tdp_watts: 15 }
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
    /// Experiment switches (see `kelvin::DEBUG_FLAGS`).
    pub flip_winding: bool,
    pub no_cull: bool,
    pub no_depth: bool,
    pub no_viewport_origin: bool,
    pub amd: VendorSettings,
    pub handheld: HandheldSettings,
    pub nvidia: VendorSettings,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { window_scale: 1.0, filter: Filter::Smooth, keep_aspect: true, fps_limit: 60, show_fps: true, debug_view: DebugView::Normal, flip_winding: false, no_cull: false, no_depth: false, no_viewport_origin: false, amd: VendorSettings::default(), handheld: HandheldSettings::default(), nvidia: VendorSettings::default() }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Which handheld a machine's product name (from the BIOS) says it is.
pub fn classify_machine(product: &str) -> Option<Handheld> {
    let p = product.to_ascii_lowercase();
    if p.contains("ally x") || p.contains("rc72") {
        Some(Handheld::RogAllyX)
    } else if p.contains("ally") || p.contains("rc71") {
        Some(Handheld::RogAlly)
    } else if p == "jupiter" || p == "galileo" || p.contains("steam deck") {
        Some(Handheld::SteamDeck)
    } else {
        None
    }
}

impl VideoSettings {
    /// Where the file lives: beside the running program.
    pub fn default_path() -> PathBuf {
        home_dir().join("xbcl-video.ini")
    }

    /// Sets one setting by its file name. The error says what was wrong, for the debug console.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let (k, v) = (key.trim(), value.trim());
        let bad = || format!("{k}: can't use \"{v}\"");
        match k {
            "window_scale" => self.window_scale = v.parse::<f32>().map_err(|_| bad())?.clamp(0.5, 4.0),
            "filter" => {
                self.filter = match v {
                    "sharp" => Filter::Sharp,
                    "smooth" => Filter::Smooth,
                    _ => return Err(bad()),
                }
            }
            "keep_aspect" => self.keep_aspect = parse_bool(v).ok_or_else(bad)?,
            "fps_limit" => self.fps_limit = v.parse().map_err(|_| bad())?,
            "show_fps" => self.show_fps = parse_bool(v).ok_or_else(bad)?,
            "debug_view" => {
                self.debug_view = match v {
                    "normal" => DebugView::Normal,
                    "textures" => DebugView::Textures,
                    "vertex_colors" => DebugView::VertexColors,
                    "raw_surface" => DebugView::RawSurface,
                    _ => return Err(bad()),
                }
            }
            "debug.flip_winding" => self.flip_winding = parse_bool(v).ok_or_else(bad)?,
            "debug.no_cull" => self.no_cull = parse_bool(v).ok_or_else(bad)?,
            "debug.no_depth" => self.no_depth = parse_bool(v).ok_or_else(bad)?,
            "debug.no_viewport_origin" => self.no_viewport_origin = parse_bool(v).ok_or_else(bad)?,
            "amd.use_vulkan" => self.amd.use_vulkan = parse_bool(v).ok_or_else(bad)?,
            "amd.prefer_this_gpu" => self.amd.prefer_this_gpu = parse_bool(v).ok_or_else(bad)?,
            "amd.upscaler" => self.amd.upscaler = parse_bool(v).ok_or_else(bad)?,
            "amd.device" => {
                self.handheld.device = match v {
                    "auto" => Handheld::Auto,
                    "rog_ally" => Handheld::RogAlly,
                    "rog_ally_x" => Handheld::RogAllyX,
                    "steam_deck" => Handheld::SteamDeck,
                    _ => return Err(bad()),
                }
            }
            "amd.power" => {
                self.handheld.power = match v {
                    "silent" => PowerMode::Silent,
                    "performance" => PowerMode::Performance,
                    "turbo" => PowerMode::Turbo,
                    "manual" => PowerMode::Manual,
                    _ => return Err(bad()),
                }
            }
            "amd.tdp_watts" => self.handheld.tdp_watts = v.parse::<u32>().map_err(|_| bad())?.clamp(4, 54),
            "nvidia.use_vulkan" => self.nvidia.use_vulkan = parse_bool(v).ok_or_else(bad)?,
            "nvidia.prefer_this_gpu" => self.nvidia.prefer_this_gpu = parse_bool(v).ok_or_else(bad)?,
            "nvidia.upscaler" => self.nvidia.upscaler = parse_bool(v).ok_or_else(bad)?,
            _ => return Err(format!("{k}: no such setting")),
        }
        Ok(())
    }

    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let _ = s.set(k, v); // a bad or unknown line keeps the default
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let b = |x: bool| if x { "1" } else { "0" };
        format!(
            "window_scale={}\nfilter={}\nkeep_aspect={}\nfps_limit={}\nshow_fps={}\ndebug_view={}\ndebug.flip_winding={}\ndebug.no_cull={}\ndebug.no_depth={}\ndebug.no_viewport_origin={}\namd.use_vulkan={}\namd.prefer_this_gpu={}\namd.upscaler={}\namd.device={}\namd.power={}\namd.tdp_watts={}\nnvidia.use_vulkan={}\nnvidia.prefer_this_gpu={}\nnvidia.upscaler={}\n",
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
            b(self.flip_winding),
            b(self.no_cull),
            b(self.no_depth),
            b(self.no_viewport_origin),
            b(self.amd.use_vulkan),
            b(self.amd.prefer_this_gpu),
            b(self.amd.upscaler),
            match self.handheld.device {
                Handheld::Auto => "auto",
                Handheld::RogAlly => "rog_ally",
                Handheld::RogAllyX => "rog_ally_x",
                Handheld::SteamDeck => "steam_deck",
            },
            match self.handheld.power {
                PowerMode::Silent => "silent",
                PowerMode::Performance => "performance",
                PowerMode::Turbo => "turbo",
                PowerMode::Manual => "manual",
            },
            self.handheld.tdp_watts,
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
        s.handheld = HandheldSettings { device: Handheld::RogAllyX, power: PowerMode::Manual, tdp_watts: 25 };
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
    fn silly_values_are_clamped_or_refused_with_a_reason() {
        assert_eq!(VideoSettings::parse("window_scale=99\n").window_scale, 4.0);
        let mut s = VideoSettings::default();
        assert!(s.set("show_fps", "maybe").unwrap_err().contains("show_fps"));
        assert!(s.set("nope", "1").unwrap_err().contains("no such setting"));
        assert!(s.set("amd.tdp_watts", "1000").is_ok());
        assert_eq!(s.handheld.tdp_watts, 54);
    }

    #[test]
    fn machines_are_told_apart_by_their_bios_product_name() {
        assert_eq!(classify_machine("ROG Ally RC71L"), Some(Handheld::RogAlly));
        assert_eq!(classify_machine("ROG Ally X RC72LA"), Some(Handheld::RogAllyX));
        assert_eq!(classify_machine("Jupiter"), Some(Handheld::SteamDeck));
        assert_eq!(classify_machine("Galileo"), Some(Handheld::SteamDeck));
        assert_eq!(classify_machine("Some Desktop"), None);
    }
}
