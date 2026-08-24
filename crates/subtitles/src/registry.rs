use std::collections::HashMap;
use std::sync::Arc;

use api_types::{SubtitleCandidate, SubtitleQuery};

use crate::error::{Result, SubtitlesError};
use crate::provider::SubtitleProvider;

/// Compile-time trait-object registry of subtitle providers, analogous to
/// the one `metadata` uses for `MetadataProvider` — per PHASE1_DESIGN.md
/// decision #10 ("Plugin system: compile-time trait-object registry, not
/// WASM/dynamic loading").
#[derive(Default, Clone)]
pub struct SubtitleProviderRegistry {
    providers: HashMap<&'static str, Arc<dyn SubtitleProvider>>,
}

impl SubtitleProviderRegistry {
    pub fn new() -> Self {
        Self {
            providers: HashMap::new(),
        }
    }

    /// Registers a provider under its own `key()`. Registering a second
    /// provider with the same key replaces the first, mirroring
    /// `HashMap::insert` semantics (last one wins).
    pub fn register(&mut self, provider: Arc<dyn SubtitleProvider>) {
        self.providers.insert(provider.key(), provider);
    }

    pub fn get(&self, key: &str) -> Option<Arc<dyn SubtitleProvider>> {
        self.providers.get(key).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// All registered provider keys, in unspecified order.
    pub fn keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.providers.keys().copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn SubtitleProvider>> {
        self.providers.values()
    }

    /// Runs `search` against one specific registered provider.
    pub async fn search(
        &self,
        provider_key: &str,
        query: SubtitleQuery,
    ) -> Result<Vec<SubtitleCandidate>> {
        let provider = self
            .get(provider_key)
            .ok_or_else(|| SubtitlesError::UnknownProvider(provider_key.to_owned()))?;
        provider.search(query).await
    }

    /// Fans the same query out to every registered provider, returning each
    /// provider's outcome individually rather than short-circuiting on the
    /// first error — one misbehaving/unconfigured provider (e.g. missing
    /// API key) shouldn't hide results from the others. Providers are
    /// queried concurrently (each is an independent network call) rather
    /// than one at a time.
    pub async fn search_all(
        &self,
        query: SubtitleQuery,
    ) -> Vec<(&'static str, Result<Vec<SubtitleCandidate>>)> {
        let futures = self.providers.values().map(|provider| {
            let query = query.clone();
            async move { (provider.key(), provider.search(query).await) }
        });
        futures::future::join_all(futures).await
    }

    /// Downloads a candidate via the provider it came from
    /// (`candidate.provider_key`), erroring out if that provider isn't
    /// registered or if the candidate belongs to a different provider than
    /// the one requested.
    pub async fn download(
        &self,
        candidate: &SubtitleCandidate,
    ) -> Result<api_types::SubtitleFile> {
        let provider = self.get(&candidate.provider_key).ok_or_else(|| {
            SubtitlesError::UnknownProvider(candidate.provider_key.clone())
        })?;
        if provider.key() != candidate.provider_key {
            return Err(SubtitlesError::ProviderMismatch {
                expected: provider.key(),
                actual: candidate.provider_key.clone(),
            });
        }
        provider.download(candidate).await
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use api_types::{MediaItemType, SubtitleFile};

    /// Minimal in-memory [`SubtitleProvider`] for exercising the registry
    /// without any network I/O: `search` either returns a fixed set of
    /// candidates or a fixed error, and `download` echoes back a
    /// [`SubtitleFile`] tagged with this provider's key.
    struct MockProvider {
        key: &'static str,
        candidates: Vec<SubtitleCandidate>,
        fail_search: bool,
    }

    impl MockProvider {
        fn ok(key: &'static str, candidates: Vec<SubtitleCandidate>) -> Arc<Self> {
            Arc::new(Self {
                key,
                candidates,
                fail_search: false,
            })
        }

        fn failing(key: &'static str) -> Arc<Self> {
            Arc::new(Self {
                key,
                candidates: Vec::new(),
                fail_search: true,
            })
        }
    }

    #[async_trait::async_trait]
    impl SubtitleProvider for MockProvider {
        fn key(&self) -> &'static str {
            self.key
        }

        async fn search(&self, _query: SubtitleQuery) -> Result<Vec<SubtitleCandidate>> {
            if self.fail_search {
                Err(SubtitlesError::Provider {
                    provider: self.key,
                    message: "mock provider configured to fail".to_owned(),
                })
            } else {
                Ok(self.candidates.clone())
            }
        }

        async fn download(&self, candidate: &SubtitleCandidate) -> Result<SubtitleFile> {
            Ok(SubtitleFile {
                provider_key: self.key.to_owned(),
                provider_external_id: candidate.provider_external_id.clone(),
                language: candidate.language.clone(),
                is_forced: candidate.is_forced,
                is_sdh: candidate.is_sdh,
                format: candidate.format.clone().unwrap_or_else(|| "srt".to_owned()),
                download_hash: "deadbeef".to_owned(),
                file_path: format!("/tmp/{}.srt", candidate.provider_external_id),
                file_size_bytes: 42,
            })
        }
    }

    fn sample_query() -> SubtitleQuery {
        SubtitleQuery {
            media_item_id: Uuid::new_v4(),
            item_type: MediaItemType::Movie,
            title: "Test Movie".to_owned(),
            year: Some(2020),
            season_number: None,
            episode_number: None,
            imdb_id: None,
            languages: vec!["en".to_owned()],
            file_name: None,
        }
    }

    fn sample_candidate(provider_key: &str, external_id: &str) -> SubtitleCandidate {
        SubtitleCandidate {
            provider_key: provider_key.to_owned(),
            provider_external_id: external_id.to_owned(),
            language: "en".to_owned(),
            is_forced: false,
            is_sdh: false,
            format: Some("srt".to_owned()),
            download_hash: None,
            release_name: None,
            download_count: None,
            rating: None,
        }
    }

    #[test]
    fn new_registry_is_empty() {
        let registry = SubtitleProviderRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.get("opensubtitles").is_none());
    }

    #[test]
    fn register_then_get_by_key_round_trips() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok("alpha", vec![]));
        registry.register(MockProvider::ok("beta", vec![]));

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());

        let alpha = registry.get("alpha").expect("alpha should be registered");
        assert_eq!(alpha.key(), "alpha");

        let beta = registry.get("beta").expect("beta should be registered");
        assert_eq!(beta.key(), "beta");

        let mut keys: Vec<&'static str> = registry.keys().collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["alpha", "beta"]);
    }

    #[test]
    fn get_unregistered_key_returns_none() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok("alpha", vec![]));

        assert!(registry.get("does-not-exist").is_none());
    }

    #[test]
    fn registering_same_key_twice_replaces_first() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok(
            "opensubtitles",
            vec![sample_candidate("opensubtitles", "first")],
        ));
        registry.register(MockProvider::ok(
            "opensubtitles",
            vec![sample_candidate("opensubtitles", "second")],
        ));

        assert_eq!(registry.len(), 1, "second registration should replace, not add");
        let provider = registry.get("opensubtitles").unwrap();
        // No public accessor for the candidates on the trait object, so go
        // through search() to observe which one is actually installed.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let results = rt.block_on(provider.search(sample_query())).unwrap();
        assert_eq!(results[0].provider_external_id, "second");
    }

    #[tokio::test]
    async fn search_by_key_delegates_to_registered_provider() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok(
            "opensubtitles",
            vec![sample_candidate("opensubtitles", "123")],
        ));

        let results = registry
            .search("opensubtitles", sample_query())
            .await
            .expect("search should succeed");

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].provider_external_id, "123");
    }

    #[tokio::test]
    async fn search_unknown_provider_key_errors() {
        let registry = SubtitleProviderRegistry::new();

        let err = registry
            .search("nope", sample_query())
            .await
            .expect_err("unregistered key should error");

        match err {
            SubtitlesError::UnknownProvider(key) => assert_eq!(key, "nope"),
            other => panic!("expected UnknownProvider, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn search_all_reports_each_providers_outcome_independently() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok(
            "good",
            vec![sample_candidate("good", "1")],
        ));
        registry.register(MockProvider::failing("bad"));

        let mut results = registry.search_all(sample_query()).await;
        results.sort_by_key(|(key, _)| *key);

        assert_eq!(results.len(), 2);

        let (bad_key, bad_result) = &results[0];
        assert_eq!(*bad_key, "bad");
        assert!(bad_result.is_err(), "failing provider should surface its error");

        let (good_key, good_result) = &results[1];
        assert_eq!(*good_key, "good");
        let good_candidates = good_result.as_ref().expect("good provider should succeed");
        assert_eq!(good_candidates.len(), 1);

        // One provider failing must not hide the other's results.
        assert!(good_result.is_ok());
    }

    #[tokio::test]
    async fn download_unknown_provider_key_errors() {
        let registry = SubtitleProviderRegistry::new();
        let candidate = sample_candidate("ghost", "1");

        let err = registry
            .download(&candidate)
            .await
            .expect_err("unregistered provider_key should error");

        match err {
            SubtitlesError::UnknownProvider(key) => assert_eq!(key, "ghost"),
            other => panic!("expected UnknownProvider, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn download_delegates_to_the_owning_provider() {
        let mut registry = SubtitleProviderRegistry::new();
        registry.register(MockProvider::ok("opensubtitles", vec![]));
        let candidate = sample_candidate("opensubtitles", "999");

        let file = registry
            .download(&candidate)
            .await
            .expect("download should succeed");

        assert_eq!(file.provider_key, "opensubtitles");
        assert_eq!(file.provider_external_id, "999");
    }
}
