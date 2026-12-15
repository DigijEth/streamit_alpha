//! Per-system facts the library page needs: what to call a system, which
//! fixes database covers it, and which libretro cores can play it.
//!
//! # Why a core table lives here at all
//!
//! A libretro core only declares which file extensions it accepts from inside
//! `retro_get_system_info`, which means loading the shared library and running
//! its static initialisers. Doing that for every core in the directory just to
//! populate a library listing would load a dozen emulators to draw a grid, so
//! the page matches on the core's short name instead — the stable
//! `<name>_libretro.<ext>` identifier every buildbot core is published under.
//!
//! The lists below are therefore not a preference ranking dressed up as fact.
//! They answer one question — "is anything installed that can play this
//! system?" — and the answer only has to be right about names. Where a game's
//! fixes database names a specific core, that name wins over anything here.
//!
//! Nothing in this file causes a core to be downloaded, bundled or installed.
//! StreamIt never ships or fetches cores; these are the names to *look for* in
//! a directory the user populated, and the names to *suggest* when it is
//! empty.

use api_types::RomSystem;
use dioxus::prelude::{asset, manganis, Asset};

/// The system's name as a person says it, rather than its wire token.
pub fn label(system: &RomSystem) -> String {
    match system {
        RomSystem::Nes => "NES".to_string(),
        RomSystem::Snes => "SNES".to_string(),
        // Two spellings of one machine reach the client, because the server's
        // wire enum carries both. They are the same console and belong in the
        // same group on screen.
        RomSystem::N64 | RomSystem::Nintendo64 => "Nintendo 64".to_string(),
        RomSystem::GameBoy => "Game Boy".to_string(),
        RomSystem::GameBoyColor => "Game Boy Color".to_string(),
        RomSystem::GameBoyAdvance => "Game Boy Advance".to_string(),
        RomSystem::GameCube => "GameCube".to_string(),
        RomSystem::Wii => "Wii".to_string(),
        RomSystem::Ps1 => "PlayStation".to_string(),
        RomSystem::Ps2 => "PlayStation 2".to_string(),
        RomSystem::Psp => "PSP".to_string(),
        RomSystem::Genesis => "Mega Drive / Genesis".to_string(),
        RomSystem::MasterSystem => "Master System".to_string(),
        RomSystem::Saturn => "Saturn".to_string(),
        RomSystem::Dreamcast => "Dreamcast".to_string(),
        RomSystem::Atari2600 => "Atari 2600".to_string(),
        // A system this build has no variant for still has a name, because
        // `RomSystem` deserialises an unknown token into `Other` rather than
        // failing. Showing the token is better than dropping the games.
        RomSystem::Other(token) => prettify_token(token),
    }
}

/// Groups the two Nintendo 64 spellings onto one key so a library holding both
/// tokens does not draw the console twice.
pub fn group_key(system: &RomSystem) -> String {
    match system {
        RomSystem::N64 | RomSystem::Nintendo64 => "n64".to_string(),
        other => other.as_wire().to_string(),
    }
}

/// `some_unknown_system` -> `Some Unknown System`.
fn prettify_token(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    for word in token.split(['_', '-']).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        token.to_string()
    } else {
        out
    }
}

/// The fixes database's own system token.
///
/// Only four systems have a fixes source behind them (PCSX2, DuckStation and
/// Dolphin's per-game files). Everything else maps to `System::Other`, which
/// resolves to core defaults — the ordinary, non-error outcome for a cartridge
/// system whose games need no per-game corrections.
pub fn fixes_system(system: &RomSystem) -> emu_gamedb::System {
    match system {
        RomSystem::Ps1 => emu_gamedb::System::Ps1,
        RomSystem::Ps2 => emu_gamedb::System::Ps2,
        RomSystem::GameCube => emu_gamedb::System::GameCube,
        RomSystem::Wii => emu_gamedb::System::Wii,
        other => emu_gamedb::System::Other(other.as_wire().to_string()),
    }
}

/// libretro core short names known to play this system, most commonly used
/// first. See this module's doc comment for what this list is and is not.
pub fn core_candidates(system: &RomSystem) -> &'static [&'static str] {
    match system {
        RomSystem::Nes => &["mesen", "nestopia", "fceumm", "quicknes"],
        RomSystem::Snes => &["snes9x", "bsnes", "bsnes_mercury_accuracy", "snes9x2010"],
        RomSystem::N64 | RomSystem::Nintendo64 => &["mupen64plus_next", "parallel_n64"],
        RomSystem::GameBoy | RomSystem::GameBoyColor => &["sameboy", "gambatte", "mgba"],
        RomSystem::GameBoyAdvance => &["mgba", "vbam", "vba_next"],
        RomSystem::GameCube | RomSystem::Wii => &["dolphin"],
        RomSystem::Ps1 => &[
            "swanstation",
            "duckstation",
            "mednafen_psx_hw",
            "mednafen_psx",
            "pcsx_rearmed",
        ],
        RomSystem::Ps2 => &["pcsx2"],
        RomSystem::Psp => &["ppsspp"],
        RomSystem::Genesis => &["genesis_plus_gx", "picodrive", "blastem"],
        RomSystem::MasterSystem => &["genesis_plus_gx", "picodrive", "smsplus"],
        RomSystem::Saturn => &["mednafen_saturn", "kronos", "yabause"],
        RomSystem::Dreamcast => &["flycast"],
        RomSystem::Atari2600 => &["stella", "stella2014"],
        // Nothing can be claimed about a system this build does not know. An
        // empty list produces an honest "no core matched" rather than a
        // confident wrong suggestion.
        RomSystem::Other(_) => &[],
    }
}

/// The console's picture, for the core store's cards.
///
/// These are libretro's "systematic" console icons from
/// `libretro/retroarch-assets` (`xmb/systematic/png/<playlist name>.png`,
/// CC BY 4.0 — the store credits them in its footer, and the repository's
/// NOTICE file records the source). Only the consoles the store offers are
/// bundled. libretro publishes no per-core logos, which is why a card is
/// console art plus the core's name rather than a brand mark.
///
/// `None` for a console with no bundled picture; the card then shows the
/// console's name in the art slot instead.
pub fn console_art(system: &RomSystem) -> Option<Asset> {
    const NES: Asset = asset!("/assets/consoles/nes.png");
    const SNES: Asset = asset!("/assets/consoles/snes.png");
    const N64: Asset = asset!("/assets/consoles/n64.png");
    const GAME_BOY: Asset = asset!("/assets/consoles/gameboy.png");
    const GBA: Asset = asset!("/assets/consoles/gba.png");
    const GAMECUBE: Asset = asset!("/assets/consoles/gamecube.png");
    const PS1: Asset = asset!("/assets/consoles/ps1.png");
    const PS2: Asset = asset!("/assets/consoles/ps2.png");
    const PSP: Asset = asset!("/assets/consoles/psp.png");
    const GENESIS: Asset = asset!("/assets/consoles/genesis.png");
    const SATURN: Asset = asset!("/assets/consoles/saturn.png");
    const DREAMCAST: Asset = asset!("/assets/consoles/dreamcast.png");
    const ATARI_2600: Asset = asset!("/assets/consoles/atari2600.png");
    match system {
        RomSystem::Nes => Some(NES),
        RomSystem::Snes => Some(SNES),
        RomSystem::N64 | RomSystem::Nintendo64 => Some(N64),
        RomSystem::GameBoy | RomSystem::GameBoyColor => Some(GAME_BOY),
        RomSystem::GameBoyAdvance => Some(GBA),
        RomSystem::GameCube => Some(GAMECUBE),
        RomSystem::Ps1 => Some(PS1),
        RomSystem::Ps2 => Some(PS2),
        RomSystem::Psp => Some(PSP),
        RomSystem::Genesis => Some(GENESIS),
        RomSystem::Saturn => Some(SATURN),
        RomSystem::Dreamcast => Some(DREAMCAST),
        RomSystem::Atari2600 => Some(ATARI_2600),
        RomSystem::Wii | RomSystem::MasterSystem | RomSystem::Other(_) => None,
    }
}

/// The extension to fall back on when the server gave no filename.
///
/// The server does supply one — `RomDetail::path_hint` is its own stored path
/// — so this is only reached when a detail lookup failed. It is a guess and is
/// treated as one: the extension decides which format a core assumes it is
/// opening, so the value here is the most common single-file form for the
/// system rather than the only one.
pub fn fallback_extension(system: &RomSystem) -> &'static str {
    match system {
        RomSystem::Nes => "nes",
        RomSystem::Snes => "sfc",
        RomSystem::N64 | RomSystem::Nintendo64 => "n64",
        RomSystem::GameBoy => "gb",
        RomSystem::GameBoyColor => "gbc",
        RomSystem::GameBoyAdvance => "gba",
        RomSystem::GameCube | RomSystem::Wii | RomSystem::Ps2 | RomSystem::Psp => "iso",
        RomSystem::Ps1 | RomSystem::Saturn => "cue",
        RomSystem::Genesis => "md",
        RomSystem::MasterSystem => "sms",
        RomSystem::Dreamcast => "gdi",
        RomSystem::Atari2600 => "a26",
        RomSystem::Other(_) => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_nintendo_64_tokens_land_in_one_group() {
        assert_eq!(
            group_key(&RomSystem::N64),
            group_key(&RomSystem::Nintendo64)
        );
        assert_eq!(label(&RomSystem::N64), label(&RomSystem::Nintendo64));
    }

    #[test]
    fn an_unknown_system_is_named_rather_than_dropped() {
        let system = RomSystem::Other("neo_geo".to_string());
        assert_eq!(label(&system), "Neo Geo");
        assert!(core_candidates(&system).is_empty());
    }

    #[test]
    fn the_four_systems_with_fixes_sources_map_onto_them() {
        assert_eq!(fixes_system(&RomSystem::Ps1), emu_gamedb::System::Ps1);
        assert_eq!(fixes_system(&RomSystem::Ps2), emu_gamedb::System::Ps2);
        assert_eq!(
            fixes_system(&RomSystem::GameCube),
            emu_gamedb::System::GameCube
        );
        assert_eq!(fixes_system(&RomSystem::Wii), emu_gamedb::System::Wii);
    }

    /// A cartridge system has no fixes source, and that has to resolve to
    /// "no entry" rather than to some other system's entries.
    #[test]
    fn a_system_with_no_fixes_source_maps_to_other() {
        assert_eq!(
            fixes_system(&RomSystem::Snes),
            emu_gamedb::System::Other("snes".to_string())
        );
    }
}
