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
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::xiso::Xiso;

/// A disc image that can be shared: the game reads from it while a mount
/// daemon serves the same image to other programs.
pub type SharedDisc = Arc<Mutex<Xiso<std::fs::File>>>;

/// What is under a drive's overlay: a folder on the PC, or a disc image read in place.
#[derive(Clone)]
enum Base {
    Folder(PathBuf),
    Disc(SharedDisc),
}

impl std::fmt::Debug for Base {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Base::Folder(p) => write!(f, "Folder({})", p.display()),
            Base::Disc(_) => write!(f, "Disc(..)"),
        }
    }
}

/// A drive: a read-only base (folder or disc) and a writable overlay folder.
#[derive(Debug, Clone)]
struct Drive {
    base: Option<Base>,
    overlay: PathBuf,
}

/// What a game can learn about a file or folder without opening it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// One line of a folder listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirItem {
    pub name: String,
    pub stat: Stat,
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
        self.drives.insert(letter.to_ascii_uppercase(), Drive { base: base.map(Base::Folder), overlay });
    }

    /// Mounts a disc image as `letter`. Files are read straight out of the
    /// image (nothing is extracted); writes still go to `overlay`.
    pub fn mount_disc(&mut self, letter: char, disc: SharedDisc, overlay: PathBuf) {
        self.drives.insert(letter.to_ascii_uppercase(), Drive { base: Some(Base::Disc(disc)), overlay });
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
        Ok(match &drive.base {
            Some(Base::Folder(b)) => Some(b.join(&relative)).filter(|p| p.exists()),
            // A disc has no host path; use `stat`, `read_range` and `list` for those.
            _ => None,
        })
    }

    /// Size and kind of `path` as the game would see it (overlay first, then the base).
    pub fn stat(&self, path: &str) -> Result<Option<Stat>, VfsError> {
        let (letter, relative) = split(path)?;
        let drive = self.drive(letter)?;
        let of = |m: std::fs::Metadata| Stat { is_dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, modified: m.modified().ok() };
        if let Ok(m) = std::fs::metadata(drive.overlay.join(&relative)) {
            return Ok(Some(of(m)));
        }
        Ok(match &drive.base {
            Some(Base::Folder(b)) => std::fs::metadata(b.join(&relative)).ok().map(of),
            Some(Base::Disc(disc)) => disc.lock().ok().and_then(|mut d| d.find(&disc_path(&relative)).ok()).map(|e| Stat { is_dir: e.is_dir, size: if e.is_dir { 0 } else { u64::from(e.size) }, modified: None }),
            None => None,
        })
    }

    /// Reads up to `len` bytes of a file starting at `offset` (fewer at the end, none past it).
    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let (letter, relative) = split(path).map_err(to_io)?;
        let drive = self.drive(letter).map_err(to_io)?;
        let from_file = |file: PathBuf| -> io::Result<Vec<u8>> {
            let mut f = std::fs::File::open(file)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut data = Vec::new();
            f.take(len as u64).read_to_end(&mut data)?;
            Ok(data)
        };
        let overlaid = drive.overlay.join(&relative);
        if overlaid.is_file() {
            return from_file(overlaid);
        }
        match &drive.base {
            Some(Base::Folder(b)) => from_file(b.join(&relative)),
            Some(Base::Disc(disc)) => {
                let mut disc = disc.lock().map_err(|_| io::Error::other("disc lock poisoned"))?;
                let entry = disc.find(&disc_path(&relative)).map_err(disc_io)?;
                if entry.is_dir {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "that is a folder"));
                }
                let mut data = vec![0u8; len.min((u64::from(entry.size)).saturating_sub(offset) as usize)];
                let got = disc.read_file_at(&entry, offset, &mut data).map_err(disc_io)?;
                data.truncate(got);
                Ok(data)
            }
            None => Err(io::Error::new(io::ErrorKind::NotFound, path.to_string())),
        }
    }

    /// The contents of a folder: the base's entries with the overlay's added
    /// on top (an overlay entry hides a base entry of the same name).
    pub fn list(&self, path: &str) -> io::Result<Vec<DirItem>> {
        let (letter, relative) = split(path).map_err(to_io)?;
        let drive = self.drive(letter).map_err(to_io)?;
        let mut found: HashMap<String, DirItem> = HashMap::new();
        let mut add = |name: String, stat: Stat| {
            found.insert(name.to_ascii_lowercase(), DirItem { name, stat });
        };
        let mut any = false;
        let mut from_folder = |dir: PathBuf, add: &mut dyn FnMut(String, Stat)| -> bool {
            let Ok(rd) = std::fs::read_dir(dir) else { return false };
            for e in rd.flatten() {
                if let Ok(m) = e.metadata() {
                    add(e.file_name().to_string_lossy().into_owned(), Stat { is_dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, modified: m.modified().ok() });
                }
            }
            true
        };
        match &drive.base {
            Some(Base::Folder(b)) => any |= from_folder(b.join(&relative), &mut add),
            Some(Base::Disc(disc)) => {
                if let Ok(entries) = disc.lock().map_err(|_| io::Error::other("disc lock poisoned"))?.read_dir(&disc_path(&relative)) {
                    any = true;
                    for e in entries {
                        add(e.name, Stat { is_dir: e.is_dir, size: if e.is_dir { 0 } else { u64::from(e.size) }, modified: None });
                    }
                }
            }
            None => {}
        }
        any |= from_folder(drive.overlay.join(&relative), &mut add);
        if !any {
            return Err(io::Error::new(io::ErrorKind::NotFound, path.to_string()));
        }
        let mut items: Vec<DirItem> = found.into_values().collect();
        items.sort_by_key(|i| i.name.to_ascii_lowercase());
        Ok(items)
    }

    /// Makes sure the overlay holds a copy of `path` (for a game that wants to
    /// write a file that only exists in the base). Does nothing if it already does.
    pub fn materialize(&self, path: &str) -> io::Result<()> {
        let (letter, relative) = split(path).map_err(to_io)?;
        let drive = self.drive(letter).map_err(to_io)?;
        let target = drive.overlay.join(&relative);
        if target.exists() {
            return Ok(());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match &drive.base {
            Some(Base::Folder(b)) => {
                std::fs::copy(b.join(&relative), &target)?;
            }
            Some(Base::Disc(_)) => {
                let mut out = std::fs::File::create(&target)?;
                let mut at = 0u64;
                loop {
                    let chunk = self.read_range(path, at, 1 << 20)?;
                    if chunk.is_empty() {
                        break;
                    }
                    out.write_all(&chunk)?;
                    at += chunk.len() as u64;
                }
            }
            None => {}
        }
        Ok(())
    }

    /// The host file a write of `path` goes to: always in the overlay.
    pub fn resolve_write(&self, path: &str) -> Result<PathBuf, VfsError> {
        let (letter, relative) = split(path)?;
        Ok(self.drive(letter)?.overlay.join(relative))
    }

    /// Reads a whole file as the game would see it.
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        match self.stat(path).map_err(to_io)? {
            Some(s) if !s.is_dir => self.read_range(path, 0, usize::try_from(s.size).unwrap_or(usize::MAX)),
            _ => Err(io::Error::new(io::ErrorKind::NotFound, path.to_string())),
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
        matches!(self.stat(path), Ok(Some(_)))
    }
}

fn to_io(err: VfsError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, err.to_string())
}

/// A relative host-style path as the disc spells it (`a\b\c`).
fn disc_path(relative: &Path) -> String {
    relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("\\")
}

fn disc_io(err: crate::xiso::XisoError) -> io::Error {
    match err {
        crate::xiso::XisoError::NotFound(p) => io::Error::new(io::ErrorKind::NotFound, p),
        crate::xiso::XisoError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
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

#[cfg(test)]
mod disc_tests {
    use super::*;
    use crate::xiso::tests::tiny_disc;

    /// A vfs whose D: is the tiny test disc, written out as a real file.
    fn with_disc() -> (tempfile::TempDir, Vfs) {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("game.iso");
        std::fs::write(&image, tiny_disc(0)).unwrap();
        let disc = Arc::new(Mutex::new(Xiso::open_file(&image).unwrap()));
        let mut vfs = Vfs::new();
        vfs.mount_disc('D', disc, dir.path().join("overlay-d"));
        (dir, vfs)
    }

    #[test]
    fn a_disc_drive_reads_in_place() {
        let (_dir, vfs) = with_disc();
        assert_eq!(vfs.read(r"D:\default.xbe").unwrap(), b"XBEH");
        assert_eq!(vfs.read_range(r"d:\MEDIA\a.txt", 1, 3).unwrap(), b"ell");
        assert!(vfs.read_range(r"D:\media\a.txt", 99, 3).unwrap().is_empty());
        let s = vfs.stat(r"D:\media").unwrap().unwrap();
        assert!(s.is_dir);
        assert_eq!(vfs.stat(r"D:\media\a.txt").unwrap().unwrap().size, 5);
        assert!(vfs.stat(r"D:\nope").unwrap().is_none());
        let names: Vec<_> = vfs.list(r"D:\").unwrap().into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["default.xbe", "media"]);
    }

    #[test]
    fn writes_to_a_disc_drive_land_in_the_overlay_and_hide_the_disc_copy() {
        let (_dir, vfs) = with_disc();
        vfs.write(r"D:\save.dat", b"progress").unwrap();
        vfs.materialize(r"D:\media\a.txt").unwrap();
        vfs.write(r"D:\media\a.txt", b"changed").unwrap();
        assert_eq!(vfs.read(r"D:\media\a.txt").unwrap(), b"changed");
        let listed: Vec<_> = vfs.list(r"D:\").unwrap().into_iter().map(|i| i.name).collect();
        assert!(listed.contains(&"save.dat".to_string()) && listed.contains(&"default.xbe".to_string()), "{listed:?}");
    }
}
