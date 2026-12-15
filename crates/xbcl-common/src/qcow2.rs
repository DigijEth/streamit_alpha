//! A read-only reader for QCOW2 disk images (the sparse format emulators use).
//!
//! The Xbox hard-disk images people share for emulators are QCOW2: a virtual
//! disk of several gigabytes stored as only the clusters that hold data. All we
//! need is to read bytes at a virtual offset: unallocated clusters read as zero,
//! allocated ones come from the file. Layout (public QEMU documentation): a
//! header, a level-1 table of pointers to level-2 tables, which point at
//! clusters; every number is big-endian. Compressed clusters and encryption
//! are not supported (the images in use have neither).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug)]
pub enum Qcow2Error {
    Io(std::io::Error),
    NotQcow2,
    Unsupported(&'static str),
}

impl std::fmt::Display for Qcow2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Qcow2Error::Io(e) => write!(f, "{e}"),
            Qcow2Error::NotQcow2 => write!(f, "not a QCOW2 file"),
            Qcow2Error::Unsupported(w) => write!(f, "unsupported QCOW2 feature: {w}"),
        }
    }
}

impl std::error::Error for Qcow2Error {}

impl From<std::io::Error> for Qcow2Error {
    fn from(e: std::io::Error) -> Self {
        Qcow2Error::Io(e)
    }
}

pub struct Qcow2 {
    file: File,
    cluster_bits: u32,
    /// The virtual disk size in bytes.
    pub size: u64,
    l1: Vec<u64>,
}

const COMPRESSED: u64 = 1 << 62;
const OFFSET_MASK: u64 = 0x00FF_FFFF_FFFF_FE00;

impl Qcow2 {
    pub fn open(path: &Path) -> Result<Self, Qcow2Error> {
        let mut file = File::open(path)?;
        let mut h = [0u8; 48];
        file.read_exact(&mut h)?;
        if &h[..4] != b"QFI\xfb" {
            return Err(Qcow2Error::NotQcow2);
        }
        let be32 = |o: usize| u32::from_be_bytes(h[o..o + 4].try_into().unwrap());
        let be64 = |o: usize| u64::from_be_bytes(h[o..o + 8].try_into().unwrap());
        let version = be32(4);
        if version != 2 && version != 3 {
            return Err(Qcow2Error::Unsupported("version"));
        }
        if be32(0x20) != 0 {
            return Err(Qcow2Error::Unsupported("encryption"));
        }
        let cluster_bits = be32(0x14);
        if !(9..=21).contains(&cluster_bits) {
            return Err(Qcow2Error::Unsupported("cluster size"));
        }
        let size = be64(0x18);
        let l1_size = be32(0x24) as usize;
        let l1_offset = be64(0x28);
        file.seek(SeekFrom::Start(l1_offset))?;
        let mut raw = vec![0u8; l1_size * 8];
        file.read_exact(&mut raw)?;
        let l1 = raw.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect();
        Ok(Self { file, cluster_bits, size, l1 })
    }

    fn cluster_size(&self) -> u64 {
        1 << self.cluster_bits
    }

    /// The file offset holding the cluster for virtual `offset` (rounded down), or `None` if
    /// that part of the disk was never written.
    fn locate(&mut self, offset: u64) -> Result<Option<u64>, Qcow2Error> {
        let cluster = offset >> self.cluster_bits;
        let entries_per_l2 = self.cluster_size() / 8;
        let (l1_index, l2_index) = ((cluster / entries_per_l2) as usize, cluster % entries_per_l2);
        let Some(&l1_entry) = self.l1.get(l1_index) else { return Ok(None) };
        let l2_offset = l1_entry & OFFSET_MASK;
        if l2_offset == 0 {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(l2_offset + l2_index * 8))?;
        let mut e = [0u8; 8];
        self.file.read_exact(&mut e)?;
        let entry = u64::from_be_bytes(e);
        if entry & COMPRESSED != 0 {
            return Err(Qcow2Error::Unsupported("compressed clusters"));
        }
        let data = entry & OFFSET_MASK;
        // Bit 0 of a v3 entry means "reads as zeros" even though a cluster is allocated.
        Ok((data != 0 && entry & 1 == 0).then_some(data))
    }

    /// Reads `buf.len()` bytes at virtual `offset`; unwritten areas and anything past the end read as zero.
    pub fn read_at(&mut self, mut offset: u64, buf: &mut [u8]) -> Result<(), Qcow2Error> {
        let mut done = 0;
        while done < buf.len() {
            let within = offset & (self.cluster_size() - 1);
            let n = ((self.cluster_size() - within) as usize).min(buf.len() - done);
            let chunk = &mut buf[done..done + n];
            match if offset < self.size { self.locate(offset)? } else { None } {
                Some(start) => {
                    self.file.seek(SeekFrom::Start(start + within))?;
                    self.file.read_exact(chunk)?;
                }
                None => chunk.fill(0),
            }
            done += n;
            offset += n as u64;
        }
        Ok(())
    }

    /// Virtual offsets of every cluster that holds data, in order (to find structures without scanning 8 GB).
    pub fn allocated_clusters(&mut self) -> Result<Vec<u64>, Qcow2Error> {
        let mut out = Vec::new();
        let per_l2 = self.cluster_size() / 8;
        for l1_index in 0..self.l1.len() {
            if self.l1[l1_index] & OFFSET_MASK == 0 {
                continue;
            }
            for l2 in 0..per_l2 {
                let virt = (l1_index as u64 * per_l2 + l2) << self.cluster_bits;
                if self.locate(virt)?.is_some() {
                    out.push(virt);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a tiny image: 512-byte clusters, one L1 entry, cluster 1 holding data.
    fn tiny(path: &Path) {
        let cluster = 512usize;
        let mut f = vec![0u8; cluster * 5];
        f[..4].copy_from_slice(b"QFI\xfb");
        f[4..8].copy_from_slice(&2u32.to_be_bytes());
        f[0x14..0x18].copy_from_slice(&9u32.to_be_bytes()); // cluster bits
        f[0x18..0x20].copy_from_slice(&(cluster as u64 * 8).to_be_bytes()); // 8 clusters of virtual disk
        f[0x24..0x28].copy_from_slice(&1u32.to_be_bytes()); // l1 entries
        f[0x28..0x30].copy_from_slice(&(cluster as u64).to_be_bytes()); // l1 at cluster 1
        f[cluster..cluster + 8].copy_from_slice(&(2 * cluster as u64).to_be_bytes()); // l2 at cluster 2
        // l2 entry for virtual cluster 3 -> data at file cluster 3
        f[2 * cluster + 3 * 8..2 * cluster + 4 * 8].copy_from_slice(&(3 * cluster as u64).to_be_bytes());
        f[3 * cluster..3 * cluster + 4].copy_from_slice(b"data");
        std::fs::write(path, f).unwrap();
    }

    #[test]
    fn allocated_clusters_read_and_the_rest_is_zero() {
        let dir = std::env::temp_dir().join(format!("xbcl-qcow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.qcow2");
        tiny(&path);
        let mut img = Qcow2::open(&path).unwrap();
        let mut b = [9u8; 4];
        img.read_at(3 * 512, &mut b).unwrap();
        assert_eq!(&b, b"data");
        img.read_at(0, &mut b).unwrap();
        assert_eq!(b, [0; 4]);
        assert_eq!(img.allocated_clusters().unwrap(), vec![3 * 512]);
        // a read that crosses a cluster boundary
        let mut c = [7u8; 8];
        img.read_at(3 * 512 - 4, &mut c).unwrap();
        assert_eq!(&c[..4], &[0; 4]);
        assert_eq!(&c[4..], b"data");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn other_files_are_rejected() {
        let p = std::env::temp_dir().join(format!("xbcl-notq-{}", std::process::id()));
        std::fs::write(&p, vec![0u8; 100]).unwrap();
        assert!(matches!(Qcow2::open(&p), Err(Qcow2Error::NotQcow2)));
        std::fs::remove_file(&p).ok();
    }
}
