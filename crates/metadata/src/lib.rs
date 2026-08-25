//! `MetadataProvider` trait + registry + TMDB/OMDb/TVmaze/TUIMDB/IGDB/
//! libretro-thumbnails (real) and TVDB (stub) implementations + centralized
//! confidence scoring, per PHASE1_DESIGN.md's "Metadata plugin contract"
//! and "Correction workflow".
//!
//! [`NormalizedMediaMetadata`] and its related shapes ([`Person`],
//! [`Artwork`], ...) are internal to this crate — the provider-facing,
//! pre-normalization form a `MetadataProvider` impl builds directly. They
//! are intentionally a different type from `api_types::NormalizedMediaMetadata`
//! (the wire shape used once a candidate is persisted and read back for the
//! frontend); [`apply::apply_metadata_to_storage`] is the seam between the
//! two worlds.

pub mod apply;
pub mod confidence;
pub mod error;
pub mod game;
pub mod provider;
pub mod providers;
pub mod registry;
pub mod types;

pub use apply::{apply_game_facts_to_storage, apply_metadata_to_storage};
pub use confidence::{classify_confidence, score_candidate, MatchDecision, CONFIDENCE_AUTO_APPLY_THRESHOLD, CONFIDENCE_REVIEW_THRESHOLD};
pub use error::{MetadataError, Result};
pub use game::{clean_game_title, GameFacts, GameLookup, GameRegion, GameSystem};
pub use provider::MetadataProvider;
pub use providers::{
    IgdbProvider, LibretroThumbnailsProvider, OmdbProvider, TmdbProvider, TuimdbProvider,
    TvdbProvider, TvmazeProvider,
};
pub use registry::ProviderRegistry;
pub use types::{Artwork, ExternalId, NormalizedMediaMetadata, Person, PersonRole, SearchQuery};
