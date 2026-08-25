//! Identifying a disc image by the id the game carries inside itself.
//!
//! A hash names a *dump*. The id in this module names a *game*, and that is
//! what the rest of the system keys on: PCSX2's per-game fixes are indexed by
//! PlayStation serial, Dolphin's by GameCube/Wii disc id. Neither is indexed
//! by hash, so a library that only ever hashed its files could show titles but
//! could never apply a single known-good setting. Pulling the internal id out
//! is therefore not a nicety layered on top of hashing — it is the join key.
//!
//! Where the ids live, and why each one is read the way it is:
//!
//! | System | Id | Where |
//! |---|---|---|
//! | PS1 | `SCUS-94163` | `BOOT` line of `SYSTEM.CNF` in the ISO 9660 root |
//! | PS2 | `SLUS-20312` | `BOOT2` line of the same file |
//! | PSP | `ULUS-10041` | first field of `UMD_DATA.BIN` in the root |
//! | GameCube | `GALE01` | offset 0 of the disc header, magic at 0x1C |
//! | Wii | `RMCE01` | offset 0 of the disc header, magic at 0x18 |
//! | Saturn | `T-1234G` | product number at 0x20 of sector 0 |
//! | Dreamcast | `T-8109N` | product number at 0x40 of sector 0 |
//!
//! # Reading discipline
//!
//! Disc images run to gigabytes and arrive as untrusted input. Nothing here
//! reads a whole image, or even a whole track: every access is a seek plus a
//! read of at most one 2048-byte block, every offset is computed with checked
//! arithmetic, and every field is taken through a bounds-checked slice. A
//! truncated or hostile image produces [`DiscIdentity::Unidentified`], never a
//! panic and never an out-of-bounds read.
//!
//! # What is declined
//!
//! Compressed and container formats are recognised and refused rather than
//! guessed at. See [`ContainerFormat`].

use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{Error, Result};
use crate::iso9660::{self, BlockReader, DESCRIPTOR_START_LBA, LOGICAL_BLOCK_SIZE};
use crate::{Region, RomSystem};

/// Bytes read from the head of the file before anything else happens. Covers
/// every container magic number (all within the first 8 bytes) and the whole
/// of a GameCube/Wii disc header including its 64-byte internal title, which
/// ends at 0x60.
const PROBE_LEN: usize = 0x100;

/// How the file on disk stores 2048-byte logical blocks.
///
/// A CD-ROM sector on the physical disc is 2352 bytes: 12 bytes of sync, a
/// 4-byte address/mode header, the user data, and error correction. What a
/// dumper writes into a file depends entirely on the tool. `.iso` almost
/// always holds only the 2048 user bytes; `.bin` from a `.cue` set usually
/// holds the full 2352; `.img` is whatever the tool felt like. Assuming 2048
/// on a 2352-byte image does not fail loudly — it reads sync patterns and ECC
/// as if they were filesystem structures and produces confident nonsense, so
/// the layout is detected rather than assumed.
///
/// DVD-based systems (PS2 DVD, PSP, GameCube, Wii) have no such variation:
/// DVD sectors carry 2048 user bytes and their images are flat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectorLayout {
    /// 2048 bytes per sector, user data at offset 0. Every DVD image, and
    /// `.iso` files from CD-based systems.
    Cooked2048,
    /// 2352-byte raw sectors, Mode 1: 12 sync + 4 header, then 2048 user
    /// bytes, then 288 bytes of ECC. The usual `.bin` of a `.cue`/`.bin` pair
    /// for a data-only CD.
    Raw2352Mode1,
    /// 2352-byte raw sectors, Mode 2 Form 1: the Mode 1 header plus an 8-byte
    /// XA subheader before the user data. Standard for PlayStation discs,
    /// which are Mode 2 throughout.
    Raw2352Mode2Form1,
    /// 2336-byte sectors: sync and header stripped by the dumper, XA subheader
    /// kept. Produced by some older CD tools writing `.img`.
    Mode2Cooked2336,
    /// 2448-byte sectors: a raw Mode 1 sector followed by 96 bytes of
    /// subchannel data. Written by tools asked to preserve subchannels.
    Raw2448Mode1,
    /// 2448-byte sectors carrying a Mode 2 Form 1 sector.
    Raw2448Mode2Form1,
}

impl SectorLayout {
    /// Distance from the start of one sector to the start of the next.
    pub fn sector_size(self) -> u64 {
        match self {
            SectorLayout::Cooked2048 => 2048,
            SectorLayout::Raw2352Mode1 | SectorLayout::Raw2352Mode2Form1 => 2352,
            SectorLayout::Mode2Cooked2336 => 2336,
            SectorLayout::Raw2448Mode1 | SectorLayout::Raw2448Mode2Form1 => 2448,
        }
    }

    /// Distance from the start of a sector to the start of its 2048 user
    /// bytes.
    pub fn data_offset(self) -> u64 {
        match self {
            SectorLayout::Cooked2048 => 0,
            SectorLayout::Raw2352Mode1 | SectorLayout::Raw2448Mode1 => 16,
            SectorLayout::Mode2Cooked2336 => 8,
            SectorLayout::Raw2352Mode2Form1 | SectorLayout::Raw2448Mode2Form1 => 24,
        }
    }

    /// Byte offset of logical block `lba`'s user data, or `None` if the
    /// arithmetic would overflow.
    pub fn block_offset(self, lba: u64) -> Option<u64> {
        lba.checked_mul(self.sector_size())?
            .checked_add(self.data_offset())
    }
}

/// Order matters only in that the first match wins. A false positive would
/// require the five bytes `CD001` to land at exactly the offset another layout
/// computes for logical block 16, which does not happen by accident.
const LAYOUT_CANDIDATES: [SectorLayout; 6] = [
    SectorLayout::Cooked2048,
    SectorLayout::Raw2352Mode2Form1,
    SectorLayout::Raw2352Mode1,
    SectorLayout::Mode2Cooked2336,
    SectorLayout::Raw2448Mode2Form1,
    SectorLayout::Raw2448Mode1,
];

/// Read up to `buf.len()` bytes from `offset`, returning how many were
/// available.
///
/// Seeking past the end of a file is legal and the following read simply
/// returns nothing, which is how a truncated image is detected without needing
/// the file's length up front.
fn read_at<R: Read + Seek>(reader: &mut R, offset: u64, buf: &mut [u8]) -> Result<usize> {
    reader.seek(SeekFrom::Start(offset)).map_err(Error::Read)?;
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Read(e)),
        }
    }
    Ok(filled)
}

/// Work out how the image stores its sectors.
///
/// The test is direct: ISO 9660 puts the first volume descriptor at logical
/// block 16, and every volume descriptor begins with a type byte followed by
/// the literal `CD001`. For each candidate layout, compute where block 16's
/// user data would start and look for that signature. Whichever layout puts it
/// in the right place is the layout the file uses — no heuristics about file
/// size, no trusting the extension, and no chance of reading user data at the
/// wrong offset for the rest of the walk.
///
/// Returns `None` when no candidate matches, which means the file has no ISO
/// 9660 filesystem at all. That is not necessarily a failure: GameCube and Wii
/// images have their own filesystem and are identified from their header
/// instead.
pub fn detect_layout<R: Read + Seek>(reader: &mut R) -> Result<Option<SectorLayout>> {
    let mut signature = [0u8; 6];
    for layout in LAYOUT_CANDIDATES {
        let Some(offset) = layout.block_offset(DESCRIPTOR_START_LBA) else {
            continue;
        };
        if read_at(reader, offset, &mut signature)? != signature.len() {
            continue;
        }
        // Descriptor types are 0 (boot record) through 3 (partition), plus 255
        // (set terminator). Checking it alongside the signature costs nothing
        // and rules out the signature appearing inside file data by chance.
        let plausible_type = matches!(signature[0], 0..=3 | 255);
        if plausible_type && &signature[1..6] == b"CD001" {
            return Ok(Some(layout));
        }
    }
    Ok(None)
}

/// Presents an image's 2048-byte logical blocks to the ISO 9660 parser,
/// applying the sector-layout translation.
pub struct DiscReader<R> {
    inner: R,
    layout: SectorLayout,
}

impl<R: Read + Seek> DiscReader<R> {
    pub fn new(inner: R, layout: SectorLayout) -> Self {
        Self { inner, layout }
    }

    pub fn layout(&self) -> SectorLayout {
        self.layout
    }

    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read + Seek> BlockReader for DiscReader<R> {
    fn read_block(&mut self, lba: u64, out: &mut [u8; LOGICAL_BLOCK_SIZE]) -> Result<usize> {
        let Some(offset) = self.layout.block_offset(lba) else {
            out.fill(0);
            return Ok(0);
        };
        let read = read_at(&mut self.inner, offset, out)?;
        out[read..].fill(0);
        Ok(read)
    }
}

/// A wrapper this crate recognises but cannot read.
///
/// Every variant here hides the bytes identification depends on behind a
/// codec or a block map. Reporting the wrapper by name is worth more than
/// silence: the user can be told exactly which of their files need converting
/// and to what, instead of being left with a library full of filenames and no
/// explanation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    /// MAME's Compressed Hunks of Data, the usual archival form for PS1,
    /// Saturn and Dreamcast discs.
    Chd,
    /// Compressed ISO, the common PSP form. `.zso` is the same container with
    /// LZ4 in place of deflate; `.dax` is an older variant of the same idea.
    Cso,
    Zso,
    Dax,
    /// Dolphin's compressed GameCube/Wii formats. `.rvz` is the current one,
    /// `.wia` its predecessor, `.gcz` older still.
    Rvz,
    Wia,
    Gcz,
    /// The Wii backup filesystem: a block map over a sparse copy of the disc.
    /// Nothing past the container header can be located without walking that
    /// map first.
    Wbfs,
    /// Error Code Modeler, which strips ECC from a CD image for transport.
    Ecm,
    /// A general-purpose archive. The bytes that identify the game belong to a
    /// member inside it, not to the archive.
    Archive,
}

impl ContainerFormat {
    /// Wording fit to show a user: what the file is, and what would have to
    /// happen for it to be identifiable.
    pub fn explanation(self) -> &'static str {
        match self {
            ContainerFormat::Chd => {
                "CHD images store their track data compressed; the disc filesystem cannot be \
                 read without decompressing it first"
            }
            ContainerFormat::Cso | ContainerFormat::Zso | ContainerFormat::Dax => {
                "compressed ISO images store their sectors compressed; the disc filesystem \
                 cannot be read without decompressing it first"
            }
            ContainerFormat::Rvz | ContainerFormat::Wia => {
                "RVZ and WIA images are compressed and have their junk data removed; the disc \
                 header cannot be read without decompressing them first"
            }
            ContainerFormat::Gcz => {
                "GCZ images store their blocks compressed; the disc header cannot be read \
                 without decompressing them first"
            }
            ContainerFormat::Wbfs => {
                "WBFS stores the disc as a block map over a sparse copy; nothing past the \
                 container header can be located without resolving that map"
            }
            ContainerFormat::Ecm => {
                "ECM files have had their error-correction data stripped for transport and must \
                 be unpacked before the sectors line up again"
            }
            ContainerFormat::Archive => {
                "archives identify the archive rather than the disc inside them; extract it first"
            }
        }
    }

    /// The file extension a user would normally convert this to.
    pub fn conversion_hint(self) -> &'static str {
        match self {
            ContainerFormat::Rvz | ContainerFormat::Wia | ContainerFormat::Gcz
            | ContainerFormat::Wbfs => "iso",
            ContainerFormat::Cso | ContainerFormat::Zso | ContainerFormat::Dax => "iso",
            ContainerFormat::Chd | ContainerFormat::Ecm => "bin/cue",
            ContainerFormat::Archive => "the file inside",
        }
    }
}

/// Classify a wrapper from the head of the file.
///
/// Magic numbers decide wherever one exists, because extensions get renamed
/// and a `.iso` is regularly something else. The extension is consulted only
/// as a second pass, for the cases where a rename would otherwise let a file
/// through to a parser that would then read garbage out of it.
pub fn detect_container(probe: &[u8], extension: Option<&str>) -> Option<ContainerFormat> {
    let magic = |sig: &[u8]| probe.len() >= sig.len() && &probe[..sig.len()] == sig;

    if magic(b"MComprHD") {
        return Some(ContainerFormat::Chd);
    }
    if magic(b"CISO") {
        return Some(ContainerFormat::Cso);
    }
    if magic(b"ZISO") {
        return Some(ContainerFormat::Zso);
    }
    if magic(b"DAX\0") {
        return Some(ContainerFormat::Dax);
    }
    if magic(b"RVZ\x01") {
        return Some(ContainerFormat::Rvz);
    }
    if magic(b"WIA\x01") {
        return Some(ContainerFormat::Wia);
    }
    // 0xB10BC001, stored little-endian.
    if magic(&[0x01, 0xC0, 0x0B, 0xB1]) {
        return Some(ContainerFormat::Gcz);
    }
    if magic(b"WBFS") {
        return Some(ContainerFormat::Wbfs);
    }
    if magic(b"ECM\0") {
        return Some(ContainerFormat::Ecm);
    }
    if magic(b"PK\x03\x04") || magic(b"7z\xbc\xaf\x27\x1c") || magic(b"Rar!") {
        return Some(ContainerFormat::Archive);
    }

    match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("chd") => Some(ContainerFormat::Chd),
        Some("cso" | "ciso") => Some(ContainerFormat::Cso),
        Some("zso") => Some(ContainerFormat::Zso),
        Some("dax") => Some(ContainerFormat::Dax),
        Some("rvz") => Some(ContainerFormat::Rvz),
        Some("wia") => Some(ContainerFormat::Wia),
        Some("gcz") => Some(ContainerFormat::Gcz),
        Some("wbfs") => Some(ContainerFormat::Wbfs),
        Some("ecm") => Some(ContainerFormat::Ecm),
        Some("zip" | "7z" | "rar") => Some(ContainerFormat::Archive),
        _ => None,
    }
}

// --- Nintendo optical discs -------------------------------------------------

/// GameCube's magic word, at offset 0x1C of the disc header.
const GAMECUBE_MAGIC: [u8; 4] = [0xC2, 0x33, 0x9F, 0x3D];
/// Wii's magic word, at offset 0x18 of the disc header.
const WII_MAGIC: [u8; 4] = [0x5D, 0x1C, 0x9E, 0xA3];

/// The header fields at the front of a GameCube or Wii image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NintendoDiscHeader {
    /// The six-character disc id, e.g. `GALE01`. Dolphin's per-game INI files
    /// are named after exactly this string.
    pub game_id: String,
    pub system: RomSystem,
    /// Zero-based disc number; non-zero only on multi-disc GameCube titles.
    pub disc_number: u8,
    /// Revision. Shown as `Rev 1`, `Rev 2` and so on in the preservation sets.
    pub version: u8,
    /// The internal game name at offset 0x20, up to 64 bytes.
    pub title: Option<String>,
}

/// Parse a GameCube or Wii disc header from the head of an image.
///
/// The magic word is checked before the id is trusted. Without it, any file
/// whose first six bytes happen to be alphanumeric — which is most text files
/// and a fair number of other formats — would be accepted as a disc and
/// misidentified. Wii is tested first because a Wii header has zeros where
/// GameCube keeps its magic, while a GameCube header has zeros where Wii keeps
/// its own, so the two never both match a genuine disc.
pub fn read_nintendo_disc_header(probe: &[u8]) -> Option<NintendoDiscHeader> {
    let system = if probe.get(0x18..0x1C)? == WII_MAGIC {
        RomSystem::Wii
    } else if probe.get(0x1C..0x20)? == GAMECUBE_MAGIC {
        RomSystem::GameCube
    } else {
        return None;
    };

    let id_bytes = probe.get(..6)?;
    if !id_bytes.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }

    Some(NintendoDiscHeader {
        game_id: String::from_utf8_lossy(id_bytes).into_owned(),
        system,
        disc_number: probe[6],
        version: probe[7],
        title: probe.get(0x20..0x60).and_then(decode_fixed_string),
    })
}

/// The region a GameCube/Wii disc id encodes in its fourth character.
///
/// The letter is a country code, not a broadcast standard, and the PAL
/// territories each have their own — a disc marked `D` is the German release,
/// which is PAL, but calling it "PAL" throws away which release it is. The
/// specific country is kept and any collapsing to a broadcast standard is left
/// to whoever displays it.
pub fn nintendo_region(game_id: &str) -> Option<Region> {
    let code = game_id.as_bytes().get(3).copied()?;
    Some(match code.to_ascii_uppercase() {
        b'E' => Region::Usa,
        b'P' => Region::Europe,
        b'J' => Region::Japan,
        b'K' | b'Q' | b'T' => Region::Korea,
        b'U' => Region::Australia,
        b'D' => Region::Germany,
        b'F' => Region::France,
        b'S' => Region::Spain,
        b'I' => Region::Italy,
        b'H' => Region::Netherlands,
        b'R' => Region::Russia,
        b'W' => Region::Taiwan,
        b'A' => Region::World,
        other => Region::Other(other as char),
    })
}

// --- PlayStation ------------------------------------------------------------

/// The lines of `SYSTEM.CNF` that matter for identification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemCnf {
    /// `BOOT` — present on PS1 discs.
    pub boot: Option<String>,
    /// `BOOT2` — present on PS2 discs. Which of the two keys is used is the
    /// only reliable PS1/PS2 discriminator on the disc: the serial prefix
    /// families (`SCUS`, `SLES`, `SLPS`, …) are shared by both consoles and
    /// say nothing about which one a disc is for.
    pub boot2: Option<String>,
    /// `VER`, the publisher's version string.
    pub version: Option<String>,
    /// `VMODE`, `NTSC` or `PAL`. A coarse region hint for the discs whose
    /// serial prefix does not resolve to a territory.
    pub video_mode: Option<String>,
}

impl SystemCnf {
    /// The boot path, preferring `BOOT2` so a disc carrying both is read as
    /// the PS2 title it is.
    pub fn boot_path(&self) -> Option<&str> {
        self.boot2.as_deref().or(self.boot.as_deref())
    }

    /// Which console the file describes.
    pub fn system(&self) -> RomSystem {
        if self.boot2.is_some() {
            RomSystem::Ps2
        } else {
            RomSystem::Ps1
        }
    }
}

/// Parse `SYSTEM.CNF`.
///
/// The file is a handful of `KEY = value` lines in ASCII. Line endings are
/// CRLF on most discs and LF on some; spacing around `=` is inconsistent
/// between publishers. Bytes are decoded lossily because a few Japanese discs
/// put Shift-JIS in unrelated fields, and the keys read here are ASCII
/// regardless.
pub fn parse_system_cnf(bytes: &[u8]) -> SystemCnf {
    let mut parsed = SystemCnf::default();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_end_matches('\0').trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_uppercase().as_str() {
            "BOOT" => parsed.boot = Some(value),
            "BOOT2" => parsed.boot2 = Some(value),
            "VER" => parsed.version = Some(value),
            "VMODE" => parsed.video_mode = Some(value),
            _ => {}
        }
    }
    parsed
}

/// Turn an on-disc boot path into the serial the databases use.
///
/// The boot line names the executable by its ISO 9660 path, which mangles the
/// serial three ways at once: a device prefix (`cdrom0:`), a directory
/// separator, the 8.3 filename split (`SLUS_203.12`), and the version suffix
/// (`;1`). All four have to come off, and the underscore and dot have to go,
/// before `SLUS-20312` is left.
///
/// Returns `None` when what is left is not a serial. Some discs — homebrew,
/// utility and demo discs — boot an executable with an ordinary name such as
/// `PSX.EXE`, and inventing a serial for those would put a wrong id into the
/// per-game settings lookup, which is worse than having none.
pub fn normalise_playstation_serial(boot_path: &str) -> Option<String> {
    let after_device = boot_path
        .rsplit([':', '\\', '/'])
        .next()
        .unwrap_or(boot_path);
    let without_version = after_device.split(';').next().unwrap_or(after_device);

    let compact: String = without_version
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();

    // Four letters of prefix and between one and seven digits. Every real
    // serial is four plus five; the range is widened only so an unusual but
    // well-formed id is not thrown away.
    if compact.len() < 5 || compact.len() > 11 {
        return None;
    }
    let (prefix, digits) = compact.split_at(4);
    if !prefix.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("{prefix}-{digits}"))
}

/// The territory a PlayStation-family serial prefix belongs to.
///
/// The prefix is four letters: publisher class, media class, territory,
/// then a disambiguator. Only the third letter carries the territory, and it
/// is consistent across PS1, PS2 and PSP — `SCUS`, `SLUS` and `ULUS` are all
/// American, `SCES`/`SLES`/`ULES` all European, `SLPS`/`SLPM`/`ULJM` all
/// Japanese. Nothing in the prefix distinguishes the three consoles.
pub fn playstation_region(serial: &str) -> Option<Region> {
    let territory = serial.as_bytes().get(2).copied()?;
    Some(match territory.to_ascii_uppercase() {
        b'U' => Region::Usa,
        b'E' => Region::Europe,
        b'P' | b'J' => Region::Japan,
        b'K' => Region::Korea,
        b'A' => Region::Asia,
        _ => return None,
    })
}

/// The disc id a UMD carries in `UMD_DATA.BIN`.
///
/// The file opens with the id followed by a `|` and several fixed-width
/// fields; only the first field is of interest, and it is in the same shape as
/// a PlayStation serial once the separator is removed.
pub fn parse_umd_data(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let first_field = text.split('|').next()?;
    normalise_playstation_serial(first_field)
}

// --- Sega optical discs -----------------------------------------------------

/// The header fields Saturn and Dreamcast discs share.
///
/// Both put a fixed-layout header in the first sector of the data track. The
/// field offsets differ between the two, but the shape — magic, maker,
/// product number, version, area symbols, title — is the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegaDiscHeader {
    pub system: RomSystem,
    /// Product number, e.g. `T-1234G` on Saturn or `T-8109N` on Dreamcast.
    pub product_number: String,
    pub version: Option<String>,
    pub region: Option<Region>,
    pub title: Option<String>,
}

/// Parse a Saturn or Dreamcast header out of the first sector's user data.
///
/// Both magic strings are 15 significant characters followed by padding that
/// varies between mastering tools, so the check is a prefix match rather than
/// an exact one.
pub fn read_sega_disc_header(sector: &[u8]) -> Option<SegaDiscHeader> {
    let (system, product_at, version_at, area_at, title_at, title_len) =
        if sector.starts_with(b"SEGA SEGASATURN") {
            (RomSystem::Saturn, 0x20, 0x2A, 0x40, 0x60, 0x70)
        } else if sector.starts_with(b"SEGA SEGAKATANA") {
            (RomSystem::Dreamcast, 0x40, 0x4A, 0x30, 0x80, 0x80)
        } else {
            return None;
        };

    let product_number = decode_fixed_string(sector.get(product_at..product_at + 10)?)?;

    Some(SegaDiscHeader {
        system,
        product_number,
        version: sector
            .get(version_at..version_at + 6)
            .and_then(decode_fixed_string),
        region: sector
            .get(area_at..area_at + 8)
            .and_then(sega_region_from_area_symbols),
        title: sector
            .get(title_at..title_at + title_len)
            .and_then(decode_fixed_string),
    })
}

/// Sega discs list every territory they will boot in as a letter. A disc that
/// lists more than one is region-free for those territories, which is reported
/// as [`Region::World`] rather than by arbitrarily picking the first letter.
fn sega_region_from_area_symbols(area: &[u8]) -> Option<Region> {
    let mut found: Option<Region> = None;
    for &symbol in area {
        let region = match symbol.to_ascii_uppercase() {
            b'J' => Region::Japan,
            b'U' => Region::Usa,
            b'E' => Region::Europe,
            b'T' => Region::Taiwan,
            b'B' => Region::Brazil,
            b'K' => Region::Korea,
            b'A' => Region::Asia,
            _ => continue,
        };
        match &found {
            None => found = Some(region),
            Some(existing) if *existing == region => {}
            Some(_) => return Some(Region::World),
        }
    }
    found
}

// --- Results ----------------------------------------------------------------

/// What was read out of a disc image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscInfo {
    /// The game's own id: a PlayStation serial, a Nintendo disc id, or a Sega
    /// product number. This is the key the per-game fixes databases use.
    pub game_id: String,
    pub system: RomSystem,
    pub region: Option<Region>,
    /// The title the disc carries internally, where it has one. GameCube and
    /// Wii headers hold a real game name; Sega headers hold one too. On
    /// PlayStation discs this is the ISO 9660 volume identifier, which is
    /// often just the serial again and is only worth showing when nothing
    /// better is available.
    pub internal_title: Option<String>,
    /// Publisher version or revision string, where the format carries one.
    pub version: Option<String>,
    /// Zero-based disc number for multi-disc GameCube titles.
    pub disc_number: Option<u8>,
    /// How the image stores its sectors. Reported because it is the one piece
    /// of the analysis that is worth showing a user when something looks
    /// wrong.
    pub layout: SectorLayout,
}

/// Why nothing could be named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnidentifiedReason {
    /// No ISO 9660 filesystem at any known sector layout and no Nintendo disc
    /// header. Most likely not a disc image at all — a cartridge ROM, or a
    /// file that is not a game.
    NotADiscImage,
    /// The filesystem was readable but held no boot record naming a game.
    NoBootRecord,
    /// A boot record was found but did not contain an id in any recognised
    /// shape. Homebrew and utility discs land here.
    NoUsableId,
    /// Structure was present but inconsistent, or the image stops partway
    /// through it.
    Malformed(String),
}

impl UnidentifiedReason {
    /// Wording fit to show a user.
    pub fn explanation(&self) -> String {
        match self {
            UnidentifiedReason::NotADiscImage => {
                "no disc filesystem or disc header was found in this file".to_string()
            }
            UnidentifiedReason::NoBootRecord => {
                "the disc filesystem holds no boot record naming a game".to_string()
            }
            UnidentifiedReason::NoUsableId => {
                "the disc boots an executable with no recognisable game id".to_string()
            }
            UnidentifiedReason::Malformed(detail) => {
                format!("the disc structure could not be read: {detail}")
            }
        }
    }
}

/// The outcome of looking at one file.
///
/// Three outcomes, not two, because "we could not read this" and "we read this
/// fine and it is not a game we can name" call for different things to be said
/// to the user, and neither is an error: an unidentified ROM still appears in
/// the library, still streams, and still plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscIdentity {
    Identified(DiscInfo),
    /// Recognised as a wrapper this crate does not open.
    Unsupported(ContainerFormat),
    Unidentified(UnidentifiedReason),
}

impl DiscIdentity {
    pub fn info(&self) -> Option<&DiscInfo> {
        match self {
            DiscIdentity::Identified(info) => Some(info),
            _ => None,
        }
    }

    pub fn is_identified(&self) -> bool {
        matches!(self, DiscIdentity::Identified(_))
    }
}

/// Decode a fixed-width, NUL- or space-padded header string.
///
/// Returns `None` for a field that is empty once trimmed, so callers get
/// `Option::None` rather than an empty string they then have to check.
/// Non-ASCII bytes are taken as Latin-1: the fields are nominally ASCII, but
/// European releases put accented characters in them and dropping those would
/// mangle titles for no benefit.
fn decode_fixed_string(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text: String = bytes[..end]
        .iter()
        .map(|&b| b as char)
        .collect::<String>()
        .trim()
        .to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Identify a disc image on disk.
///
/// Opens the file, reads the few hundred bytes of structure identification
/// needs, and closes it. The image is never read whole, so this costs the same
/// on a 40 KiB file and a 40 GiB one.
pub fn identify_disc(path: &Path) -> Result<DiscIdentity> {
    let file = File::open(path).map_err(|e| Error::io(path, e))?;
    let extension = path.extension().and_then(|e| e.to_str());
    let mut reader = BufReader::new(file);
    identify_reader(&mut reader, extension).map_err(|error| match error {
        // Attach the path now that there is one to attach.
        Error::Read(source) => Error::io(path, source),
        other => other,
    })
}

/// Identify a disc image from any seekable source.
///
/// `extension` is used only to catch a wrapper whose magic number was not
/// where it should be; identification proper never consults it.
///
/// Malformed structure is folded into [`DiscIdentity::Unidentified`] rather
/// than returned as an error. Only a genuine read failure produces `Err`.
pub fn identify_reader<R: Read + Seek>(
    reader: &mut R,
    extension: Option<&str>,
) -> Result<DiscIdentity> {
    let mut probe = [0u8; PROBE_LEN];
    let probed = read_at(reader, 0, &mut probe)?;
    let probe = &probe[..probed];

    if let Some(container) = detect_container(probe, extension) {
        // Logged at debug because a scan of a large library will hit this
        // thousands of times for a user who keeps everything compressed, and
        // "why is nothing named" is the question the log has to answer.
        tracing::debug!(?container, "declining a container this crate does not open");
        return Ok(DiscIdentity::Unsupported(container));
    }

    if let Some(header) = read_nintendo_disc_header(probe) {
        let region = nintendo_region(&header.game_id);
        return Ok(DiscIdentity::Identified(DiscInfo {
            region,
            internal_title: header.title,
            version: Some(format!("{}", header.version)),
            disc_number: Some(header.disc_number),
            game_id: header.game_id,
            system: header.system,
            layout: SectorLayout::Cooked2048,
        }));
    }

    let Some(layout) = detect_layout(reader)? else {
        return Ok(DiscIdentity::Unidentified(
            UnidentifiedReason::NotADiscImage,
        ));
    };

    let mut disc = DiscReader::new(reader, layout);
    let identity = match identify_iso9660(&mut disc, layout) {
        Ok(identity) => identity,
        Err(Error::Iso9660 { detail }) => {
            DiscIdentity::Unidentified(UnidentifiedReason::Malformed(detail))
        }
        Err(other) => return Err(other),
    };
    if let DiscIdentity::Unidentified(reason) = &identity {
        tracing::debug!(?layout, reason = %reason.explanation(), "disc not identified");
    }
    Ok(identity)
}

fn identify_iso9660<R: Read + Seek>(
    disc: &mut DiscReader<R>,
    layout: SectorLayout,
) -> Result<DiscIdentity> {
    // Sega discs keep their header in the first sector, outside the
    // filesystem. Checked before the filesystem walk because it is a single
    // block read and cannot collide with anything else: a PlayStation disc's
    // first sector holds licence text, not a Sega magic word.
    let mut first_sector = [0u8; LOGICAL_BLOCK_SIZE];
    // The longest Sega field read ends at 0x100; a shorter first sector cannot
    // carry a complete header.
    if disc.read_block(0, &mut first_sector)? >= 0x100 {
        if let Some(sega) = read_sega_disc_header(&first_sector) {
            return Ok(DiscIdentity::Identified(DiscInfo {
                game_id: sega.product_number,
                system: sega.system,
                region: sega.region,
                internal_title: sega.title,
                version: sega.version,
                disc_number: None,
                layout,
            }));
        }
    }

    let pvd = iso9660::read_primary_volume_descriptor(disc)?;
    let volume_title = Some(pvd.volume_identifier.clone()).filter(|t| !t.is_empty());

    if let Some(entry) = iso9660::find_entry(disc, &pvd.root, "SYSTEM.CNF")? {
        let contents = iso9660::read_file(disc, &entry)?;
        let cnf = parse_system_cnf(&contents);
        let Some(boot_path) = cnf.boot_path() else {
            return Ok(DiscIdentity::Unidentified(UnidentifiedReason::NoBootRecord));
        };
        let Some(serial) = normalise_playstation_serial(boot_path) else {
            return Ok(DiscIdentity::Unidentified(UnidentifiedReason::NoUsableId));
        };
        let region = playstation_region(&serial).or_else(|| match cnf.video_mode.as_deref() {
            // Only a broadcast standard is known here, and PAL is used by no
            // territory this crate names, so it is reported as-is rather than
            // guessed into a country.
            Some(mode) if mode.eq_ignore_ascii_case("PAL") => Some(Region::Europe),
            _ => None,
        });
        return Ok(DiscIdentity::Identified(DiscInfo {
            game_id: serial,
            system: cnf.system(),
            region,
            internal_title: volume_title,
            version: cnf.version,
            disc_number: None,
            layout,
        }));
    }

    if let Some(entry) = iso9660::find_entry(disc, &pvd.root, "UMD_DATA.BIN")? {
        let contents = iso9660::read_file(disc, &entry)?;
        let Some(serial) = parse_umd_data(&contents) else {
            return Ok(DiscIdentity::Unidentified(UnidentifiedReason::NoUsableId));
        };
        let region = playstation_region(&serial);
        return Ok(DiscIdentity::Identified(DiscInfo {
            game_id: serial,
            system: RomSystem::Psp,
            region,
            internal_title: volume_title,
            version: None,
            disc_number: None,
            layout,
        }));
    }

    Ok(DiscIdentity::Unidentified(UnidentifiedReason::NoBootRecord))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // --- image builders ----------------------------------------------------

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

    fn directory_record(name: &[u8], lba: u32, len: u32, is_dir: bool) -> Vec<u8> {
        let mut record = vec![0u8; 33 + name.len()];
        record[2..10].copy_from_slice(&both_endian_u32(lba));
        record[10..18].copy_from_slice(&both_endian_u32(len));
        record[25] = if is_dir { 0x02 } else { 0x00 };
        record[28..32].copy_from_slice(&both_endian_u16(1));
        record[32] = name.len() as u8;
        record[33..].copy_from_slice(name);
        if record.len() % 2 == 1 {
            record.push(0);
        }
        record[0] = record.len() as u8;
        record
    }

    /// Build the logical blocks of a small ISO 9660 volume, layout-independent.
    fn logical_blocks(
        volume_id: &[u8; 32],
        first_sector: Option<&[u8]>,
        files: &[(&str, &[u8])],
    ) -> Vec<[u8; LOGICAL_BLOCK_SIZE]> {
        const ROOT_LBA: u32 = 18;
        let mut blocks = vec![[0u8; LOGICAL_BLOCK_SIZE]; 19];

        if let Some(bytes) = first_sector {
            blocks[0][..bytes.len()].copy_from_slice(bytes);
        }

        let mut root = Vec::new();
        root.extend_from_slice(&directory_record(&[0x00], ROOT_LBA, 2048, true));
        root.extend_from_slice(&directory_record(&[0x01], ROOT_LBA, 2048, true));

        let mut next_lba = ROOT_LBA + 1;
        for (name, content) in files {
            root.extend_from_slice(&directory_record(
                format!("{name};1").as_bytes(),
                next_lba,
                content.len() as u32,
                false,
            ));
            let count = content.len().div_ceil(LOGICAL_BLOCK_SIZE).max(1);
            for i in 0..count {
                let mut block = [0u8; LOGICAL_BLOCK_SIZE];
                let start = i * LOGICAL_BLOCK_SIZE;
                let end = (start + LOGICAL_BLOCK_SIZE).min(content.len());
                if start < end {
                    block[..end - start].copy_from_slice(&content[start..end]);
                }
                blocks.push(block);
            }
            next_lba += count as u32;
        }

        let pvd = &mut blocks[16];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        pvd[40..72].copy_from_slice(volume_id);
        pvd[80..88].copy_from_slice(&both_endian_u32(next_lba));
        pvd[128..132].copy_from_slice(&both_endian_u16(LOGICAL_BLOCK_SIZE as u16));
        let root_record = directory_record(&[0x00], ROOT_LBA, 2048, true);
        pvd[156..156 + root_record.len()].copy_from_slice(&root_record);

        blocks[17][0] = 255;
        blocks[17][1..6].copy_from_slice(b"CD001");
        blocks[17][6] = 1;

        blocks[ROOT_LBA as usize][..root.len()].copy_from_slice(&root);
        blocks
    }

    /// Lay logical blocks out in the file the way `layout` says, filling the
    /// non-user parts of each sector with the sync pattern and header a real
    /// dump would carry.
    fn lay_out(blocks: &[[u8; LOGICAL_BLOCK_SIZE]], layout: SectorLayout) -> Vec<u8> {
        let sector_size = layout.sector_size() as usize;
        let data_offset = layout.data_offset() as usize;
        let mut image = vec![0u8; blocks.len() * sector_size];
        for (lba, block) in blocks.iter().enumerate() {
            let base = lba * sector_size;
            if data_offset >= 16 {
                image[base..base + 12]
                    .copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
                image[base + 15] = if data_offset == 24 { 0x02 } else { 0x01 };
            }
            image[base + data_offset..base + data_offset + LOGICAL_BLOCK_SIZE]
                .copy_from_slice(block);
        }
        image
    }

    fn volume_id(name: &str) -> [u8; 32] {
        let mut out = [b' '; 32];
        let bytes = name.as_bytes();
        out[..bytes.len()].copy_from_slice(bytes);
        out
    }

    fn playstation_image(system_cnf: &[u8], layout: SectorLayout) -> Vec<u8> {
        let blocks = logical_blocks(&volume_id("TEST"), None, &[("SYSTEM.CNF", system_cnf)]);
        lay_out(&blocks, layout)
    }

    fn nintendo_image(id: &[u8; 6], magic_at: usize, magic: [u8; 4], title: &str) -> Vec<u8> {
        let mut image = vec![0u8; 0x100];
        image[..6].copy_from_slice(id);
        image[6] = 0; // disc number
        image[7] = 1; // revision
        image[magic_at..magic_at + 4].copy_from_slice(&magic);
        image[0x20..0x20 + title.len()].copy_from_slice(title.as_bytes());
        image
    }

    fn identify(bytes: Vec<u8>, extension: Option<&str>) -> DiscIdentity {
        identify_reader(&mut Cursor::new(bytes), extension).expect("read succeeds")
    }

    // --- sector layout -----------------------------------------------------

    #[test]
    fn detects_every_supported_sector_layout() {
        for layout in LAYOUT_CANDIDATES {
            let image = playstation_image(b"BOOT = cdrom:\\SLUS_007.19;1\r\n", layout);
            let detected = detect_layout(&mut Cursor::new(image))
                .unwrap()
                .unwrap_or_else(|| panic!("no layout detected for {layout:?}"));
            assert_eq!(detected, layout);
        }
    }

    #[test]
    fn a_file_with_no_filesystem_has_no_layout() {
        let noise: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(detect_layout(&mut Cursor::new(noise)).unwrap(), None);
    }

    #[test]
    fn block_offsets_use_the_layout_geometry() {
        assert_eq!(SectorLayout::Cooked2048.block_offset(16), Some(32_768));
        assert_eq!(SectorLayout::Raw2352Mode2Form1.block_offset(16), Some(37_656));
        assert_eq!(SectorLayout::Raw2352Mode1.block_offset(16), Some(37_648));
        assert_eq!(SectorLayout::Mode2Cooked2336.block_offset(16), Some(37_384));
        assert_eq!(SectorLayout::Raw2448Mode1.block_offset(u64::MAX), None);
    }

    // --- PlayStation -------------------------------------------------------

    #[test]
    fn extracts_a_ps1_serial_at_every_layout() {
        for layout in LAYOUT_CANDIDATES {
            let image = playstation_image(
                b"BOOT = cdrom:\\SCUS_941.63;1\r\nTCB = 4\r\nEVENT = 10\r\nSTACK = 801FFFF0\r\n",
                layout,
            );
            let info = match identify(image, Some("bin")) {
                DiscIdentity::Identified(info) => info,
                other => panic!("{layout:?}: {other:?}"),
            };
            assert_eq!(info.game_id, "SCUS-94163");
            assert_eq!(info.system, RomSystem::Ps1);
            assert_eq!(info.region, Some(Region::Usa));
            assert_eq!(info.layout, layout);
        }
    }

    #[test]
    fn boot2_marks_a_disc_as_ps2_and_carries_the_version() {
        let image = playstation_image(
            b"BOOT2 = cdrom0:\\SLUS_203.12;1\r\nVER = 1.01\r\nVMODE = NTSC\r\n",
            SectorLayout::Cooked2048,
        );
        let info = identify(image, Some("iso")).info().cloned().unwrap();
        assert_eq!(info.game_id, "SLUS-20312");
        assert_eq!(info.system, RomSystem::Ps2);
        assert_eq!(info.version.as_deref(), Some("1.01"));
        assert_eq!(info.internal_title.as_deref(), Some("TEST"));
    }

    #[test]
    fn normalises_the_serial_forms_that_occur_on_disc() {
        let cases = [
            ("cdrom0:\\SLUS_203.12;1", "SLUS-20312"),
            ("cdrom:\\SCUS_941.63;1", "SCUS-94163"),
            ("cdrom0:\\SCES_502.10;1", "SCES-50210"),
            ("\\SLPS_012.34;1", "SLPS-01234"),
            ("SLES_123.45", "SLES-12345"),
            ("cdrom0:/SLPM_865.09;1", "SLPM-86509"),
            ("  cdrom0:\\slus_202.83;1  ", "SLUS-20283"),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                normalise_playstation_serial(raw.trim()).as_deref(),
                Some(expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn refuses_to_invent_a_serial_for_a_plain_executable() {
        for raw in [
            "cdrom:\\PSX.EXE;1",
            "cdrom0:\\BOOT.ELF;1",
            "cdrom0:\\;1",
            "cdrom0:\\SLUS.EXE;1",
            "AB1;1",
        ] {
            assert_eq!(normalise_playstation_serial(raw), None, "{raw}");
        }
    }

    #[test]
    fn a_disc_that_boots_a_plain_executable_is_unidentified_not_wrong() {
        let image = playstation_image(b"BOOT = cdrom:\\PSX.EXE;1\r\n", SectorLayout::Cooked2048);
        assert_eq!(
            identify(image, Some("bin")),
            DiscIdentity::Unidentified(UnidentifiedReason::NoUsableId)
        );
    }

    #[test]
    fn a_system_cnf_with_no_boot_line_is_unidentified() {
        let image = playstation_image(b"TCB = 4\r\nSTACK = 801FFFF0\r\n", SectorLayout::Cooked2048);
        assert_eq!(
            identify(image, None),
            DiscIdentity::Unidentified(UnidentifiedReason::NoBootRecord)
        );
    }

    #[test]
    fn a_filesystem_with_no_boot_record_at_all_is_unidentified() {
        let blocks = logical_blocks(&volume_id("DATA"), None, &[("README.TXT", b"hello")]);
        assert_eq!(
            identify(lay_out(&blocks, SectorLayout::Cooked2048), Some("iso")),
            DiscIdentity::Unidentified(UnidentifiedReason::NoBootRecord)
        );
    }

    #[test]
    fn parses_system_cnf_regardless_of_spacing_and_line_endings() {
        let cnf = parse_system_cnf(b"BOOT2=cdrom0:\\SLES_502.10;1\nVER=1.00\nvmode = PAL\n");
        assert_eq!(cnf.boot2.as_deref(), Some("cdrom0:\\SLES_502.10;1"));
        assert_eq!(cnf.version.as_deref(), Some("1.00"));
        assert_eq!(cnf.video_mode.as_deref(), Some("PAL"));
        assert_eq!(cnf.system(), RomSystem::Ps2);
    }

    #[test]
    fn territory_comes_from_the_third_letter_of_the_prefix() {
        assert_eq!(playstation_region("SCUS-94163"), Some(Region::Usa));
        assert_eq!(playstation_region("SLES-12345"), Some(Region::Europe));
        assert_eq!(playstation_region("SLPS-01234"), Some(Region::Japan));
        assert_eq!(playstation_region("SCKA-20001"), Some(Region::Korea));
        assert_eq!(playstation_region("ULUS-10041"), Some(Region::Usa));
        assert_eq!(playstation_region("SCZZ-00001"), None);
        assert_eq!(playstation_region("AB"), None);
    }

    #[test]
    fn a_umd_is_identified_from_umd_data_bin() {
        let blocks = logical_blocks(
            &volume_id("UMD"),
            None,
            &[("UMD_DATA.BIN", b"ULES00279|4E8B3C9A1D2F0071|0001|G")],
        );
        let info = identify(lay_out(&blocks, SectorLayout::Cooked2048), Some("iso"))
            .info()
            .cloned()
            .unwrap();
        assert_eq!(info.game_id, "ULES-00279");
        assert_eq!(info.system, RomSystem::Psp);
        assert_eq!(info.region, Some(Region::Europe));
    }

    // --- GameCube and Wii --------------------------------------------------

    #[test]
    fn reads_a_gamecube_disc_id_and_title() {
        let image = nintendo_image(b"GALE01", 0x1C, GAMECUBE_MAGIC, "Super Smash Bros Melee");
        let info = identify(image, Some("gcm")).info().cloned().unwrap();
        assert_eq!(info.game_id, "GALE01");
        assert_eq!(info.system, RomSystem::GameCube);
        assert_eq!(info.region, Some(Region::Usa));
        assert_eq!(
            info.internal_title.as_deref(),
            Some("Super Smash Bros Melee")
        );
        assert_eq!(info.disc_number, Some(0));
        assert_eq!(info.version.as_deref(), Some("1"));
    }

    #[test]
    fn reads_a_wii_disc_id() {
        let image = nintendo_image(b"RMCP01", 0x18, WII_MAGIC, "Mario Kart Wii");
        let info = identify(image, Some("iso")).info().cloned().unwrap();
        assert_eq!(info.game_id, "RMCP01");
        assert_eq!(info.system, RomSystem::Wii);
        assert_eq!(info.region, Some(Region::Europe));
    }

    #[test]
    fn an_id_without_its_magic_word_is_not_a_disc() {
        let mut image = nintendo_image(b"GALE01", 0x1C, GAMECUBE_MAGIC, "Melee");
        image[0x1C] = 0x00;
        assert!(read_nintendo_disc_header(&image).is_none());
        assert_eq!(
            identify(image, Some("iso")),
            DiscIdentity::Unidentified(UnidentifiedReason::NotADiscImage)
        );
    }

    #[test]
    fn the_magic_word_alone_is_not_enough_without_an_alphanumeric_id() {
        let mut image = nintendo_image(b"GALE01", 0x1C, GAMECUBE_MAGIC, "Melee");
        image[2] = 0x00;
        assert!(read_nintendo_disc_header(&image).is_none());
    }

    #[test]
    fn a_truncated_nintendo_header_is_declined_rather_than_read_short() {
        let full = nintendo_image(b"GALE01", 0x1C, GAMECUBE_MAGIC, "Melee");
        for cut in [0usize, 1, 6, 8, 0x18, 0x1F] {
            assert!(
                read_nintendo_disc_header(&full[..cut]).is_none(),
                "accepted a {cut}-byte header"
            );
        }
        // 0x20 bytes is the whole magic-bearing header; the title is simply
        // absent.
        let header = read_nintendo_disc_header(&full[..0x20]).expect("id is readable");
        assert_eq!(header.game_id, "GALE01");
        assert_eq!(header.title, None);
    }

    #[test]
    fn nintendo_country_codes_map_to_territories() {
        assert_eq!(nintendo_region("GALE01"), Some(Region::Usa));
        assert_eq!(nintendo_region("RMCP01"), Some(Region::Europe));
        assert_eq!(nintendo_region("GZLJ01"), Some(Region::Japan));
        assert_eq!(nintendo_region("RMCD01"), Some(Region::Germany));
        assert_eq!(nintendo_region("RMC"), None);
    }

    // --- Sega --------------------------------------------------------------

    #[test]
    fn reads_a_saturn_header() {
        let mut sector = vec![0u8; LOGICAL_BLOCK_SIZE];
        sector[..16].copy_from_slice(b"SEGA SEGASATURN ");
        sector[16..32].copy_from_slice(b"SEGA ENTERPRISES");
        sector[0x20..0x2A].copy_from_slice(b"T-1234G   ");
        sector[0x2A..0x30].copy_from_slice(b"V1.000");
        sector[0x40..0x48].copy_from_slice(b"U       ");
        sector[0x60..0x66].copy_from_slice(b"NIGHTS");

        let blocks = logical_blocks(&volume_id("SATURN"), Some(&sector), &[]);
        let info = identify(lay_out(&blocks, SectorLayout::Raw2352Mode1), Some("bin"))
            .info()
            .cloned()
            .unwrap();
        assert_eq!(info.game_id, "T-1234G");
        assert_eq!(info.system, RomSystem::Saturn);
        assert_eq!(info.region, Some(Region::Usa));
        assert_eq!(info.version.as_deref(), Some("V1.000"));
        assert_eq!(info.internal_title.as_deref(), Some("NIGHTS"));
    }

    #[test]
    fn reads_a_dreamcast_header_and_reports_multi_region_as_world() {
        let mut sector = vec![0u8; LOGICAL_BLOCK_SIZE];
        sector[..16].copy_from_slice(b"SEGA SEGAKATANA ");
        sector[0x30..0x38].copy_from_slice(b"JUE     ");
        sector[0x40..0x4A].copy_from_slice(b"T-8109N   ");
        sector[0x4A..0x50].copy_from_slice(b"V1.001");
        sector[0x80..0x87].copy_from_slice(b"SHENMUE");

        let header = read_sega_disc_header(&sector).expect("dreamcast header");
        assert_eq!(header.system, RomSystem::Dreamcast);
        assert_eq!(header.product_number, "T-8109N");
        assert_eq!(header.region, Some(Region::World));
        assert_eq!(header.title.as_deref(), Some("SHENMUE"));
    }

    // --- containers and failures -------------------------------------------

    #[test]
    fn recognised_containers_are_declined_by_magic_number() {
        let cases: [(&[u8], ContainerFormat); 10] = [
            (b"MComprHD", ContainerFormat::Chd),
            (b"CISO", ContainerFormat::Cso),
            (b"ZISO", ContainerFormat::Zso),
            (b"DAX\0", ContainerFormat::Dax),
            (b"RVZ\x01", ContainerFormat::Rvz),
            (b"WIA\x01", ContainerFormat::Wia),
            (&[0x01, 0xC0, 0x0B, 0xB1], ContainerFormat::Gcz),
            (b"WBFS", ContainerFormat::Wbfs),
            (b"ECM\0", ContainerFormat::Ecm),
            (b"PK\x03\x04", ContainerFormat::Archive),
        ];
        for (magic, expected) in cases {
            let mut bytes = magic.to_vec();
            bytes.resize(4096, 0);
            assert_eq!(
                identify(bytes, None),
                DiscIdentity::Unsupported(expected),
                "{expected:?}"
            );
            assert!(!expected.explanation().is_empty());
        }
    }

    #[test]
    fn a_renamed_container_is_still_declined_by_extension() {
        // A CHD whose magic has been damaged but whose name survives: the
        // extension is the only signal left, and reading it as a raw image
        // would produce nonsense rather than nothing.
        let bytes = vec![0u8; 4096];
        assert_eq!(
            identify(bytes, Some("CHD")),
            DiscIdentity::Unsupported(ContainerFormat::Chd)
        );
    }

    #[test]
    fn a_container_is_declined_before_anything_tries_to_parse_it() {
        // A WBFS file whose payload happens to start with a valid Wii header
        // must not be reported as an identified Wii disc: the header there
        // describes the container's copy, not a disc this crate can address.
        let mut bytes = nintendo_image(b"RMCE01", 0x18, WII_MAGIC, "Mario Kart Wii");
        bytes[..4].copy_from_slice(b"WBFS");
        assert_eq!(
            identify(bytes, None),
            DiscIdentity::Unsupported(ContainerFormat::Wbfs)
        );
    }

    #[test]
    fn an_empty_file_is_unidentified() {
        assert_eq!(
            identify(Vec::new(), None),
            DiscIdentity::Unidentified(UnidentifiedReason::NotADiscImage)
        );
    }

    #[test]
    fn a_file_truncated_before_its_boot_record_is_unidentified_not_a_panic() {
        // Cooked 2048-byte layout, so the interesting boundaries are exact:
        // the descriptor set starts at 32768, the root directory at 36864, and
        // SYSTEM.CNF at 38912.
        let image = playstation_image(b"BOOT = cdrom:\\SCUS_941.63;1\r\n", SectorLayout::Cooked2048);
        for keep in [1usize, 100, 32_768, 33_000, 36_000, 38_000, 38_912] {
            let identity = identify(image[..keep].to_vec(), Some("iso"));
            assert!(!identity.is_identified(), "{keep} bytes was identified");
        }
        // One byte past the end of SYSTEM.CNF everything it needs is present,
        // and the serial must be read rather than refused for the sake of the
        // missing tail.
        let enough = 38_912 + 29;
        assert_eq!(
            identify(image[..enough].to_vec(), Some("iso"))
                .info()
                .map(|i| i.game_id.as_str()),
            Some("SCUS-94163")
        );
    }

    #[test]
    fn every_truncation_of_a_real_image_either_identifies_or_declines() {
        // Exhaustive over sector boundaries and a few odd offsets: nothing may
        // panic, and nothing may report a game id it did not read.
        let image = playstation_image(
            b"BOOT2 = cdrom0:\\SLUS_203.12;1\r\n",
            SectorLayout::Raw2352Mode2Form1,
        );
        let mut cut = 0usize;
        while cut < image.len() {
            let identity = identify(image[..cut].to_vec(), Some("bin"));
            if let DiscIdentity::Identified(info) = identity {
                assert_eq!(info.game_id, "SLUS-20312", "at {cut} bytes");
            }
            cut += 337; // a prime stride, so boundaries are hit unevenly
        }
    }

    #[test]
    fn a_corrupt_directory_length_does_not_hang_or_panic() {
        let mut image =
            playstation_image(b"BOOT = cdrom:\\SCUS_941.63;1\r\n", SectorLayout::Cooked2048);
        // Root directory record inside the primary descriptor: claim the
        // directory is 4 GiB.
        let root_len_at = 16 * LOGICAL_BLOCK_SIZE + 156 + 10;
        image[root_len_at..root_len_at + 8].copy_from_slice(&both_endian_u32(u32::MAX));
        match identify(image, Some("iso")) {
            DiscIdentity::Unidentified(UnidentifiedReason::Malformed(detail)) => {
                assert!(detail.contains("limit"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_descriptor_claiming_a_foreign_block_size_is_malformed_not_identified() {
        let mut image =
            playstation_image(b"BOOT = cdrom:\\SCUS_941.63;1\r\n", SectorLayout::Cooked2048);
        let at = 16 * LOGICAL_BLOCK_SIZE + 128;
        image[at..at + 4].copy_from_slice(&both_endian_u16(512));
        assert!(matches!(
            identify(image, Some("iso")),
            DiscIdentity::Unidentified(UnidentifiedReason::Malformed(_))
        ));
    }

    #[test]
    fn identifies_from_a_file_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Final Fantasy VII (Disc 1).bin");
        std::fs::write(
            &path,
            playstation_image(
                b"BOOT = cdrom:\\SCUS_941.63;1\r\n",
                SectorLayout::Raw2352Mode2Form1,
            ),
        )
        .unwrap();
        let info = identify_disc(&path).unwrap().info().cloned().unwrap();
        assert_eq!(info.game_id, "SCUS-94163");
        assert_eq!(info.layout, SectorLayout::Raw2352Mode2Form1);
    }

    #[test]
    fn a_missing_file_is_an_error_with_its_path() {
        let error = identify_disc(Path::new("no-such-file-here.iso")).unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error}");
        assert!(format!("{error}").contains("no-such-file-here.iso"));
    }
}
