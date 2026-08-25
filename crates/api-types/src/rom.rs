//! ROM library wire DTOs — `/api/v1/roms`.
//!
//! A ROM library is a media library like any other, but what a client needs
//! from it is different enough to justify its own surface rather than
//! reusing [`crate::media_item::MediaItem`]: an emulator front-end wants the
//! system, the publisher's own game identifier, and a hash it can cache the
//! image by, and it does not want seasons, episodes, or codec probe data.
//!
//! # `content_hash` is a cache key, not a checksum service
//!
//! It is computed once, when the library is scanned, and stored. A client is
//! expected to treat it as the identity of the bytes it already has on disk:
//! same hash, same file, no re-download. That is the whole reason it is on
//! the summary rather than behind an endpoint of its own — a disc image runs
//! to tens of gigabytes, and re-reading one per request to answer "has this
//! changed?" would cost more than sending the file.
//!
//! # Saves are opaque
//!
//! Battery saves and save states are raw bytes on this wire and raw bytes on
//! the server's disk. Their formats belong to the emulator core that wrote
//! them, differ per core, and change between core versions, so nothing here
//! parses, validates, or converts them. They are therefore not DTOs at all —
//! the only save-related type in this module is the *listing* of which state
//! slots exist ([`SaveStateSummary`]).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::OffsetDateTime;
use uuid::Uuid;

/// One ROM as it appears in a library listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomSummary {
    pub id: Uuid,
    /// The real game title where the file could be identified, otherwise a
    /// cleaned-up form of the filename. Never empty, so a client always has
    /// something to render.
    pub title: String,
    pub system: RomSystem,
    /// The identifier the publisher wrote into the media: a PlayStation
    /// serial (`"SCUS-94163"`), a GameCube/Wii disc id (`"GALE01"`). This is
    /// what per-game emulator databases are keyed on — PCSX2 indexes its
    /// fixes by serial, Dolphin names its per-game INI files after the disc
    /// id — so a client that has it can reach those, and one that does not
    /// simply runs with core defaults.
    pub game_id: Option<String>,
    pub region: Option<String>,
    pub size_bytes: i64,
    /// Stable content hash of the image, computed at scan time. See this
    /// module's doc comment.
    pub content_hash: String,
    /// Genres from whichever game metadata provider matched this title, so a
    /// games library can be browsed by genre as well as by system. Empty
    /// until something matches it, which is the ordinary state for a ROM no
    /// database recognises.
    #[serde(default)]
    pub genres: Vec<String>,
    /// `false` when nothing but the filename was available — homebrew,
    /// hacks, prototypes, and region variants no database ever catalogued
    /// all land here, and all of them are still listed and still stream.
    pub identified: bool,
}

/// Everything on [`RomSummary`] plus the fields a detail view shows.
///
/// Every added field is optional because identification is allowed to come
/// up empty: an unidentified ROM still has a detail page, it just has less
/// on it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomDetail {
    pub summary: RomSummary,
    /// A display-only hint at where the file sits in the library — never a
    /// path a client can open. Clients read ROMs over
    /// `GET /api/v1/roms/{id}/file`, which is the only path that works when
    /// the client is on a different machine than the server, i.e. the normal
    /// case.
    pub path_hint: Option<String>,
    pub players: Option<i32>,
    pub release_year: Option<i32>,
    pub description: Option<String>,
    pub box_art_url: Option<String>,
}

/// The systems a ROM library can hold.
///
/// `Other` carries the system's name as text so a library type this build has
/// no variant for is still displayable rather than being dropped from the
/// listing.
///
/// # Wire form
///
/// A single lowercase string (`"snes"`, `"ps1"`, `"game_boy_advance"`), not a
/// tagged object, and any string this build does not recognise deserializes
/// into `Other` instead of failing. Both halves matter: a client built
/// against an older revision of this crate must keep working against a newer
/// server that has learned a new system, showing it as an unfamiliar name
/// rather than failing to parse the entire library listing over one entry.
///
/// The one consequence to be aware of is that `Other("snes")` round-trips
/// back as `Snes`. That is the intended reading — `Other` exists for systems
/// with no variant, not as a second spelling of one that has a variant.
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
    /// This system's wire token. Stable — it is persisted server-side and
    /// compared by clients, so these strings are not free to change.
    pub fn as_wire(&self) -> &str {
        match self {
            RomSystem::Nes => "nes",
            RomSystem::Snes => "snes",
            RomSystem::N64 => "n64",
            RomSystem::GameBoy => "game_boy",
            RomSystem::GameBoyColor => "game_boy_color",
            RomSystem::GameBoyAdvance => "game_boy_advance",
            RomSystem::Nintendo64 => "nintendo64",
            RomSystem::GameCube => "gamecube",
            RomSystem::Wii => "wii",
            RomSystem::Ps1 => "ps1",
            RomSystem::Ps2 => "ps2",
            RomSystem::Psp => "psp",
            RomSystem::Genesis => "genesis",
            RomSystem::MasterSystem => "master_system",
            RomSystem::Saturn => "saturn",
            RomSystem::Dreamcast => "dreamcast",
            RomSystem::Atari2600 => "atari2600",
            RomSystem::Other(name) => name,
        }
    }

    /// Parses a wire token. Never fails: an unrecognised token becomes
    /// [`RomSystem::Other`], per this type's doc comment.
    pub fn from_wire(token: &str) -> Self {
        match token {
            "nes" => RomSystem::Nes,
            "snes" => RomSystem::Snes,
            "n64" => RomSystem::N64,
            "game_boy" => RomSystem::GameBoy,
            "game_boy_color" => RomSystem::GameBoyColor,
            "game_boy_advance" => RomSystem::GameBoyAdvance,
            "nintendo64" => RomSystem::Nintendo64,
            "gamecube" => RomSystem::GameCube,
            "wii" => RomSystem::Wii,
            "ps1" => RomSystem::Ps1,
            "ps2" => RomSystem::Ps2,
            "psp" => RomSystem::Psp,
            "genesis" => RomSystem::Genesis,
            "master_system" => RomSystem::MasterSystem,
            "saturn" => RomSystem::Saturn,
            "dreamcast" => RomSystem::Dreamcast,
            "atari2600" => RomSystem::Atari2600,
            other => RomSystem::Other(other.to_string()),
        }
    }
}

impl std::fmt::Display for RomSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_wire())
    }
}

impl Serialize for RomSystem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire())
    }
}

impl<'de> Deserialize<'de> for RomSystem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let token = String::deserialize(deserializer)?;
        Ok(RomSystem::from_wire(&token))
    }
}

/// One occupied save-state slot.
///
/// There is no `id` because a slot *is* the identity: writing slot 3 replaces
/// slot 3, which is how every emulator front-end's slot UI already behaves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveStateSummary {
    pub slot: i32,
    /// When the slot's current contents were written. A slot is replaced
    /// wholesale on write, so "created" and "last written" are the same
    /// instant.
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub size_bytes: i64,
}

/// `GET /api/v1/roms?library_id=...`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomListResponse {
    pub roms: Vec<RomSummary>,
}

/// `GET /api/v1/roms/{id}/states`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveStateListResponse {
    pub states: Vec<SaveStateSummary>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_system_round_trips_as_a_bare_string() {
        let json = serde_json::to_string(&RomSystem::GameBoyAdvance).unwrap();
        assert_eq!(json, "\"game_boy_advance\"");
        assert_eq!(
            serde_json::from_str::<RomSystem>(&json).unwrap(),
            RomSystem::GameBoyAdvance
        );
    }

    #[test]
    fn unknown_system_deserializes_into_other_rather_than_failing() {
        let parsed: RomSystem = serde_json::from_str("\"neo_geo\"").unwrap();
        assert_eq!(parsed, RomSystem::Other("neo_geo".to_string()));
        assert_eq!(serde_json::to_string(&parsed).unwrap(), "\"neo_geo\"");
    }

    #[test]
    fn summary_round_trips() {
        let summary = RomSummary {
            id: Uuid::nil(),
            title: "Final Fantasy VII".to_string(),
            system: RomSystem::Ps1,
            game_id: Some("SCUS-94163".to_string()),
            region: Some("USA".to_string()),
            size_bytes: 736_249_856,
            content_hash: "abc123".to_string(),
            identified: true,
        };
        let json = serde_json::to_string(&summary).unwrap();
        let back: RomSummary = serde_json::from_str(&json).unwrap();
        assert_eq!(back.system, RomSystem::Ps1);
        assert_eq!(back.game_id.as_deref(), Some("SCUS-94163"));
        assert!(back.identified);
    }
}
