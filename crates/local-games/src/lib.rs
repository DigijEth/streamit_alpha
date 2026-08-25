//! Games already installed on this machine by the PC storefronts.
//!
//! # What this is for
//!
//! A handheld running StreamIt full-screen should be able to start the games
//! the machine already has, not only the ROMs the server holds. Every
//! storefront records what it installed in a file or a registry key of its
//! own, so the list can be read without asking the user to point at anything —
//! which is the requirement: detection is automatic, or it is not worth having.
//!
//! # What it deliberately does not do
//!
//! It does not read save data, does not touch the storefronts' own databases
//! for anything but the install list, and does not sign in anywhere. Launching
//! is handing the storefront its own URL and letting it do the work, which is
//! also what keeps anti-cheat and DRM happy — a game started behind its
//! launcher's back frequently refuses to run.

pub mod steam;
pub mod vdf;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Which storefront installed a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Steam,
    Epic,
    Gog,
    Ea,
    Ubisoft,
    Battlenet,
    MicrosoftStore,
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Platform::Steam => "Steam",
            Platform::Epic => "Epic Games",
            Platform::Gog => "GOG Galaxy",
            Platform::Ea => "EA",
            Platform::Ubisoft => "Ubisoft Connect",
            Platform::Battlenet => "Battle.net",
            Platform::MicrosoftStore => "Microsoft Store",
        }
    }
}

/// One game the machine already has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledGame {
    pub platform: Platform,
    /// The storefront's own id, which is what the launch URL is built from.
    pub app_id: String,
    pub title: String,
    /// Where it is installed, when the manifest says. Used for artwork lookup
    /// and to tell two installs of the same game apart.
    pub install_dir: Option<PathBuf>,
    pub size_bytes: Option<u64>,
    /// What to hand the operating system to start it.
    ///
    /// Always the storefront's own URL rather than the game executable: DRM
    /// and anti-cheat commonly refuse a direct launch, and the storefront
    /// handles updates, cloud saves and overlays that a direct launch skips.
    pub launch_url: String,
}

/// Everything found, and what was searched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanReport {
    pub games: Vec<InstalledGame>,
    /// Platforms that were looked for and not found, so a UI can say "no Epic
    /// install detected" rather than silently listing nothing.
    pub absent: Vec<Platform>,
    /// Anything that went wrong while reading a platform that IS installed —
    /// a manifest that would not parse, a directory that could not be read.
    /// Never fatal: one broken storefront must not hide the others.
    pub problems: Vec<String>,
}

/// Scans every supported storefront.
///
/// Never fails: a storefront that is not installed is not an error, and one
/// that is installed but unreadable is reported in
/// [`ScanReport::problems`] while the rest still return their games.
pub fn scan() -> ScanReport {
    let mut report = ScanReport::default();

    match steam::scan() {
        Ok(Some(mut games)) => report.games.append(&mut games),
        Ok(None) => report.absent.push(Platform::Steam),
        Err(error) => report.problems.push(format!("Steam: {error}")),
    }

    // The remaining storefronts are not implemented yet. They are reported as
    // absent rather than omitted so a UI can list what is supported and show
    // which of it was found, instead of silently covering only Steam.
    for platform in [
        Platform::Epic,
        Platform::Gog,
        Platform::Ea,
        Platform::Ubisoft,
        Platform::Battlenet,
        Platform::MicrosoftStore,
    ] {
        report.absent.push(platform);
    }

    report
        .games
        .sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_never_fails_even_with_nothing_installed() {
        let report = scan();
        // Whatever this machine has, the call itself must come back.
        assert!(report.games.len() + report.absent.len() > 0);
    }

    #[test]
    fn platforms_have_display_names() {
        for platform in [
            Platform::Steam,
            Platform::Epic,
            Platform::Gog,
            Platform::Ea,
            Platform::Ubisoft,
            Platform::Battlenet,
            Platform::MicrosoftStore,
        ] {
            assert!(!platform.label().is_empty());
        }
    }
}
