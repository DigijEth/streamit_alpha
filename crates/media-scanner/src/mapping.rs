//! `api_types::MediaItemType` <-> the `TEXT` values stored in
//! `media_items.item_type` / `provider_matches.item_type`
//! (`CHECK (... IN ('movie','show','season','episode'))`) plus
//! `libraries.item_type` (`CHECK (... IN ('movie','show','game'))` as of the
//! migration that added `'game'`). `'game'` is a `media_items.item_type`
//! value as of `m20250109_000001_rom_files`, written by the ROM branch of
//! the scan pipeline.
//!
//! Also holds the `rom_identify::RomSystem`/`Region` <-> TEXT mapping for
//! `rom_files.system` and `rom_files.region`. It lives here, not in
//! `storage`, for the same reason `stereo_format`'s does: `storage` stores
//! the strings and stays free of the crate that produces them.

use api_types::{MediaItemType, StereoFormat};
use rom_identify::{Region, RomSystem};

pub fn item_type_to_str(item_type: MediaItemType) -> &'static str {
    match item_type {
        MediaItemType::Movie => "movie",
        MediaItemType::Show => "show",
        MediaItemType::Season => "season",
        MediaItemType::Episode => "episode",
        MediaItemType::Game => "game",
    }
}

pub fn str_to_item_type(value: &str) -> Option<MediaItemType> {
    match value {
        "movie" => Some(MediaItemType::Movie),
        "show" => Some(MediaItemType::Show),
        "season" => Some(MediaItemType::Season),
        "episode" => Some(MediaItemType::Episode),
        "game" => Some(MediaItemType::Game),
        _ => None,
    }
}

/// `api_types::StereoFormat` <-> `media_files.stereo_format`'s
/// `CHECK (... IN ('sbs','hsbs'))` TEXT values. `NULL` ("not 3D") is the
/// outer `Option` at every call site — there's no string for it here.
pub fn stereo_format_to_str(stereo_format: StereoFormat) -> &'static str {
    match stereo_format {
        StereoFormat::Sbs => "sbs",
        StereoFormat::Hsbs => "hsbs",
        StereoFormat::Ou => "ou",
        StereoFormat::Hou => "hou",
    }
}

pub fn str_to_stereo_format(value: &str) -> Option<StereoFormat> {
    match value {
        "sbs" => Some(StereoFormat::Sbs),
        "hsbs" => Some(StereoFormat::Hsbs),
        _ => None,
    }
}

/// `rom_identify::RomSystem` -> the TEXT stored in `rom_files.system`.
///
/// The stored token is the system's own display label, not a slug: it is
/// what a listing shows, and `RomSystem::Other` already carries its console
/// name as text, so a slug would need a second, lossy translation for
/// exactly the open-ended cases the `Other` variant exists to carry.
///
/// `RomSystem::Nintendo64` and `RomSystem::N64` are the same console — the
/// wire enum lists both — and both store as `"Nintendo 64"`, so a library
/// listing cannot end up with two buckets for one system.
pub fn rom_system_to_str(system: &RomSystem) -> String {
    system.label().to_string()
}

/// The inverse of [`rom_system_to_str`]. Total: a token that names no known
/// system comes back as `RomSystem::Other`, carrying the stored text
/// unchanged, so a row written by a newer build still displays correctly on
/// an older one.
pub fn str_to_rom_system(value: &str) -> RomSystem {
    match value {
        "NES" => RomSystem::Nes,
        "SNES" => RomSystem::Snes,
        "Nintendo 64" => RomSystem::N64,
        "Game Boy" => RomSystem::GameBoy,
        "Game Boy Color" => RomSystem::GameBoyColor,
        "Game Boy Advance" => RomSystem::GameBoyAdvance,
        "GameCube" => RomSystem::GameCube,
        "Wii" => RomSystem::Wii,
        "PlayStation" => RomSystem::Ps1,
        "PlayStation 2" => RomSystem::Ps2,
        "PlayStation Portable" => RomSystem::Psp,
        "Genesis" => RomSystem::Genesis,
        "Master System" => RomSystem::MasterSystem,
        "Saturn" => RomSystem::Saturn,
        "Dreamcast" => RomSystem::Dreamcast,
        "Atari 2600" => RomSystem::Atari2600,
        other => RomSystem::Other(other.to_string()),
    }
}

/// The TEXT stored in `rom_files.system` -> the wire token the ROM API sends.
///
/// The database column holds the console's display label (`"PlayStation"`),
/// while `api_types::RomSystem` serializes as a slug (`"ps1"`). Both spellings
/// are fixed for their own reasons — the label is what a listing renders and
/// what `RomSystem::Other` already carries, the slug is frozen by the client
/// contract — so the boundary between them needs a translation rather than
/// either side adopting the other's strings.
///
/// Going through [`str_to_rom_system`] anchors that translation to the one
/// table that already maps these consoles, so a console added there cannot
/// silently fall through to `Other` here. An unrecognised label still reaches
/// the client as `RomSystem::Other` carrying the stored text unchanged, which
/// is what lets a row written by a newer server display on an older client.
pub fn str_to_wire_rom_system(value: &str) -> api_types::RomSystem {
    match str_to_rom_system(value) {
        RomSystem::Nes => api_types::RomSystem::Nes,
        RomSystem::Snes => api_types::RomSystem::Snes,
        RomSystem::N64 | RomSystem::Nintendo64 => api_types::RomSystem::N64,
        RomSystem::GameBoy => api_types::RomSystem::GameBoy,
        RomSystem::GameBoyColor => api_types::RomSystem::GameBoyColor,
        RomSystem::GameBoyAdvance => api_types::RomSystem::GameBoyAdvance,
        RomSystem::GameCube => api_types::RomSystem::GameCube,
        RomSystem::Wii => api_types::RomSystem::Wii,
        RomSystem::Ps1 => api_types::RomSystem::Ps1,
        RomSystem::Ps2 => api_types::RomSystem::Ps2,
        RomSystem::Psp => api_types::RomSystem::Psp,
        RomSystem::Genesis => api_types::RomSystem::Genesis,
        RomSystem::MasterSystem => api_types::RomSystem::MasterSystem,
        RomSystem::Saturn => api_types::RomSystem::Saturn,
        RomSystem::Dreamcast => api_types::RomSystem::Dreamcast,
        RomSystem::Atari2600 => api_types::RomSystem::Atari2600,
        RomSystem::Other(name) => api_types::RomSystem::Other(name),
    }
}

/// `rom_identify::Region` -> the TEXT stored in `rom_files.region`, using
/// the region's own territory name.
pub fn region_to_str(region: Region) -> String {
    region.to_string()
}

/// The inverse of [`region_to_str`]. A single character that names no
/// territory is a raw code letter off a serial, which is exactly what
/// `Region::Other` holds; anything else unrecognised yields `None` rather
/// than a `Region` invented from it.
pub fn str_to_region(value: &str) -> Option<Region> {
    Some(match value {
        "USA" => Region::Usa,
        "Europe" => Region::Europe,
        "Japan" => Region::Japan,
        "Korea" => Region::Korea,
        "Australia" => Region::Australia,
        "Asia" => Region::Asia,
        "China" => Region::China,
        "Taiwan" => Region::Taiwan,
        "Brazil" => Region::Brazil,
        "Russia" => Region::Russia,
        "Germany" => Region::Germany,
        "France" => Region::France,
        "Spain" => Region::Spain,
        "Italy" => Region::Italy,
        "Netherlands" => Region::Netherlands,
        "World" => Region::World,
        other => {
            let mut chars = other.chars();
            let (Some(code), None) = (chars.next(), chars.next()) else {
                return None;
            };
            Region::Other(code)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_variant() {
        for item_type in [
            MediaItemType::Movie,
            MediaItemType::Show,
            MediaItemType::Season,
            MediaItemType::Episode,
            MediaItemType::Game,
        ] {
            let s = item_type_to_str(item_type);
            assert_eq!(str_to_item_type(s), Some(item_type));
        }
    }

    #[test]
    fn unknown_string_maps_to_none() {
        assert_eq!(str_to_item_type("documentary_short"), None);
    }

    #[test]
    fn stereo_format_round_trips_every_variant() {
        for stereo_format in [StereoFormat::Sbs, StereoFormat::Hsbs] {
            let s = stereo_format_to_str(stereo_format);
            assert_eq!(str_to_stereo_format(s), Some(stereo_format));
        }
    }

    #[test]
    fn unknown_stereo_format_string_maps_to_none() {
        assert_eq!(str_to_stereo_format("anaglyph"), None);
    }

    /// Every named system in the contract's `RomSystem` enum has to survive
    /// a write to `rom_files.system` and a read back out of it, or a library
    /// listing would relabel consoles between scans.
    #[test]
    fn every_rom_system_round_trips_through_its_stored_token() {
        for system in [
            RomSystem::Nes,
            RomSystem::Snes,
            RomSystem::N64,
            RomSystem::GameBoy,
            RomSystem::GameBoyColor,
            RomSystem::GameBoyAdvance,
            RomSystem::GameCube,
            RomSystem::Wii,
            RomSystem::Ps1,
            RomSystem::Ps2,
            RomSystem::Psp,
            RomSystem::Genesis,
            RomSystem::MasterSystem,
            RomSystem::Saturn,
            RomSystem::Dreamcast,
            RomSystem::Atari2600,
            RomSystem::Other("Game Gear".to_string()),
        ] {
            let stored = rom_system_to_str(&system);
            assert_eq!(str_to_rom_system(&stored), system, "round trip for {stored}");
        }
    }

    #[test]
    fn the_duplicate_nintendo64_variant_folds_onto_n64() {
        let stored = rom_system_to_str(&RomSystem::Nintendo64);
        assert_eq!(stored, rom_system_to_str(&RomSystem::N64));
        assert_eq!(str_to_rom_system(&stored), RomSystem::N64);
    }

    #[test]
    fn regions_round_trip_including_an_unrecognised_code_letter() {
        for region in [Region::Usa, Region::Japan, Region::World, Region::Other('Q')] {
            let stored = region_to_str(region);
            assert_eq!(str_to_region(&stored), Some(region), "round trip for {stored}");
        }
    }

    #[test]
    fn a_multi_character_unknown_region_is_not_invented_into_one() {
        assert_eq!(str_to_region("Atlantis"), None);
    }
}
