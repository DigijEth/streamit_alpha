//! A read-only reader for FATX, the Xbox's file system.
//!
//! FATX is FAT's small cousin: a 4 KB superblock (`"FATX"`, a volume id, how
//! many 512-byte sectors make a cluster), then one file-allocation table
//! (16-bit entries on small volumes, 32-bit on big ones), then the clusters.
//! Directories are lists of 64-byte entries (name length, attributes, a name
//! up to 42 bytes, first cluster, size, timestamps). Layout from the
//! community's published documentation of the format.

/// Anything bytes can be read from at an offset (a disk image, a file, memory).
pub trait ReadAt {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), String>;
}

impl ReadAt for crate::qcow2::Qcow2 {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
        crate::qcow2::Qcow2::read_at(self, offset, buf).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub first_cluster: u32,
    pub size: u32,
}

pub struct Fatx<'a, R: ReadAt> {
    disk: &'a mut R,
    /// Where the volume starts on the disk, and how long it is.
    base: u64,
    cluster_size: u64,
    fat_offset: u64,
    wide: bool,
    data_offset: u64,
    cluster_count: u64,
    root_cluster: u32,
}

const END_16: u32 = 0xFFF8;
const END_32: u32 = 0xFFFF_FFF8;

impl<'a, R: ReadAt> Fatx<'a, R> {
    /// Opens the volume that starts at `base` and is `size` bytes long, if it has a FATX superblock.
    pub fn open(disk: &'a mut R, base: u64, size: u64) -> Result<Self, String> {
        let mut sb = [0u8; 16];
        disk.read_at(base, &mut sb)?;
        if &sb[..4] != b"FATX" {
            return Err("no FATX superblock here".into());
        }
        let sectors_per_cluster = u32::from_le_bytes(sb[8..12].try_into().unwrap()) as u64;
        let root_cluster = u32::from_le_bytes(sb[12..16].try_into().unwrap());
        if sectors_per_cluster == 0 || sectors_per_cluster > 128 {
            return Err("odd cluster size".into());
        }
        let cluster_size = sectors_per_cluster * 512;
        // Cluster count is judged from the *whole* volume; the table then sits in front of the data.
        let cluster_count = (size - 0x1000) / cluster_size;
        let wide = cluster_count >= 0xFFF0;
        let fat_bytes = (cluster_count + 1) * if wide { 4 } else { 2 };
        let fat_bytes = fat_bytes.div_ceil(0x1000) * 0x1000;
        Ok(Self { disk, base, cluster_size, fat_offset: 0x1000, wide, data_offset: 0x1000 + fat_bytes, cluster_count, root_cluster })
    }

    fn next_cluster(&mut self, cluster: u32) -> Result<Option<u32>, String> {
        let width = if self.wide { 4 } else { 2 };
        let mut b = [0u8; 4];
        self.disk.read_at(self.base + self.fat_offset + u64::from(cluster) * width, &mut b[..width as usize])?;
        let v = u32::from_le_bytes(b);
        let end = if self.wide { END_32 } else { END_16 };
        Ok((v < end && v != 0 && u64::from(v) <= self.cluster_count).then_some(v))
    }

    fn read_cluster(&mut self, cluster: u32, buf: &mut [u8]) -> Result<(), String> {
        let at = self.base + self.data_offset + (u64::from(cluster) - 1) * self.cluster_size;
        self.disk.read_at(at, buf)
    }

    /// The whole chain of a file or directory, concatenated.
    fn read_chain(&mut self, first: u32, limit: Option<u64>) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut cluster = first;
        let mut buf = vec![0u8; self.cluster_size as usize];
        let mut guard = 0u64;
        while cluster != 0 && guard <= self.cluster_count {
            guard += 1;
            self.read_cluster(cluster, &mut buf)?;
            out.extend_from_slice(&buf);
            if limit.is_some_and(|l| out.len() as u64 >= l) {
                break;
            }
            match self.next_cluster(cluster)? {
                Some(n) => cluster = n,
                None => break,
            }
        }
        if let Some(l) = limit {
            out.truncate(l as usize);
        }
        Ok(out)
    }

    pub fn list(&mut self, dir_cluster: u32) -> Result<Vec<DirEntry>, String> {
        let data = self.read_chain(dir_cluster, None)?;
        let mut out = Vec::new();
        for e in data.chunks_exact(64) {
            let name_len = e[0] as usize;
            if name_len == 0xFF || name_len == 0 {
                break; // end of the directory
            }
            if name_len == 0xE5 || name_len > 42 {
                continue; // deleted
            }
            out.push(DirEntry {
                name: String::from_utf8_lossy(&e[2..2 + name_len]).into_owned(),
                is_dir: e[1] & 0x10 != 0,
                first_cluster: u32::from_le_bytes(e[44..48].try_into().unwrap()),
                size: u32::from_le_bytes(e[48..52].try_into().unwrap()),
            });
        }
        Ok(out)
    }

    pub fn root(&mut self) -> Result<Vec<DirEntry>, String> {
        self.list(self.root_cluster)
    }

    /// Finds `path` (folders separated by `\` or `/`, case-insensitive) from the root.
    pub fn find(&mut self, path: &str) -> Result<DirEntry, String> {
        let mut dir = self.root_cluster;
        let mut found = DirEntry { name: String::new(), is_dir: true, first_cluster: dir, size: 0 };
        for part in path.split(['\\', '/']).filter(|p| !p.is_empty()) {
            let entries = self.list(dir)?;
            found = entries.into_iter().find(|e| e.name.eq_ignore_ascii_case(part)).ok_or_else(|| format!("{part}: not found"))?;
            dir = found.first_cluster;
        }
        Ok(found)
    }

    pub fn read_file(&mut self, entry: &DirEntry) -> Result<Vec<u8>, String> {
        if entry.size == 0 {
            return Ok(Vec::new());
        }
        self.read_chain(entry.first_cluster, Some(u64::from(entry.size)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl ReadAt for Mem {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
            let o = offset as usize;
            buf.copy_from_slice(self.0.get(o..o + buf.len()).ok_or("past the end")?);
            Ok(())
        }
    }

    /// A 1 MB volume with 1-sector clusters, a root holding one file "hello.txt" and one folder "sub".
    fn volume() -> Mem {
        let size = 1 << 20;
        let mut d = vec![0u8; size];
        d[..4].copy_from_slice(b"FATX");
        d[8..12].copy_from_slice(&1u32.to_le_bytes()); // sectors per cluster
        d[12..16].copy_from_slice(&1u32.to_le_bytes()); // root cluster
        // 16-bit FAT at 0x1000. Data starts after the table.
        let cluster_count = (size as u64 - 0x1000) / 512;
        let fat_bytes = ((cluster_count + 1) * 2).div_ceil(0x1000) * 0x1000;
        let data = 0x1000 + fat_bytes as usize;
        let set_fat = |d: &mut Vec<u8>, c: usize, v: u16| d[0x1000 + c * 2..0x1000 + c * 2 + 2].copy_from_slice(&v.to_le_bytes());
        set_fat(&mut d, 1, 0xFFFF); // root: one cluster
        set_fat(&mut d, 2, 0xFFFF); // hello.txt: one cluster
        set_fat(&mut d, 3, 0xFFFF); // sub
        let entry = |d: &mut Vec<u8>, at: usize, name: &str, attr: u8, cluster: u32, size: u32| {
            d[at] = name.len() as u8;
            d[at + 1] = attr;
            d[at + 2..at + 2 + name.len()].copy_from_slice(name.as_bytes());
            d[at + 44..at + 48].copy_from_slice(&cluster.to_le_bytes());
            d[at + 48..at + 52].copy_from_slice(&size.to_le_bytes());
        };
        entry(&mut d, data, "hello.txt", 0, 2, 5);
        entry(&mut d, data + 64, "sub", 0x10, 3, 0);
        d[data + 128] = 0xFF; // end of directory
        d[data + 512..data + 517].copy_from_slice(b"howdy");
        Mem(d)
    }

    #[test]
    fn lists_finds_and_reads() {
        let mut m = volume();
        let size = m.0.len() as u64;
        let mut fs = Fatx::open(&mut m, 0, size).unwrap();
        let root = fs.root().unwrap();
        assert_eq!(root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["hello.txt", "sub"]);
        assert!(root[1].is_dir);
        let f = fs.find("\\HELLO.TXT").unwrap();
        assert_eq!(fs.read_file(&f).unwrap(), b"howdy");
        assert!(fs.find("nope").is_err());
    }

    #[test]
    fn a_non_fatx_disk_is_refused() {
        let mut m = Mem(vec![0u8; 8192]);
        assert!(Fatx::open(&mut m, 0, 8192).is_err());
    }
}
