//! Real, live-network proof that TVmaze is wired as a genuine, registered
//! `MetadataProvider` — not a stub. Builds the registry through the exact
//! same production path `crates/server/src/main.rs` uses at startup
//! (`plugin_api::providers::build_provider_state`, backed by a fresh
//! in-memory SQLite `StreamitStorage` and a default `AppConfig`), fetches
//! the "tvmaze" provider back out of that registry by key (exactly what
//! `ProviderRegistry::get` is for — see `metadata::registry`'s doc comment),
//! and calls `search()` against the real `https://api.tvmaze.com` endpoint
//! for a well-known show ("Arrow"). No mocking, no fixture JSON: this test
//! fails if TVmaze's real API is unreachable or its response shape ever
//! stops matching what `TvmazeProvider::search` expects.
//!
//! Requires outbound internet access to api.tvmaze.com.

use api_types::MediaItemType;
use config::AppConfig;
use metadata::SearchQuery;
use plugin_api::providers::build_provider_state;
use storage::StreamitStorage;

#[tokio::test]
async fn tvmaze_search_for_arrow_returns_real_results_via_the_registered_provider() {
    // Fresh in-memory DB, migrated exactly like server startup — nothing
    // hand-rolled about provider construction here.
    let storage = StreamitStorage::connect("sqlite::memory:")
        .await
        .expect("connect to in-memory sqlite");
    storage.migrate().await.expect("run migrations");

    let config = AppConfig::default();

    // The exact function `crates/server/src/main.rs` calls at startup to
    // build every provider registry (metadata + subtitle) plus the
    // YouTube/Twitch services. TVmaze needs no credential (see
    // `metadata::providers::tvmaze`'s module doc comment) so it's included
    // and enabled with nothing configured, just like in production.
    let provider_state = build_provider_state(&storage, &config, std::env::temp_dir().as_path(), None).await;

    let tvmaze = provider_state
        .metadata_registry
        .get("tvmaze")
        .expect("tvmaze must be registered by build_provider_state, same as production startup");
    assert_eq!(tvmaze.key(), "tvmaze");
    assert!(tvmaze.supports(MediaItemType::Show));

    // Real network call — no fixture, no mock.
    let query = SearchQuery::new("Arrow", MediaItemType::Show);
    let results = tvmaze
        .search(&query)
        .await
        .expect("live search against api.tvmaze.com must succeed");

    assert!(!results.is_empty(), "expected at least one real result for 'Arrow'");

    let arrow = results
        .iter()
        .find(|r| r.title.eq_ignore_ascii_case("Arrow"))
        .expect("expected an exact-title 'Arrow' match among the real results");

    println!("=== REAL TVmaze search('Arrow') result (via registry.get(\"tvmaze\")) ===");
    println!("source_key:   {}", arrow.source_key);
    println!("external_id:  {}", arrow.external_id);
    println!("title:        {}", arrow.title);
    println!("year:         {:?}", arrow.year);
    println!("runtime_min:  {:?}", arrow.runtime_minutes);
    println!("genres:       {:?}", arrow.genres);
    println!("overview:     {:?}", arrow.overview.as_deref().map(|s| &s[..s.len().min(120)]));
    println!("artwork:      {:?}", arrow.artwork.first().map(|a| &a.url));
    println!("external_ids: {:?}", arrow.external_ids);

    assert_eq!(arrow.source_key, "tvmaze");
    assert_eq!(arrow.item_type, MediaItemType::Show);
    // TVmaze's real show id for Arrow is 4 (stable, documented on tvmaze.com/shows/4/arrow).
    assert_eq!(arrow.external_id, "4", "TVmaze's real, stable show id for Arrow");
    assert_eq!(arrow.year, Some(2012), "Arrow premiered in 2012");
    assert!(arrow.overview.as_ref().is_some_and(|o| !o.is_empty()), "real overview text expected");
    assert!(!arrow.genres.is_empty(), "real genre list expected");

    // Also fetch the full detail record by id (second real network call) to
    // prove `fetch()` (not just `search()`) is wired to the real API too,
    // and pull embedded episodes back out.
    let detail = tvmaze
        .fetch(&arrow.external_id, MediaItemType::Show)
        .await
        .expect("live fetch of Arrow's detail record must succeed");
    println!("=== REAL TVmaze fetch(\"4\") detail ===");
    println!("title:       {}", detail.title);
    println!("runtime_min: {:?}", detail.runtime_minutes);
    println!("cast (n):    {}", detail.people.len());
    if let Some(first_cast) = detail.people.first() {
        println!("first cast:  {}", first_cast.name);
    }
    assert_eq!(detail.title, "Arrow");
    assert!(!detail.people.is_empty(), "expected real embedded cast data from ?embed[]=cast");
}
