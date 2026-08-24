//! `ProviderRegistry` — the trait-object registry called for by
//! PHASE1_DESIGN.md decision #10 ("compile-time trait-object registry, not
//! WASM/dynamic loading"). Holds every enabled `MetadataProvider`; the
//! correction workflow's auto-match step ("calls every enabled provider's
//! `search()`") goes through this.

use std::sync::Arc;

use api_types::MediaItemType;

use crate::error::Result;
use crate::provider::MetadataProvider;
use crate::types::{NormalizedMediaMetadata, SearchQuery};

#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: Vec<Arc<dyn MetadataProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    pub fn register(&mut self, provider: Arc<dyn MetadataProvider>) {
        self.providers.push(provider);
    }

    pub fn with_provider(mut self, provider: Arc<dyn MetadataProvider>) -> Self {
        self.register(provider);
        self
    }

    /// All registered providers, in registration order (registration order
    /// is the default priority; per-library overrides live in
    /// `library_provider_config` and are applied by the caller, not here).
    pub fn all(&self) -> &[Arc<dyn MetadataProvider>] {
        &self.providers
    }

    pub fn get(&self, key: &str) -> Option<&Arc<dyn MetadataProvider>> {
        self.providers.iter().find(|p| p.key() == key)
    }

    /// Registered providers that support the given item type, in
    /// registration order.
    pub fn supporting(&self, item_type: MediaItemType) -> impl Iterator<Item = &Arc<dyn MetadataProvider>> {
        self.providers.iter().filter(move |p| p.supports(item_type))
    }

    /// Calls `search()` on every registered provider that supports
    /// `query.item_type`, per the correction workflow's auto-match step.
    /// One provider's failure (missing API key, network error, ...) doesn't
    /// abort the others — each result carries its provider key so the
    /// caller can log/report individually. Providers are queried
    /// concurrently (each is an independent network call) rather than one
    /// at a time.
    pub async fn search_all(
        &self,
        query: &SearchQuery,
    ) -> Vec<(&'static str, Result<Vec<NormalizedMediaMetadata>>)> {
        Self::search_selected(query, &self.supporting(query.item_type).cloned().collect::<Vec<_>>()).await
    }

    /// Calls `search()` on exactly `providers` — a caller-selected/ordered
    /// subset (e.g. a library's `library_provider_config` priority order,
    /// per this struct's `all()` doc comment) — instead of "every registered
    /// provider supporting this item type". Same concurrent-`join_all`
    /// shape and per-provider-key result pairing as [`Self::search_all`],
    /// which is now just this called with its own full supporting-provider
    /// list. Not `&self` since the caller-supplied provider slice already
    /// carries everything needed.
    pub async fn search_selected(
        query: &SearchQuery,
        providers: &[Arc<dyn MetadataProvider>],
    ) -> Vec<(&'static str, Result<Vec<NormalizedMediaMetadata>>)> {
        let outcomes = futures::future::join_all(providers.iter().map(|p| p.search(query))).await;
        providers.iter().map(|p| p.key()).zip(outcomes).collect()
    }
}
