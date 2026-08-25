//! Game-specific lookup keys and facts shared by the game metadata
//! providers ([`crate::providers::igdb`], [`crate::providers::libretro`]).
//!
//! # Why this module exists at all
//!
//! [`crate::types::NormalizedMediaMetadata`] is the shape every provider
//! maps into, and it is deliberately film/TV shaped: title, overview, year,
//! runtime, cast/crew, genres, artwork. A ROM library needs two things that
//! shape has nowhere to put — the console the ROM runs on (which is a
//! *query* input, not a result) and the player count (a *result* with no
//! film/TV analogue). Both live here rather than as new fields on
//! `NormalizedMediaMetadata`, which is constructed by struct literal in
//! five providers plus several test doubles across three other crates;
//! growing it would break every one of those for the sake of one field
//! only game providers ever populate.
//!
//! # The lookup key, and the limits of the identifiers we hold
//!
//! A ROM that was identified from its own header carries a console-assigned
//! id — a Sony serial (`SCUS-94163`) or a GameCube/Wii disc id (`GALE01`).
//! That id is the strongest identifier a scan can produce, so it is what
//! [`GameLookup`] is built around. What it cannot do is *query* the web
//! sources: neither IGDB nor libretro's thumbnail repositories index
//! console serials at all — IGDB's `external_games` table covers storefronts
//! (Steam, GOG, Epic), and libretro's thumbnails are keyed by No-Intro /
//! Redump release *names*. The only catalogues keyed on serials are the
//! No-Intro and Redump DAT files themselves, which are multi-megabyte
//! per-system downloads; pulling one per lookup, or shipping a local mirror
//! of them, is a different feature (a bundled offline game database) rather
//! than a metadata provider, so it is ruled out here.
//!
//! So the serial is used for the two things it *can* decide with certainty,
//! and the title carries the actual query:
//!
//! * **Region.** A serial's prefix (`SLUS`/`SLES`/`SLPS`, `ULUS`/`ULES`/
//!   `ULJM`) and a disc id's fourth character (`GALE01` → `E`) name the
//!   release region exactly. That is what orders libretro's box-art
//!   candidates, so a USA disc gets the USA cover rather than whichever
//!   region happens to be probed first.
//! * **Provenance.** The id is emitted on every result as an
//!   [`crate::types::ExternalId`] so the match record keeps the serial it
//!   was made against, and a later re-match can be checked against it.
//!
//! Where no id was produced (a bare `.nes` file, say), the cleaned filename
//! title plus the system is all there is, and both providers fall back to
//! it.

use serde::{Deserialize, Serialize};

/// The console a ROM runs on, as far as the metadata providers care.
///
/// This is intentionally a metadata-crate type rather than a re-use of the
/// wire enum: `crates/api-types` owns the shape the client sees, and this
/// crate is queried by callers that may hold that enum, a raw scanner
/// string, or a user-typed override. [`GameSystem::parse`] accepts all of
/// them and never fails — an unrecognised console is an ordinary miss (no
/// platform filter, no thumbnail directory), not an error, because a
/// library full of systems no provider covers still has to scan.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GameSystem {
    Nes,
    Snes,
    N64,
    GameBoy,
    GameBoyColor,
    GameBoyAdvance,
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
    /// Carried through verbatim so an unknown token round-trips instead of
    /// being silently rewritten to something else.
    Other(String),
}

impl GameSystem {
    /// The canonical token — the snake_case spelling the wire enum
    /// serialises to, so a caller holding the API type can pass
    /// `serde_json`'s rendering of it straight in.
    pub fn as_str(&self) -> &str {
        match self {
            GameSystem::Nes => "nes",
            GameSystem::Snes => "snes",
            GameSystem::N64 => "n64",
            GameSystem::GameBoy => "game_boy",
            GameSystem::GameBoyColor => "game_boy_color",
            GameSystem::GameBoyAdvance => "game_boy_advance",
            GameSystem::GameCube => "game_cube",
            GameSystem::Wii => "wii",
            GameSystem::Ps1 => "ps1",
            GameSystem::Ps2 => "ps2",
            GameSystem::Psp => "psp",
            GameSystem::Genesis => "genesis",
            GameSystem::MasterSystem => "master_system",
            GameSystem::Saturn => "saturn",
            GameSystem::Dreamcast => "dreamcast",
            GameSystem::Atari2600 => "atari2600",
            GameSystem::Other(name) => name,
        }
    }

    /// Never fails. Accepts the canonical token plus the spellings that
    /// actually turn up in scanner output and user input (`psx`, `megadrive`,
    /// `gc`, `gba`, ...) — the same tolerance the emulation-side system
    /// parser has, for the same reason: one spelling difference must not
    /// cost a library its artwork.
    pub fn parse(token: &str) -> GameSystem {
        let folded: String = token
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match folded.as_str() {
            "nes" | "famicom" | "nintendoentertainmentsystem" => GameSystem::Nes,
            "snes" | "superfamicom" | "supernintendo" | "supernintendoentertainmentsystem" => {
                GameSystem::Snes
            }
            "n64" | "nintendo64" => GameSystem::N64,
            "gameboy" | "gb" => GameSystem::GameBoy,
            "gameboycolor" | "gbc" => GameSystem::GameBoyColor,
            "gameboyadvance" | "gba" => GameSystem::GameBoyAdvance,
            "gamecube" | "gc" | "ngc" => GameSystem::GameCube,
            "wii" => GameSystem::Wii,
            "ps1" | "psx" | "playstation" => GameSystem::Ps1,
            "ps2" | "playstation2" => GameSystem::Ps2,
            "psp" | "playstationportable" => GameSystem::Psp,
            "genesis" | "megadrive" | "segagenesis" | "segamegadrive" => GameSystem::Genesis,
            "mastersystem" | "sms" | "segamastersystem" => GameSystem::MasterSystem,
            "saturn" | "segasaturn" => GameSystem::Saturn,
            "dreamcast" | "segadreamcast" | "dc" => GameSystem::Dreamcast,
            "atari2600" | "2600" | "vcs" => GameSystem::Atari2600,
            _ => GameSystem::Other(token.trim().to_string()),
        }
    }

    /// True for the consoles whose ids are Sony serials, which are the ones
    /// spelled two different ways depending on where they were read from
    /// (`SLUS_005.94` in the ISO9660 directory, `SLUS-00594` in every
    /// catalogue) and so need folding onto one form.
    fn uses_sony_serial(&self) -> bool {
        matches!(self, GameSystem::Ps1 | GameSystem::Ps2 | GameSystem::Psp)
    }
}

/// Folds a console-assigned id onto the spelling catalogues use.
///
/// Uppercased and stripped of whitespace; for Sony serials the ISO9660
/// spelling `SLUS_005.94` is folded onto `SLUS-00594`. The dot is dropped
/// rather than replaced because it is padding the 8.3 filesystem naming
/// introduced, not part of the serial. Ids on other systems keep every
/// character — they have no separator convention to reconcile.
pub fn normalise_game_id(system: &GameSystem, id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for ch in id.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if system.uses_sony_serial() {
            match ch {
                '_' => {
                    out.push('-');
                    continue;
                }
                '.' => continue,
                _ => {}
            }
        }
        out.extend(ch.to_uppercase());
    }
    out
}

/// Release region, spelled the way No-Intro and Redump spell it — which is
/// also exactly how libretro's thumbnail filenames spell it, so this string
/// goes straight into a candidate filename with no second mapping table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameRegion {
    Usa,
    Europe,
    Japan,
    Korea,
    World,
}

impl GameRegion {
    pub fn as_str(&self) -> &'static str {
        match self {
            GameRegion::Usa => "USA",
            GameRegion::Europe => "Europe",
            GameRegion::Japan => "Japan",
            GameRegion::Korea => "Korea",
            GameRegion::World => "World",
        }
    }

    /// Region as the scanner may already have recorded it on the ROM row
    /// (`RomSummary::region`), which is free text. Unrecognised input is a
    /// miss, not an error.
    pub fn parse(token: &str) -> Option<GameRegion> {
        let folded: String = token
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match folded.as_str() {
            "usa" | "us" | "ntscu" | "northamerica" | "america" => Some(GameRegion::Usa),
            "europe" | "eu" | "eur" | "pal" => Some(GameRegion::Europe),
            "japan" | "jp" | "jpn" | "ntscj" => Some(GameRegion::Japan),
            "korea" | "kor" | "kr" => Some(GameRegion::Korea),
            "world" | "worldwide" | "global" => Some(GameRegion::World),
            _ => None,
        }
    }
}

/// Reads the release region out of a console-assigned id.
///
/// Sony serials encode it in the third character of the four-letter prefix
/// (`SLUS`/`SCUS`/`ULUS` → U, `SLES`/`ULES` → E, `SLPS`/`SLPM`/`ULJM` → P or
/// J). GameCube and Wii disc ids encode it in the fourth character of the
/// six (`GALE01` → `E`), where the PAL territories each get their own
/// language letter — `D` German, `F` French, `S` Spanish, `I` Italian, `H`
/// Dutch — all of which are Europe as far as artwork goes.
///
/// Returns `None` for an id whose shape isn't recognised rather than
/// guessing: a wrong region picks the wrong box art, which is worse than
/// falling back to the region-ordering default.
pub fn region_from_game_id(system: &GameSystem, game_id: &str) -> Option<GameRegion> {
    let id = normalise_game_id(system, game_id);
    match system {
        GameSystem::Ps1 | GameSystem::Ps2 | GameSystem::Psp => {
            let prefix: Vec<char> = id.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
            match prefix.get(2)? {
                'U' => Some(GameRegion::Usa),
                'E' => Some(GameRegion::Europe),
                'P' | 'J' => Some(GameRegion::Japan),
                'K' => Some(GameRegion::Korea),
                _ => None,
            }
        }
        GameSystem::GameCube | GameSystem::Wii => match id.chars().nth(3)? {
            'E' => Some(GameRegion::Usa),
            'J' => Some(GameRegion::Japan),
            'K' | 'T' => Some(GameRegion::Korea),
            'P' | 'D' | 'F' | 'S' | 'I' | 'H' | 'X' | 'Y' | 'Z' | 'U' => Some(GameRegion::Europe),
            _ => None,
        },
        _ => None,
    }
}

/// Everything a game provider is given to look one ROM up with, assembled
/// from a [`crate::types::SearchQuery`] by
/// [`GameLookup::from_query`].
#[derive(Debug, Clone)]
pub struct GameLookup {
    /// Cleaned title — a real game title where identification produced one,
    /// otherwise whatever the filename parser salvaged.
    pub title: String,
    /// Console-assigned id, already normalised, where the scan produced one.
    pub game_id: Option<String>,
    pub system: Option<GameSystem>,
    /// Read from `game_id` where possible, otherwise from the free-text
    /// region the scanner recorded.
    pub region: Option<GameRegion>,
    pub year: Option<i32>,
}

impl GameLookup {
    /// Builds a lookup from the generic query shape, doing the id
    /// normalisation and region derivation once so both providers see the
    /// same interpretation of the same query.
    pub fn from_query(query: &crate::types::SearchQuery) -> GameLookup {
        let system = query.system.as_deref().map(GameSystem::parse);
        let game_id = match (&system, query.game_id.as_deref()) {
            (Some(system), Some(id)) if !id.trim().is_empty() => {
                Some(normalise_game_id(system, id))
            }
            // Without a system there is no folding rule to apply, so the id
            // is kept exactly as given rather than guessed at.
            (None, Some(id)) if !id.trim().is_empty() => Some(id.trim().to_string()),
            _ => None,
        };
        let region = match (&system, &game_id) {
            (Some(system), Some(id)) => region_from_game_id(system, id),
            _ => None,
        }
        .or_else(|| query.region.as_deref().and_then(GameRegion::parse));

        GameLookup {
            title: clean_game_title(&query.title),
            game_id,
            system,
            region,
            year: query.year,
        }
    }
}

/// Strips the release-tag furniture No-Intro/Redump filenames carry so the
/// remainder can be sent to a title search.
///
/// Only bracketed groups are removed — `(USA)`, `(Rev 1)`, `[!]`, `[b]` and
/// friends — because those are catalogue annotations, never part of a
/// title. Anything outside brackets is left alone: subtitles after a colon
/// or dash are real (`Metal Gear Solid 3: Snake Eater`), and stripping them
/// would lose the only thing distinguishing entries in a series.
///
/// The leading-article swap No-Intro applies (`Legend of Zelda, The`) is
/// undone, since search engines index the natural order.
pub fn clean_game_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            _ if depth_paren == 0 && depth_bracket == 0 => out.push(ch),
            _ => {}
        }
    }

    let trimmed = out.trim().trim_end_matches(['-', '_', '.']).trim();
    restore_leading_article(trimmed)
}

/// Turns `"Legend of Zelda, The"` back into `"The Legend of Zelda"`.
/// Restricted to the three English articles: a comma before any other word
/// is part of the title (`"Bust-A-Move 2 - Arcade Edition"` has none, but
/// `"Tom Clancy's Rainbow Six, Rogue Spear"` would lose its subtitle if any
/// trailing word were treated as an article).
fn restore_leading_article(title: &str) -> String {
    const ARTICLES: [&str; 3] = ["The", "A", "An"];
    if let Some((head, tail)) = title.rsplit_once(", ") {
        let tail = tail.trim();
        if ARTICLES.iter().any(|a| a.eq_ignore_ascii_case(tail)) {
            return format!("{tail} {head}");
        }
    }
    title.to_string()
}

/// Facts a game metadata source returns that
/// [`crate::types::NormalizedMediaMetadata`] has no field for — see this
/// module's opening comment for why they live out here.
///
/// Fetched through [`crate::provider::MetadataProvider::game_facts`], whose
/// default implementation returns this empty, so every existing provider
/// keeps compiling and answers "nothing to add" without knowing games
/// exist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameFacts {
    /// Maximum players supported locally or online, whichever is higher.
    /// `None` where the source says nothing — distinct from `Some(1)`,
    /// which is a positive "single player only".
    pub players: Option<i32>,
    /// Free-text modes as the source names them (`"Single player"`,
    /// `"Co-operative"`, `"Split screen"`). Kept verbatim rather than mapped
    /// onto an enum: the set differs per source and a closed enum would
    /// silently drop modes a source adds later.
    pub game_modes: Vec<String>,
}

impl GameFacts {
    pub fn is_empty(&self) -> bool {
        self.players.is_none() && self.game_modes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SearchQuery;
    use api_types::MediaItemType;

    #[test]
    fn sony_serials_fold_onto_the_catalogue_spelling() {
        assert_eq!(normalise_game_id(&GameSystem::Ps1, "SLUS_005.94"), "SLUS-00594");
        assert_eq!(normalise_game_id(&GameSystem::Ps1, "slus-00594"), "SLUS-00594");
        assert_eq!(normalise_game_id(&GameSystem::Ps2, "SLUS_202.30"), "SLUS-20230");
    }

    #[test]
    fn disc_ids_are_only_uppercased() {
        assert_eq!(normalise_game_id(&GameSystem::GameCube, "gale01"), "GALE01");
        // A dot in a non-Sony id is content, not 8.3 padding, so it stays.
        assert_eq!(normalise_game_id(&GameSystem::Wii, "r.x1"), "R.X1");
    }

    #[test]
    fn unknown_systems_survive_a_round_trip() {
        let system = GameSystem::parse("Neo Geo");
        assert_eq!(system, GameSystem::Other("Neo Geo".to_string()));
        assert_eq!(system.as_str(), "Neo Geo");
    }

    #[test]
    fn system_parsing_accepts_the_spellings_scanners_actually_emit() {
        assert_eq!(GameSystem::parse("psx"), GameSystem::Ps1);
        assert_eq!(GameSystem::parse("PlayStation"), GameSystem::Ps1);
        assert_eq!(GameSystem::parse("game_boy_advance"), GameSystem::GameBoyAdvance);
        assert_eq!(GameSystem::parse("GBA"), GameSystem::GameBoyAdvance);
        assert_eq!(GameSystem::parse("Mega Drive"), GameSystem::Genesis);
        assert_eq!(GameSystem::parse("game_cube"), GameSystem::GameCube);
    }

    #[test]
    fn region_comes_out_of_sony_serial_prefixes() {
        assert_eq!(
            region_from_game_id(&GameSystem::Ps1, "SCUS-94163"),
            Some(GameRegion::Usa)
        );
        assert_eq!(
            region_from_game_id(&GameSystem::Ps1, "SLES-00001"),
            Some(GameRegion::Europe)
        );
        assert_eq!(
            region_from_game_id(&GameSystem::Ps1, "SLPS-00001"),
            Some(GameRegion::Japan)
        );
        assert_eq!(
            region_from_game_id(&GameSystem::Psp, "ULJM-05500"),
            Some(GameRegion::Japan)
        );
    }

    #[test]
    fn region_comes_out_of_the_fourth_character_of_a_disc_id() {
        assert_eq!(
            region_from_game_id(&GameSystem::GameCube, "GALE01"),
            Some(GameRegion::Usa)
        );
        assert_eq!(
            region_from_game_id(&GameSystem::GameCube, "GALP01"),
            Some(GameRegion::Europe)
        );
        // German-language PAL release: still Europe for artwork purposes.
        assert_eq!(
            region_from_game_id(&GameSystem::GameCube, "GALD01"),
            Some(GameRegion::Europe)
        );
        assert_eq!(
            region_from_game_id(&GameSystem::Wii, "RMCJ01"),
            Some(GameRegion::Japan)
        );
    }

    #[test]
    fn systems_without_an_id_convention_yield_no_region() {
        assert_eq!(region_from_game_id(&GameSystem::Snes, "whatever"), None);
        assert_eq!(region_from_game_id(&GameSystem::Ps1, "??"), None);
    }

    #[test]
    fn title_cleaning_drops_catalogue_tags_but_keeps_subtitles() {
        assert_eq!(
            clean_game_title("Final Fantasy VII (USA) (Disc 1) [!]"),
            "Final Fantasy VII"
        );
        assert_eq!(
            clean_game_title("Metal Gear Solid 3 - Snake Eater (USA)"),
            "Metal Gear Solid 3 - Snake Eater"
        );
        assert_eq!(
            clean_game_title("Chrono Trigger (USA) (Rev 1)"),
            "Chrono Trigger"
        );
    }

    #[test]
    fn title_cleaning_restores_the_leading_article() {
        assert_eq!(
            clean_game_title("Legend of Zelda, The - Ocarina of Time (USA)"),
            "Legend of Zelda, The - Ocarina of Time",
            "the comma group is mid-title here, so nothing to restore"
        );
        assert_eq!(clean_game_title("Legend of Zelda, The (USA)"), "The Legend of Zelda");
        assert_eq!(clean_game_title("Bug's Life, A (USA)"), "A Bug's Life");
    }

    #[test]
    fn lookup_prefers_the_serial_derived_region_over_the_recorded_one() {
        let query = SearchQuery::new("Final Fantasy VII (USA)", MediaItemType::Game)
            .with_system(Some("ps1".to_string()))
            .with_game_id(Some("SCUS_941.63".to_string()))
            .with_region(Some("Europe".to_string()));

        let lookup = GameLookup::from_query(&query);

        assert_eq!(lookup.title, "Final Fantasy VII");
        assert_eq!(lookup.game_id.as_deref(), Some("SCUS-94163"));
        assert_eq!(lookup.system, Some(GameSystem::Ps1));
        assert_eq!(
            lookup.region,
            Some(GameRegion::Usa),
            "the serial is authoritative; the recorded free-text region is the fallback"
        );
    }

    #[test]
    fn lookup_falls_back_to_the_recorded_region_when_there_is_no_serial() {
        let query = SearchQuery::new("Super Mario World", MediaItemType::Game)
            .with_system(Some("snes".to_string()))
            .with_region(Some("Japan".to_string()));

        let lookup = GameLookup::from_query(&query);

        assert_eq!(lookup.game_id, None);
        assert_eq!(lookup.region, Some(GameRegion::Japan));
    }

    #[test]
    fn empty_game_facts_are_reported_as_empty() {
        assert!(GameFacts::default().is_empty());
        assert!(!GameFacts {
            players: Some(2),
            game_modes: vec![],
        }
        .is_empty());
    }
}
