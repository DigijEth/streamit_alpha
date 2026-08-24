//! The `MetadataProvider` trait, exactly as specified in
//! PHASE1_DESIGN.md's "Metadata plugin contract".

use api_types::MediaItemType;
use async_trait::async_trait;

use crate::error::Result;
use crate::types::{NormalizedMediaMetadata, SearchQuery};

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    /// `metadata_sources.key` this provider registers under (e.g. `"tmdb"`).
    fn key(&self) -> &'static str;

    /// Whether this provider can be queried for the given item type.
    fn supports(&self, item_type: MediaItemType) -> bool;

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
}
