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

/// What a provider is asked to search for. Provider-facing — not an API DTO.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub title: String,
    pub year: Option<i32>,
    pub item_type: MediaItemType,
}

impl SearchQuery {
    pub fn new(title: impl Into<String>, item_type: MediaItemType) -> Self {
        Self {
            title: title.into(),
            year: None,
            item_type,
        }
    }

    pub fn with_year(mut self, year: Option<i32>) -> Self {
        self.year = year;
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
