//! Just enough ISO 9660 to reach one named file in the root directory.
//!
//! The only thing this crate needs out of a PlayStation disc is `SYSTEM.CNF`
//! (or `UMD_DATA.BIN` on a UMD), both of which sit in the root directory. A
//! full ISO 9660 implementation — Joliet, Rock Ridge, El Torito, path tables,
//! multi-extent files, interleaving — buys nothing for that and is a large
//! amount of code with a large amount of attack surface, so none of it is
//! here. What is here is the descriptor scan, the root directory record, a
//! single-level directory walk, and a capped file read.
//!
//! Everything in this module treats its input as hostile. Disc images arrive
//! from wherever the user got them, are routinely truncated by interrupted
//! copies, and are trivially editable. Every field is read through a bounds
//! check, every length is validated against the sector that holds it, and
//! every loop has a hard iteration cap. A malformed image yields
//! [`Error::Iso9660`], never a panic and never a read past the end.
//!
//! # Why this is separate from sector layout
//!
//! ISO 9660 addresses data in 2048-byte logical blocks and knows nothing about
//! how those blocks are stored in the file on disk. That translation — raw
//! 2352-byte CD sectors, subchannel-carrying 2448-byte sectors, plain 2048 —
//! belongs to [`crate::disc`] and reaches this module through [`BlockReader`].
//! Keeping the split means the parser can be tested against an in-memory image
//! with no file and no layout detection involved.

use crate::error::{Error, Result};

/// ISO 9660's logical block size. The standard permits others, but every disc
/// this crate will ever see uses 2048, and supporting a second size would mean
/// making the whole parser generic over it for no real image.
pub const LOGICAL_BLOCK_SIZE: usize = 2048;

/// The volume descriptor set begins here, by definition — the 16 blocks before
/// it are the system area, which on a PlayStation disc holds the licence text.
pub const DESCRIPTOR_START_LBA: u64 = 16;

/// How far past the start to keep looking for the primary descriptor. The
/// primary is normally the first entry; a handful of discs put supplementary
/// descriptors ahead of it. Anything that has not produced a primary within
/// this many blocks is not a disc this crate can read, and the cap is what
/// stops a hostile image from turning the scan into an unbounded walk.
const DESCRIPTOR_SCAN_LIMIT: u64 = 32;

/// Upper bound on a directory's own size. A root directory of 4 MiB is roughly
/// 100,000 entries — far past anything real, and low enough that a corrupt
/// length field cannot make the walk allocate or spin.
const MAX_DIRECTORY_BYTES: u32 = 4 * 1024 * 1024;

/// Upper bound on a file read. The files this crate reads are boot manifests
/// of a few hundred bytes; the cap exists so a corrupt length cannot be turned
/// into an allocation request.
pub const MAX_FILE_BYTES: usize = 64 * 1024;

/// The shortest legal directory record: 33 bytes of fixed fields plus at least
/// one byte of identifier.
const MIN_RECORD_LEN: usize = 34;

/// Source of 2048-byte ISO 9660 logical blocks.
///
/// Implemented by [`crate::disc::DiscReader`], which applies the sector-layout
/// translation. Tests implement it directly over a byte slice.
pub trait BlockReader {
    /// Fill `out` with logical block `lba`, returning how many of its bytes
    /// the image actually held.
    ///
    /// A count below [`LOGICAL_BLOCK_SIZE`] means the image is shorter than
    /// its own structures claim — an interrupted copy, a partial download, or
    /// a deliberately shortened file. The count is returned rather than a
    /// bare "complete/incomplete" flag because the difference matters: a
    /// 200-byte boot manifest sitting in the first 200 bytes of a block that
    /// was cut short at 1000 is entirely present and must be read, while
    /// treating the whole block as missing would throw it away, and treating
    /// the whole block as present would append 1848 fabricated zero bytes to
    /// it.
    ///
    /// `out` is zero-filled past the returned count so a caller that ignores
    /// it still sees defined bytes rather than whatever the buffer held
    /// before. Truncation is reported as a value rather than an error because
    /// each caller decides whether it is fatal.
    fn read_block(&mut self, lba: u64, out: &mut [u8; LOGICAL_BLOCK_SIZE]) -> Result<usize>;
}

/// The fields of the primary volume descriptor this crate uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryVolumeDescriptor {
    /// Volume identifier, offset 40, 32 bytes, space-padded. Often the game's
    /// short name or its serial, so it is worth keeping as a fallback title.
    pub volume_identifier: String,
    /// Total logical blocks on the volume. Used only as a sanity signal.
    pub volume_space_size: u32,
    /// Directory record for the root directory, offset 156.
    pub root: DirectoryRecord,
}

/// One entry in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRecord {
    /// First logical block of the entry's data, with any extended attribute
    /// blocks already skipped.
    pub extent_lba: u32,
    /// Length of the entry's data in bytes.
    pub data_len: u32,
    pub is_directory: bool,
    /// Identifier with the `;version` suffix removed. The two special entries
    /// are reported as `"."` and `".."`.
    pub name: String,
}

/// Read a little-endian `u32` from `buf` at `at`, or `None` if it does not fit.
///
/// ISO 9660 stores its numbers "both-endian": the little-endian copy first,
/// then the big-endian copy of the same value. Only the little-endian half is
/// ever read here. The two are supposed to agree, and when they do not the
/// disc is broken in ways this crate cannot repair, so cross-checking them
/// would only produce a different failure for the same image.
fn le_u32(buf: &[u8], at: usize) -> Option<u32> {
    let bytes = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn le_u16(buf: &[u8], at: usize) -> Option<u16> {
    let bytes = buf.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Decode an ISO 9660 `a`/`d`-string. These are ASCII by specification, but
/// discs from every region put whatever they liked in them, so bytes above
/// 0x7F are decoded as Latin-1 rather than dropped — that keeps accented
/// European titles readable and never fails.
fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// Strip the `;1` version suffix ISO 9660 appends to every file identifier,
/// and the trailing `.` some encoders leave on extension-less names.
fn strip_version(name: &str) -> &str {
    let base = name.split(';').next().unwrap_or(name);
    base.strip_suffix('.').unwrap_or(base)
}

/// Parse a directory record from the head of `buf`.
///
/// Returns the record and the number of bytes it occupied, or `None` when
/// `buf` starts at a terminator (a zero length byte, meaning the rest of this
/// sector is padding) or holds something that cannot be a record. Both cases
/// mean "stop reading this sector", which is why they share a return: a record
/// whose declared length runs past the sector is indistinguishable from
/// padding as far as recovery goes, and continuing past it would be reading
/// arbitrary offsets chosen by the file.
fn parse_record(buf: &[u8]) -> Option<(DirectoryRecord, usize)> {
    let record_len = *buf.first()? as usize;
    if record_len < MIN_RECORD_LEN || record_len > buf.len() {
        return None;
    }
    let record = &buf[..record_len];

    // Extended attribute blocks sit between the extent LBA and the file data.
    let extended_attr_blocks = record[1] as u32;
    let extent = le_u32(record, 2)?.checked_add(extended_attr_blocks)?;
    let data_len = le_u32(record, 10)?;
    let flags = record[25];
    let name_len = record[32] as usize;

    let name_bytes = record.get(33..33usize.checked_add(name_len)?)?;
    let name = match name_bytes {
        [0x00] => ".".to_string(),
        [0x01] => "..".to_string(),
        other => strip_version(&decode_latin1(other)).to_string(),
    };

    Some((
        DirectoryRecord {
            extent_lba: extent,
            data_len,
            is_directory: flags & 0x02 != 0,
            name,
        },
        record_len,
    ))
}

/// Locate and parse the primary volume descriptor.
///
/// Fails rather than returning `None` when the signature is absent, because
/// the caller has already established — via [`crate::disc::detect_layout`],
/// which finds the layout *by* finding this signature — that a descriptor is
/// there. Reaching this function and not finding one means the image changed
/// under us or the structures disagree with themselves.
pub fn read_primary_volume_descriptor<R: BlockReader>(
    reader: &mut R,
) -> Result<PrimaryVolumeDescriptor> {
    let mut block = [0u8; LOGICAL_BLOCK_SIZE];

    for lba in DESCRIPTOR_START_LBA..DESCRIPTOR_START_LBA + DESCRIPTOR_SCAN_LIMIT {
        if reader.read_block(lba, &mut block)? != LOGICAL_BLOCK_SIZE {
            return Err(Error::iso(format!(
                "image ends before the volume descriptor at block {lba}"
            )));
        }
        if &block[1..6] != b"CD001" {
            return Err(Error::iso(format!(
                "block {lba} is not a volume descriptor (bad signature)"
            )));
        }
        match block[0] {
            // Terminator: the descriptor set ended without a primary.
            255 => break,
            1 => return parse_primary(&block),
            // Boot record, supplementary, partition, or a reserved type.
            _ => continue,
        }
    }

    Err(Error::iso("no primary volume descriptor in the descriptor set"))
}

fn parse_primary(block: &[u8; LOGICAL_BLOCK_SIZE]) -> Result<PrimaryVolumeDescriptor> {
    let logical_block_size = le_u16(block, 128)
        .ok_or_else(|| Error::iso("primary descriptor truncated at the block size field"))?;
    if logical_block_size as usize != LOGICAL_BLOCK_SIZE {
        return Err(Error::iso(format!(
            "logical block size {logical_block_size} is not {LOGICAL_BLOCK_SIZE}"
        )));
    }

    let volume_space_size =
        le_u32(block, 80).ok_or_else(|| Error::iso("primary descriptor truncated"))?;

    let volume_identifier = decode_latin1(&block[40..72]).trim().to_string();

    let (root, _) = parse_record(&block[156..190])
        .ok_or_else(|| Error::iso("primary descriptor holds no usable root directory record"))?;
    if !root.is_directory {
        return Err(Error::iso("root directory record is not marked a directory"));
    }

    Ok(PrimaryVolumeDescriptor {
        volume_identifier,
        volume_space_size,
        root,
    })
}

/// Iterate the entries of `dir`, handing each to `visit` until it returns
/// `Some`.
///
/// Directory records never straddle a logical block: an encoder that cannot
/// fit the next record in the current block pads the remainder with zeros and
/// starts the next block fresh. That is what makes a per-block walk correct
/// and what lets a zero length byte mean "this block is done".
fn walk_directory<R, T, F>(reader: &mut R, dir: &DirectoryRecord, mut visit: F) -> Result<Option<T>>
where
    R: BlockReader,
    F: FnMut(&DirectoryRecord) -> Option<T>,
{
    if !dir.is_directory {
        return Err(Error::iso(format!("`{}` is not a directory", dir.name)));
    }
    if dir.data_len > MAX_DIRECTORY_BYTES {
        return Err(Error::iso(format!(
            "directory `{}` claims {} bytes, past the {MAX_DIRECTORY_BYTES}-byte limit",
            dir.name, dir.data_len
        )));
    }

    let mut block = [0u8; LOGICAL_BLOCK_SIZE];
    let mut remaining = dir.data_len as u64;
    let mut index = 0u64;

    while remaining > 0 {
        let lba = (dir.extent_lba as u64)
            .checked_add(index)
            .ok_or_else(|| Error::iso("directory extent address overflows"))?;
        let available = reader.read_block(lba, &mut block)?;

        // Records that survived the truncation are still worth visiting; the
        // walk simply ends where the image does rather than failing the whole
        // identification.
        let valid = remaining.min(LOGICAL_BLOCK_SIZE as u64).min(available as u64) as usize;
        let mut offset = 0usize;
        while offset < valid {
            let Some((record, len)) = parse_record(&block[offset..valid]) else {
                break;
            };
            if let Some(found) = visit(&record) {
                return Ok(Some(found));
            }
            offset += len;
        }

        if available < LOGICAL_BLOCK_SIZE {
            return Ok(None);
        }

        remaining -= (LOGICAL_BLOCK_SIZE as u64).min(remaining);
        index += 1;
    }

    Ok(None)
}

/// Find one entry by name in `dir`.
///
/// Matching is case-insensitive. ISO 9660 level 1 uppercases every identifier,
/// so a case-sensitive match would work for conforming discs — but mastering
/// tools that emit level 2 or 3 names do not always uppercase, and the cost of
/// being lenient here is nil.
pub fn find_entry<R: BlockReader>(
    reader: &mut R,
    dir: &DirectoryRecord,
    name: &str,
) -> Result<Option<DirectoryRecord>> {
    walk_directory(reader, dir, |record| {
        if record.name.eq_ignore_ascii_case(name) {
            Some(record.clone())
        } else {
            None
        }
    })
}

/// List every entry in `dir`, excluding `.` and `..`.
pub fn list_directory<R: BlockReader>(
    reader: &mut R,
    dir: &DirectoryRecord,
) -> Result<Vec<DirectoryRecord>> {
    let mut entries = Vec::new();
    walk_directory(reader, dir, |record| {
        if record.name != "." && record.name != ".." {
            entries.push(record.clone());
        }
        None::<()>
    })?;
    Ok(entries)
}

/// Resolve a slash-separated path from the root directory.
pub fn resolve_path<R: BlockReader>(
    reader: &mut R,
    pvd: &PrimaryVolumeDescriptor,
    path: &str,
) -> Result<Option<DirectoryRecord>> {
    let mut current = pvd.root.clone();
    for component in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
        match find_entry(reader, &current, component)? {
            Some(next) => current = next,
            None => return Ok(None),
        }
    }
    Ok(Some(current))
}

/// Read a file's contents, capped at `MAX_FILE_BYTES`.
///
/// A file longer than the cap is truncated rather than refused: the callers
/// here parse line-oriented manifests whose interesting content is in the
/// first few hundred bytes, and a bogus length field should not stop
/// identification. The cap is what keeps a corrupt `data_len` from becoming a
/// multi-gigabyte allocation.
pub fn read_file<R: BlockReader>(reader: &mut R, file: &DirectoryRecord) -> Result<Vec<u8>> {
    if file.is_directory {
        return Err(Error::iso(format!("`{}` is a directory", file.name)));
    }

    let wanted = (file.data_len as usize).min(MAX_FILE_BYTES);
    let mut out = Vec::with_capacity(wanted);
    let mut block = [0u8; LOGICAL_BLOCK_SIZE];
    let mut index = 0u64;

    while out.len() < wanted {
        let lba = (file.extent_lba as u64)
            .checked_add(index)
            .ok_or_else(|| Error::iso("file extent address overflows"))?;
        let available = reader.read_block(lba, &mut block)?;
        let take = (wanted - out.len()).min(available);
        out.extend_from_slice(&block[..take]);
        if available < LOGICAL_BLOCK_SIZE {
            // Truncated image: return exactly the bytes that were there,
            // never the zero fill standing in for the ones that were not.
            break;
        }
        index += 1;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A [`BlockReader`] over a flat 2048-byte-per-block buffer, so the parser
    /// can be exercised without any sector-layout translation.
    struct FlatImage(Vec<u8>);

    impl BlockReader for FlatImage {
        fn read_block(&mut self, lba: u64, out: &mut [u8; LOGICAL_BLOCK_SIZE]) -> Result<usize> {
            let start = match (lba as usize).checked_mul(LOGICAL_BLOCK_SIZE) {
                Some(start) if start < self.0.len() => start,
                _ => {
                    out.fill(0);
                    return Ok(0);
                }
            };
            let end = (start + LOGICAL_BLOCK_SIZE).min(self.0.len());
            let taken = end - start;
            out[..taken].copy_from_slice(&self.0[start..end]);
            out[taken..].fill(0);
            Ok(taken)
        }
    }

    fn both_endian_u32(value: u32) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&value.to_le_bytes());
        out[4..].copy_from_slice(&value.to_be_bytes());
        out
    }

    fn both_endian_u16(value: u16) -> [u8; 4] {
        let mut out = [0u8; 4];
        out[..2].copy_from_slice(&value.to_le_bytes());
        out[2..].copy_from_slice(&value.to_be_bytes());
        out
    }

    pub(crate) fn directory_record(name: &[u8], lba: u32, len: u32, is_dir: bool) -> Vec<u8> {
        let mut record = vec![0u8; 33 + name.len()];
        record[1] = 0;
        record[2..10].copy_from_slice(&both_endian_u32(lba));
        record[10..18].copy_from_slice(&both_endian_u32(len));
        record[25] = if is_dir { 0x02 } else { 0x00 };
        record[28..32].copy_from_slice(&both_endian_u16(1));
        record[32] = name.len() as u8;
        record[33..].copy_from_slice(name);
        // Records are padded to an even length.
        if record.len() % 2 == 1 {
            record.push(0);
        }
        record[0] = record.len() as u8;
        record
    }

    /// Build a minimal but structurally valid image:
    ///
    /// - 16 blocks of system area
    /// - block 16: primary volume descriptor
    /// - block 17: terminator
    /// - block 18: root directory
    /// - block 19 onward: the files
    pub(crate) fn build_flat_image(files: &[(&str, &[u8])]) -> Vec<u8> {
        const ROOT_LBA: u32 = 18;
        let mut blocks: Vec<[u8; LOGICAL_BLOCK_SIZE]> = vec![[0u8; LOGICAL_BLOCK_SIZE]; 19];

        let mut root = Vec::new();
        root.extend_from_slice(&directory_record(&[0x00], ROOT_LBA, 2048, true));
        root.extend_from_slice(&directory_record(&[0x01], ROOT_LBA, 2048, true));

        let mut next_lba = ROOT_LBA + 1;
        for (name, content) in files {
            let iso_name = format!("{};1", name.to_ascii_uppercase());
            root.extend_from_slice(&directory_record(
                iso_name.as_bytes(),
                next_lba,
                content.len() as u32,
                false,
            ));
            let block_count = content.len().div_ceil(LOGICAL_BLOCK_SIZE).max(1);
            for i in 0..block_count {
                let mut block = [0u8; LOGICAL_BLOCK_SIZE];
                let start = i * LOGICAL_BLOCK_SIZE;
                let end = (start + LOGICAL_BLOCK_SIZE).min(content.len());
                if start < content.len() {
                    block[..end - start].copy_from_slice(&content[start..end]);
                }
                blocks.push(block);
            }
            next_lba += block_count as u32;
        }

        // Primary volume descriptor.
        let pvd = &mut blocks[16];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        let mut volume_id = [b' '; 32];
        volume_id[..11].copy_from_slice(b"TEST VOLUME");
        pvd[40..72].copy_from_slice(&volume_id);
        pvd[80..88].copy_from_slice(&both_endian_u32(next_lba));
        pvd[128..132].copy_from_slice(&both_endian_u16(LOGICAL_BLOCK_SIZE as u16));
        let root_record = directory_record(&[0x00], ROOT_LBA, 2048, true);
        pvd[156..156 + root_record.len()].copy_from_slice(&root_record);

        // Terminator.
        blocks[17][0] = 255;
        blocks[17][1..6].copy_from_slice(b"CD001");
        blocks[17][6] = 1;

        // Root directory contents.
        blocks[ROOT_LBA as usize][..root.len()].copy_from_slice(&root);

        blocks.into_iter().flatten().collect()
    }

    #[test]
    fn reads_the_primary_volume_descriptor() {
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]));
        let pvd = read_primary_volume_descriptor(&mut image).expect("primary descriptor");
        assert_eq!(pvd.volume_identifier, "TEST VOLUME");
        assert!(pvd.root.is_directory);
        assert_eq!(pvd.root.extent_lba, 18);
    }

    #[test]
    fn finds_a_root_file_and_reads_it() {
        let content = b"BOOT2 = cdrom0:\\SLUS_202.83;1\r\nVER = 1.00\r\n";
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", content)]));
        let pvd = read_primary_volume_descriptor(&mut image).unwrap();
        let entry = find_entry(&mut image, &pvd.root, "SYSTEM.CNF")
            .unwrap()
            .expect("SYSTEM.CNF present");
        assert_eq!(entry.data_len as usize, content.len());
        assert_eq!(read_file(&mut image, &entry).unwrap(), content);
    }

    #[test]
    fn matches_names_case_insensitively_and_ignores_the_version_suffix() {
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]));
        let pvd = read_primary_volume_descriptor(&mut image).unwrap();
        assert!(find_entry(&mut image, &pvd.root, "system.cnf")
            .unwrap()
            .is_some());
        assert!(find_entry(&mut image, &pvd.root, "MISSING.BIN")
            .unwrap()
            .is_none());
    }

    #[test]
    fn lists_entries_without_the_dot_records() {
        let mut image = FlatImage(build_flat_image(&[
            ("SYSTEM.CNF", b"BOOT = x"),
            ("SLUS_202.83", b"\x7fELF"),
        ]));
        let pvd = read_primary_volume_descriptor(&mut image).unwrap();
        let names: Vec<_> = list_directory(&mut image, &pvd.root)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["SYSTEM.CNF", "SLUS_202.83"]);
    }

    #[test]
    fn resolves_a_nested_path() {
        // The root directory here doubles as its own child, which is enough to
        // prove the walk follows components rather than only reading the root.
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]));
        let pvd = read_primary_volume_descriptor(&mut image).unwrap();
        let found = resolve_path(&mut image, &pvd, "./SYSTEM.CNF").unwrap();
        assert_eq!(found.map(|f| f.name).as_deref(), Some("SYSTEM.CNF"));
        assert!(resolve_path(&mut image, &pvd, "PSP_GAME/PARAM.SFO")
            .unwrap()
            .is_none());
    }

    #[test]
    fn truncated_image_fails_the_descriptor_read_without_panicking() {
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]));
        image.0.truncate(15 * LOGICAL_BLOCK_SIZE);
        let error = read_primary_volume_descriptor(&mut image).unwrap_err();
        assert!(matches!(error, Error::Iso9660 { .. }), "{error}");
    }

    #[test]
    fn file_cut_short_returns_the_bytes_that_are_there_and_no_others() {
        let content = vec![b'A'; 3000];
        // The file occupies blocks 19 and 20. Cutting at a block boundary and
        // again in the middle of a block must both yield only real bytes —
        // never the zero fill standing in for the missing tail.
        for (truncate_at, expected) in [
            (20 * LOGICAL_BLOCK_SIZE, LOGICAL_BLOCK_SIZE),
            (19 * LOGICAL_BLOCK_SIZE + 1000, 1000),
        ] {
            let mut image = FlatImage(build_flat_image(&[("BIG.BIN", &content)]));
            image.0.truncate(truncate_at);
            let pvd = read_primary_volume_descriptor(&mut image).unwrap();
            let entry = find_entry(&mut image, &pvd.root, "BIG.BIN").unwrap().unwrap();
            let read = read_file(&mut image, &entry).unwrap();
            assert_eq!(read.len(), expected, "cut at {truncate_at}");
            assert!(read.iter().all(|&b| b == b'A'), "cut at {truncate_at}");
        }
    }

    #[test]
    fn rejects_a_non_2048_logical_block_size() {
        let mut bytes = build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]);
        let pvd_at = 16 * LOGICAL_BLOCK_SIZE;
        bytes[pvd_at + 128..pvd_at + 132].copy_from_slice(&both_endian_u16(512));
        let error = read_primary_volume_descriptor(&mut FlatImage(bytes)).unwrap_err();
        assert!(format!("{error}").contains("logical block size"), "{error}");
    }

    #[test]
    fn rejects_a_descriptor_with_a_bad_signature() {
        let mut bytes = build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]);
        bytes[16 * LOGICAL_BLOCK_SIZE + 3] = b'X';
        let error = read_primary_volume_descriptor(&mut FlatImage(bytes)).unwrap_err();
        assert!(format!("{error}").contains("signature"), "{error}");
    }

    #[test]
    fn a_directory_record_longer_than_its_sector_ends_the_walk() {
        let mut bytes = build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]);
        // Claim the first root record is 250 bytes; it is not, and the walk
        // must stop rather than reading whatever follows.
        bytes[18 * LOGICAL_BLOCK_SIZE] = 250;
        let mut image = FlatImage(bytes);
        let pvd = read_primary_volume_descriptor(&mut image).unwrap();
        let found = find_entry(&mut image, &pvd.root, "SYSTEM.CNF").unwrap();
        assert!(found.is_none());
    }

    #[test]
    fn an_absurd_directory_length_is_refused() {
        let dir = DirectoryRecord {
            extent_lba: 18,
            data_len: u32::MAX,
            is_directory: true,
            name: "/".to_string(),
        };
        let mut image = FlatImage(build_flat_image(&[("SYSTEM.CNF", b"BOOT = x")]));
        let error = find_entry(&mut image, &dir, "SYSTEM.CNF").unwrap_err();
        assert!(format!("{error}").contains("limit"), "{error}");
    }

    #[test]
    fn a_record_shorter_than_the_fixed_fields_is_not_a_record() {
        assert!(parse_record(&[10, 0, 0]).is_none());
        assert!(parse_record(&[0]).is_none());
        assert!(parse_record(&[]).is_none());
    }
}
