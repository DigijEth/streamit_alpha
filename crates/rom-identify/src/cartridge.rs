//! Cartridge identification.
//!
//! Discs and cartridges need different treatment, and the reason is simply
//! that discs carry a serial and most cartridges do not. A PlayStation image
//! names itself `SCUS-94163` in its own filesystem; a Mega Drive cartridge
//! carries a serial in its header; a NES cartridge carries nothing whatsoever.
//! There is no header to read on an `.nes`, `.a26`, `.lnx` or `.pce` dump,
//! because the bytes are the raw contents of a mask ROM and nobody in 1985 was
//! writing metadata into them.
//!
//! So for a large share of cartridge systems, **the filename plus the content
//! hash is genuinely all there is, and that is fine.** A hash matched against
//! a No-Intro set names the game exactly; without one, the filename names it
//! well enough to browse a library. Those systems also need almost no
//! per-game special handling — an NES cartridge either runs or its mapper is
//! unsupported — which is why the community fixes databases are overwhelmingly
//! about disc systems. Nothing is missing here; there is nothing to read.
//!
//! Where a system *does* put a header on the cartridge, this module reads it,
//! because a real title and a real serial beat a filename:
//!
//! | System | Header at | What it yields |
//! |---|---|---|
//! | SNES | 0x7FC0 / 0xFFC0 / 0x40FFC0 | title, territory, revision |
//! | Game Boy / Color | 0x100 | title, Color flag, territory |
//! | Game Boy Advance | 0xA0 | title, four-character game code, territory |
//! | Nintendo 64 | 0x00 | title, game code, territory |
//! | Mega Drive / Genesis | 0x100 | domestic and international title, serial, territory |
//! | Master System / Game Gear | 0x1FF0 / 0x3FF0 / 0x7FF0 | product code, territory |
//!
//! Everything else — NES, Famicom Disk System, Atari 2600/7800, Lynx,
//! PC Engine, WonderSwan, ColecoVision and the rest — falls back to
//! [`clean_filename`].
//!
//! # System detection never trusts the extension alone
//!
//! Files get renamed, and `.bin` means nothing at all. Detection reads magic
//! bytes first and consults the extension only for systems that have no
//! signature to read: an Atari 2600 dump is raw 6507 code from byte zero and
//! there is nothing in it to recognise. Where the extension and the bytes
//! disagree, the bytes win.
//!
//! # Untrusted input
//!
//! Every byte read here comes from a file a user dropped in a directory, and a
//! truncated or hostile file must produce a boring answer rather than a panic.
//! All reads go through [`RomSource`], which clamps to what exists and returns
//! short rather than reading past the end, and every parser checks the length
//! it got back before slicing.

use std::path::Path;

use crate::hash::{BytesSource, CanonicalForm, FileSource, HeaderKind, RomSource};
use crate::{Region, Result, RomSystem};

/// Where a title came from, so a caller can tell a real identification from a
/// reading of the filename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleSource {
    /// Read out of the cartridge's own header.
    InternalHeader,
    /// Derived from the filename, because the cartridge carries no header —
    /// or because the filename was the better of the two.
    Filename,
}

/// What could be learned about a cartridge from the file alone.
#[derive(Debug, Clone)]
pub struct CartridgeInfo {
    pub system: RomSystem,
    /// The title to show. See [`identify_source`] for which source wins.
    pub title: String,
    pub title_source: TitleSource,
    /// A serial or game code, where the system has one: a GBA or N64 game
    /// code, a Mega Drive serial, a Master System product code. `None` for
    /// SNES and for every headerless system — those have no serial to give,
    /// and inventing one would produce a join key that matches nothing.
    pub game_id: Option<String>,
    pub region: Option<Region>,
    /// The parsed header, when the cartridge had one.
    pub header: Option<InternalHeader>,
    /// What the filename said, kept even when the header won, because the
    /// filename usually carries the tags — revision, disc, dump status — that
    /// no cartridge header records.
    pub filename: FilenameInfo,
}

impl CartridgeInfo {
    /// Whether anything beyond the filename was available.
    ///
    /// This is what the API's `identified` flag means: true when the file
    /// itself said what game it is, false when the name was all there was.
    pub fn identified(&self) -> bool {
        self.header.is_some()
    }

    /// The title the cartridge's own header claims, if it has one.
    pub fn header_title(&self) -> Option<&str> {
        self.header.as_ref().and_then(InternalHeader::title)
    }

    /// Every title worth indexing for search: the displayed one first, then
    /// any distinct alternative. A Mega Drive cartridge often carries both a
    /// domestic and an international title and users search for either.
    pub fn titles(&self) -> Vec<String> {
        let mut out = vec![self.title.clone()];
        let mut push = |candidate: &str| {
            let candidate = candidate.trim();
            if !candidate.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(candidate)) {
                out.push(candidate.to_string());
            }
        };
        push(&self.filename.title);
        if let Some(header) = &self.header {
            for title in header.all_titles() {
                push(&title);
            }
        }
        out
    }
}

/// A cartridge header, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalHeader {
    Snes(SnesHeader),
    GameBoy(GameBoyHeader),
    GameBoyAdvance(GbaHeader),
    Nintendo64(N64Header),
    MegaDrive(MegaDriveHeader),
    /// Master System and Game Gear share one header layout.
    SegaEightBit(SegaEightBitHeader),
}

impl InternalHeader {
    fn title(&self) -> Option<&str> {
        let title = match self {
            InternalHeader::Snes(header) => header.title.as_str(),
            InternalHeader::GameBoy(header) => header.title.as_str(),
            InternalHeader::GameBoyAdvance(header) => header.title.as_str(),
            InternalHeader::Nintendo64(header) => header.title.as_str(),
            InternalHeader::MegaDrive(header) => header.preferred_title(),
            // The Sega 8-bit header carries a product code and no title at all.
            InternalHeader::SegaEightBit(_) => "",
        };
        (!title.is_empty()).then_some(title)
    }

    fn all_titles(&self) -> Vec<String> {
        match self {
            InternalHeader::MegaDrive(header) => vec![
                header.international_title.clone(),
                header.domestic_title.clone(),
            ],
            other => other
                .title()
                .map(|title| vec![title.to_string()])
                .unwrap_or_default(),
        }
    }

    fn game_id(&self) -> Option<String> {
        match self {
            InternalHeader::GameBoyAdvance(header) => Some(header.game_code.clone()),
            InternalHeader::Nintendo64(header) => Some(header.game_code.clone()),
            InternalHeader::MegaDrive(header) => {
                (!header.serial.is_empty()).then(|| header.serial.clone())
            }
            InternalHeader::SegaEightBit(header) => Some(header.product_code.clone()),
            // The SNES header has a developer id and a version but no
            // per-game serial, so there is nothing to return.
            InternalHeader::Snes(_) => None,
            // Later Game Boy cartridges gave up part of the title field for a
            // four-character code, which is the same code No-Intro and the
            // Nintendo databases use.
            InternalHeader::GameBoy(header) => header.manufacturer_code.clone(),
        }
    }

    fn region(&self) -> Option<Region> {
        match self {
            InternalHeader::Snes(header) => header.region,
            InternalHeader::GameBoy(header) => header.region,
            InternalHeader::GameBoyAdvance(header) => header.region,
            InternalHeader::Nintendo64(header) => header.region,
            InternalHeader::MegaDrive(header) => header.region(),
            InternalHeader::SegaEightBit(header) => header.region,
        }
    }
}

// ---------------------------------------------------------------------------
// SNES
// ---------------------------------------------------------------------------

/// Which of the three cartridge mappings a SNES ROM uses, which is also what
/// decides where its header sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnesMap {
    LoRom,
    HiRom,
    ExHiRom,
}

impl SnesMap {
    /// Offset of the 32-byte header within the ROM data.
    fn base(self) -> u64 {
        match self {
            SnesMap::LoRom => 0x7FC0,
            SnesMap::HiRom => 0xFFC0,
            SnesMap::ExHiRom => 0x40FFC0,
        }
    }

    /// The low nibble the header's own map-mode byte carries if the header
    /// really belongs at this offset.
    fn mode_nibble(self) -> u8 {
        match self {
            SnesMap::LoRom => 0x0,
            SnesMap::HiRom => 0x1,
            SnesMap::ExHiRom => 0x5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnesHeader {
    pub title: String,
    pub map: SnesMap,
    /// The destination code as stored. Kept raw alongside [`SnesHeader::region`]
    /// because the code space includes territories the shared [`Region`] enum
    /// has no variant for — Sweden, Finland, Denmark, Indonesia, Canada — and
    /// discarding the byte would lose which release this is.
    pub destination: u8,
    pub region: Option<Region>,
    pub version: u8,
    /// The stored checksum and its complement. They are kept because their
    /// agreement is the strongest evidence that a header was found rather than
    /// stumbled upon.
    pub checksum: u16,
    pub complement: u16,
    /// Where in the file the header was found, any copier-header shift
    /// included.
    pub offset: u64,
}

impl SnesHeader {
    pub fn checksum_valid(&self) -> bool {
        self.checksum != 0 && (self.checksum ^ self.complement) == 0xFFFF
    }

    /// The territory name for every destination code, including the ones
    /// [`Region`] cannot express.
    pub fn destination_name(&self) -> Option<&'static str> {
        Some(match self.destination {
            0x00 => "Japan",
            0x01 => "USA",
            0x02 => "Europe",
            0x03 => "Sweden",
            0x04 => "Finland",
            0x05 => "Denmark",
            0x06 => "France",
            0x07 => "Netherlands",
            0x08 => "Spain",
            0x09 => "Germany",
            0x0A => "Italy",
            0x0B => "China",
            0x0C => "Indonesia",
            0x0D => "Korea",
            0x0E => "World",
            0x0F => "Canada",
            0x10 => "Brazil",
            0x11 => "Australia",
            _ => return None,
        })
    }
}

/// The SNES header has no magic number, so finding it is a matter of scoring
/// the three candidate offsets and taking the best — the same approach the
/// emulators take, for the same reason: there is nothing better available.
///
/// The score is only meaningful next to the acceptance rule in [`score_snes`]:
/// a candidate is a header only if it scores at least this *and* either its
/// checksum pair agrees or its title field is real ASCII. Without that second
/// clause a run of arbitrary bytes can accumulate points from the weak signals
/// alone, and a wrong hit here would strip 512 bytes off a file that never had
/// a copier header.
const SNES_MIN_SCORE: u32 = 8;

fn score_snes(raw: &[u8], map: SnesMap, offset: u64) -> Option<(SnesHeader, u32)> {
    if raw.len() < 32 {
        return None;
    }
    let printable = raw[..21]
        .iter()
        .filter(|byte| matches!(byte, 0x20..=0x7E))
        .count();
    let complement = u16::from_le_bytes([raw[28], raw[29]]);
    let checksum = u16::from_le_bytes([raw[30], raw[31]]);
    let checksum_ok = checksum != 0 && (checksum ^ complement) == 0xFFFF;

    let mut score = 0u32;
    if checksum_ok {
        score += 6;
    }
    if raw[21] & 0x0F == map.mode_nibble() {
        score += 3;
    }
    // ROM size is stored as a power-of-two exponent; 0x08..=0x0D spans
    // 256 KiB to 8 MiB, which covers every commercial cartridge.
    if (0x08..=0x0D).contains(&raw[23]) {
        score += 2;
    }
    if raw[25] <= 0x11 {
        score += 1;
    }
    // A Japanese title is stored in Shift-JIS and will not be mostly ASCII,
    // which is exactly why printability adds points rather than gating.
    if printable >= 16 {
        score += 2;
    } else if printable >= 12 {
        score += 1;
    }

    if score < SNES_MIN_SCORE || !(checksum_ok || printable >= 16) {
        return None;
    }

    Some((
        SnesHeader {
            title: ascii_field(&raw[..21]),
            map,
            destination: raw[25],
            region: snes_region(raw[25]),
            version: raw[27],
            checksum,
            complement,
            offset,
        },
        score,
    ))
}

/// The best-scoring SNES header, searching all three mappings at `shift` bytes
/// into the file.
fn best_snes_header(source: &mut dyn RomSource, shift: u64) -> Option<(SnesHeader, u32)> {
    let mut best: Option<(SnesHeader, u32)> = None;
    for map in [SnesMap::LoRom, SnesMap::HiRom, SnesMap::ExHiRom] {
        let Some(offset) = shift.checked_add(map.base()) else {
            continue;
        };
        let raw = source.read_at(offset, 32);
        if let Some(candidate) = score_snes(&raw, map, offset) {
            if best.as_ref().is_none_or(|(_, best)| candidate.1 > *best) {
                best = Some(candidate);
            }
        }
    }
    best
}

/// Whether a 512-byte copier header sits in front of this SNES ROM.
///
/// Called from [`crate::hash`], which has already established that the file's
/// length leaves a 512-byte remainder — the tell that a copier header is
/// present, since a cartridge is always a whole number of KiB. That test alone
/// is not enough to act on: plenty of files that are not SNES ROMs have that
/// length. The confirmation is that the cartridge's own header validates 512
/// bytes further in and scores better there than at zero.
pub(crate) fn has_snes_copier_header(source: &mut dyn RomSource) -> bool {
    let shifted = best_snes_header(source, 512).map(|(_, score)| score);
    let unshifted = best_snes_header(source, 0).map(|(_, score)| score);
    match (shifted, unshifted) {
        (Some(shifted), Some(unshifted)) => shifted > unshifted,
        (Some(_), None) => true,
        _ => false,
    }
}

fn snes_region(code: u8) -> Option<Region> {
    Some(match code {
        0x00 => Region::Japan,
        0x01 => Region::Usa,
        0x02 => Region::Europe,
        0x06 => Region::France,
        0x07 => Region::Netherlands,
        0x08 => Region::Spain,
        0x09 => Region::Germany,
        0x0A => Region::Italy,
        0x0B => Region::China,
        0x0D => Region::Korea,
        0x0E => Region::World,
        0x10 => Region::Brazil,
        0x11 => Region::Australia,
        // Sweden, Finland, Denmark, Indonesia and Canada have no variant.
        // `SnesHeader::destination_name` still names them.
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Game Boy / Game Boy Color
// ---------------------------------------------------------------------------

/// The first bytes of the Nintendo logo the boot ROM checks. The full logo is
/// 48 bytes; eight identify it beyond doubt and cost nothing to carry.
const GB_LOGO_HEAD: [u8; 8] = [0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameBoyHeader {
    pub title: String,
    /// The four-character code later cartridges carry in the tail of the title
    /// field. Absent on earlier ones, which used the whole field for a title.
    pub manufacturer_code: Option<String>,
    /// 0x80 on a cartridge that uses Color features but still runs on a DMG,
    /// 0xC0 on one that requires a Color.
    pub cgb_flag: u8,
    pub sgb_support: bool,
    /// The destination byte as stored; only two values are defined.
    pub destination: u8,
    pub region: Option<Region>,
    pub version: u8,
}

impl GameBoyHeader {
    pub fn requires_color(&self) -> bool {
        self.cgb_flag == 0xC0
    }

    pub fn uses_color(&self) -> bool {
        matches!(self.cgb_flag, 0x80 | 0xC0)
    }
}

/// Parse the header from bytes beginning at 0x100.
fn parse_gameboy(raw: &[u8]) -> Option<GameBoyHeader> {
    if raw.len() < 0x50 {
        return None;
    }
    if raw[0x04..0x0C] != GB_LOGO_HEAD {
        return None;
    }
    let cgb_flag = raw[0x43];
    // A Color cartridge gave up the last five bytes of the title field for a
    // manufacturer code, so its title field is shorter than a DMG one's.
    let (title_bytes, manufacturer) = if matches!(cgb_flag, 0x80 | 0xC0) {
        (&raw[0x34..0x3F], Some(ascii_field(&raw[0x3F..0x43])))
    } else {
        (&raw[0x34..0x44], None)
    };
    let destination = raw[0x4A];
    Some(GameBoyHeader {
        title: ascii_field(title_bytes),
        manufacturer_code: manufacturer.filter(|code| code.len() == 4),
        cgb_flag,
        sgb_support: raw[0x46] == 0x03,
        destination,
        region: match destination {
            0x00 => Some(Region::Japan),
            // The cartridge only says "not Japan"; every territory outside it
            // shared one release.
            0x01 => Some(Region::World),
            _ => None,
        },
        version: raw[0x4C],
    })
}

// ---------------------------------------------------------------------------
// Game Boy Advance
// ---------------------------------------------------------------------------

/// The first bytes of the GBA's own Nintendo logo, at 0x04.
const GBA_LOGO_HEAD: [u8; 8] = [0x24, 0xFF, 0xAE, 0x51, 0x69, 0x9A, 0xA2, 0x21];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GbaHeader {
    pub title: String,
    /// The four-character code at 0xAC, e.g. `AXVE`. Its last character is the
    /// territory, which is why it is worth keeping whole rather than split.
    pub game_code: String,
    pub maker_code: String,
    pub region: Option<Region>,
    pub version: u8,
}

fn parse_gba(raw: &[u8]) -> Option<GbaHeader> {
    if raw.len() < 0xC0 {
        return None;
    }
    // The fixed 0x96 at 0xB2 is checked as well as the logo: the logo alone
    // also appears in GBA multiboot payloads and BIOS dumps.
    if raw[0x04..0x0C] != GBA_LOGO_HEAD || raw[0xB2] != 0x96 {
        return None;
    }
    let game_code = ascii_field(&raw[0xAC..0xB0]);
    let region = game_code.chars().nth(3).and_then(nintendo_region_letter);
    Some(GbaHeader {
        title: ascii_field(&raw[0xA0..0xAC]),
        game_code,
        maker_code: ascii_field(&raw[0xB0..0xB2]),
        region,
        version: raw[0xBC],
    })
}

/// The territory letter Nintendo used on GBA game codes and N64 country codes
/// alike. Shared because the vocabulary is one vocabulary.
fn nintendo_region_letter(letter: char) -> Option<Region> {
    if !letter.is_ascii_alphanumeric() {
        return None;
    }
    Some(match letter.to_ascii_uppercase() {
        'A' => Region::Asia,
        'B' => Region::Brazil,
        'C' => Region::China,
        'D' => Region::Germany,
        'E' => Region::Usa,
        'F' => Region::France,
        'G' | 'H' => Region::Netherlands,
        'I' => Region::Italy,
        'J' => Region::Japan,
        'K' => Region::Korea,
        'N' => Region::Netherlands,
        'P' | 'X' | 'Y' | 'Z' => Region::Europe,
        'S' => Region::Spain,
        'U' => Region::Australia,
        // Keeps the letter rather than throwing the territory away.
        other => Region::Other(other),
    })
}

// ---------------------------------------------------------------------------
// Nintendo 64
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct N64Header {
    pub title: String,
    /// Media format character, cartridge id and country code together — the
    /// form the code is always written in: `NSME`, `NZLE`.
    pub game_code: String,
    pub region: Option<Region>,
    pub version: u8,
}

/// Parse the N64 header out of bytes already normalised to big-endian order.
///
/// Byte order matters more here than anywhere else in this module: read a
/// `.v64` header without undoing the swap and every field comes out as
/// transposed pairs, which looks like a plausible-but-wrong title rather than
/// an obvious failure.
fn parse_n64(raw: &[u8]) -> Option<N64Header> {
    if raw.len() < 0x40 || raw[..4] != [0x80, 0x37, 0x12, 0x40] {
        return None;
    }
    Some(N64Header {
        title: ascii_field(&raw[0x20..0x34]),
        game_code: ascii_field(&raw[0x3B..0x3F]),
        region: n64_country(raw[0x3E] as char),
        version: raw[0x3F],
    })
}

fn n64_country(code: char) -> Option<Region> {
    match code {
        // '7' marks a beta build rather than a territory; the rest of the
        // vocabulary is shared with the GBA game code.
        '7' => None,
        other => nintendo_region_letter(other),
    }
}

// ---------------------------------------------------------------------------
// Mega Drive / Genesis
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MegaDriveHeader {
    /// The console name field, e.g. `SEGA MEGA DRIVE` or `SEGA 32X`. Kept
    /// because it is what distinguishes a 32X cartridge from a plain one.
    pub console: String,
    pub domestic_title: String,
    pub international_title: String,
    /// The serial as printed on the cartridge, e.g. `GM MK-1552 -00`.
    pub serial: String,
    /// Every territory the region field declares, in the order Japan, USA,
    /// Europe. A cartridge routinely declares two.
    pub regions: Vec<Region>,
    /// The region field exactly as stored, since the two conventions that
    /// share it are not recoverable from the decoded list.
    pub raw_region: String,
}

impl MegaDriveHeader {
    /// The international title where there is one, since that is the form an
    /// English-language library expects; the domestic title otherwise.
    pub fn preferred_title(&self) -> &str {
        if self.international_title.is_empty() {
            &self.domestic_title
        } else {
            &self.international_title
        }
    }

    /// A single territory when the cartridge declares one, and `World` when it
    /// declares several — which is what `World` means.
    pub fn region(&self) -> Option<Region> {
        match self.regions.len() {
            0 => None,
            1 => Some(self.regions[0]),
            _ => Some(Region::World),
        }
    }

    pub fn is_32x(&self) -> bool {
        self.console.contains("32X")
    }

    pub fn is_pico(&self) -> bool {
        self.console.contains("PICO")
    }
}

/// Parse the header from bytes beginning at 0x100.
fn parse_mega_drive(raw: &[u8]) -> Option<MegaDriveHeader> {
    if raw.len() < 0xF4 {
        return None;
    }
    let console = ascii_field(&raw[0x00..0x10]).to_ascii_uppercase();
    if !console.contains("SEGA") {
        return None;
    }
    let raw_region = ascii_field(&raw[0xF0..0xF4]);
    Some(MegaDriveHeader {
        console,
        domestic_title: ascii_field(&raw[0x20..0x50]),
        international_title: ascii_field(&raw[0x50..0x80]),
        serial: ascii_field(&raw[0x80..0x8E]),
        regions: mega_drive_regions(&raw_region),
        raw_region,
    })
}

/// Two conventions live in the same four bytes.
///
/// Early cartridges wrote letters — `J`, `U`, `E`, or a combination such as
/// `JUE`. Later ones wrote a single hexadecimal digit whose bits mean Japan,
/// the Americas and Europe. Both are read, because both are common and
/// guessing wrong misfiles the cartridge. The letter form is tried first: `E`
/// is both a valid letter and a valid hex digit, and as a letter it means
/// Europe while as a digit it would mean Japan and Europe together.
fn mega_drive_regions(field: &str) -> Vec<Region> {
    let field = field.trim();
    if field.is_empty() {
        return Vec::new();
    }

    let letters: Vec<Region> = field
        .chars()
        .filter_map(|c| match c.to_ascii_uppercase() {
            'J' => Some(Region::Japan),
            'U' => Some(Region::Usa),
            'E' => Some(Region::Europe),
            _ => None,
        })
        .collect();
    if letters.len() == field.chars().count() && !letters.is_empty() {
        return letters;
    }

    let Some(digit) = field.chars().next().and_then(|c| c.to_digit(16)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if digit & 0b0001 != 0 {
        out.push(Region::Japan);
    }
    if digit & 0b0100 != 0 {
        out.push(Region::Usa);
    }
    if digit & 0b1000 != 0 {
        out.push(Region::Europe);
    }
    out
}

// ---------------------------------------------------------------------------
// Master System / Game Gear
// ---------------------------------------------------------------------------

/// The Sega 8-bit header sits at one of three offsets, depending on how much
/// of the ROM the cartridge actually uses. Largest first, because that is
/// where it is on all but the smallest cartridges.
const SEGA8_OFFSETS: [u64; 3] = [0x7FF0, 0x3FF0, 0x1FF0];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegaEightBitHeader {
    /// The five-digit product code, stored as BCD and reassembled here.
    pub product_code: String,
    pub version: u8,
    /// The header distinguishes only the domestic market from the export one,
    /// so an export cartridge decodes to [`Region::World`]: it really was one
    /// release for every territory outside Japan.
    pub region: Option<Region>,
    /// True when the region nibble says Game Gear rather than Master System.
    /// This is the only place either console is named, which is why system
    /// detection consults it rather than the extension.
    pub game_gear: bool,
    pub offset: u64,
}

fn parse_sega8(raw: &[u8], offset: u64) -> Option<SegaEightBitHeader> {
    if raw.len() < 16 || &raw[..8] != b"TMR SEGA" {
        return None;
    }
    // The product code is five BCD digits over two and a half bytes: the low
    // four digits little-endian at 0x0C..0x0E, the fifth in the high nibble of
    // 0x0E. The low nibble of that same byte is the version.
    let low = ((raw[0x0D] as u32) << 8) | raw[0x0C] as u32;
    let high = (raw[0x0E] >> 4) as u32;
    let digits = format!("{high}{low:04X}");
    let trimmed = digits.trim_start_matches('0');
    let (region, game_gear) = match raw[0x0F] >> 4 {
        3 => (Some(Region::Japan), false),
        4 => (Some(Region::World), false),
        5 => (Some(Region::Japan), true),
        6 | 7 => (Some(Region::World), true),
        _ => (None, false),
    };
    Some(SegaEightBitHeader {
        product_code: if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        },
        version: raw[0x0E] & 0x0F,
        region,
        game_gear,
        offset,
    })
}

fn find_sega8(source: &mut dyn RomSource, shift: u64) -> Option<SegaEightBitHeader> {
    SEGA8_OFFSETS.iter().find_map(|&offset| {
        let at = shift.checked_add(offset)?;
        parse_sega8(&source.read_at(at, 16), at)
    })
}

// ---------------------------------------------------------------------------
// Identification
// ---------------------------------------------------------------------------

/// Identify a cartridge on disk.
///
/// Reads only the few dozen bytes of header the systems above define, plus the
/// first kilobyte for magic numbers — never the whole file. Hashing is a
/// separate pass in [`crate::hash`], and the two are kept apart so a caller who
/// only wants a title does not pay for a full read.
pub fn identify(path: &Path) -> Result<CartridgeInfo> {
    let mut source = FileSource::open(path)?;
    Ok(identify_source(path, &mut source))
}

/// Identify a cartridge already held in memory. Small cartridge ROMs are often
/// read whole anyway, and this saves a second open.
pub fn identify_bytes(path_hint: &Path, bytes: &[u8]) -> CartridgeInfo {
    let mut source = BytesSource(bytes);
    identify_source(path_hint, &mut source)
}

/// The shared body of both entry points.
///
/// # Which title wins
///
/// The filename wins unless it produced nothing usable. Cartridge title fields
/// are fixed width and uppercase, so they truncate — a header reading
/// `LEGEND OF ZELDA` belongs to a game whose real name is much longer — and
/// they read badly in a list, while a filename from any of the community sets
/// is the full title with its punctuation intact. The case this gets wrong is
/// a file named `sonic1.md`, where the header title is plainly better, so the
/// header title is never discarded: it stays on the header, is reachable
/// through [`CartridgeInfo::header_title`], and is indexed for search by
/// [`CartridgeInfo::titles`].
pub fn identify_source(path: &Path, source: &mut dyn RomSource) -> CartridgeInfo {
    let filename = clean_filename(path);
    let form = CanonicalForm::detect(path, source);
    // A copier or emulator header pushes the cartridge's own data forward, so
    // every internal offset is measured from the end of it.
    let shift = form.header_len();

    let header = read_header(source, &form, shift);
    let system = detect_system(path, &form, header.as_ref());

    let header_title = header.as_ref().and_then(InternalHeader::title);
    let cleaned = filename.title.trim();
    let (title, title_source) = if cleaned.chars().count() >= 3 {
        (cleaned.to_string(), TitleSource::Filename)
    } else if let Some(header_title) = header_title {
        (header_title.to_string(), TitleSource::InternalHeader)
    } else if !cleaned.is_empty() {
        (cleaned.to_string(), TitleSource::Filename)
    } else {
        ("Unknown game".to_string(), TitleSource::Filename)
    };

    let game_id = header.as_ref().and_then(InternalHeader::game_id);
    let region = header
        .as_ref()
        .and_then(InternalHeader::region)
        .or(filename.region);

    CartridgeInfo {
        system,
        title,
        title_source,
        game_id,
        region,
        header,
        filename,
    }
}

/// Try every header layout, most distinctive first.
fn read_header(
    source: &mut dyn RomSource,
    form: &CanonicalForm,
    shift: u64,
) -> Option<InternalHeader> {
    // An N64 header has to be un-interleaved before it is legible at all.
    if let Some(order) = form.n64_order {
        let mut raw = source.read_at(shift, 0x40);
        let transform = order.transform();
        let usable = raw.len() - raw.len() % transform.alignment();
        transform.apply(&mut raw[..usable]);
        return parse_n64(&raw).map(InternalHeader::Nintendo64);
    }

    let front = source.read_at(shift, 0x200);
    if let Some(gba) = parse_gba(&front) {
        return Some(InternalHeader::GameBoyAdvance(gba));
    }
    if front.len() > 0x100 {
        let at_0x100 = &front[0x100..];
        if let Some(gameboy) = parse_gameboy(at_0x100) {
            return Some(InternalHeader::GameBoy(gameboy));
        }
        if let Some(mega_drive) = parse_mega_drive(at_0x100) {
            return Some(InternalHeader::MegaDrive(mega_drive));
        }
    }
    if let Some(sega8) = find_sega8(source, shift) {
        return Some(InternalHeader::SegaEightBit(sega8));
    }
    if let Some((snes, _)) = best_snes_header(source, shift) {
        return Some(InternalHeader::Snes(snes));
    }
    None
}

/// Work out which system a file belongs to.
///
/// Order matters. A parsed header is the strongest evidence there is; the
/// front-of-file magic that [`CanonicalForm`] already found comes next; the
/// extension is consulted only when the bytes said nothing at all. A file
/// whose name says one thing and whose bytes say another resolves in favour of
/// the bytes, because renaming a file is common and rewriting its header is
/// not.
pub fn detect_system(
    path: &Path,
    form: &CanonicalForm,
    header: Option<&InternalHeader>,
) -> RomSystem {
    if let Some(kind) = form.header {
        return match kind {
            HeaderKind::INes => RomSystem::Nes,
            HeaderKind::Fds => RomSystem::Other("Famicom Disk System".to_string()),
            HeaderKind::Lynx => RomSystem::Other("Atari Lynx".to_string()),
            HeaderKind::Atari7800 => RomSystem::Other("Atari 7800".to_string()),
            HeaderKind::SnesCopier => RomSystem::Snes,
        };
    }

    match header {
        Some(InternalHeader::Nintendo64(_)) => return RomSystem::N64,
        Some(InternalHeader::GameBoyAdvance(_)) => return RomSystem::GameBoyAdvance,
        Some(InternalHeader::GameBoy(gameboy)) => {
            return if gameboy.uses_color() {
                RomSystem::GameBoyColor
            } else {
                RomSystem::GameBoy
            }
        }
        Some(InternalHeader::MegaDrive(mega_drive)) => {
            return if mega_drive.is_32x() {
                RomSystem::Other("Sega 32X".to_string())
            } else if mega_drive.is_pico() {
                RomSystem::Other("Sega Pico".to_string())
            } else {
                RomSystem::Genesis
            }
        }
        Some(InternalHeader::SegaEightBit(sega8)) => {
            return if sega8.game_gear {
                RomSystem::Other("Game Gear".to_string())
            } else {
                RomSystem::MasterSystem
            }
        }
        Some(InternalHeader::Snes(_)) => return RomSystem::Snes,
        None => {}
    }

    // A Nintendo 64 dump still announces itself in its first four bytes even
    // when the rest of its header is unreadable.
    if form.n64_order.is_some() {
        return RomSystem::N64;
    }

    system_from_extension(path).unwrap_or_else(|| RomSystem::Other("Unknown".to_string()))
}

/// The last resort, for the systems whose dumps carry no signature at all.
///
/// An Atari 2600 dump is raw 6507 code from byte zero and a PC Engine dump is
/// raw HuC6280 code; there is nothing in either to recognise. For those the
/// extension is not a shortcut past the bytes, it is the only information that
/// exists.
pub fn system_from_extension(path: &Path) -> Option<RomSystem> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "nes" | "unf" | "unif" | "fam" => RomSystem::Nes,
        "sfc" | "smc" | "fig" | "swc" | "bs" => RomSystem::Snes,
        "n64" | "z64" | "v64" | "u64" | "ndd" => RomSystem::N64,
        "gb" => RomSystem::GameBoy,
        "gbc" | "cgb" => RomSystem::GameBoyColor,
        "gba" | "agb" | "srl" => RomSystem::GameBoyAdvance,
        "md" | "gen" | "smd" | "bin" => RomSystem::Genesis,
        "sms" => RomSystem::MasterSystem,
        "a26" => RomSystem::Atari2600,
        "gg" => RomSystem::Other("Game Gear".to_string()),
        "32x" => RomSystem::Other("Sega 32X".to_string()),
        "sg" => RomSystem::Other("SG-1000".to_string()),
        "fds" => RomSystem::Other("Famicom Disk System".to_string()),
        "lnx" | "lyx" => RomSystem::Other("Atari Lynx".to_string()),
        "a78" => RomSystem::Other("Atari 7800".to_string()),
        "a52" => RomSystem::Other("Atari 5200".to_string()),
        "j64" | "jag" => RomSystem::Other("Atari Jaguar".to_string()),
        "pce" | "sgx" => RomSystem::Other("PC Engine".to_string()),
        "ws" => RomSystem::Other("WonderSwan".to_string()),
        "wsc" => RomSystem::Other("WonderSwan Color".to_string()),
        "ngp" => RomSystem::Other("Neo Geo Pocket".to_string()),
        "ngpc" => RomSystem::Other("Neo Geo Pocket Color".to_string()),
        "col" => RomSystem::Other("ColecoVision".to_string()),
        "int" => RomSystem::Other("Intellivision".to_string()),
        "vb" | "vboy" => RomSystem::Other("Virtual Boy".to_string()),
        "nds" | "dsi" => RomSystem::Other("Nintendo DS".to_string()),
        "3ds" | "cia" => RomSystem::Other("Nintendo 3DS".to_string()),
        "vec" => RomSystem::Other("Vectrex".to_string()),
        "min" => RomSystem::Other("Pokemon Mini".to_string()),
        _ => return None,
    })
}

/// The wire enum lists both `N64` and `Nintendo64` for the same console.
///
/// Nothing in this crate ever emits `Nintendo64`; the duplicate is folded onto
/// `N64` here so that a value arriving from anywhere else compares equal to
/// what identification produces. Without it the same console sorts into two
/// buckets in a library listing.
pub fn canonical_system(system: RomSystem) -> RomSystem {
    match system {
        RomSystem::Nintendo64 => RomSystem::N64,
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Text handling
// ---------------------------------------------------------------------------

/// Read a fixed-width header text field.
///
/// Padding is not consistent across systems or even across cartridges from one
/// system — spaces, NULs and 0xFF all appear — so anything outside printable
/// ASCII is treated as a gap, runs of gaps collapse to a single space, and the
/// result is trimmed. A Shift-JIS Japanese title therefore comes back empty or
/// mangled, which is why every caller has a filename to fall back to and why
/// the SNES scorer does not require a legible title.
fn ascii_field(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut gap = false;
    for &byte in bytes {
        match byte {
            0x21..=0x7E => {
                if gap && !out.is_empty() {
                    out.push(' ');
                }
                gap = false;
                out.push(byte as char);
            }
            _ => gap = true,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Filename fallback
// ---------------------------------------------------------------------------

/// What a filename appears to say about a dump.
///
/// This is a *reading of a name*, never an identification. A wrong reading
/// costs a title that looks slightly odd in a list; nothing is filed on disk
/// under it, no save data is keyed on it, and
/// [`CartridgeInfo::identified`] stays false.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilenameInfo {
    /// The name with its trailing tags removed and separators normalised.
    pub title: String,
    pub region: Option<Region>,
    /// Disc number from a `(Disc 2)`-style tag, for multi-disc releases.
    pub disc: Option<u32>,
    /// Revision exactly as written — `Rev A`, `Rev 1` and `v1.1` are three
    /// upstream conventions and flattening them into one number would lose
    /// which one the dump actually used.
    pub revision: Option<String>,
    /// Every group that was stripped, in the order it appeared, so a caller
    /// can read a tag this struct does not model.
    pub tags: Vec<String>,
}

/// Strip the No-Intro / Redump / GoodTools / TOSEC tag conventions off a
/// filename.
///
/// All four put the release title first and everything else in parentheses or
/// brackets:
///
/// ```text
/// Legend of Zelda, The - A Link to the Past (USA) (Rev 1) [!].sfc
/// └─────────────── title ───────────────┘ └── tags ───────────┘
/// ```
///
/// A trailing group is removed only when it is bracketed — brackets are never
/// part of a real title in any of these conventions — or when its contents
/// look like a tag those conventions actually use. `Mario Bros. (Classic)` is
/// a title with a parenthesis in it, not a title with a tag after it, and it
/// survives intact.
pub fn clean_filename(path: &Path) -> FilenameInfo {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut body = stem.trim().to_string();
    let mut tags: Vec<String> = Vec::new();
    while let Some((head, inner, bracketed)) = trailing_group(&body) {
        if !bracketed && !looks_like_tag(&inner) {
            break;
        }
        tags.push(inner);
        body = head;
    }
    tags.reverse();

    let mut title = normalise(&body);
    if title.is_empty() {
        // Every group looked like a tag, which happens with names that are
        // nothing but tags. The raw stem is a worse title than a parsed one
        // and a far better one than an empty string.
        title = normalise(&stem);
    }

    let mut info = FilenameInfo {
        title,
        ..Default::default()
    };
    for tag in &tags {
        let lower = tag.to_ascii_lowercase();
        if info.region.is_none() {
            info.region = region_entry(&lower).flatten();
        }
        if info.disc.is_none() {
            info.disc = disc_of(&lower);
        }
        if info.revision.is_none() {
            info.revision = revision_of(tag, &lower);
        }
    }
    info.tags = tags;
    info
}

/// Split a trailing `(...)` or `[...]` off the end, honouring nesting so that
/// `(Disc 1 (of 2))` comes off in one piece. Returns the text before the
/// group, the group's contents, and whether it was bracketed.
fn trailing_group(text: &str) -> Option<(String, String, bool)> {
    let trimmed = text.trim_end();
    let bytes = trimmed.as_bytes();
    let (open, close, bracketed) = match bytes.last()? {
        b')' => (b'(', b')', false),
        b']' => (b'[', b']', true),
        _ => return None,
    };

    let mut depth = 0usize;
    let mut start = None;
    for (index, byte) in bytes.iter().enumerate().rev() {
        if *byte == close {
            depth += 1;
        } else if *byte == open {
            depth -= 1;
            if depth == 0 {
                start = Some(index);
                break;
            }
        }
    }
    let start = start?;
    let head = trimmed[..start].trim_end().to_string();
    let inner = trimmed[start + 1..trimmed.len() - 1].trim().to_string();
    Some((head, inner, bracketed))
}

/// Whether a parenthesised group's contents match one of the tag vocabularies
/// the dump-naming conventions use.
fn looks_like_tag(inner: &str) -> bool {
    let lower = inner.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    // Comma-separated lists are how territories and languages are written:
    // `(USA, Europe)`, `(En,Fr,De,Es,It)`. Every part has to qualify, so
    // `(Special Edition, Remastered)` does not.
    if lower.contains(',') {
        return lower.split(',').all(|part| simple_tag(part.trim()));
    }
    simple_tag(&lower)
}

fn simple_tag(lower: &str) -> bool {
    if lower.is_empty() {
        return true;
    }
    if region_entry(lower).is_some() || LANGUAGES.contains(&lower) || DUMP_FLAGS.contains(&lower) {
        return true;
    }
    for prefix in [
        "rev ", "revision ", "disc ", "disk ", "cd ", "side ", "tape ", "set ", "v0.", "v1.",
        "v2.", "beta", "proto", "demo", "sample", "alt", "alpha", "hack", "trans", "unl",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    // A bare year, `(1994)`.
    if lower.len() == 4 && lower.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // GoodTools dump flags: a letter then digits — `[b1]`, `[a2]`, `[t1]`.
    if lower.len() <= 3 {
        let mut chars = lower.chars();
        if let Some(first) = chars.next() {
            if first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    // `(4-in-1)`, `(150 in 1)` — multicart compilations.
    lower.contains("in 1") || lower.contains("-in-1")
}

const LANGUAGES: &[&str] = &[
    "en", "ja", "jp", "fr", "de", "es", "it", "nl", "pt", "sv", "no", "da", "fi", "zh", "ko", "ru",
    "pl", "el", "tr", "he", "ar", "cs", "hu",
];

const DUMP_FLAGS: &[&str] = &[
    "!",
    "b",
    "a",
    "o",
    "h",
    "f",
    "t",
    "p",
    "u",
    "x",
    "unl",
    "unlicensed",
    "aftermarket",
    "homebrew",
    "pirate",
    "proto",
    "prototype",
    "beta",
    "alpha",
    "demo",
    "sample",
    "kiosk",
    "debug",
    "program",
    "test program",
    "verified",
    "good",
    "bad dump",
    "fixed",
    "trained",
    "translated",
    "hack",
    "alt",
    "virtual console",
    "gamecube",
    "wii",
    "wii u",
    "switch online",
    "e-reader",
    "classic mini",
    "steam",
    "np",
    "gb compatible",
    "sgb enhanced",
    "gbc",
    "rumble version",
];

/// Region words as the naming conventions write them.
///
/// The second element is the territory when [`Region`] can express it. Some
/// entries deliberately map to `None`: `(Sweden)` and `(Canada)` are certainly
/// tags and must come off the title, but the shared enum has no variant for
/// them and inventing one here would put a wrong territory on the release.
/// Recognising a tag and decoding a tag are separate questions.
const REGION_WORDS: &[(&str, Option<Region>)] = &[
    ("usa", Some(Region::Usa)),
    ("us", Some(Region::Usa)),
    ("u", Some(Region::Usa)),
    ("ntsc", Some(Region::Usa)),
    ("ntsc-u", Some(Region::Usa)),
    ("america", Some(Region::Usa)),
    ("north america", Some(Region::Usa)),
    ("usa, canada", Some(Region::Usa)),
    ("japan", Some(Region::Japan)),
    ("jpn", Some(Region::Japan)),
    ("jp", Some(Region::Japan)),
    ("j", Some(Region::Japan)),
    ("ntsc-j", Some(Region::Japan)),
    ("europe", Some(Region::Europe)),
    ("eur", Some(Region::Europe)),
    ("e", Some(Region::Europe)),
    ("pal", Some(Region::Europe)),
    ("uk", Some(Region::Europe)),
    ("united kingdom", Some(Region::Europe)),
    ("world", Some(Region::World)),
    ("usa, europe", Some(Region::World)),
    ("japan, usa", Some(Region::World)),
    ("japan, usa, europe", Some(Region::World)),
    ("europe, australia", Some(Region::World)),
    ("asia", Some(Region::Asia)),
    ("australia", Some(Region::Australia)),
    ("korea", Some(Region::Korea)),
    ("china", Some(Region::China)),
    ("taiwan", Some(Region::Taiwan)),
    ("brazil", Some(Region::Brazil)),
    ("russia", Some(Region::Russia)),
    ("germany", Some(Region::Germany)),
    ("france", Some(Region::France)),
    ("spain", Some(Region::Spain)),
    ("italy", Some(Region::Italy)),
    ("netherlands", Some(Region::Netherlands)),
    ("canada", None),
    ("sweden", None),
    ("norway", None),
    ("denmark", None),
    ("finland", None),
    ("greece", None),
    ("poland", None),
    ("portugal", None),
    ("turkey", None),
    ("israel", None),
    ("india", None),
    ("hong kong", None),
    ("south africa", None),
    ("latin america", None),
    ("scandinavia", None),
    ("unknown", None),
];

/// `Some(None)` means "a region tag whose territory this crate does not
/// model"; `None` means "not a region tag at all".
fn region_entry(lower: &str) -> Option<Option<Region>> {
    REGION_WORDS
        .iter()
        .find(|(word, _)| *word == lower)
        .map(|(_, region)| *region)
}

fn disc_of(lower: &str) -> Option<u32> {
    for prefix in ["disc ", "disk ", "cd ", "side "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            // `Disc 1 of 2` and `Disc 1` start the same way.
            let number: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !number.is_empty() {
                return number.parse().ok();
            }
        }
    }
    None
}

fn revision_of(tag: &str, lower: &str) -> Option<String> {
    for prefix in ["rev ", "revision "] {
        if lower.starts_with(prefix) {
            let rest = tag[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    if lower.starts_with('v') && lower[1..].starts_with(|c: char| c.is_ascii_digit()) {
        return Some(tag.trim().to_string());
    }
    None
}

/// Separator cleanup, then the article move.
fn normalise(text: &str) -> String {
    let mut out = text.replace('_', " ");
    // A dot is a separator only when nothing else is: `Super.Mario.World` is a
    // renamed download, while `Mario Bros.` is an abbreviation that has to
    // keep its full stop.
    if !out.contains(' ') && out.matches('.').count() >= 2 {
        out = out.replace('.', " ");
    }
    let mut collapsed = String::with_capacity(out.len());
    let mut space = false;
    for ch in out.chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !collapsed.is_empty() {
            collapsed.push(' ');
        }
        space = false;
        collapsed.push(ch);
    }
    let trimmed = collapsed.trim_end_matches([' ', '-']).trim().to_string();
    move_article(&trimmed)
}

/// `Legend of Zelda, The` is how every one of these databases files a title
/// that begins with an article, and it is not how anyone reads one.
fn move_article(text: &str) -> String {
    const ARTICLES: &[&str] = &[
        "The", "A", "An", "Le", "La", "Les", "Der", "Die", "Das", "El", "Los", "Las", "Il", "Lo",
        "Os", "As", "De", "Het", "Een",
    ];
    let Some((head, tail)) = text.split_once(", ") else {
        return text.to_string();
    };
    let head = head.trim();
    if head.is_empty() || tail.trim().is_empty() {
        return text.to_string();
    }
    // Only the article moves; a subtitle after it stays where it is, which is
    // what gives `Legend of Zelda, The - A Link to the Past` its natural form.
    let (article, subtitle) = match tail.find(" - ") {
        Some(at) => tail.split_at(at),
        None => (tail, ""),
    };
    let article = article.trim();
    if ARTICLES.iter().any(|a| a.eq_ignore_ascii_case(article)) {
        format!("{article} {head}{subtitle}")
    } else {
        text.to_string()
    }
}

/// Builders for synthetic cartridges, shared with [`crate::hash`]'s tests.
///
/// No ROM can be committed to the repository, so every header test constructs
/// the exact bytes the hardware would have seen.
#[cfg(test)]
pub(crate) mod tests_support {
    /// A LoROM SNES cartridge with an agreeing checksum pair.
    pub(crate) fn lorom(size: usize, title: &str, destination: u8) -> Vec<u8> {
        let mut rom = vec![0u8; size.max(0x8000)];
        let mut header = [0x20u8; 32];
        for (slot, byte) in header[..21].iter_mut().zip(title.bytes()) {
            *slot = byte;
        }
        header[21] = 0x20; // map mode: LoROM, slow ROM
        header[22] = 0x00; // ROM only
        header[23] = 0x0A; // 1 MiB
        header[24] = 0x00; // no save RAM
        header[25] = destination;
        header[26] = 0x33; // extended header follows
        header[27] = 0x01; // version
        let checksum: u16 = 0x1234;
        let complement = !checksum;
        header[28..30].copy_from_slice(&complement.to_le_bytes());
        header[30..32].copy_from_slice(&checksum.to_le_bytes());
        rom[0x7FC0..0x7FE0].copy_from_slice(&header);
        rom
    }

    /// A Game Boy cartridge. `cgb` goes straight into the Color flag byte.
    pub(crate) fn gameboy(title: &str, cgb: u8, japan: bool) -> Vec<u8> {
        let mut rom = vec![0u8; 0x8000];
        rom[0x104..0x10C].copy_from_slice(&super::GB_LOGO_HEAD);
        let field = if matches!(cgb, 0x80 | 0xC0) { 11 } else { 16 };
        for (index, byte) in title.bytes().take(field).enumerate() {
            rom[0x134 + index] = byte;
        }
        if matches!(cgb, 0x80 | 0xC0) {
            rom[0x13F..0x143].copy_from_slice(b"AZLE");
        }
        rom[0x143] = cgb;
        rom[0x146] = 0x03;
        rom[0x14A] = if japan { 0x00 } else { 0x01 };
        rom[0x14C] = 0x02;
        rom
    }

    /// A Game Boy Advance cartridge.
    pub(crate) fn gba(title: &str, game_code: &str) -> Vec<u8> {
        let mut rom = vec![0u8; 0x8000];
        rom[0x04..0x0C].copy_from_slice(&super::GBA_LOGO_HEAD);
        for (index, byte) in title.bytes().take(12).enumerate() {
            rom[0xA0 + index] = byte;
        }
        for (index, byte) in game_code.bytes().take(4).enumerate() {
            rom[0xAC + index] = byte;
        }
        rom[0xB0..0xB2].copy_from_slice(b"01");
        rom[0xB2] = 0x96;
        rom[0xBC] = 0x01;
        rom
    }

    /// A Mega Drive cartridge. `region` is written verbatim into the region
    /// field so both conventions can be exercised.
    pub(crate) fn mega_drive(
        console: &str,
        domestic: &str,
        international: &str,
        serial: &str,
        region: &str,
    ) -> Vec<u8> {
        let mut rom = vec![0u8; 0x40000];
        let mut write = |offset: usize, len: usize, text: &str| {
            for index in 0..len {
                rom[offset + index] = text.as_bytes().get(index).copied().unwrap_or(b' ');
            }
        };
        write(0x100, 0x10, console);
        write(0x110, 0x10, "(C)SEGA 1991.APR");
        write(0x120, 0x30, domestic);
        write(0x150, 0x30, international);
        write(0x180, 0x0E, serial);
        write(0x1F0, 0x04, region);
        rom
    }

    /// A Master System or Game Gear cartridge, header at 0x7FF0.
    pub(crate) fn sega8(product_code: u32, region_nibble: u8) -> Vec<u8> {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
        let low = product_code % 10000;
        let high = (product_code / 10000) as u8;
        // The low four digits are stored as BCD, not as a binary number.
        let bcd = ((low / 1000 % 10) << 12
            | (low / 100 % 10) << 8
            | (low / 10 % 10) << 4
            | (low % 10)) as u16;
        rom[0x7FFC..0x7FFE].copy_from_slice(&bcd.to_le_bytes());
        rom[0x7FFE] = (high << 4) | 0x01;
        rom[0x7FFF] = region_nibble << 4;
        rom
    }

    /// A Nintendo 64 cartridge in big-endian (`.z64`) order.
    pub(crate) fn n64(title: &str, game_code: &str) -> Vec<u8> {
        let mut rom = vec![0u8; 0x1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        for index in 0..20 {
            rom[0x20 + index] = title.as_bytes().get(index).copied().unwrap_or(b' ');
        }
        for (index, byte) in game_code.bytes().take(4).enumerate() {
            rom[0x3B + index] = byte;
        }
        rom[0x3F] = 0x01;
        rom
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;
    use std::path::PathBuf;

    fn p(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    fn info(name: &str, bytes: &[u8]) -> CartridgeInfo {
        identify_bytes(&p(name), bytes)
    }

    // -- header extraction --------------------------------------------------

    #[test]
    fn a_snes_header_gives_up_its_title_and_territory() {
        let rom = lorom(0x100000, "SUPER TEST GAME", 0x01);
        let found = info("cart.sfc", &rom);
        assert_eq!(found.system, RomSystem::Snes);
        assert!(found.identified());
        assert_eq!(found.header_title(), Some("SUPER TEST GAME"));
        assert_eq!(found.region, Some(Region::Usa));
        // The SNES header has no per-game serial, and none is invented.
        assert_eq!(found.game_id, None);

        let Some(InternalHeader::Snes(header)) = &found.header else {
            panic!("expected a SNES header, got {:?}", found.header);
        };
        assert_eq!(header.map, SnesMap::LoRom);
        assert_eq!(header.version, 1);
        assert!(header.checksum_valid());
        assert_eq!(header.offset, 0x7FC0);
    }

    /// The territories the shared enum cannot express are still named, rather
    /// than silently becoming no region at all.
    #[test]
    fn a_snes_territory_outside_the_region_enum_is_still_reported() {
        let rom = lorom(0x100000, "NORDIC GAME", 0x03);
        let found = info("cart.sfc", &rom);
        assert_eq!(found.region, None);
        let Some(InternalHeader::Snes(header)) = &found.header else {
            panic!("expected a SNES header");
        };
        assert_eq!(header.destination, 0x03);
        assert_eq!(header.destination_name(), Some("Sweden"));
    }

    #[test]
    fn a_copier_header_shifts_the_snes_header_and_is_followed() {
        let rom = lorom(0x100000, "SUPER TEST GAME", 0x02);
        let mut copiered = vec![0u8; 512];
        copiered.extend_from_slice(&rom);

        let found = info("cart.smc", &copiered);
        assert_eq!(found.system, RomSystem::Snes);
        assert_eq!(found.header_title(), Some("SUPER TEST GAME"));
        assert_eq!(found.region, Some(Region::Europe));
        let Some(InternalHeader::Snes(header)) = &found.header else {
            panic!("expected a SNES header");
        };
        assert_eq!(header.offset, 512 + 0x7FC0);
    }

    #[test]
    fn a_game_boy_colour_cartridge_is_told_apart_from_a_mono_one() {
        let mono = info("game.gb", &gameboy("TETRIS", 0x00, true));
        assert_eq!(mono.system, RomSystem::GameBoy);
        assert_eq!(mono.header_title(), Some("TETRIS"));
        assert_eq!(mono.region, Some(Region::Japan));

        let colour = info("game.gb", &gameboy("ZELDA DX", 0xC0, false));
        assert_eq!(colour.system, RomSystem::GameBoyColor);
        assert_eq!(colour.header_title(), Some("ZELDA DX"));
        assert_eq!(colour.region, Some(Region::World));
        assert_eq!(colour.game_id.as_deref(), Some("AZLE"));
        let Some(InternalHeader::GameBoy(header)) = &colour.header else {
            panic!("expected a Game Boy header");
        };
        assert!(header.requires_color());
        assert!(header.sgb_support);
    }

    #[test]
    fn a_gba_game_code_is_read_from_0xac() {
        let found = info("game.gba", &gba("POKEMON RUBY", "AXVE"));
        assert_eq!(found.system, RomSystem::GameBoyAdvance);
        assert_eq!(found.game_id.as_deref(), Some("AXVE"));
        assert_eq!(found.header_title(), Some("POKEMON RUBY"));
        // The fourth character of the game code is the territory.
        assert_eq!(found.region, Some(Region::Usa));

        assert_eq!(
            info("game.gba", &gba("POKEMON RUBY", "AXVJ")).region,
            Some(Region::Japan)
        );
    }

    #[test]
    fn a_mega_drive_header_gives_both_titles_and_a_serial() {
        let rom = mega_drive(
            "SEGA MEGA DRIVE ",
            "SONIC THE HEDGEHOG",
            "SONIC THE HEDGEHOG 2",
            "GM MK-1552 -00",
            "JUE",
        );
        let found = info("sonic.md", &rom);
        assert_eq!(found.system, RomSystem::Genesis);
        assert_eq!(found.game_id.as_deref(), Some("GM MK-1552 -00"));
        assert_eq!(found.region, Some(Region::World));
        assert_eq!(found.header_title(), Some("SONIC THE HEDGEHOG 2"));
        // Both titles are indexed, because users search for either.
        let titles = found.titles();
        assert!(titles.iter().any(|t| t == "SONIC THE HEDGEHOG"));
        assert!(titles.iter().any(|t| t == "SONIC THE HEDGEHOG 2"));
    }

    #[test]
    fn both_mega_drive_region_conventions_are_read() {
        let letters = mega_drive("SEGA GENESIS    ", "T", "T", "GM 00001-00", "U   ");
        assert_eq!(info("g.gen", &letters).region, Some(Region::Usa));

        // The later form packs the same territories into one hex digit;
        // 0xC is the Americas and Europe together.
        let bitfield = mega_drive("SEGA GENESIS    ", "T", "T", "GM 00001-00", "C   ");
        let found = info("g.gen", &bitfield);
        assert_eq!(found.region, Some(Region::World));
        let Some(InternalHeader::MegaDrive(header)) = &found.header else {
            panic!("expected a Mega Drive header");
        };
        assert_eq!(header.regions, vec![Region::Usa, Region::Europe]);
        assert_eq!(header.raw_region, "C");
    }

    #[test]
    fn a_32x_cartridge_is_not_filed_as_a_mega_drive_one() {
        let rom = mega_drive("SEGA 32X        ", "DOOM", "DOOM", "GM 00002-00", "U   ");
        assert_eq!(
            info("doom.32x", &rom).system,
            RomSystem::Other("Sega 32X".to_string())
        );
    }

    #[test]
    fn the_sega_eight_bit_header_yields_a_product_code_and_splits_the_consoles() {
        let sms = info("game.sms", &sega8(27001, 4));
        assert_eq!(sms.system, RomSystem::MasterSystem);
        assert_eq!(sms.game_id.as_deref(), Some("27001"));
        assert_eq!(sms.region, Some(Region::World));

        // The region nibble, not the extension, is what says Game Gear.
        let game_gear = info("game.sms", &sega8(27001, 6));
        assert_eq!(
            game_gear.system,
            RomSystem::Other("Game Gear".to_string())
        );

        let japanese = info("game.sms", &sega8(4001, 3));
        assert_eq!(japanese.region, Some(Region::Japan));
        assert_eq!(japanese.game_id.as_deref(), Some("4001"));
    }

    #[test]
    fn an_n64_header_is_read_through_the_byte_order_it_was_dumped_in() {
        let native = n64("SUPER MARIO 64", "NSME");

        let mut swapped = native.clone();
        for pair in swapped.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
        let mut little = native.clone();
        for quad in little.chunks_exact_mut(4) {
            quad.swap(0, 3);
            quad.swap(1, 2);
        }

        for (name, bytes) in [
            ("mario.z64", &native),
            ("mario.v64", &swapped),
            ("mario.n64", &little),
        ] {
            let found = info(name, bytes);
            assert_eq!(found.system, RomSystem::N64, "{name}");
            assert_eq!(found.header_title(), Some("SUPER MARIO 64"), "{name}");
            assert_eq!(found.game_id.as_deref(), Some("NSME"), "{name}");
            assert_eq!(found.region, Some(Region::Usa), "{name}");
        }
    }

    // -- system detection ---------------------------------------------------

    #[test]
    fn the_bytes_beat_the_extension_when_the_two_disagree() {
        // A GBA cartridge someone renamed to .bin, whose extension would
        // otherwise make it a Mega Drive game.
        assert_eq!(
            info("mystery.bin", &gba("SOME GAME", "BPRE")).system,
            RomSystem::GameBoyAdvance
        );
        // A Mega Drive cartridge carrying a Nintendo extension.
        let rom = mega_drive("SEGA MEGA DRIVE ", "X", "X", "GM 00003-00", "E   ");
        assert_eq!(info("wrong.nes", &rom).system, RomSystem::Genesis);
        // A real iNES file with no extension at all.
        let mut ines = b"NES\x1a\x02\x01".to_vec();
        ines.resize(16 + 0x8000, 0);
        assert_eq!(info("no-extension", &ines).system, RomSystem::Nes);
    }

    #[test]
    fn systems_with_nothing_to_read_fall_back_to_the_extension() {
        // An Atari 2600 dump is raw 6507 code; there is no signature at all,
        // which is the whole reason the extension is consulted.
        let raw = vec![0xA9u8; 4096];
        let found = info("Adventure (USA).a26", &raw);
        assert_eq!(found.system, RomSystem::Atari2600);
        assert!(!found.identified());
        assert_eq!(found.title, "Adventure");
        assert_eq!(found.title_source, TitleSource::Filename);
        assert_eq!(found.region, Some(Region::Usa));
        assert_eq!(found.game_id, None);

        assert_eq!(
            info("something.qqq", &raw).system,
            RomSystem::Other("Unknown".to_string())
        );
    }

    #[test]
    fn the_duplicate_n64_variant_folds_onto_one() {
        assert_eq!(canonical_system(RomSystem::Nintendo64), RomSystem::N64);
        assert_eq!(canonical_system(RomSystem::Snes), RomSystem::Snes);
    }

    // -- title selection ----------------------------------------------------

    #[test]
    fn a_readable_filename_beats_a_truncated_header_title() {
        let rom = lorom(0x100000, "LEGEND OF ZELDA", 0x01);
        let found = info("Legend of Zelda, The - A Link to the Past (USA).sfc", &rom);
        assert_eq!(found.title, "The Legend of Zelda - A Link to the Past");
        assert_eq!(found.title_source, TitleSource::Filename);
        // The header title is still there for anyone who wants it.
        assert_eq!(found.header_title(), Some("LEGEND OF ZELDA"));
        assert!(found.titles().iter().any(|t| t == "LEGEND OF ZELDA"));
    }

    #[test]
    fn a_useless_filename_gives_way_to_the_header_title() {
        let rom = mega_drive("SEGA MEGA DRIVE ", "SONIC", "SONIC THE HEDGEHOG", "GM 1", "U");
        let found = info("s1.md", &rom);
        assert_eq!(found.title, "SONIC THE HEDGEHOG");
        assert_eq!(found.title_source, TitleSource::InternalHeader);
    }

    // -- untrusted input ----------------------------------------------------

    #[test]
    fn truncated_and_empty_files_produce_an_answer_rather_than_a_panic() {
        for bytes in [
            Vec::new(),
            vec![0u8; 1],
            b"NES\x1a".to_vec(),
            b"TMR SEGA".to_vec(),
            gba("X", "AB").into_iter().take(0x40).collect(),
            gameboy("X", 0xC0, false).into_iter().take(0x140).collect(),
            mega_drive("SEGA MEGA DRIVE ", "A", "B", "C", "U")
                .into_iter()
                .take(0x150)
                .collect(),
            n64("A", "NABE").into_iter().take(0x30).collect(),
            lorom(0x8000, "TRUNCATED", 0x01).into_iter().take(0x7FD0).collect(),
        ] {
            let found = info("truncated.bin", &bytes);
            assert!(!found.title.is_empty());
        }
    }

    #[test]
    fn arbitrary_bytes_are_never_mistaken_for_a_snes_header() {
        let noise: Vec<u8> = (0..0x10000).map(|i| (i * 7 + 3) as u8).collect();
        let mut source = BytesSource(&noise);
        assert!(best_snes_header(&mut source, 0).is_none());
        assert!(!has_snes_copier_header(&mut source));
    }

    // -- filename cleaning --------------------------------------------------

    #[test]
    fn a_no_intro_name_loses_its_tags_and_keeps_its_title() {
        let cleaned = clean_filename(&p("/roms/Chrono Trigger (USA) (Rev 1) [!].sfc"));
        assert_eq!(cleaned.title, "Chrono Trigger");
        assert_eq!(cleaned.region, Some(Region::Usa));
        assert_eq!(cleaned.revision.as_deref(), Some("1"));
        assert_eq!(cleaned.tags, ["USA", "Rev 1", "!"]);
    }

    #[test]
    fn the_article_moves_to_where_a_person_reads_it() {
        assert_eq!(
            clean_filename(&p("Legend of Zelda, The - A Link to the Past (Europe).sfc")).title,
            "The Legend of Zelda - A Link to the Past"
        );
        assert_eq!(
            clean_filename(&p("Legend of Zelda, The (Europe).sfc")).region,
            Some(Region::Europe)
        );
    }

    /// The whole reason a trailing group is inspected rather than always
    /// stripped.
    #[test]
    fn a_parenthesis_that_belongs_to_the_title_survives() {
        assert_eq!(
            clean_filename(&p("Mario Bros. (Classic).nes")).title,
            "Mario Bros. (Classic)"
        );
        assert_eq!(
            clean_filename(&p("Sonic (Special Edition, Remastered).md")).title,
            "Sonic (Special Edition, Remastered)"
        );
        assert_eq!(
            clean_filename(&p("Tekken 3 (Arcade Perfect Edition).bin")).title,
            "Tekken 3 (Arcade Perfect Edition)"
        );
    }

    #[test]
    fn multi_disc_and_language_tags_are_read() {
        let disc = clean_filename(&p("Final Fantasy VII (USA) (Disc 2).cue"));
        assert_eq!(disc.title, "Final Fantasy VII");
        assert_eq!(disc.disc, Some(2));

        let nested = clean_filename(&p("Metal Gear Solid (USA) (Disc 1 (of 2)).cue"));
        assert_eq!(nested.title, "Metal Gear Solid");
        assert_eq!(nested.disc, Some(1));

        assert_eq!(
            clean_filename(&p("Pokemon Stadium (Europe) (En,Fr,De,Es,It).n64")).title,
            "Pokemon Stadium"
        );
    }

    #[test]
    fn a_region_tag_with_no_matching_territory_still_comes_off_the_title() {
        let cleaned = clean_filename(&p("Some Game (Sweden).smc"));
        assert_eq!(cleaned.title, "Some Game");
        assert_eq!(cleaned.region, None);
        assert_eq!(cleaned.tags, ["Sweden"]);
    }

    #[test]
    fn download_separator_conventions_are_normalised() {
        assert_eq!(
            clean_filename(&p("Super_Mario_World.sfc")).title,
            "Super Mario World"
        );
        assert_eq!(
            clean_filename(&p("Super.Mario.World.sfc")).title,
            "Super Mario World"
        );
        // A single dot with spaces elsewhere is an abbreviation, not a
        // separator, and stays.
        assert_eq!(clean_filename(&p("Mario Bros..nes")).title, "Mario Bros.");
    }

    #[test]
    fn a_name_made_entirely_of_tags_still_produces_something_to_show() {
        assert!(!clean_filename(&p("(USA) [!].nes")).title.is_empty());
    }

    #[test]
    fn a_plain_name_is_left_exactly_as_it_is() {
        assert_eq!(clean_filename(&p("/roms/ct.sfc")).title, "ct");
        assert_eq!(
            clean_filename(&p("/roms/Chrono Trigger.sfc")).title,
            "Chrono Trigger"
        );
        assert_eq!(
            clean_filename(&p("homebrew demo.gba")).title,
            "homebrew demo"
        );
    }

    #[test]
    fn goodtools_and_tosec_flags_come_off_too() {
        assert_eq!(clean_filename(&p("Contra (U) [!][b1].nes")).title, "Contra");
        assert_eq!(
            clean_filename(&p("Street Fighter II (1994) [a2].smc")).title,
            "Street Fighter II"
        );
        // Stripping stops at the first group that is not a tag, and does not
        // resume behind it. `(Capcom)` is not a tag, so the year in front of
        // it stays where it is — reaching past a real part of the title to
        // delete something would be the worse mistake.
        assert_eq!(
            clean_filename(&p("Street Fighter II (1994) (Capcom) [a2].smc")).title,
            "Street Fighter II (1994) (Capcom)"
        );
        let versioned = clean_filename(&p("Homebrew Thing (v1.2).gba"));
        assert_eq!(versioned.title, "Homebrew Thing");
        assert_eq!(versioned.revision.as_deref(), Some("v1.2"));
    }
}
