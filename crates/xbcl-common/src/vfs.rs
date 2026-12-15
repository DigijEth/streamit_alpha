//! The file system a game sees.
//!
//! A console game names files by drive letter, such as `D:\media\intro.bik`.
//! [`Vfs`] maps each drive to a folder on the PC, and keeps the game folder
//! **read-only**: anything the game writes goes to a separate overlay folder,
//! and reads look at the overlay first. The game's files are never modified,
//! so a game can be deleted and re-added, or run twice, without side effects.
//!
//! Paths the game uses are checked so they can't escape their drive:
//! `..` and absolute host paths are refused.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

/// A drive: a read-only base folder and a writable overlay folder.
#[derive(Debug, Clone)]
struct Drive {
    base: Option<PathBuf>,
    overlay: PathBuf,
}

/// Why a path was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VfsError {
    #[error("no such drive: {0}")]
    NoDrive(char),
    #[error("the path is not valid for a console drive: {0}")]
    BadPath(String),
}

#[derive(Debug, Default)]
pub struct Vfs {
    drives: HashMap<char, Drive>,
}

/// Splits `D:\a\b.txt` (either slash direction) into the drive and the
/// relative path inside it.
fn split(path: &str) -> Result<(char, PathBuf), VfsError> {
    let bad = || VfsError::BadPath(path.to_string());
    let mut chars = path.chars();
    let letter = chars.next().filter(|c| c.is_ascii_alphabetic()).ok_or_else(bad)?;
    if chars.next() != Some(':') {
        return Err(bad());
    }
    let rest = chars.as_str().replace('\\', "/");
    let mut relative = PathBuf::new();
    for part in rest.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." || part.contains(':') {
            return Err(bad());
        }
        relative.push(part);
    }
    Ok((letter.to_ascii_uppercase(), relative))
}

impl Vfs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mounts `base` (read-only; `None` for a drive that starts empty, like
    /// a save partition) as `letter`, with writes going to `overlay`.
    pub fn mount(&mut self, letter: char, base: Option<PathBuf>, overlay: PathBuf) {
        self.drives.insert(letter.to_ascii_uppercase(), Drive { base, overlay });
    }

    fn drive(&self, letter: char) -> Result<&Drive, VfsError> {
        self.drives.get(&letter).ok_or(VfsError::NoDrive(letter))
    }

    /// The host file a read of `path` should open: the overlay's copy if the
    /// game has written one, otherwise the game folder's. `Ok(None)` when it
    /// exists in neither.
    pub fn resolve_read(&self, path: &str) -> Result<Option<PathBuf>, VfsError> {
        let (letter, relative) = split(path)?;
        let drive = self.drive(letter)?;
        let overlaid = drive.overlay.join(&relative);
        if overlaid.exists() {
            return Ok(Some(overlaid));
        }
        Ok(drive.base.as_ref().map(|b| b.join(&relative)).filter(|p| p.exists()))
    }

    /// The host file a write of `path` goes to: always in the overlay.
    pub fn resolve_write(&self, path: &str) -> Result<PathBuf, VfsError> {
        let (letter, relative) = split(path)?;
        Ok(self.drive(letter)?.overlay.join(relative))
    }

    /// Reads a whole file as the game would see it.
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        match self.resolve_read(path).map_err(to_io)? {
            Some(host) => std::fs::read(host),
            None => Err(io::Error::new(io::ErrorKind::NotFound, path.to_string())),
        }
    }

    /// Writes a whole file into the overlay, creating folders as needed. The
    /// game folder is untouched.
    pub fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let host = self.resolve_write(path).map_err(to_io)?;
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(host, data)
    }

    /// Whether `path` exists as the game would see it.
    pub fn exists(&self, path: &str) -> bool {
        matches!(self.resolve_read(path), Ok(Some(_)))
    }
}

fn to_io(err: VfsError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, err.to_string())
}

/// Whether `child` is inside `parent` once both are cleaned of `.` and `..`
/// (for checking a host path a core was handed).
pub fn is_within(parent: &Path, child: &Path) -> bool {
    fn clean(p: &Path) -> Vec<std::ffi::OsString> {
        let mut out: Vec<std::ffi::OsString> = Vec::new();
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                other => out.push(other.as_os_str().to_os_string()),
            }
        }
        out
    }
    let (p, c) = (clean(parent), clean(child));
    c.len() >= p.len() && c[..p.len()] == p[..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Vfs) {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        std::fs::create_dir_all(game.join("media")).unwrap();
        std::fs::write(game.join("media").join("intro.bik"), b"original").unwrap();
        let mut vfs = Vfs::new();
        vfs.mount('d', Some(game), dir.path().join("overlay-d"));
        vfs.mount('E', None, dir.path().join("saves"));
        (dir, vfs)
    }

    #[test]
    fn paths_split_into_drive_and_relative_path_either_slash_way() {
        assert_eq!(split(r"D:\media\intro.bik").unwrap(), ('D', PathBuf::from("media").join("intro.bik")));
        assert_eq!(split("d:/media//./intro.bik").unwrap(), ('D', PathBuf::from("media").join("intro.bik")));
        assert_eq!(split(r"D:\").unwrap(), ('D', PathBuf::new()));
        for bad in ["media/intro.bik", r"\\host\share", r"D:\..\secret", r"D:\a\..\..\b", "DD:\\x", "D:\\C:\\x", ""] {
            assert!(split(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_come_from_the_game_folder() {
        let (_dir, vfs) = setup();
        assert_eq!(vfs.read(r"D:\media\intro.bik").unwrap(), b"original");
        assert!(vfs.exists(r"d:\MEDIA\intro.bik") || cfg!(not(windows)));
        assert!(!vfs.exists(r"D:\nothing.bin"));
        assert_eq!(vfs.read(r"D:\nothing.bin").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(vfs.resolve_read(r"Q:\x"), Err(VfsError::NoDrive('Q')));
    }

    #[test]
    fn writes_go_to_the_overlay_and_the_game_folder_never_changes() {
        let (dir, vfs) = setup();
        vfs.write(r"D:\media\intro.bik", b"patched").unwrap();
        vfs.write(r"D:\profile\save.dat", b"progress").unwrap();
        assert_eq!(vfs.read(r"D:\media\intro.bik").unwrap(), b"patched", "the overlay wins on reads");
        assert_eq!(vfs.read(r"D:\profile\save.dat").unwrap(), b"progress");
        let untouched = std::fs::read(dir.path().join("game").join("media").join("intro.bik")).unwrap();
        assert_eq!(untouched, b"original");
        assert!(!dir.path().join("game").join("profile").exists());
    }

    #[test]
    fn a_drive_with_no_base_starts_empty() {
        let (_dir, vfs) = setup();
        assert!(!vfs.exists(r"E:\save.bin"));
        vfs.write(r"E:\save.bin", b"1").unwrap();
        assert!(vfs.exists(r"E:\save.bin"));
    }

    #[test]
    fn escaping_a_drive_is_refused() {
        let (_dir, vfs) = setup();
        assert!(vfs.write(r"D:\..\escape.txt", b"x").is_err());
        assert!(vfs.read(r"D:\..\..\game").is_err());
    }

    #[test]
    fn host_paths_can_be_checked_for_containment() {
        let root = Path::new("/a/b");
        assert!(is_within(root, Path::new("/a/b/c/d")));
        assert!(is_within(root, Path::new("/a/b/c/../d")));
        assert!(!is_within(root, Path::new("/a/b/../x")));
        assert!(!is_within(root, Path::new("/a")));
    }
}
