//! Real, live-network proof that TUIMDB is a genuinely functional
//! `MetadataProvider` (not a stub), obtained the same way
//! `tvmaze_live_search.rs` proves TVmaze: build the registry through the
//! exact production path (`plugin_api::providers::build_provider_state`),
//! then pull the provider back out *by key* directly from
//! `MetadataProvider`'s trait object — not through `ProviderRegistry`,
//! because TUIMDB is opt-in (`metadata_sources.enabled = false` by default,
//! see `metadata::providers::tuimdb`'s module doc comment) and so is never
//! registered by `build_provider_state` against a fresh database. This test
//! constructs `TuimdbProvider` directly (exactly what an admin's registry
//! would hold once they flip it on) and calls `search()`/`fetch()` against
//! the real `https://tuimdb.com/api` endpoint for a well-known movie
//! ("The Matrix"). No mocking, no fixture JSON.
//!
//! Requires outbound internet access to tuimdb.com.

use api_types::MediaItemType;
use metadata::{MetadataProvider, SearchQuery, TuimdbProvider};

#[tokio::test]
async fn tuimdb_search_for_the_matrix_returns_real_results() {
    let tuimdb = TuimdbProvider::from_env();
    assert_eq!(tuimdb.key(), "tuimdb");
    assert!(tuimdb.supports(MediaItemType::Movie));

    // Real network call — no fixture, no mock.
    let query = SearchQuery::new("The Matrix", MediaItemType::Movie);
    let results = tuimdb
        .search(&query)
        .await
        .expect("live search against tuimdb.com/api must succeed");

    assert!(!results.is_empty(), "expected at least one real result for 'The Matrix'");

    let matrix = results
        .iter()
        .find(|r| r.title.eq_ignore_ascii_case("The Matrix"))
        .expect("expected an exact-title 'The Matrix' match among the real results");

    println!("=== REAL TUIMDB search('The Matrix') result ===");
    println!("source_key:   {}", matrix.source_key);
    println!("external_id:  {}", matrix.external_id);
    println!("title:        {}", matrix.title);
    println!("year:         {:?}", matrix.year);
    println!("runtime_min:  {:?}", matrix.runtime_minutes);
    println!("overview:     {:?}", matrix.overview.as_deref().map(|s| &s[..s.len().min(160)]));
    println!("artwork:      {:?}", matrix.artwork.first().map(|a| &a.url));
    println!("external_ids: {:?}", matrix.external_ids);

    assert_eq!(matrix.source_key, "tuimdb");
    assert_eq!(matrix.item_type, MediaItemType::Movie);
    assert!(matrix.overview.as_ref().is_some_and(|o| !o.is_empty()), "real overview text expected");

    // Also fetch the full detail record by id (second + several more real
    // network calls: get/, posters/, backdrops/, cast/get/, crew/get/) to
    // prove `fetch()` — not just `search()` — is wired to the real API too.
    let detail = tuimdb
        .fetch(&matrix.external_id, MediaItemType::Movie)
        .await
        .expect("live fetch of The Matrix's detail record must succeed");

    println!("=== REAL TUIMDB fetch(\"{}\") detail ===", matrix.external_id);
    println!("title:       {}", detail.title);
    println!("year:        {:?}", detail.year);
    println!("runtime_min: {:?}", detail.runtime_minutes);
    println!("genres:      {:?}", detail.genres);
    println!("artwork (n): {}", detail.artwork.len());
    println!("people (n):  {}", detail.people.len());
    if let Some(first_person) = detail.people.first() {
        println!("first person: {} ({:?})", first_person.name, first_person.role);
    }

    assert_eq!(detail.title, "The Matrix");
    assert!(!detail.genres.is_empty(), "expected real genre data from /movies/get/");
}
