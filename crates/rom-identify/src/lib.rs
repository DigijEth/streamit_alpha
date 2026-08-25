//! Naming a game from the file that holds it.
//!
//! A ROM library is only useful if it shows *Final Fantasy VII* rather than
//! `scus94163.bin`. There are two ways to get there and this crate does both,
//! because they answer different questions:
//!
//! - **Content hashing** ([`hash`]) names a *dump*. It is what the
//!   preservation databases (No-Intro, Redump) are keyed on, and it is what
//!   the server stores as `content_hash` so a client can cache by it.
//! - **Internal identifiers** ([`disc`], [`cartridge`]) name a *game*. The
//!   PlayStation serial `SCUS-94163` and the GameCube disc id `GALE01` are
//!   written into the media by the publisher, and they are what the per-game
//!   compatibility databases key on — PCSX2 indexes its fixes by serial,
//!   Dolphin names its per-game INI files after the disc id. Neither indexes
//!   by hash, so a library that only hashed could never reach a single one of
//!   those fixes.
//!
//! # Everything here is allowed to come up empty
//!
//! Identification failing is the normal case, not an error. Homebrew, hacks,
//! prototypes, region variants no database ever catalogued, and files whose
//! internal fields were never filled in all reach the library, and all of them
//! must still appear in it and still stream. So the identification entry
//! points return a three-way result — identified, recognised-but-unreadable,
//! or unidentified-with-a-reason — and reserve [`Error`] for the case where
//! the file could not be read at all.
//!
//! The middle outcome exists because "this is a CHD and CHD is compressed" is
//! worth telling a user, and is a different thing from "this file makes no
//! sense". See [`disc::ContainerFormat`].
//!
//! # Reading discipline
//!
//! Disc images run to tens of gigabytes and are untrusted input: they come
//! from wherever the user got them, they are routinely truncated by
//! interrupted copies, and their length fields are trivially editable. No
//! entry point in this crate reads a whole image. Identification seeks to the
//! handful of sectors that carry structure and reads those, so it costs the
//! same on a 40 KiB cartridge and a 40 GiB dual-layer disc. Every offset is
//! computed with checked arithmetic and every field is taken through a
//! bounds-checked slice, so a hostile image yields a refusal rather than a
//! panic or an out-of-bounds read.
//!
//! # Layout
//!
//! - [`disc`] — optical media: sector-layout detection, PlayStation serials,
//!   GameCube/Wii disc ids, Sega product numbers, container refusal.
//! - [`iso9660`] — the slice of ISO 9660 needed to reach one named file.
//! - [`cartridge`] — internal headers on cartridge dumps.
//! - [`hash`] — content hashing over the canonical bytes.

#![forbid(unsafe_code)]

pub mod cartridge;
pub mod disc;
mod error;
pub mod hash;
pub mod iso9660;

pub use disc::{
    detect_container, detect_layout, identify_disc, identify_reader, ContainerFormat, DiscIdentity,
    DiscInfo, DiscReader, SectorLayout, UnidentifiedReason,
};
pub use error::{Error, Result};

use std::fmt;

/// The systems this crate can name a file for.
///
/// The variant set mirrors the server's wire enum exactly so the mapping
/// between them is one arm per variant with nothing to decide. It is declared
/// here rather than imported so that identification stays independent of the
/// HTTP layer: this crate is usable, and testable, without the API types
/// present.
///
/// `Other` carries the system name as text for the library types that exist
/// but have no dedicated variant, so an unknown system is still displayable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RomSystem {
    Nes,
    Snes,
    N64,
    GameBoy,
    GameBoyColor,
    GameBoyAdvance,
    Nintendo64,
    GameCube,
    Wii,
    Ps1,
    Ps2,
    Psp,
    Genesis,
    MasterSystem,
    Saturn,
    Dreamcast,
    Atari2600,
    Other(String),
}

impl RomSystem {
    /// A short, stable, human-readable name. Used in log lines and as the
    /// fallback label when nothing richer is available.
    pub fn label(&self) -> &str {
        match self {
            RomSystem::Nes => "NES",
            RomSystem::Snes => "SNES",
            RomSystem::N64 | RomSystem::Nintendo64 => "Nintendo 64",
            RomSystem::GameBoy => "Game Boy",
            RomSystem::GameBoyColor => "Game Boy Color",
            RomSystem::GameBoyAdvance => "Game Boy Advance",
            RomSystem::GameCube => "GameCube",
            RomSystem::Wii => "Wii",
            RomSystem::Ps1 => "PlayStation",
            RomSystem::Ps2 => "PlayStation 2",
            RomSystem::Psp => "PlayStation Portable",
            RomSystem::Genesis => "Genesis",
            RomSystem::MasterSystem => "Master System",
            RomSystem::Saturn => "Saturn",
            RomSystem::Dreamcast => "Dreamcast",
            RomSystem::Atari2600 => "Atari 2600",
            RomSystem::Other(name) => name,
        }
    }

    /// Whether the system's media is optical, and so whether [`disc`] is the
    /// module that can name it.
    pub fn is_optical(&self) -> bool {
        matches!(
            self,
            RomSystem::GameCube
                | RomSystem::Wii
                | RomSystem::Ps1
                | RomSystem::Ps2
                | RomSystem::Psp
                | RomSystem::Saturn
                | RomSystem::Dreamcast
        )
    }
}

impl fmt::Display for RomSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The territory a release was made for.
///
/// Territories, not broadcast standards. A GameCube disc marked `D` is the
/// German release; calling it "PAL" is true but discards which release it is,
/// and the preservation databases both name the country. Collapsing a
/// territory to NTSC or PAL is a display decision and is left to whoever
/// displays it.
///
/// `Other` keeps the raw code letter so an unrecognised territory still
/// round-trips instead of becoming `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Usa,
    Europe,
    Japan,
    Korea,
    Australia,
    Asia,
    China,
    Taiwan,
    Brazil,
    Russia,
    Germany,
    France,
    Spain,
    Italy,
    Netherlands,
    /// The media declares more than one territory: region-free, or a
    /// multi-region release.
    World,
    /// A code letter with no known territory.
    Other(char),
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Region::Usa => "USA",
            Region::Europe => "Europe",
            Region::Japan => "Japan",
            Region::Korea => "Korea",
            Region::Australia => "Australia",
            Region::Asia => "Asia",
            Region::China => "China",
            Region::Taiwan => "Taiwan",
            Region::Brazil => "Brazil",
            Region::Russia => "Russia",
            Region::Germany => "Germany",
            Region::France => "France",
            Region::Spain => "Spain",
            Region::Italy => "Italy",
            Region::Netherlands => "Netherlands",
            Region::World => "World",
            Region::Other(code) => return write!(f, "{code}"),
        };
        f.write_str(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_render_as_territory_names() {
        assert_eq!(Region::Usa.to_string(), "USA");
        assert_eq!(Region::World.to_string(), "World");
        assert_eq!(Region::Other('Z').to_string(), "Z");
    }

    #[test]
    fn optical_systems_are_the_ones_disc_can_name() {
        assert!(RomSystem::Ps2.is_optical());
        assert!(RomSystem::Wii.is_optical());
        assert!(!RomSystem::Snes.is_optical());
        assert!(!RomSystem::Other("ZX Spectrum".into()).is_optical());
    }

    #[test]
    fn other_carries_its_own_label() {
        assert_eq!(RomSystem::Other("Neo Geo".into()).to_string(), "Neo Geo");
    }
}
