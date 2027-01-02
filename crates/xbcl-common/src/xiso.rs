//! A read-only reader for XDVDFS, the original Xbox's disc file system
//! (what people call an "XISO").
//!
//! The layout, from the community's published documentation:
//!
//! - Sectors are 2048 bytes. The *volume descriptor* lives at sector 32 of the
//!   game partition. It starts and ends with `MICROSOFT*XBOX*MEDIA`, and says
//!   where the root directory is (sector + size in bytes).
//! - A directory is a **binary search tree** stored in its sectors. Each node
//!   is: left (u16, in 4-byte units), right (u16), first sector (u32), size in
//!   bytes (u32), attributes (u8), name length (u8), then the name. Nodes are
//!   padded to 4 bytes. Offset 0 means "no child"; a sector of 0xFF bytes is
//!   an empty directory.
//! - A full-disc dump carries extra video/security data in front, so the game
//!   partition starts at a known offset: 0 for a trimmed XISO, or one of a few
//!   fixed offsets for whole-disc dumps. We probe each for the magic.
//!
//! Nothing here extracts the disc: files are read in place, by offset, so a
//! 3.5 GB image costs no disk space and opens instantly.

use std::io::{self, Read, Seek, SeekFrom};

pub const SECTOR: u64 = 2048;
const MAGIC: &[u8; 20] = b"MICROSOFT*XBOX*MEDIA";
/// Where the game partition can start in a disc dump (bytes): a trimmed XISO,
/// then the three whole-disc layouts.
const PARTITION_STARTS: [u64; 4] = [0, 0x1830_0000, 0x0FD9_0000, 0x0209_0000];
const ATTR_DIRECTORY: u8 = 0x10;
/// Directory trees are small; this only stops a corrupt image looping forever.
const MAX_NODES_PER_DIR: usize = 100_000;

/// One file or folder on the disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XisoEntry {
    pub name: String,
    pub is_dir: bool,
    /// First sector, relative to the game partition.
    pub sector: u32,
    /// Size in bytes (for a folder, the size of its directory table).
    pub size: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum XisoError {
    #[error("not an Xbox disc image (no XDVDFS volume descriptor found)")]
    NotXiso,
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("no such file on the disc: {0}")]
    NotFound(String),
    #[error("the disc's directory data looks corrupt: {0}")]
    Corrupt(&'static str),
}

/// An opened disc image. Works over anything seekable: a file, or memory in tests.
pub struct Xiso<R: Read + Seek> {
    source: R,
    /// Byte offset of the game partition inside the image.
    base: u64,
    root_sector: u32,
    root_size: u32,
    total: u64,
}

impl<R: Read + Seek> Xiso<R> {
    /// Finds the volume descriptor and opens the disc.
    pub fn open(mut source: R) -> Result<Self, XisoError> {
        let total = source.seek(SeekFrom::End(0))?;
        for base in PARTITION_STARTS {
            let at = base + 32 * SECTOR;
            if at + 0x20 > total {
                continue;
            }
            let mut head = [0u8; 0x20];
            source.seek(SeekFrom::Start(at))?;
            source.read_exact(&mut head)?;
            if &head[..20] != MAGIC {
                continue;
            }
            let root_sector = u32::from_le_bytes(head[0x14..0x18].try_into().unwrap());
            let root_size = u32::from_le_bytes(head[0x18..0x1C].try_into().unwrap());
            return Ok(Self { source, base, root_sector, root_size, total });
        }
        Err(XisoError::NotXiso)
    }

    /// Where the game partition starts in the image, in bytes.
    pub fn partition_offset(&self) -> u64 {
        self.base
    }

    /// Size of the whole image in bytes.
    pub fn image_size(&self) -> u64 {
        self.total
    }

    fn read_bytes(&mut self, sector: u32, offset: u64, buf: &mut [u8]) -> Result<(), XisoError> {
        let at = self.base + u64::from(sector) * SECTOR + offset;
        self.source.seek(SeekFrom::Start(at))?;
        self.source.read_exact(buf)?;
        Ok(())
    }

    /// Lists one folder (`sector`/`size` from its entry, or the root's).
    fn read_table(&mut self, sector: u32, size: u32) -> Result<Vec<XisoEntry>, XisoError> {
        if size == 0 || u64::from(size) > 64 * 1024 * 1024 {
            return Ok(Vec::new());
        }
        let mut table = vec![0u8; size as usize];
        self.read_bytes(sector, 0, &mut table)?;
        // An empty folder is a sector of 0xFF.
        if table.len() >= 4 && table[..4] == [0xFF; 4] {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut stack = vec![0usize]; // byte offsets still to visit
        let mut seen = std::collections::HashSet::new();
        while let Some(at) = stack.pop() {
            if !seen.insert(at) {
                return Err(XisoError::Corrupt("a directory entry points back at itself"));
            }
            if seen.len() > MAX_NODES_PER_DIR {
                return Err(XisoError::Corrupt("too many entries"));
            }
            if at + 14 > table.len() {
                return Err(XisoError::Corrupt("an entry runs off the end of its folder"));
            }
            let left = u16::from_le_bytes([table[at], table[at + 1]]) as usize * 4;
            let right = u16::from_le_bytes([table[at + 2], table[at + 3]]) as usize * 4;
            let first = u32::from_le_bytes(table[at + 4..at + 8].try_into().unwrap());
            let length = u32::from_le_bytes(table[at + 8..at + 12].try_into().unwrap());
            let attributes = table[at + 12];
            let name_len = table[at + 13] as usize;
            let name_end = at + 14 + name_len;
            if name_end > table.len() {
                return Err(XisoError::Corrupt("a name runs off the end of its folder"));
            }
            // Names are plain single-byte text; anything else still shows up (lossily) rather than vanishing.
            let name = String::from_utf8_lossy(&table[at + 14..name_end]).into_owned();
            out.push(XisoEntry { name, is_dir: attributes & ATTR_DIRECTORY != 0, sector: first, size: length });
            if right != 0 {
                stack.push(right);
            }
            if left != 0 {
                stack.push(left);
            }
        }
        out.sort_by_key(|e| e.name.to_ascii_lowercase());
        Ok(out)
    }

    /// Lists the folder at `path` (`""`, `"\\"` or `"/"` is the root).
    pub fn read_dir(&mut self, path: &str) -> Result<Vec<XisoEntry>, XisoError> {
        let (sector, size) = self.find_dir(path)?;
        self.read_table(sector, size)
    }

    fn find_dir(&mut self, path: &str) -> Result<(u32, u32), XisoError> {
        let mut here = (self.root_sector, self.root_size);
        for part in path.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
            let entries = self.read_table(here.0, here.1)?;
            let found = entries
                .into_iter()
                .find(|e| e.is_dir && e.name.eq_ignore_ascii_case(part))
                .ok_or_else(|| XisoError::NotFound(path.to_string()))?;
            here = (found.sector, found.size);
        }
        Ok(here)
    }

    /// Looks up one file or folder by path (either slash, any case, like the console does).
    pub fn find(&mut self, path: &str) -> Result<XisoEntry, XisoError> {
        let trimmed = path.trim_matches(['\\', '/']);
        let (parent, name) = match trimmed.rsplit_once(['\\', '/']) {
            Some((p, n)) => (p, n),
            None => ("", trimmed),
        };
        if name.is_empty() {
            return Ok(XisoEntry { name: String::new(), is_dir: true, sector: self.root_sector, size: self.root_size });
        }
        self.read_dir(parent)?
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| XisoError::NotFound(path.to_string()))
    }

    /// Reads part of a file. Returns how many bytes were read (0 at the end).
    pub fn read_file_at(&mut self, entry: &XisoEntry, offset: u64, buf: &mut [u8]) -> Result<usize, XisoError> {
        if offset >= u64::from(entry.size) {
            return Ok(0);
        }
        let want = buf.len().min((u64::from(entry.size) - offset) as usize);
        self.read_bytes(entry.sector, offset, &mut buf[..want])?;
        Ok(want)
    }

    /// Reads a whole file. Meant for small ones (an XBE header); big files go through [`Self::read_file_at`].
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, XisoError> {
        let entry = self.find(path)?;
        if entry.is_dir {
            return Err(XisoError::NotFound(path.to_string()));
        }
        let mut data = vec![0u8; entry.size as usize];
        self.read_file_at(&entry, 0, &mut data)?;
        Ok(data)
    }

    /// Every file on the disc with its full `\`-separated path, folders first-come order.
    pub fn walk(&mut self) -> Result<Vec<(String, XisoEntry)>, XisoError> {
        let mut out = Vec::new();
        let mut pending = vec![(String::new(), self.root_sector, self.root_size)];
        while let Some((prefix, sector, size)) = pending.pop() {
            for entry in self.read_table(sector, size)? {
                let path = if prefix.is_empty() { entry.name.clone() } else { format!("{prefix}\\{}", entry.name) };
                if entry.is_dir {
                    pending.push((path.clone(), entry.sector, entry.size));
                }
                out.push((path, entry));
            }
        }
        out.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        Ok(out)
    }
}

impl Xiso<std::fs::File> {
    /// Opens a disc image file.
    pub fn open_file(path: &std::path::Path) -> Result<Self, XisoError> {
        Self::open(std::fs::File::open(path)?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// One directory node, padded to 4 bytes.
    fn node(left: u16, right: u16, sector: u32, size: u32, attr: u8, name: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(left.to_le_bytes());
        v.extend(right.to_le_bytes());
        v.extend(sector.to_le_bytes());
        v.extend(size.to_le_bytes());
        v.push(attr);
        v.push(name.len() as u8);
        v.extend(name.as_bytes());
        while v.len() % 4 != 0 {
            v.push(0xFF);
        }
        v
    }

    /// A tiny disc: root holds `default.xbe`, `media\` (which holds `a.txt`).
    /// `base` is where the partition starts in the image.
    pub(crate) fn tiny_disc(base: u64) -> Vec<u8> {
        let mut img = vec![0u8; (base + 40 * SECTOR) as usize];
        let put = |img: &mut Vec<u8>, sector: u64, bytes: &[u8]| {
            let at = (base + sector * SECTOR) as usize;
            if img.len() < at + bytes.len() {
                img.resize(at + bytes.len(), 0);
            }
            img[at..at + bytes.len()].copy_from_slice(bytes);
        };
        // Volume descriptor at sector 32: root at sector 33, 2048 bytes.
        let mut vd = Vec::new();
        vd.extend(MAGIC);
        vd.extend(33u32.to_le_bytes());
        vd.extend(2048u32.to_le_bytes());
        put(&mut img, 32, &vd);
        // Root: "media" is the tree root (offset 0); "default.xbe" hangs off its
        // left. The "media" node is 20 bytes, so its child sits at dword 5.
        let mut root = node(5, 0, 34, 2048, ATTR_DIRECTORY, "media");
        assert_eq!(root.len(), 20);
        root.extend(node(0, 0, 35, 4, 0x20, "default.xbe"));
        put(&mut img, 33, &root);
        put(&mut img, 34, &node(0, 0, 36, 5, 0x20, "a.txt"));
        put(&mut img, 35, b"XBEH");
        put(&mut img, 36, b"hello");
        img
    }

    #[test]
    fn finds_the_volume_at_each_known_partition_start() {
        for base in [0u64, 0x0209_0000] {
            let mut disc = Xiso::open(Cursor::new(tiny_disc(base))).unwrap();
            assert_eq!(disc.partition_offset(), base);
            let names: Vec<_> = disc.read_dir("").unwrap().into_iter().map(|e| e.name).collect();
            assert_eq!(names, ["default.xbe", "media"]);
        }
    }

    #[test]
    fn reads_files_and_folders_by_path_in_any_case_and_slash() {
        let mut disc = Xiso::open(Cursor::new(tiny_disc(0))).unwrap();
        assert_eq!(disc.read_file(r"\DEFAULT.XBE").unwrap(), b"XBEH");
        assert_eq!(disc.read_file("media/a.txt").unwrap(), b"hello");
        assert!(disc.find("media").unwrap().is_dir);
        assert!(matches!(disc.find(r"media\nope.txt"), Err(XisoError::NotFound(_))));
        assert!(matches!(disc.read_dir("default.xbe"), Err(XisoError::NotFound(_))));
    }

    #[test]
    fn reads_part_of_a_file_and_stops_at_its_end() {
        let mut disc = Xiso::open(Cursor::new(tiny_disc(0))).unwrap();
        let entry = disc.find("media/a.txt").unwrap();
        let mut buf = [0u8; 3];
        assert_eq!(disc.read_file_at(&entry, 1, &mut buf).unwrap(), 3);
        assert_eq!(&buf, b"ell");
        assert_eq!(disc.read_file_at(&entry, 4, &mut buf).unwrap(), 1);
        assert_eq!(disc.read_file_at(&entry, 5, &mut buf).unwrap(), 0);
    }

    #[test]
    fn walk_lists_everything_with_full_paths() {
        let mut disc = Xiso::open(Cursor::new(tiny_disc(0))).unwrap();
        let paths: Vec<_> = disc.walk().unwrap().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, ["default.xbe", "media", r"media\a.txt"]);
    }

    #[test]
    fn something_that_is_not_a_disc_is_refused() {
        assert!(matches!(Xiso::open(Cursor::new(vec![0u8; 0x20000])), Err(XisoError::NotXiso)));
        assert!(matches!(Xiso::open(Cursor::new(vec![1u8; 10])), Err(XisoError::NotXiso)));
    }

    #[test]
    fn a_looping_directory_is_an_error_not_a_hang() {
        let mut img = tiny_disc(0);
        // The tree is fine as built...
        assert!(Xiso::open(Cursor::new(img.clone())).unwrap().read_dir("").is_ok());
        // ...until the second entry (byte 20) names itself as its own right child.
        let second = (33 * SECTOR) as usize + 20;
        img[second + 2..second + 4].copy_from_slice(&5u16.to_le_bytes());
        let err = Xiso::open(Cursor::new(img)).unwrap().read_dir("").unwrap_err();
        assert!(matches!(err, XisoError::Corrupt(_)), "{err}");
    }
}
