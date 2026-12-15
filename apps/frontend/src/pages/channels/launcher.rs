//! Launcher channels: an app installed on this PC that StreamIt starts.
//!
//! A launcher channel is the simplest kind: StreamIt does not stream anything
//! itself, it finds the vendor's own app and starts it. PlayStation Plus is
//! one (Sony's PC app streams PS Plus games from Sony's cloud).
//!
//! # Finding the app
//!
//! Each app has one default location ([`LauncherApp::default_path`]). If the
//! user has set a custom path in the Channels settings, that path is checked
//! instead, and only that path: it can be the program itself or a folder,
//! which is searched for the program's file name a few levels down. An app
//! that is not found is not offered.
//!
//! Detection runs once when the client starts ([`detect_at_startup`]) and
//! again whenever a custom path changes or the user asks to check again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

/// An app a launcher channel starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherApp {
    /// Stable id, used as the key for its custom path.
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// The program's file name, searched for inside a custom folder.
    pub exe_name: &'static str,
    /// Where the vendor's installer puts it.
    pub default_path: &'static str,
}

/// Sony's PlayStation Plus PC app: streams PS Plus games from Sony's cloud.
pub const PLAYSTATION_PLUS: LauncherApp = LauncherApp {
    id: "playstation-plus",
    name: "PlayStation Plus",
    description: "Stream PlayStation Plus games from Sony's cloud with Sony's PlayStation Plus app.",
    exe_name: "pspluslauncher.exe",
    default_path: r"C:\Program Files (x86)\PlayStationPlus\pspluslauncher.exe",
};

/// A channel and the launcher apps it offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherChannel {
    pub id: &'static str,
    pub name: &'static str,
    pub apps: &'static [LauncherApp],
}

/// Every launcher channel, in the order the Channels page shows them.
pub const LAUNCHER_CHANNELS: &[LauncherChannel] =
    &[LauncherChannel { id: "playstation", name: "PlayStation", apps: &[PLAYSTATION_PLUS] }];

/// How deep a custom folder is searched for the program.
const MAX_SCAN_DEPTH: usize = 3;

/// Where `app` is on this PC, or `None` if it isn't found.
///
/// With a custom path set, only that path is checked: the file itself if it
/// is one, otherwise the folder and its subfolders (up to
/// [`MAX_SCAN_DEPTH`] levels) for [`LauncherApp::exe_name`].
pub fn find_app(app: &LauncherApp, custom: Option<&Path>) -> Option<PathBuf> {
    match custom {
        Some(path) if path.is_file() => Some(path.to_path_buf()),
        Some(path) if path.is_dir() => scan_for(path, app.exe_name, MAX_SCAN_DEPTH),
        Some(_) => None,
        None => {
            let default = PathBuf::from(app.default_path);
            default.is_file().then_some(default)
        }
    }
}

/// Searches `dir` for a file named `exe_name` (case-insensitively, as
/// Windows does), breadth first so the shallowest match wins.
fn scan_for(dir: &Path, exe_name: &str, depth: usize) -> Option<PathBuf> {
    let mut level = vec![dir.to_path_buf()];
    for _ in 0..=depth {
        let mut next = Vec::new();
        for folder in &level {
            let Ok(entries) = std::fs::read_dir(folder) else { continue };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                if path.is_file() && entry.file_name().to_string_lossy().eq_ignore_ascii_case(exe_name) {
                    return Some(path);
                }
                if path.is_dir() {
                    next.push(path);
                }
            }
        }
        level = next;
    }
    None
}

/// Starts the app in its own process and returns at once. The app opens its
/// own window; StreamIt keeps running.
pub fn launch(exe: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(exe);
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Couldn't start {}: {err}", exe.display()))
}

// ---------------------------------------------------------------------------
// Settings: custom paths
// ---------------------------------------------------------------------------

/// The Channels settings, saved as `<config dir>/StreamIt/channels.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettings {
    /// App id → the path the user set for it.
    pub custom_paths: BTreeMap<String, String>,
}

impl ChannelSettings {
    pub fn custom_path(&self, app: &LauncherApp) -> Option<PathBuf> {
        self.custom_paths
            .get(app.id)
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    }

    /// Sets or, with an empty path, clears the custom path for `app`.
    pub fn set_custom_path(&mut self, app: &LauncherApp, path: &str) {
        let path = path.trim();
        if path.is_empty() {
            self.custom_paths.remove(app.id);
        } else {
            self.custom_paths.insert(app.id.to_string(), path.to_string());
        }
    }

    pub fn load_from(path: &Path) -> ChannelSettings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        std::fs::write(path, text).map_err(|err| err.to_string())
    }
}

/// `<config dir>/StreamIt/channels.json`.
pub fn settings_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("StreamIt").join("channels.json"))
}

pub fn load_settings() -> ChannelSettings {
    settings_path().map(|p| ChannelSettings::load_from(&p)).unwrap_or_default()
}

pub fn save_settings(settings: &ChannelSettings) -> Result<(), String> {
    let path = settings_path().ok_or("couldn't find a per-user config folder")?;
    settings.save_to(&path)
}

// ---------------------------------------------------------------------------
// Detection, done at startup
// ---------------------------------------------------------------------------

/// Where each app was found: app id → program path. Apps not found are absent.
pub type Detected = BTreeMap<&'static str, PathBuf>;

static DETECTED: RwLock<Option<Detected>> = RwLock::new(None);

/// Checks every launcher app against `settings`.
pub fn detect(settings: &ChannelSettings) -> Detected {
    LAUNCHER_CHANNELS
        .iter()
        .flat_map(|channel| channel.apps.iter())
        .filter_map(|app| find_app(app, settings.custom_path(app).as_deref()).map(|path| (app.id, path)))
        .collect()
}

/// Runs detection and remembers the result for the Channels page. Called
/// once when the client starts, and again after a settings change.
pub fn detect_at_startup() -> Detected {
    let found = detect(&load_settings());
    *DETECTED.write().unwrap_or_else(|p| p.into_inner()) = Some(found.clone());
    found
}

/// The last detection result, running it first if it never ran.
pub fn detected() -> Detected {
    if let Some(found) = DETECTED.read().unwrap_or_else(|p| p.into_inner()).clone() {
        return found;
    }
    detect_at_startup()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_in(dir: &Path) -> LauncherApp {
        // Same app, but with its default location inside the test folder.
        let default: &'static str =
            Box::leak(dir.join("PlayStationPlus").join("pspluslauncher.exe").display().to_string().into_boxed_str());
        LauncherApp { default_path: default, ..PLAYSTATION_PLUS }
    }

    #[test]
    fn the_default_install_is_found_and_a_missing_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_in(dir.path());
        assert_eq!(find_app(&app, None), None);

        let exe = PathBuf::from(app.default_path);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_app(&app, None), Some(exe));
    }

    #[test]
    fn a_custom_folder_is_scanned_and_replaces_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_in(dir.path());
        // Installed at the default location too: the custom path still wins.
        let default = PathBuf::from(app.default_path);
        std::fs::create_dir_all(default.parent().unwrap()).unwrap();
        std::fs::write(&default, b"").unwrap();

        let custom = dir.path().join("Games");
        let nested = custom.join("Sony").join("PS Plus").join("PSPlusLauncher.exe");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, b"").unwrap();
        assert_eq!(find_app(&app, Some(&custom)), Some(nested), "found case-insensitively, two levels down");

        let empty = dir.path().join("Empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(find_app(&app, Some(&empty)), None, "a custom path is the only place looked");
        assert_eq!(find_app(&app, Some(&dir.path().join("missing"))), None);
    }

    #[test]
    fn a_custom_path_can_name_the_program_itself() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("pspluslauncher.exe");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_app(&app_in(dir.path()), Some(&exe)), Some(exe));
    }

    #[test]
    fn the_scan_stops_at_its_depth() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a/b/c/d/e/pspluslauncher.exe");
        std::fs::create_dir_all(deep.parent().unwrap()).unwrap();
        std::fs::write(&deep, b"").unwrap();
        assert_eq!(find_app(&app_in(dir.path()), Some(dir.path())), None);
    }

    #[test]
    fn custom_paths_save_load_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("StreamIt/channels.json");
        let mut settings = ChannelSettings::default();
        settings.set_custom_path(&PLAYSTATION_PLUS, r"  D:\Games\PlayStationPlus  ");
        settings.save_to(&path).unwrap();
        let loaded = ChannelSettings::load_from(&path);
        assert_eq!(loaded.custom_path(&PLAYSTATION_PLUS), Some(PathBuf::from(r"D:\Games\PlayStationPlus")));

        let mut cleared = loaded;
        cleared.set_custom_path(&PLAYSTATION_PLUS, "  ");
        assert_eq!(cleared.custom_path(&PLAYSTATION_PLUS), None);
        assert_eq!(ChannelSettings::load_from(&dir.path().join("none.json")), ChannelSettings::default());
    }

    #[test]
    fn detection_lists_only_apps_that_were_found() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = ChannelSettings::default();
        settings.set_custom_path(&PLAYSTATION_PLUS, &dir.path().display().to_string());
        assert!(detect(&settings).is_empty());

        let exe = dir.path().join("pspluslauncher.exe");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(detect(&settings).get("playstation-plus"), Some(&exe));
    }
}
