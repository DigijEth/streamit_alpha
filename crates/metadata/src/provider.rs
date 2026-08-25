//! The `MetadataProvider` trait, exactly as specified in
//! PHASE1_DESIGN.md's "Metadata plugin contract".

use api_types::MediaItemType;
use async_trait::async_trait;

use crate::error::Result;
use crate::game::GameFacts;
use crate::types::{NormalizedMediaMetadata, SearchQuery};

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    /// `metadata_sources.key` this provider registers under (e.g. `"tmdb"`).
    fn key(&self) -> &'static str;

    /// Whether this provider can be queried for the given item type.
    fn supports(&self, item_type: MediaItemType) -> bool;

    /// Whether this provider has everything it needs to answer a request.
    ///
    /// A provider missing its API key is constructed and registered like any
    /// other — keys can be added while the server runs — but every call it
    /// receives fails. Offering it in a picker is offering a button that
    /// cannot work, so a UI needs to ask this first. Providers needing no
    /// credentials are always configured, which is the default here.
    fn is_configured(&self) -> bool {
        true
    }

    /// Whether [`MetadataProvider::search`] is actually implemented.
    ///
    /// Separate from [`MetadataProvider::is_configured`]: a provider can be
    /// fully credentialled and still have no search, which is a permanent
    /// property rather than something the operator can fix by pasting a key.
    /// Listing such a provider in a "search with" picker produces a dead
    /// control no amount of configuration will revive.
    fn can_search(&self) -> bool {
        true
    }

    /// Auto-match / manual-search: returns every reasonable candidate,
    /// unranked (confidence scoring is centralized — see
    /// [`crate::confidence`] — not the provider's job).
    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>>;

    /// Resolves one specific provider id to its full normalized record
    /// (used when a candidate is selected/re-applied).
    async fn fetch(
        &self,
        external_id: &str,
        item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata>;

    /// Game-only facts [`NormalizedMediaMetadata`] has no field for —
    /// currently player count and game modes. See
    /// [`crate::game`]'s module comment for why they are fetched
    /// separately instead of widening the normalized shape.
    ///
    /// Defaulted to "nothing to add" so film/TV providers need no
    /// awareness of games at all, and so a caller holding an
    /// `Arc<dyn MetadataProvider>` can call this on any provider without
    /// first asking which one it has. A provider that does answer is
    /// expected to be given an `external_id` from its own namespace, the
    /// same one [`Self::fetch`] takes.
    async fn game_facts(&self, _external_id: &str) -> Result<GameFacts> {
        Ok(GameFacts::default())
    }
}
