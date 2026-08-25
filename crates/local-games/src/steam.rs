//! Steam: where it keeps its libraries, and what is installed in them.
//!
//! Steam records every library folder in `steamapps/libraryfolders.vdf` and
//! every installed game in a `steamapps/appmanifest_<appid>.acf` beside it.
//! Both are plain text, both are readable without Steam running, and the same
//! layout is used on Linux and macOS — which is why Steam is the storefront
//! worth doing first: no registry, no database, no platform-specific code
//! beyond knowing where Steam itself lives.

use std::path::{Path, PathBuf};

use crate::{InstalledGame, Platform};
use crate::vdf;

/// A game whose install is not complete is skipped: `StateFlags` is a bitfield
/// and bit 2 (`4`) is "fully installed". Listing a half-downloaded game gives
/// the user a tile that cannot start.
const STATE_FULLY_INSTALLED: u64 = 4;

/// Steam installs runtimes and redistributables into the same library as
/// games, with the same manifest shape. They have no launch of their own and
/// listing them puts entries in a games menu that do nothing when picked.
///
/// Matched by app id rather than by name: the names are localised, the ids are
/// not.
const NOT_GAMES: &[&str] = &[
    "228980",  // Steamworks Common Redistributables
    "1070560", // Steam Linux Runtime 1.0 (scout)
    "1391110", // Steam Linux Runtime 2.0 (soldier)
    "1628350", // Steam Linux Runtime 3.0 (sniper)
    "1493710", // Proton Experimental
];

/// Proton and the other compatibility tools are versioned, so they cannot be
/// listed by id — their names are stable instead.
fn is_compatibility_tool(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.starts_with("proton")
        || lower.starts_with("steam linux runtime")
        || lower.starts_with("steamworks common")
}

/// Scans every Steam library.
///
/// `Ok(None)` means Steam is not installed, which is not a problem. `Err` is
/// only for a Steam that IS installed and could not be read.
pub fn scan() -> std::io::Result<Option<Vec<InstalledGame>>> {
    let Some(root) = steam_root() else {
        return Ok(None);
    };

    let mut games = Vec::new();
    for library in library_paths(&root) {
        let steamapps = library.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&steamapps) else {
            // A library folder recorded in the VDF but absent from disk is
            // ordinary — an external drive that is not plugged in.
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(game) = game_from_manifest(&text, &steamapps) {
                games.push(game);
            }
        }
    }
    Ok(Some(games))
}

/// Where Steam itself is installed.
///
/// The default locations are checked directly rather than going through the
/// registry, so the same code path works on every platform. `STEAM_PATH` wins
/// when set, which is how a non-standard install is handled without asking the
/// user to configure anything.
fn steam_root() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("STEAM_PATH") {
        let path = PathBuf::from(explicit);
        if path.join("steamapps").is_dir() {
            return Some(path);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Ok(base) = std::env::var(var) {
                candidates.push(PathBuf::from(base).join("Steam"));
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let home = PathBuf::from(home);
            // The layout Steam uses on Linux, and the Flatpak one beside it.
            candidates.push(home.join(".steam/steam"));
            candidates.push(home.join(".local/share/Steam"));
            candidates.push(home.join(".var/app/com.valvesoftware.Steam/data/Steam"));
            // macOS.
            candidates.push(home.join("Library/Application Support/Steam"));
        }
    }

    candidates.into_iter().find(|path| path.join("steamapps").is_dir())
}

/// Every library folder Steam knows about, the install root included.
///
/// Games are commonly spread across drives — this machine has one library
/// under Program Files and another on a second disk — so reading only the
/// install root would miss most of a collection.
fn library_paths(root: &Path) -> Vec<PathBuf> {
    let mut paths = vec![root.to_path_buf()];

    let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = std::fs::read_to_string(&vdf_path) {
        let parsed = vdf::parse(&text);
        for (_, entry) in parsed.entries() {
            if let Some(path) = entry.get_str("path") {
                let path = PathBuf::from(path);
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Builds a game from one `appmanifest_*.acf`, or `None` when it does not
/// describe a fully installed game.
fn game_from_manifest(text: &str, steamapps: &Path) -> Option<InstalledGame> {
    let parsed = vdf::parse(text);
    let app_id = parsed.get_str("appid")?.to_string();
    let title = parsed.get_str("name")?.trim().to_string();
    if app_id.is_empty() || title.is_empty() {
        return None;
    }

    if NOT_GAMES.contains(&app_id.as_str()) || is_compatibility_tool(&title) {
        return None;
    }

    let state: u64 = parsed
        .get_str("StateFlags")
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(0);
    if state & STATE_FULLY_INSTALLED == 0 {
        return None;
    }

    let install_dir = parsed
        .get_str("installdir")
        .map(|dir| steamapps.join("common").join(dir))
        .filter(|path| path.is_dir());

    Some(InstalledGame {
        platform: Platform::Steam,
        // `rungameid` rather than `run`: it is the form Steam's own shortcuts
        // use, and it works for non-Steam entries too.
        launch_url: format!("steam://rungameid/{app_id}"),
        app_id,
        title,
        install_dir,
        size_bytes: parsed.get_str("SizeOnDisk").and_then(|raw| raw.parse().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#""AppState"
{
	"appid"		"250820"
	"name"		"SteamVR"
	"StateFlags"		"4"
	"installdir"		"SteamVR"
	"SizeOnDisk"		"5796124569"
}"#;

    #[test]
    fn a_manifest_becomes_a_launchable_game() {
        let dir = tempfile::tempdir().expect("tempdir");
        let game = game_from_manifest(MANIFEST, dir.path()).expect("a game");
        assert_eq!(game.title, "SteamVR");
        assert_eq!(game.app_id, "250820");
        assert_eq!(game.launch_url, "steam://rungameid/250820");
        assert_eq!(game.size_bytes, Some(5_796_124_569));
        assert_eq!(game.platform, Platform::Steam);
    }

    /// A game still downloading would give the user a tile that cannot start.
    #[test]
    fn a_partially_installed_game_is_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let downloading = MANIFEST.replace(r#""StateFlags"		"4""#, r#""StateFlags"		"1026""#);
        assert!(game_from_manifest(&downloading, dir.path()).is_none());
    }

    #[test]
    fn a_manifest_with_no_name_is_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nameless = MANIFEST.replace(r#""name"		"SteamVR""#, r#""name"		"""#);
        assert!(game_from_manifest(&nameless, dir.path()).is_none());
    }

    /// Libraries on other drives are where most of a collection lives.
    #[test]
    fn every_library_folder_is_read_not_just_the_install_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let steamapps = dir.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).expect("create steamapps");
        std::fs::write(
            steamapps.join("libraryfolders.vdf"),
            "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}",
        )
        .expect("write vdf");

        let paths = library_paths(dir.path());
        assert!(paths.contains(&dir.path().to_path_buf()));
        assert!(paths.contains(&PathBuf::from(r"D:\SteamLibrary")));
    }

    /// Missing Steam is an ordinary answer, not a failure.
    #[test]
    fn a_machine_without_steam_reports_absence_rather_than_an_error() {
        // `scan` returns Ok either way; this asserts it does not panic and
        // does not error on whatever this machine happens to have.
        assert!(scan().is_ok());
    }
    /// Runtimes share the manifest shape but are not playable, and a menu
    /// entry that does nothing when picked is worse than an absent one.
    #[test]
    fn runtimes_and_redistributables_are_not_listed_as_games() {
        let dir = tempfile::tempdir().expect("tempdir");
        let redist = MANIFEST
            .replace(r#""appid"		"250820""#, r#""appid"		"228980""#)
            .replace(r#""name"		"SteamVR""#, r#""name"		"Steamworks Common Redistributables""#);
        assert!(game_from_manifest(&redist, dir.path()).is_none());

        let proton = MANIFEST.replace(r#""name"		"SteamVR""#, r#""name"		"Proton 9.0""#);
        assert!(game_from_manifest(&proton, dir.path()).is_none());
    }

}
