//! TVDB stub. Real implementation deliberately deferred rather than
//! guessed at:
//!
//! // TODO: TVDB's v4 API needs a login exchange (POST /login with
//! // {apikey, pin} -> short-lived JWT, then `Authorization: Bearer <token>`
//! // on every subsequent call, with refresh-before-expiry handling) plus a
//! // separate response shape per endpoint (`/search`, `/movies/{id}/extended`,
//! // `/series/{id}/extended`, episode-level lookups nested under a series) —
//! // enough unknowns (subscription tier gating some fields, the exact
//! // extended-record JSON shape) that it needs real research against a live
//! // account rather than a guess. TMDB/OMDb cover Phase 1's "TMDB first,
//! // TVDB/OMDb as configurable fallbacks" priority (decision #7) without
//! // this, so it's not blocking.
//!
//! Registered like a real provider (`key()` = `"tvdb"`, `supports()` scoped
//! to TV-shaped item types) so the registry/priority wiring around it can
//! be built and tested now; `search`/`fetch` return
//! [`MetadataError::NotImplemented`] until the real HTTP implementation
//! lands.

use async_trait::async_trait;

use api_types::MediaItemType;

use crate::error::{MetadataError, Result};
use crate::provider::MetadataProvider;
use crate::types::{NormalizedMediaMetadata, SearchQuery};

const PROVIDER_KEY: &str = "tvdb";

#[derive(Default)]
pub struct TvdbProvider;

impl TvdbProvider {
    pub fn from_env() -> Self {
        Self
    }
}

#[async_trait]
impl MetadataProvider for TvdbProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    /// No search implementation exists yet, so this provider must never
    /// be offered in a "search with" picker: every attempt returns
    /// "tvdb search is not implemented yet".
    fn can_search(&self) -> bool {
        false
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        matches!(
            item_type,
            MediaItemType::Show | MediaItemType::Season | MediaItemType::Episode
        )
    }

    async fn search(&self, _query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        // TODO: see module doc — needs the TVDB v4 login/token flow.
        Err(MetadataError::NotImplemented("tvdb search"))
    }

    async fn fetch(
        &self,
        _external_id: &str,
        _item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata> {
        // TODO: see module doc — needs the TVDB v4 login/token flow.
        Err(MetadataError::NotImplemented("tvdb fetch"))
    }
}
