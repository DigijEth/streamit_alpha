//! Provider-facing, pre-normalization shapes.
//!
//! `NormalizedMediaMetadata` here is deliberately **internal to this
//! crate**, distinct from `api_types::NormalizedMediaMetadata` (the wire
//! shape the server round-trips through `provider_matches.normalized_payload`
//! JSON for the frontend). This one is what a `MetadataProvider` impl builds
//! directly out of a provider's response, before anything about storage or
//! the wire format is decided; [`crate::apply::apply_metadata_to_storage`]
//! is what turns it into `metadata_field_values` rows.

use api_types::{ArtworkType, MediaItemType};
use serde::{Deserialize, Serialize};

pub use api_types::{Rating, RatingSource};

/// What a provider is asked to search for. Provider-facing — not an API DTO.
///
/// The `game_id`/`system`/`region` fields are only ever populated for
/// [`MediaItemType::Game`] and are ignored by every film/TV provider. They
/// are plain `Option<String>` rather than typed enums so this crate stays
/// independent of the ROM wire enums in `api-types`: a caller passes the
/// snake_case token its own enum serialises to, and
/// [`crate::game::GameSystem::parse`] accepts that plus every other
/// spelling scanners emit. They are set through the builder methods below
/// (never by struct literal), so adding them broke no existing caller.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub title: String,
    pub year: Option<i32>,
    pub item_type: MediaItemType,
    /// Console-assigned id where identification produced one — a Sony
    /// serial (`SCUS-94163`) or a GameCube/Wii disc id (`GALE01`). Either
    /// spelling of a Sony serial is fine; it is folded on the way in.
    pub game_id: Option<String>,
    /// Console token, e.g. `"ps1"`, `"snes"`, `"game_boy_advance"`.
    pub system: Option<String>,
    /// Release region as the scan recorded it, used only where `game_id`
    /// doesn't already settle the question.
    pub region: Option<String>,
}

impl SearchQuery {
    pub fn new(title: impl Into<String>, item_type: MediaItemType) -> Self {
        Self {
            title: title.into(),
            year: None,
            item_type,
            game_id: None,
            system: None,
            region: None,
        }
    }

    pub fn with_year(mut self, year: Option<i32>) -> Self {
        self.year = year;
        self
    }

    pub fn with_game_id(mut self, game_id: Option<String>) -> Self {
        self.game_id = game_id;
        self
    }

    pub fn with_system(mut self, system: Option<String>) -> Self {
        self.system = system;
        self
    }

    pub fn with_region(mut self, region: Option<String>) -> Self {
        self.region = region;
        self
    }
}

/// The shared shape every `MetadataProvider` maps its response into per
/// PHASE1_DESIGN.md's "Metadata plugin contract": title, overview, year,
/// runtime, cast/crew, genres, artwork URLs, external ID cross-refs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedMediaMetadata {
    /// `metadata_sources.key` of the provider that produced this result
    /// (e.g. `"tmdb"`).
    pub source_key: String,
    /// This result's id in the provider's own namespace.
    pub external_id: String,
    pub item_type: MediaItemType,

    pub title: String,
    pub original_title: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,

    pub genres: Vec<String>,
    /// Cast and crew, merged into one list distinguished by [`PersonRole`]
    /// — mirrors how most provider APIs return a single credits payload.
    pub people: Vec<Person>,
    pub artwork: Vec<Artwork>,
    /// Cross-references to *other* providers' ids for the same title (e.g.
    /// a TMDB result's known IMDB id), not this result's own identity.
    pub external_ids: Vec<ExternalId>,
    /// Scores this provider knows about. Usually its own; OMDb additionally
    /// republishes Rotten Tomatoes and Metacritic, which is the only route
    /// those reach this crate by.
    #[allow(clippy::struct_field_names)]
    pub ratings: Vec<Rating>,
}

impl NormalizedMediaMetadata {
    pub fn cast(&self) -> impl Iterator<Item = &Person> {
        self.people
            .iter()
            .filter(|p| matches!(p.role, PersonRole::Cast { .. }))
    }

    pub fn crew(&self) -> impl Iterator<Item = &Person> {
        self.people
            .iter()
            .filter(|p| matches!(p.role, PersonRole::Crew { .. }))
    }

    pub fn artwork_of(&self, image_type: ArtworkType) -> impl Iterator<Item = &Artwork> {
        self.artwork.iter().filter(move |a| a.image_type == image_type)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub role: PersonRole,
    pub profile_image_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersonRole {
    Cast {
        character: Option<String>,
        order: Option<i32>,
    },
    Crew {
        job: String,
        department: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artwork {
    pub image_type: ArtworkType,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalId {
    pub source_key: String,
    pub external_id: String,
}

#[cfg(test)]
mod rating_tests {
    use super::*;

    /// The three shapes OMDb actually publishes.
    #[test]
    fn the_published_score_formats_all_normalise_to_a_percentage() {
        let rt = Rating::parse("Rotten Tomatoes", "65%").expect("a percentage");
        assert_eq!(rt.source, RatingSource::RottenTomatoes);
        assert_eq!(rt.percent, 65.0);
        assert_eq!(rt.display, "65%");

        let imdb = Rating::parse("Internet Movie Database", "7.4/10").expect("out of ten");
        assert_eq!(imdb.source, RatingSource::Imdb);
        assert!((imdb.percent - 74.0).abs() < 0.01);

        let mc = Rating::parse("Metacritic", "67/100").expect("out of a hundred");
        assert_eq!(mc.source, RatingSource::Metacritic);
        assert_eq!(mc.percent, 67.0);
    }

    /// A wrong score is worse than a missing one, so anything unreadable is
    /// dropped rather than guessed at.
    #[test]
    fn an_unreadable_score_is_dropped_rather_than_guessed() {
        assert!(Rating::parse("Rotten Tomatoes", "N/A").is_none());
        assert!(Rating::parse("Metacritic", "").is_none());
        assert!(Rating::parse("IMDb", "7.4 out of 10").is_none());
        // A denominator of zero must not divide.
        assert!(Rating::parse("IMDb", "7/0").is_none());
        // Out of range is refused.
        assert!(Rating::parse("Rotten Tomatoes", "140%").is_none());
    }

    /// Providers spell the same critic differently; they must share a bucket.
    #[test]
    fn source_names_from_different_providers_fold_together() {
        assert_eq!(RatingSource::parse("Rotten Tomatoes"), RatingSource::RottenTomatoes);
        assert_eq!(RatingSource::parse("rottentomatoes"), RatingSource::RottenTomatoes);
        assert_eq!(RatingSource::parse("The Movie DB"), RatingSource::Tmdb);
        assert_eq!(RatingSource::parse("Letterboxd"), RatingSource::Other("Letterboxd".to_string()));
    }
}
