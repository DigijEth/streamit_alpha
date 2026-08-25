//! TVmaze provider — genuinely keyless. Per TVmaze's own API docs
//! (<https://www.tvmaze.com/api>): "We provide a free, fast and clean REST
//! API that's easy to use, returns JSON and conforms to the HATEOAS and HAL
//! principles." No API key, token, or registration of any kind gates the
//! public endpoints this provider calls (`/search/shows`, `/shows/{id}`) —
//! only a per-IP rate limit applies ("at least 20 calls every 10 seconds"),
//! enforced by TVmaze returning HTTP 429, which this provider surfaces like
//! any other non-2xx response via [`MetadataError::Api`]. Unlike
//! TMDB/OMDb/TVDB, there is deliberately no `api_key: Option<String>` field
//! and no [`MetadataError::MissingApiKey`] path here — this provider is
//! always ready to use.
//!
//! TV-only: TVmaze has no movie catalog, so [`TvmazeProvider::supports`]
//! only returns `true` for [`MediaItemType::Show`]. `Season`/`Episode` are
//! `UnsupportedItemType` here for the same reason they are on every other
//! provider in this crate — [`NormalizedMediaMetadata`] has no per-episode
//! field, so season/episode-level lookups aren't this trait's contract yet
//! (that's a media-scanner-level concern, per TMDB's/OMDb's identical
//! comments on their own `search`/`fetch`).
//!
//! [`TvmazeProvider::fetch`] asks for both `embed[]=cast` and
//! `embed[]=episodes` on `/shows/{id}` in one request (TVmaze accepts
//! multiple `embed[]` query params) rather than a second call to
//! `/shows/{id}/episodes`: cast becomes `people`, and since
//! `NormalizedMediaMetadata` has nowhere to hold an episode list, the
//! embedded episodes are used only to backfill `runtime_minutes` (as the
//! average of episode runtimes) on the rare show whose top-level
//! `runtime`/`averageRuntime` are both null.

use async_trait::async_trait;
use serde::Deserialize;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::provider::MetadataProvider;
use crate::types::{Artwork, ExternalId, NormalizedMediaMetadata, Person, PersonRole, SearchQuery};

const PROVIDER_KEY: &str = "tvmaze";
const DEFAULT_BASE_URL: &str = "https://api.tvmaze.com";

pub struct TvmazeProvider {
    client: reqwest::Client,
    base_url: String,
}

impl Default for TvmazeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TvmazeProvider {
    /// No credential resolution needed — see this module's doc comment.
    /// Always succeeds, matching every other provider's "never fails at
    /// construction" contract.
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Named to match `TmdbProvider::from_env`/`OmdbProvider::from_env`/
    /// `TvdbProvider::from_env` even though there's no env var to read —
    /// keeps provider construction call sites (`plugin-api`, tests)
    /// uniform regardless of whether a given provider needs credentials.
    pub fn from_env() -> Self {
        Self::new()
    }

    #[cfg(test)]
    fn with_base_url(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, url: &str, query: &[(&str, &str)]) -> Result<T> {
        let response = self
            .client
            .get(url)
            .query(query)
            .send()
            .await
            .map_err(|source| MetadataError::Http {
                provider: PROVIDER_KEY,
                source,
            })?;

        let status = response.status();
        if !status.is_success() {
            let message = response.text().await.unwrap_or_default();
            return Err(MetadataError::Api {
                provider: PROVIDER_KEY,
                status: status.as_u16(),
                message,
            });
        }

        response.json::<T>().await.map_err(|source| MetadataError::Http {
            provider: PROVIDER_KEY,
            source,
        })
    }
}

#[async_trait]
impl MetadataProvider for TvmazeProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        // TVmaze has no movie catalog at all, and (like every other
        // provider here) no standalone season/episode search — see module
        // doc comment.
        matches!(item_type, MediaItemType::Show)
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        if query.item_type != MediaItemType::Show {
            return Err(MetadataError::UnsupportedItemType);
        }

        let url = format!("{}/search/shows", self.base_url);
        let params = [("q", query.title.as_str())];
        let results: Vec<TvmazeSearchResult> = self.get_json(&url, &params).await?;
        Ok(results.into_iter().map(|r| normalize_show(r.show)).collect())
    }

    async fn fetch(
        &self,
        external_id: &str,
        item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata> {
        if item_type != MediaItemType::Show {
            return Err(MetadataError::UnsupportedItemType);
        }

        let url = format!("{}/shows/{}", self.base_url, external_id);
        // Multiple `embed[]` params in one request — cast for `people`,
        // episodes only as a `runtime_minutes` fallback (see module doc).
        let params = [("embed[]", "cast"), ("embed[]", "episodes")];
        let detail: TvmazeShow = self.get_json(&url, &params).await?;
        Ok(normalize_show(detail))
    }
}

fn parse_year(date: &Option<String>) -> Option<i32> {
    date.as_deref().and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok())
}

/// TVmaze's `summary` field is a snippet of HTML (typically one or more
/// `<p>...</p>` blocks) rather than plain text — this strips tags and
/// collapses the resulting whitespace so `overview` reads like the plain
/// text every other provider returns.
fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn non_empty_summary(summary: Option<String>) -> Option<String> {
    summary.map(|s| strip_html_tags(&s)).filter(|s| !s.is_empty())
}

fn image_url(image: &Option<TvmazeImage>) -> Option<String> {
    image
        .as_ref()
        .and_then(|img| img.original.clone().or_else(|| img.medium.clone()))
}

fn poster_artwork(image: &Option<TvmazeImage>) -> Vec<Artwork> {
    image_url(image)
        .map(|url| Artwork {
            image_type: ArtworkType::Poster,
            url,
            width: None,
            height: None,
        })
        .into_iter()
        .collect()
}

fn external_ids(externals: &Option<TvmazeExternals>) -> Vec<ExternalId> {
    let Some(externals) = externals else {
        return Vec::new();
    };
    let imdb = externals.imdb.clone().map(|id| ExternalId {
        source_key: "imdb".to_string(),
        external_id: id,
    });
    let tvdb = externals.thetvdb.map(|id| ExternalId {
        source_key: "tvdb".to_string(),
        external_id: id.to_string(),
    });
    let tvrage = externals.tvrage.map(|id| ExternalId {
        source_key: "tvrage".to_string(),
        external_id: id.to_string(),
    });
    [imdb, tvdb, tvrage].into_iter().flatten().collect()
}

fn cast_to_people(embedded: &Option<TvmazeEmbedded>) -> Vec<Person> {
    let Some(embedded) = embedded else {
        return Vec::new();
    };
    embedded
        .cast
        .iter()
        .map(|c| Person {
            name: c.person.name.clone(),
            role: PersonRole::Cast {
                character: Some(c.character.name.clone()),
                order: None,
            },
            profile_image_url: image_url(&c.person.image),
        })
        .collect()
}

/// Average of embedded episodes' individual runtimes, used only when the
/// show-level `runtime`/`averageRuntime` are both absent (see module doc).
fn runtime_from_episodes(embedded: &Option<TvmazeEmbedded>) -> Option<i32> {
    let episodes = &embedded.as_ref()?.episodes;
    let runtimes: Vec<i32> = episodes.iter().filter_map(|e| e.runtime).collect();
    if runtimes.is_empty() {
        return None;
    }
    Some((runtimes.iter().sum::<i32>() as f64 / runtimes.len() as f64).round() as i32)
}

fn normalize_show(show: TvmazeShow) -> NormalizedMediaMetadata {
    let runtime_minutes = show
        .runtime
        .or(show.average_runtime)
        .or_else(|| runtime_from_episodes(&show.embedded));

    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: show.id.to_string(),
        item_type: MediaItemType::Show,
        title: show.name,
        original_title: None,
        overview: non_empty_summary(show.summary),
        year: parse_year(&show.premiered),
        runtime_minutes,
        genres: show.genres,
        people: cast_to_people(&show.embedded),
        artwork: poster_artwork(&show.image),
        external_ids: external_ids(&show.externals),
        ratings: Vec::new(),
    }
}

#[derive(Debug, Deserialize)]
struct TvmazeSearchResult {
    show: TvmazeShow,
}

#[derive(Debug, Deserialize)]
struct TvmazeShow {
    id: i64,
    name: String,
    #[serde(default)]
    genres: Vec<String>,
    premiered: Option<String>,
    runtime: Option<i32>,
    #[serde(rename = "averageRuntime")]
    average_runtime: Option<i32>,
    summary: Option<String>,
    image: Option<TvmazeImage>,
    externals: Option<TvmazeExternals>,
    #[serde(rename = "_embedded")]
    embedded: Option<TvmazeEmbedded>,
}

#[derive(Debug, Deserialize)]
struct TvmazeImage {
    medium: Option<String>,
    original: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TvmazeExternals {
    imdb: Option<String>,
    thetvdb: Option<i64>,
    tvrage: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TvmazeEmbedded {
    #[serde(default)]
    cast: Vec<TvmazeCastMember>,
    #[serde(default)]
    episodes: Vec<TvmazeEpisode>,
}

#[derive(Debug, Deserialize)]
struct TvmazeCastMember {
    person: TvmazePerson,
    character: TvmazeCharacter,
}

#[derive(Debug, Deserialize)]
struct TvmazePerson {
    name: String,
    image: Option<TvmazeImage>,
}

#[derive(Debug, Deserialize)]
struct TvmazeCharacter {
    name: String,
}

#[derive(Debug, Deserialize)]
struct TvmazeEpisode {
    runtime: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // A trimmed-down, but real-shaped, fixture of TVmaze's
    // `/search/shows?q=...` response (based on the documented example for
    // "Girls", https://www.tvmaze.com/api). No network access in this test.
    const SEARCH_FIXTURE: &str = r#"[
        {
            "score": 0.9005066,
            "show": {
                "id": 139,
                "name": "Girls",
                "genres": ["Drama", "Romance"],
                "runtime": 30,
                "averageRuntime": 30,
                "premiered": "2012-04-15",
                "summary": "<p>Emmy-winning series examining the experiences of young women.</p>",
                "image": {
                    "medium": "https://static.tvmaze.com/uploads/images/medium_portrait/31/78286.jpg",
                    "original": "https://static.tvmaze.com/uploads/images/original_untouched/31/78286.jpg"
                },
                "externals": {
                    "tvrage": 30124,
                    "thetvdb": 220411,
                    "imdb": "tt1723816"
                }
            }
        }
    ]"#;

    // A trimmed-down `/shows/{id}?embed[]=cast&embed[]=episodes` fixture —
    // no top-level `runtime`/`averageRuntime` on purpose, so the episode
    // runtime fallback in `normalize_show` is actually exercised.
    const DETAIL_FIXTURE: &str = r#"{
        "id": 1,
        "name": "Under the Dome",
        "genres": ["Drama", "Science-Fiction", "Thriller"],
        "runtime": null,
        "averageRuntime": null,
        "premiered": "2013-06-24",
        "summary": "<p>A small town is <b>suddenly</b> sealed off.</p>",
        "image": {
            "medium": "https://static.tvmaze.com/uploads/images/medium_portrait/0/1.jpg",
            "original": "https://static.tvmaze.com/uploads/images/original_untouched/0/1.jpg"
        },
        "externals": {
            "tvrage": 25988,
            "thetvdb": 264492,
            "imdb": "tt1553656"
        },
        "_embedded": {
            "cast": [
                {
                    "person": {
                        "name": "Mike Vogel",
                        "image": {
                            "medium": "https://static.tvmaze.com/uploads/images/medium_portrait/0/2.jpg",
                            "original": "https://static.tvmaze.com/uploads/images/original_untouched/0/2.jpg"
                        }
                    },
                    "character": { "name": "Dale \"Barbie\" Barbara" }
                }
            ],
            "episodes": [
                { "runtime": 60 },
                { "runtime": 42 }
            ]
        }
    }"#;

    #[test]
    fn parses_search_fixture_into_normalized_metadata() {
        let results: Vec<TvmazeSearchResult> = serde_json::from_str(SEARCH_FIXTURE).unwrap();
        let normalized: Vec<NormalizedMediaMetadata> = results.into_iter().map(|r| normalize_show(r.show)).collect();

        assert_eq!(normalized.len(), 1);
        let girls = &normalized[0];
        assert_eq!(girls.source_key, "tvmaze");
        assert_eq!(girls.external_id, "139");
        assert_eq!(girls.item_type, MediaItemType::Show);
        assert_eq!(girls.title, "Girls");
        assert_eq!(girls.year, Some(2012));
        assert_eq!(girls.runtime_minutes, Some(30));
        assert_eq!(girls.genres, vec!["Drama", "Romance"]);
        assert_eq!(
            girls.overview.as_deref(),
            Some("Emmy-winning series examining the experiences of young women.")
        );
        assert_eq!(girls.artwork.len(), 1);
        assert_eq!(girls.artwork[0].image_type, ArtworkType::Poster);
        assert!(girls.artwork[0].url.ends_with("78286.jpg"));
        assert!(girls.people.is_empty(), "search results carry no embedded cast");

        let imdb = girls.external_ids.iter().find(|e| e.source_key == "imdb").unwrap();
        assert_eq!(imdb.external_id, "tt1723816");
        let tvdb = girls.external_ids.iter().find(|e| e.source_key == "tvdb").unwrap();
        assert_eq!(tvdb.external_id, "220411");
        let tvrage = girls.external_ids.iter().find(|e| e.source_key == "tvrage").unwrap();
        assert_eq!(tvrage.external_id, "30124");
    }

    #[test]
    fn parses_detail_fixture_with_cast_and_episode_runtime_fallback() {
        let detail: TvmazeShow = serde_json::from_str(DETAIL_FIXTURE).unwrap();
        let normalized = normalize_show(detail);

        assert_eq!(normalized.title, "Under the Dome");
        assert_eq!(normalized.year, Some(2013));
        // No top-level runtime/averageRuntime in the fixture -> falls back
        // to the average of the embedded episodes' runtimes: (60+42)/2 = 51.
        assert_eq!(normalized.runtime_minutes, Some(51));
        assert_eq!(normalized.people.len(), 1);
        let cast_member = &normalized.people[0];
        assert_eq!(cast_member.name, "Mike Vogel");
        assert!(matches!(
            &cast_member.role,
            PersonRole::Cast { character: Some(c), .. } if c == "Dale \"Barbie\" Barbara"
        ));
        assert_eq!(normalized.overview.as_deref(), Some("A small town is suddenly sealed off."));
    }

    #[test]
    fn supports_only_show_item_type() {
        let provider = TvmazeProvider::new();
        assert!(provider.supports(MediaItemType::Show));
        assert!(!provider.supports(MediaItemType::Movie));
        assert!(!provider.supports(MediaItemType::Season));
        assert!(!provider.supports(MediaItemType::Episode));
        assert!(!provider.supports(MediaItemType::Game));
    }

    #[tokio::test]
    async fn search_rejects_non_show_item_type_without_any_network_call() {
        let provider = TvmazeProvider::with_base_url(DEFAULT_BASE_URL.to_string());
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie);
        let err = provider.search(&query).await.unwrap_err();
        assert!(matches!(err, MetadataError::UnsupportedItemType));
    }

    #[tokio::test]
    async fn fetch_rejects_non_show_item_type_without_any_network_call() {
        let provider = TvmazeProvider::with_base_url(DEFAULT_BASE_URL.to_string());
        let err = provider.fetch("1", MediaItemType::Movie).await.unwrap_err();
        assert!(matches!(err, MetadataError::UnsupportedItemType));
    }

    #[test]
    fn strips_html_tags_and_collapses_whitespace() {
        assert_eq!(
            strip_html_tags("<p>Hello   <b>world</b>.</p>\n<p>Second.</p>"),
            "Hello world. Second."
        );
        assert_eq!(strip_html_tags(""), "");
    }

    #[test]
    fn parses_year_from_premiered_date() {
        assert_eq!(parse_year(&Some("2012-04-15".to_string())), Some(2012));
        assert_eq!(parse_year(&None), None);
    }
}
