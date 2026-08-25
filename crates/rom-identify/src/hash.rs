//! Content hashing, done the way the preservation databases do it.
//!
//! Every ROM the scanner sees is hashed exactly once, when it is scanned, and
//! the result is stored. The hash is the client's cache key: it decides
//! whether a client already holds the bytes the server is about to serve. A
//! multi-gigabyte disc image cannot be re-read on every request, so nothing in
//! this module is ever called from a request path.
//!
//! # Four digests, one pass
//!
//! No-Intro and Redump both record CRC32, MD5 and SHA-1 alongside the exact
//! byte size for every entry, and different tools key on different ones, so
//! all three are needed to match a database. CRC32 is far too weak to trust
//! alone and is only meaningful together with the size, but a great many older
//! DATs carry nothing else.
//!
//! SHA-256 is computed as well and is what [`HashedRom::content_hash`]
//! returns. The cache key is a different job from database matching: it is
//! written into the API, it will outlive whichever DAT formats are current,
//! and a client may use it to check that a resumed transfer reassembled
//! correctly. None of the legacy three are worth carrying into a new wire
//! format for that. The fourth digest costs roughly a third more CPU on the
//! scan pass, which is paid once per file and never on a request.
//!
//! All four are computed while the bytes stream past, because reading a large
//! image once per digest is the difference between a scan that finishes and
//! one the user abandons.
//!
//! # Two hash sets, still one pass
//!
//! A file usually needs *two* digest sets, not one:
//!
//! * the bytes exactly as they sit on disk — this is what the client
//!   downloads, so this is the cache key; and
//! * the canonical bytes, with any dumping-hardware header removed and any
//!   byte-order interleave undone — this is what the databases are keyed on.
//!
//! Both come out of the same read. The header-stripped stream is fed to a
//! second digest set starting a few bytes later, so a 4 GiB image is still
//! read exactly once even when its canonical form differs from its stored
//! form.
//!
//! # The header quirks that decide whether a hash matches anything
//!
//! A naive "hash the file" misses the databases constantly, for two reasons
//! handled here and one that cannot be:
//!
//! 1. **Dumping headers.** Copiers and emulators prepend a fixed block that is
//!    not part of the cartridge: 16 bytes on iNES `.nes`, 16 on `.fds`, 64 on
//!    Lynx, 128 on Atari 7800, 512 from a SNES copier. No-Intro's canonical
//!    sets are headerless, so the header has to come off before hashing.
//! 2. **Byte order.** Nintendo 64 dumps circulate in three interleavings of
//!    identical data. The DATs are keyed on big-endian (`.z64`); `.v64` and
//!    `.n64` must be converted, not merely renamed.
//! 3. **Containers.** A `.chd`, a `.zip` or an interleaved `.smd` hides the
//!    bytes identity depends on. Those are left alone: the file digests are
//!    still produced (they are a valid cache key for the bytes served) and the
//!    canonical set is reported as absent with a note saying why. A
//!    confidently wrong hash is worse than an honest miss.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::Sha256;

use crate::{Error, Result};

/// How many bytes of the front of a file are enough to classify it by magic.
///
/// The deepest signature read from the front block is the Mega Drive console
/// name at 0x100 and the Game Boy logo at 0x104, so 1 KiB settles every case
/// that lives at the start of a file. The SNES and Master System internal
/// headers sit much deeper and are reached by seeking, not from this block.
pub const PROBE_LEN: usize = 1024;

/// Read size for the hashing pass. A multiple of 4 so no byte-order group is
/// ever split across two reads, and large enough that syscall overhead is
/// irrelevant next to the digest cost.
const CHUNK: usize = 1 << 20;

/// Random access to a ROM's bytes, with every read clamped to what exists.
///
/// Header parsing reads from fixed offsets that a truncated or unrelated file
/// simply will not have. Rather than dot the parsers with length checks that
/// are easy to get subtly wrong on untrusted input, every read goes through
/// this trait and comes back short — or empty — instead of panicking.
pub trait RomSource {
    /// Total size in bytes.
    fn size(&self) -> u64;

    /// Up to `len` bytes starting at `offset`. Returns fewer bytes at end of
    /// file, and an empty vector when `offset` is past the end or the read
    /// fails. A read error is deliberately indistinguishable from absent
    /// bytes: identification is best-effort and must not abort a scan.
    fn read_at(&mut self, offset: u64, len: usize) -> Vec<u8>;
}

/// A [`RomSource`] backed by an open file.
pub struct FileSource {
    file: File,
    size: u64,
}

impl FileSource {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error::io(path, e))?;
        let size = file.metadata().map_err(|e| Error::io(path, e))?.len();
        Ok(Self { file, size })
    }
}

impl RomSource for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, len: usize) -> Vec<u8> {
        if offset >= self.size || len == 0 {
            return Vec::new();
        }
        let want = len.min((self.size - offset) as usize);
        if self.file.seek(SeekFrom::Start(offset)).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u8; want];
        let mut filled = 0;
        while filled < want {
            match self.file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(_) => break,
            }
        }
        buf.truncate(filled);
        buf
    }
}

/// A [`RomSource`] over bytes already in memory, for the small cartridge ROMs
/// a caller has loaded anyway, and for tests.
pub struct BytesSource<'a>(pub &'a [u8]);

impl RomSource for BytesSource<'_> {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, len: usize) -> Vec<u8> {
        let Ok(start) = usize::try_from(offset) else {
            return Vec::new();
        };
        if start >= self.0.len() {
            return Vec::new();
        }
        let end = start.saturating_add(len).min(self.0.len());
        self.0[start..end].to_vec()
    }
}

/// The digest set a database entry is keyed on, plus the one the API uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RomHashes {
    pub size: u64,
    pub crc32: u32,
    pub md5: [u8; 16],
    pub sha1: [u8; 20],
    pub sha256: [u8; 32],
}

impl RomHashes {
    pub fn crc32_hex(&self) -> String {
        format!("{:08x}", self.crc32)
    }

    pub fn md5_hex(&self) -> String {
        hex::encode(self.md5)
    }

    pub fn sha1_hex(&self) -> String {
        hex::encode(self.sha1)
    }

    pub fn sha256_hex(&self) -> String {
        hex::encode(self.sha256)
    }
}

/// A fixed block that dumping hardware or an emulator prepended, which the
/// canonical hash does not include.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderKind {
    /// `NES\x1a`, 16 bytes. Covers NES 2.0, which reuses the same header size
    /// and differs only in how its trailing fields are read.
    INes,
    /// `FDS\x1a`, 16 bytes, on Famicom Disk System dumps.
    Fds,
    /// `LYNX`, 64 bytes.
    Lynx,
    /// 128 bytes, Atari 7800. Recognised by the `ATARI7800` signature at
    /// offset 1 — the size alone is not distinctive enough to act on.
    Atari7800,
    /// 512 bytes, from a SNES copier (SMC/FIG/SWC). There is no magic number
    /// at all; see [`CanonicalForm::detect`] for how it is confirmed.
    SnesCopier,
}

impl HeaderKind {
    /// Bytes to skip before the canonical ROM data begins.
    pub fn bytes(self) -> u64 {
        match self {
            HeaderKind::INes | HeaderKind::Fds => 16,
            HeaderKind::Lynx => 64,
            HeaderKind::Atari7800 => 128,
            HeaderKind::SnesCopier => 512,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HeaderKind::INes => "iNES",
            HeaderKind::Fds => "FDS",
            HeaderKind::Lynx => "Lynx",
            HeaderKind::Atari7800 => "Atari 7800",
            HeaderKind::SnesCopier => "SNES copier",
        }
    }
}

/// Interleaving of a Nintendo 64 dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum N64Order {
    /// Big-endian, `.z64`. What the DATs are keyed on; nothing to undo.
    Native,
    /// 16-bit byteswapped, `.v64` — the Doctor V64 order.
    Swapped,
    /// 32-bit little-endian, `.n64`.
    LittleEndian,
}

impl N64Order {
    /// The extension a dump in this order conventionally carries. Worth
    /// reporting when telling a user why a file they believe is a `.z64`
    /// hashes as something else.
    pub fn extension(self) -> &'static str {
        match self {
            N64Order::Native => "z64",
            N64Order::Swapped => "v64",
            N64Order::LittleEndian => "n64",
        }
    }

    /// What has to be done to this order to reach big-endian.
    pub fn transform(self) -> Transform {
        match self {
            N64Order::Native => Transform::None,
            N64Order::Swapped => Transform::Swap16,
            N64Order::LittleEndian => Transform::Swap32,
        }
    }
}

/// A byte-level rewrite applied to the stream before hashing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    None,
    /// Swap every adjacent byte pair.
    Swap16,
    /// Reverse every group of four bytes.
    Swap32,
}

impl Transform {
    /// Rewrite `buf` in place. Trailing bytes that do not fill a group are
    /// left untouched; the caller carries them into the next buffer.
    pub fn apply(self, buf: &mut [u8]) {
        match self {
            Transform::None => {}
            Transform::Swap16 => {
                for pair in buf.chunks_exact_mut(2) {
                    pair.swap(0, 1);
                }
            }
            Transform::Swap32 => {
                for quad in buf.chunks_exact_mut(4) {
                    quad.swap(0, 3);
                    quad.swap(1, 2);
                }
            }
        }
    }

    /// Group size. Bytes are only ever transformed a whole group at a time.
    pub fn alignment(self) -> usize {
        match self {
            Transform::None => 1,
            Transform::Swap16 => 2,
            Transform::Swap32 => 4,
        }
    }
}

/// Why the canonical bytes could not be recovered from a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opaque {
    /// A `.chd`. The track data is behind CHD's own codecs; nothing short of a
    /// full CHD reader gets back the bytes Redump hashed.
    CompressedDisc,
    /// An interleaved `.smd` Mega Drive dump. The 512-byte header is the easy
    /// part — the body is stored in 16 KiB blocks with every even byte ahead
    /// of every odd byte, and the block layouts in circulation differ.
    InterleavedSmd,
    /// A `.zip`/`.7z`/`.rar`. The archive hashes as an archive; the member has
    /// to be extracted before its hash means anything.
    Archive,
    /// An `.m3u` multi-disc playlist. It names other files and has no content
    /// of its own.
    Playlist,
}

impl Opaque {
    /// Wording fit to show a user, explaining the miss without blaming them.
    pub fn explanation(self) -> &'static str {
        match self {
            Opaque::CompressedDisc => {
                "CHD images are compressed, and the disc databases are keyed on the \
                 uncompressed track data, so this file cannot be matched as it stands"
            }
            Opaque::InterleavedSmd => {
                "interleaved Mega Drive dumps (.smd) store the ROM in a block order that \
                 does not match the database hash"
            }
            Opaque::Archive => {
                "an archive hashes as an archive rather than as the game inside it; \
                 extract it first"
            }
            Opaque::Playlist => "a playlist lists other files and has no content of its own",
        }
    }
}

/// What has to happen to a file's bytes before its hash means anything to a
/// preservation database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CanonicalForm {
    /// A dumping header to skip, if any.
    pub header: Option<HeaderKind>,
    /// The byte order of a Nintendo 64 dump, if this is one.
    pub n64_order: Option<N64Order>,
    /// Set when the canonical bytes are simply not recoverable from this file.
    pub opaque: Option<Opaque>,
}

impl CanonicalForm {
    /// Bytes skipped at the front before canonical data begins.
    pub fn header_len(&self) -> u64 {
        self.header.map(HeaderKind::bytes).unwrap_or(0)
    }

    /// The byte-order rewrite to apply while hashing.
    pub fn transform(&self) -> Transform {
        self.n64_order
            .map(N64Order::transform)
            .unwrap_or(Transform::None)
    }

    /// Whether the canonical bytes differ from the file's own bytes. When they
    /// do not, one digest set covers both and the second is never run.
    pub fn rewrites_stream(&self) -> bool {
        self.header_len() != 0 || self.transform() != Transform::None
    }

    /// Classify a file from its bytes.
    ///
    /// Magic numbers decide wherever one exists, because extensions get
    /// renamed freely and a `.bin` may be anything at all. The extension is
    /// consulted only where the format genuinely carries no signature: the
    /// SNES copier header, and the container formats whose identity *is* their
    /// extension.
    ///
    /// The SNES copier header is the awkward one. It has no magic, and the
    /// usual test — cartridge ROMs are a whole number of KiB, so a 512-byte
    /// remainder must be a header — also fires on plenty of files that are not
    /// SNES ROMs at all, and stripping 512 bytes off one of those would
    /// produce a stable, confident, wrong hash. So the remainder only opens
    /// the question; the answer comes from the cartridge's own internal header
    /// validating 512 bytes further in, which `cartridge::has_snes_copier_header`
    /// checks because that is where the rest of the SNES header knowledge is.
    pub fn detect(path: &Path, source: &mut dyn RomSource) -> Self {
        let ext = extension_lower(path);
        let size = source.size();
        let probe = source.read_at(0, PROBE_LEN);

        let opaque = if probe.starts_with(b"MComprHD") || ext == "chd" {
            Some(Opaque::CompressedDisc)
        } else if probe.starts_with(b"PK\x03\x04")
            || probe.starts_with(b"7z\xbc\xaf\x27\x1c")
            || probe.starts_with(b"Rar!")
            || matches!(ext.as_str(), "zip" | "7z" | "rar")
        {
            Some(Opaque::Archive)
        } else if ext == "m3u" {
            Some(Opaque::Playlist)
        } else if ext == "smd" || (ext == "md" && size % 16384 == 512) {
            Some(Opaque::InterleavedSmd)
        } else {
            None
        };
        if opaque.is_some() {
            return Self {
                opaque,
                ..Self::default()
            };
        }

        if let Some(header) = fixed_header(&probe) {
            return Self {
                header: Some(header),
                ..Self::default()
            };
        }

        if let Some(order) = n64_order(&probe) {
            return Self {
                n64_order: Some(order),
                ..Self::default()
            };
        }

        if size % 1024 == 512 && crate::cartridge::has_snes_copier_header(source) {
            return Self {
                header: Some(HeaderKind::SnesCopier),
                ..Self::default()
            };
        }

        Self::default()
    }
}

/// The headers that announce themselves with a signature at the front.
fn fixed_header(probe: &[u8]) -> Option<HeaderKind> {
    if probe.starts_with(b"NES\x1a") {
        return Some(HeaderKind::INes);
    }
    if probe.starts_with(b"FDS\x1a") {
        return Some(HeaderKind::Fds);
    }
    if probe.starts_with(b"LYNX") {
        return Some(HeaderKind::Lynx);
    }
    if probe.len() >= 10 && &probe[1..10] == b"ATARI7800" {
        return Some(HeaderKind::Atari7800);
    }
    None
}

/// The three interleavings a Nintendo 64 dump circulates in, read off the PI
/// bus configuration word that every cartridge begins with.
pub fn n64_order(probe: &[u8]) -> Option<N64Order> {
    match probe.get(..4)? {
        [0x80, 0x37, 0x12, 0x40] => Some(N64Order::Native),
        [0x37, 0x80, 0x40, 0x12] => Some(N64Order::Swapped),
        [0x40, 0x12, 0x37, 0x80] => Some(N64Order::LittleEndian),
        _ => None,
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// A running four-way digest.
struct MultiHasher {
    crc: crc32fast::Hasher,
    md5: Md5,
    sha1: Sha1,
    sha256: Sha256,
    len: u64,
}

impl MultiHasher {
    fn new() -> Self {
        Self {
            crc: crc32fast::Hasher::new(),
            md5: Md5::new(),
            sha1: Sha1::new(),
            sha256: Sha256::new(),
            len: 0,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.crc.update(bytes);
        self.md5.update(bytes);
        self.sha1.update(bytes);
        self.sha256.update(bytes);
        self.len += bytes.len() as u64;
    }

    fn finish(self) -> RomHashes {
        RomHashes {
            size: self.len,
            crc32: self.crc.finalize(),
            md5: self.md5.finalize().into(),
            sha1: self.sha1.finalize().into(),
            sha256: self.sha256.finalize().into(),
        }
    }
}

/// Everything hashing can say about a file, from a single read of it.
#[derive(Debug, Clone)]
pub struct HashedRom {
    pub path: PathBuf,
    pub form: CanonicalForm,
    /// The file exactly as it sits on disk. Always present — these are the
    /// bytes the server serves and the client caches.
    pub file: RomHashes,
    /// The canonical data: header removed, byte order normalised. `None` only
    /// when [`CanonicalForm::opaque`] is set, or when the file is no longer
    /// than its own header.
    pub canonical: Option<RomHashes>,
    /// Anything a user would want to know: a header that was skipped, a format
    /// that could not be reduced to canonical bytes, a dump that looks
    /// truncated. Empty in the ordinary case.
    pub notes: Vec<String>,
}

impl HashedRom {
    /// The stable content hash for the API: SHA-256 of the file exactly as
    /// stored, in lowercase hex.
    ///
    /// It is the *file* hash and not the canonical hash on purpose. This value
    /// is the client's cache key, and what the client receives from
    /// `GET /api/v1/roms/{id}/file` is the file verbatim, headers and all — so
    /// the key has to describe those exact bytes. The canonical hash answers a
    /// different question (which game is this?) and two files with the same
    /// canonical hash can legitimately differ byte for byte.
    ///
    /// Computed once at scan time and stored. It must never be recomputed to
    /// serve a request: a dual-layer disc image would have to be read in full
    /// to produce it.
    pub fn content_hash(&self) -> String {
        self.file.sha256_hex()
    }

    /// Every digest set that could legitimately match a database entry:
    /// canonical first because that is what the DATs are keyed on, then the
    /// raw file, because headered DAT variants exist too.
    pub fn candidates(&self) -> Vec<&RomHashes> {
        let mut out = Vec::with_capacity(2);
        if let Some(canonical) = &self.canonical {
            out.push(canonical);
        }
        if self.canonical != Some(self.file) {
            out.push(&self.file);
        }
        out
    }
}

/// Hash a file on disk, producing both the stored-bytes and canonical digest
/// sets in one pass.
///
/// Only genuine I/O failure is an error. An unrecognised or un-reducible
/// format is an ordinary outcome: the file digests still come back, the
/// canonical ones are `None`, and a note says why.
pub fn hash_file(path: &Path) -> Result<HashedRom> {
    let mut source = FileSource::open(path)?;
    let form = CanonicalForm::detect(path, &mut source);
    let (header_len, transform, mut notes) = plan(&form);

    let handle = File::open(path).map_err(|e| Error::io(path, e))?;
    let (file, canonical) = hash_stream(handle, header_len, transform, &mut notes)
        .map_err(|e| Error::io(path, e))?;

    Ok(HashedRom {
        path: path.to_path_buf(),
        form,
        file,
        canonical: form.opaque.is_none().then_some(canonical).flatten(),
        notes,
    })
}

/// What the hashing pass has to do to a file in this form, and what the user
/// should be told about it.
///
/// Shared by both entry points on purpose: the notes are the only explanation
/// a user gets for why a hash did or did not match a database, and having them
/// appear from one entry point and not the other would make that explanation
/// depend on which one the caller happened to reach for.
fn plan(form: &CanonicalForm) -> (u64, Transform, Vec<String>) {
    let mut notes = Vec::new();

    // An opaque container is hashed exactly as it stands, so the bytes still
    // have a cache key, and no canonical hash is invented for it.
    if let Some(opaque) = form.opaque {
        notes.push(opaque.explanation().to_string());
        return (0, Transform::None, notes);
    }

    if let Some(header) = form.header {
        notes.push(format!(
            "skipped the {}-byte {} header so the canonical hash matches the headerless \
             database entry",
            header.bytes(),
            header.label()
        ));
    }
    if let Some(order) = form.n64_order {
        if order != N64Order::Native {
            notes.push(format!(
                "normalised {} byte order to big-endian (.z64) before hashing",
                order.extension()
            ));
        }
    }

    (form.header_len(), form.transform(), notes)
}

/// Hash bytes already in memory, classifying them exactly as [`hash_file`]
/// would. `path_hint` supplies only the extension, for the formats that carry
/// no signature.
pub fn hash_in_memory(path_hint: &Path, bytes: &[u8]) -> HashedRom {
    let mut source = BytesSource(bytes);
    let form = CanonicalForm::detect(path_hint, &mut source);
    let (header_len, transform, mut notes) = plan(&form);

    let (file, canonical) = hash_stream(bytes, header_len, transform, &mut notes)
        .expect("reading from a slice cannot fail");

    HashedRom {
        path: path_hint.to_path_buf(),
        form,
        file,
        canonical: form.opaque.is_none().then_some(canonical).flatten(),
        notes,
    }
}

/// Digest a buffer with no header handling at all.
pub fn hash_bytes(bytes: &[u8]) -> RomHashes {
    let mut hasher = MultiHasher::new();
    hasher.update(bytes);
    hasher.finish()
}

/// The single read that produces both digest sets.
///
/// The raw digests take every byte. The canonical digests take everything from
/// `header_len` onwards, run through `transform` a whole group at a time. A
/// group is never split across two reads: leftovers wait in `carry` for the
/// next one, which matters because a `Read` implementation is free to return
/// fewer bytes than asked for at any point, and a split group would silently
/// corrupt the canonical hash rather than fail.
fn hash_stream<R: Read>(
    mut reader: R,
    header_len: u64,
    transform: Transform,
    notes: &mut Vec<String>,
) -> std::io::Result<(RomHashes, Option<RomHashes>)> {
    let rewrites = header_len != 0 || transform != Transform::None;
    let align = transform.alignment();

    let mut raw = MultiHasher::new();
    let mut canon = MultiHasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut carry: Vec<u8> = Vec::new();
    if rewrites && align > 1 {
        carry.reserve(CHUNK + align);
    }
    let mut pos: u64 = 0;

    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        let chunk = &buf[..read];
        raw.update(chunk);

        if rewrites {
            let skip = header_len.saturating_sub(pos).min(read as u64) as usize;
            let body = &chunk[skip..];
            if !body.is_empty() {
                if align == 1 {
                    canon.update(body);
                } else {
                    carry.extend_from_slice(body);
                    let usable = carry.len() - carry.len() % align;
                    transform.apply(&mut carry[..usable]);
                    canon.update(&carry[..usable]);
                    carry.drain(..usable);
                }
            }
        }
        pos += read as u64;
    }

    if !carry.is_empty() {
        // Only reachable on a dump whose length is not a multiple of its own
        // word size, which means it is truncated. The tail is hashed unchanged
        // rather than dropped, so the digest still covers every byte present.
        notes.push(format!(
            "the last {} byte(s) do not fill a {align}-byte word; this dump looks truncated",
            carry.len()
        ));
        canon.update(&carry);
    }

    let file = raw.finish();
    let canonical = if !rewrites {
        Some(file)
    } else if pos <= header_len {
        notes.push(format!(
            "file is {pos} bytes, no longer than its own {header_len}-byte header, so there \
             is no canonical data to hash"
        ));
        None
    } else {
        Some(canon.finish())
    };

    Ok((file, canonical))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    /// A body long enough to cross several transform groups, with no
    /// accidental symmetry that would let a broken swap still match.
    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + 3) as u8).collect()
    }

    #[test]
    fn a_plain_file_hashes_once_and_both_digest_sets_agree() {
        let bytes = body(4096);
        let hashed = hash_in_memory(&p("game.bin"), &bytes);
        assert_eq!(hashed.file, hash_bytes(&bytes));
        assert_eq!(hashed.canonical, Some(hashed.file));
        assert_eq!(hashed.candidates().len(), 1);
        assert_eq!(hashed.content_hash(), hashed.file.sha256_hex());
        assert!(hashed.notes.is_empty());
    }

    #[test]
    fn the_digests_are_the_ones_the_databases_publish() {
        // Known vectors, so a mis-wired or swapped digest is caught rather
        // than merely being self-consistent.
        let empty = hash_bytes(&[]);
        assert_eq!(empty.size, 0);
        assert_eq!(empty.crc32_hex(), "00000000");
        assert_eq!(empty.md5_hex(), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(empty.sha1_hex(), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            empty.sha256_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let abc = hash_bytes(b"abc");
        assert_eq!(abc.crc32_hex(), "352441c2");
        assert_eq!(abc.md5_hex(), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(abc.sha1_hex(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            abc.sha256_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Each signature-bearing header, stripped to the exact documented length.
    #[test]
    fn every_fixed_header_comes_off_before_the_canonical_hash() {
        let cases: [(&str, Vec<u8>, HeaderKind, usize); 4] = [
            ("g.nes", b"NES\x1a".to_vec(), HeaderKind::INes, 16),
            ("g.fds", b"FDS\x1a".to_vec(), HeaderKind::Fds, 16),
            ("g.lnx", b"LYNX".to_vec(), HeaderKind::Lynx, 64),
            (
                "g.a78",
                {
                    let mut magic = vec![0x01u8];
                    magic.extend_from_slice(b"ATARI7800");
                    magic
                },
                HeaderKind::Atari7800,
                128,
            ),
        ];

        for (name, magic, kind, len) in cases {
            let data = body(2048);
            let mut file = magic.clone();
            file.resize(len, 0);
            file.extend_from_slice(&data);

            let hashed = hash_in_memory(&p(name), &file);
            assert_eq!(hashed.form.header, Some(kind), "{name}");
            assert_eq!(hashed.form.header_len(), len as u64, "{name}");
            assert_eq!(hashed.canonical, Some(hash_bytes(&data)), "{name}");
            assert_eq!(hashed.file, hash_bytes(&file), "{name}");
            // Both sets are offered to a lookup, since headered DAT variants
            // exist alongside the headerless ones.
            assert_eq!(hashed.candidates().len(), 2, "{name}");
            assert!(
                hashed.notes.iter().any(|note| note.contains(kind.label())),
                "{name}"
            );
        }
    }

    /// A renamed file is still classified correctly: the extension says NES,
    /// the bytes say Lynx, and the bytes win.
    #[test]
    fn magic_beats_the_extension_when_they_disagree() {
        let data = body(1024);
        let mut file = b"LYNX".to_vec();
        file.resize(64, 0);
        file.extend_from_slice(&data);
        let hashed = hash_in_memory(&p("definitely a nes game.nes"), &file);
        assert_eq!(hashed.form.header, Some(HeaderKind::Lynx));
        assert_eq!(hashed.canonical, Some(hash_bytes(&data)));
    }

    /// Build the three interleavings of one image and confirm they reduce to
    /// the same canonical digest, which is the entire point of normalising.
    #[test]
    fn the_three_n64_byte_orders_all_reduce_to_the_same_hash() {
        let mut native = vec![0x80, 0x37, 0x12, 0x40];
        native.extend_from_slice(&body(8188));

        let mut swapped = native.clone();
        for pair in swapped.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
        let mut little = native.clone();
        for quad in little.chunks_exact_mut(4) {
            quad.swap(0, 3);
            quad.swap(1, 2);
        }

        assert_eq!(swapped[..4], [0x37, 0x80, 0x40, 0x12]);
        assert_eq!(little[..4], [0x40, 0x12, 0x37, 0x80]);

        let z = hash_in_memory(&p("g.z64"), &native);
        let v = hash_in_memory(&p("g.v64"), &swapped);
        let n = hash_in_memory(&p("g.n64"), &little);

        assert_eq!(z.form.n64_order, Some(N64Order::Native));
        assert_eq!(v.form.n64_order, Some(N64Order::Swapped));
        assert_eq!(n.form.n64_order, Some(N64Order::LittleEndian));

        let expected = hash_bytes(&native);
        assert_eq!(z.canonical, Some(expected));
        assert_eq!(v.canonical, Some(expected));
        assert_eq!(n.canonical, Some(expected));

        // The stored bytes still differ, so the cache keys must differ too.
        assert_ne!(v.content_hash(), z.content_hash());
        assert_ne!(n.content_hash(), z.content_hash());
    }

    /// A `Read` that hands back three bytes at a time, which is legal and
    /// which splits every four-byte transform group. The carry buffer exists
    /// for exactly this.
    struct Dribble<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl Read for Dribble<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let take = 3.min(buf.len()).min(self.bytes.len() - self.at);
            buf[..take].copy_from_slice(&self.bytes[self.at..self.at + take]);
            self.at += take;
            Ok(take)
        }
    }

    #[test]
    fn a_transform_group_is_never_split_across_short_reads() {
        let mut native = vec![0x80, 0x37, 0x12, 0x40];
        native.extend_from_slice(&body(1020));
        let mut little = native.clone();
        for quad in little.chunks_exact_mut(4) {
            quad.swap(0, 3);
            quad.swap(1, 2);
        }

        let mut notes = Vec::new();
        let (file, canonical) = hash_stream(
            Dribble {
                bytes: &little,
                at: 0,
            },
            0,
            Transform::Swap32,
            &mut notes,
        )
        .unwrap();

        assert_eq!(file, hash_bytes(&little));
        assert_eq!(canonical, Some(hash_bytes(&native)));
        assert!(notes.is_empty());
    }

    #[test]
    fn a_dump_that_does_not_fill_its_last_word_is_hashed_and_flagged() {
        let mut little = vec![0x40, 0x12, 0x37, 0x80];
        little.extend_from_slice(&body(6)); // ten bytes: two whole quads plus two
        let hashed = hash_in_memory(&p("g.n64"), &little);
        assert!(hashed.canonical.is_some());
        assert!(hashed.notes.iter().any(|note| note.contains("truncated")));
    }

    #[test]
    fn a_file_shorter_than_its_own_header_does_not_panic() {
        let stub = b"NES\x1a\x01\x02".to_vec();
        let hashed = hash_in_memory(&p("truncated.nes"), &stub);
        assert_eq!(hashed.form.header, Some(HeaderKind::INes));
        assert_eq!(hashed.file, hash_bytes(&stub));
        assert_eq!(hashed.canonical, None);
        assert!(hashed
            .notes
            .iter()
            .any(|note| note.contains("no canonical data")));

        // An empty file is the degenerate case of the same thing.
        let empty = hash_in_memory(&p("empty.nes"), &[]);
        assert_eq!(empty.file.size, 0);
        assert_eq!(empty.canonical, Some(empty.file));
    }

    #[test]
    fn opaque_formats_still_produce_a_cache_key_and_say_why_they_missed() {
        let mut chd = b"MComprHD".to_vec();
        chd.extend_from_slice(&body(512));
        let hashed = hash_in_memory(&p("game.chd"), &chd);
        assert_eq!(hashed.form.opaque, Some(Opaque::CompressedDisc));
        assert_eq!(hashed.canonical, None);
        assert_eq!(hashed.file, hash_bytes(&chd));
        assert!(!hashed.content_hash().is_empty());
        assert!(hashed.notes.iter().any(|note| note.contains("compressed")));

        let zip = hash_in_memory(&p("set.zip"), b"PK\x03\x04rest of it");
        assert_eq!(zip.form.opaque, Some(Opaque::Archive));
        assert_eq!(zip.canonical, None);

        let smd = hash_in_memory(&p("game.smd"), &body(16384 + 512));
        assert_eq!(smd.form.opaque, Some(Opaque::InterleavedSmd));

        let m3u = hash_in_memory(&p("game.m3u"), b"disc1.cue\ndisc2.cue\n");
        assert_eq!(m3u.form.opaque, Some(Opaque::Playlist));
    }

    #[test]
    fn a_snes_copier_header_is_stripped_only_when_the_cartridge_header_confirms_it() {
        let rom = crate::cartridge::tests_support::lorom(0x8000, "SUPER TEST GAME", 0x01);

        let mut copiered = vec![0u8; 512];
        copiered.extend_from_slice(&rom);
        let hashed = hash_in_memory(&p("game.smc"), &copiered);
        assert_eq!(hashed.form.header, Some(HeaderKind::SnesCopier));
        assert_eq!(hashed.canonical, Some(hash_bytes(&rom)));

        // The same length profile with no SNES header underneath it: nothing
        // is stripped, because a wrong strip produces a confident wrong hash.
        let noise = body(0x8000 + 512);
        let hashed = hash_in_memory(&p("something.bin"), &noise);
        assert_eq!(hashed.form.header, None);
        assert_eq!(hashed.canonical, Some(hash_bytes(&noise)));
    }

    #[test]
    fn a_headerless_snes_rom_is_left_alone() {
        let rom = crate::cartridge::tests_support::lorom(0x8000, "SUPER TEST GAME", 0x01);
        let hashed = hash_in_memory(&p("game.sfc"), &rom);
        assert_eq!(hashed.form.header, None);
        assert_eq!(hashed.canonical, Some(hash_bytes(&rom)));
    }

    #[test]
    fn hashing_a_real_file_matches_hashing_the_same_bytes_in_memory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("Chrono Trigger (USA).sfc");
        let rom = crate::cartridge::tests_support::lorom(0x8000, "CHRONO TRIGGER", 0x01);
        std::fs::write(&path, &rom).expect("write rom");

        let from_disk = hash_file(&path).expect("hash file");
        let from_memory = hash_in_memory(&path, &rom);
        assert_eq!(from_disk.file, from_memory.file);
        assert_eq!(from_disk.canonical, from_memory.canonical);
        assert_eq!(from_disk.content_hash(), from_memory.content_hash());
    }

    #[test]
    fn a_bytes_source_never_reads_past_the_end() {
        let data = body(10);
        let mut source = BytesSource(&data);
        assert_eq!(source.read_at(0, 4).len(), 4);
        assert_eq!(source.read_at(8, 100).len(), 2);
        assert!(source.read_at(10, 4).is_empty());
        assert!(source.read_at(u64::MAX, 4).is_empty());
        assert_eq!(source.size(), 10);
    }

    #[test]
    fn a_file_source_never_reads_past_the_end_either() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("short.bin");
        std::fs::write(&path, body(10)).expect("write");

        let mut source = FileSource::open(&path).expect("open");
        assert_eq!(source.size(), 10);
        assert_eq!(source.read_at(0, 4).len(), 4);
        assert_eq!(source.read_at(8, 100).len(), 2);
        assert!(source.read_at(10, 4).is_empty());
        assert!(source.read_at(u64::MAX, 4).is_empty());
    }
}
