//! Working out which Xbox console a game is for, so the right core runs it.
//!
//! Detection reads only the first bytes of a file, or looks for well-known
//! files in a folder. It never loads or runs anything.
//!
//! | Signal | Console |
//! | --- | --- |
//! | file starts with `XBEH` | original Xbox |
//! | file starts with `XEX2` or `XEX1` | Xbox 360 |
//! | `MZ` executable in a folder with `MicrosoftGame.Config` | Xbox One / Series (GDK) |
//! | folder holds `default.xbe` / `default.xex` | original Xbox / Xbox 360 |
//!
//! Disc images are not recognised yet.

use std::io::Read;
use std::path::Path;

/// The console family a game belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Console {
    /// The original Xbox (2001): x86, `.xbe` executables.
    Xbox,
    /// The Xbox 360: PowerPC, `.xex` executables.
    Xbox360,
    /// Xbox One and Series X|S: x86-64, GDK packages.
    Gdk,
}

impl Console {
    pub fn name(self) -> &'static str {
        match self {
            Console::Xbox => "Xbox",
            Console::Xbox360 => "Xbox 360",
            Console::Gdk => "Xbox One / Series (GDK)",
        }
    }

    /// Whether game code runs natively on an x86-64 PC, so no CPU
    /// translator is needed.
    pub fn runs_natively(self) -> bool {
        !matches!(self, Console::Xbox360)
    }
}

/// What was recognised, and by what.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    XbeHeader,
    XexHeader,
    GdkConfig,
    DefaultXbe,
    DefaultXex,
    /// An `.appx`/`.msix` package: how Xbox One dev-mode (UWP) apps ship.
    UwpPackage,
}

/// A detection result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detected {
    pub console: Console,
    pub evidence: Evidence,
}

/// Classifies an executable from its first bytes.
///
/// `MZ` (a Windows-format executable) alone is *not* enough: it could be any
/// PC program. It only means GDK when [`detect_path`] also finds the
/// package's `MicrosoftGame.Config` beside it.
pub fn detect_header(header: &[u8]) -> Option<Detected> {
    match header.get(..4)? {
        b"XBEH" => Some(Detected { console: Console::Xbox, evidence: Evidence::XbeHeader }),
        b"XEX2" | b"XEX1" => Some(Detected { console: Console::Xbox360, evidence: Evidence::XexHeader }),
        _ => None,
    }
}

fn read_header(path: &Path) -> std::io::Result<[u8; 4]> {
    let mut buf = [0u8; 4];
    std::fs::File::open(path)?.read_exact(&mut buf)?;
    Ok(buf)
}

/// File names compared the way Windows does: ignoring case.
fn find_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name) && e.path().is_file())
        .map(|e| e.path())
}

/// Detects what `path` is: a game file, or a game folder.
///
/// `None` when nothing is recognised. Unreadable or too-short files are
/// "not recognised", not errors.
pub fn detect_path(path: &Path) -> Option<Detected> {
    if path.is_file() {
        let header = read_header(path).ok()?;
        if let Some(found) = detect_header(&header) {
            return Some(found);
        }
        // Xbox One homebrew and dev-mode apps are UWP packages: zip files (they
        // start with "PK") named .appx/.msix or the bundle forms. Same x86-64
        // family as GDK, so they land in the same core.
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if header.starts_with(b"PK") && matches!(ext.as_str(), "appx" | "msix" | "appxbundle" | "msixbundle") {
            return Some(Detected { console: Console::Gdk, evidence: Evidence::UwpPackage });
        }
        // A bare MZ executable is GDK only beside its package config.
        if header.starts_with(b"MZ") {
            let dir = path.parent()?;
            if find_file(dir, "MicrosoftGame.Config").is_some() {
                return Some(Detected { console: Console::Gdk, evidence: Evidence::GdkConfig });
            }
        }
        return None;
    }
    if path.is_dir() {
        if find_file(path, "MicrosoftGame.Config").is_some() {
            return Some(Detected { console: Console::Gdk, evidence: Evidence::GdkConfig });
        }
        if let Some(xbe) = find_file(path, "default.xbe") {
            return Some(
                detect_path(&xbe).unwrap_or(Detected { console: Console::Xbox, evidence: Evidence::DefaultXbe }),
            );
        }
        if let Some(xex) = find_file(path, "default.xex") {
            return Some(
                detect_path(&xex).unwrap_or(Detected { console: Console::Xbox360, evidence: Evidence::DefaultXex }),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_are_told_apart_by_their_first_four_bytes() {
        assert_eq!(detect_header(b"XBEH\0\0").unwrap().console, Console::Xbox);
        assert_eq!(detect_header(b"XEX2....").unwrap().console, Console::Xbox360);
        assert_eq!(detect_header(b"XEX1....").unwrap().console, Console::Xbox360);
        assert_eq!(detect_header(b"MZ\x90\0"), None, "a plain PC executable is not a console game");
        assert_eq!(detect_header(b"XB"), None, "too short");
        assert_eq!(detect_header(b""), None);
    }

    #[test]
    fn uwp_packages_are_xbox_one_apps_but_only_if_they_are_zips() {
        let dir = std::env::temp_dir().join(format!("xbcl-uwp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("game.appx");
        std::fs::write(&good, b"PK\x03\x04rest").unwrap();
        let fake = dir.join("fake.appx");
        std::fs::write(&fake, b"not a zip").unwrap();
        assert_eq!(detect_path(&good).map(|d| d.evidence), Some(Evidence::UwpPackage));
        assert_eq!(detect_path(&fake), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_360_needs_a_cpu_translator() {
        assert!(Console::Xbox.runs_natively());
        assert!(Console::Gdk.runs_natively());
        assert!(!Console::Xbox360.runs_natively());
    }

    #[test]
    fn files_are_detected_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let xbe = dir.path().join("game.xbe");
        std::fs::write(&xbe, b"XBEHrest of header").unwrap();
        assert_eq!(detect_path(&xbe).unwrap(), Detected { console: Console::Xbox, evidence: Evidence::XbeHeader });

        let short = dir.path().join("tiny.bin");
        std::fs::write(&short, b"XB").unwrap();
        assert_eq!(detect_path(&short), None);
        assert_eq!(detect_path(&dir.path().join("missing.xex")), None);
    }

    #[test]
    fn a_pc_executable_is_gdk_only_beside_its_package_config() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Game.exe");
        std::fs::write(&exe, b"MZ\x90\0\x03\0\0\0").unwrap();
        assert_eq!(detect_path(&exe), None, "no config: just a PC program");

        std::fs::write(dir.path().join("microsoftgame.config"), b"<Game/>").unwrap();
        let found = detect_path(&exe).unwrap();
        assert_eq!(found, Detected { console: Console::Gdk, evidence: Evidence::GdkConfig });
        assert_eq!(detect_path(dir.path()).unwrap().console, Console::Gdk, "the folder too, case-insensitively");
    }

    #[test]
    fn game_folders_are_recognised_by_their_default_executable() {
        let xbox = tempfile::tempdir().unwrap();
        std::fs::write(xbox.path().join("default.xbe"), b"XBEH").unwrap();
        assert_eq!(detect_path(xbox.path()).unwrap().console, Console::Xbox);

        let x360 = tempfile::tempdir().unwrap();
        std::fs::write(x360.path().join("default.xex"), b"XEX2").unwrap();
        assert_eq!(detect_path(x360.path()).unwrap().console, Console::Xbox360);

        // The name alone is accepted when the header can't be read.
        let odd = tempfile::tempdir().unwrap();
        std::fs::write(odd.path().join("default.xbe"), b"??").unwrap();
        assert_eq!(detect_path(odd.path()).unwrap().evidence, Evidence::DefaultXbe);

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(detect_path(empty.path()), None);
    }
}
