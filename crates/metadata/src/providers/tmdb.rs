//! TMDB (The Movie Database) provider. Default first-priority provider for
//! both movies and TV per PHASE1_DESIGN.md decision #7. Reads its API key
//! from `TMDB_API_KEY` at call time — a missing key is a normal, non-panic
//! error ([`MetadataError::MissingApiKey`]), not a startup failure, since
//! providers can be constructed before the operator has configured any
//! keys.

use async_trait::async_trait;
use serde::Deserialize;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::provider::MetadataProvider;
use crate::types::{Rating, Artwork, ExternalId, NormalizedMediaMetadata, Person, PersonRole, SearchQuery};

const PROVIDER_KEY: &str = "tmdb";
const API_KEY_ENV_VAR: &str = "TMDB_API_KEY";
const DEFAULT_BASE_URL: &str = "https://api.themoviedb.org/3";
const IMAGE_BASE_URL: &str = "https://image.tmdb.org/t/p/original";

pub struct TmdbProvider {
    client: reqwest::Client,
    api_key: Option<String>,
    base_url: String,
}

impl TmdbProvider {
    /// Builds a provider with an explicit (possibly absent) API key —
    /// used once the credential-resolution chain (`app_settings` DB row
    /// first, `TMDB_API_KEY` env fallback second) has already picked a
    /// value. Absent is fine — the provider is still constructed, it just
    /// errors when `search`/`fetch` is actually called.
    pub fn new(api_key: Option<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key,
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Reads `TMDB_API_KEY` from the environment directly, bypassing the
    /// DB-first credential chain. Kept for callers (tests, anything
    /// constructing a provider outside `plugin_api::providers`) that just
    /// want the old env-only behavior.
    pub fn from_env() -> Self {
        Self::new(std::env::var(API_KEY_ENV_VAR).ok())
    }

    #[cfg(test)]
    fn with_base_url(api_key: Option<String>, base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key,
            base_url,
        }
    }

    fn require_api_key(&self) -> Result<&str> {
        self.api_key
            .as_deref()
            .ok_or(MetadataError::MissingApiKey {
                provider: PROVIDER_KEY,
                env_var: API_KEY_ENV_VAR,
            })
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
impl MetadataProvider for TmdbProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        // TMDB has no free-text search for a season/episode in isolation —
        // those are looked up nested under a show's id, which is a
        // media-scanner-level concern (parent resolution), not this
        // provider's `search`/`fetch` contract.
        matches!(item_type, MediaItemType::Movie | MediaItemType::Show)
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        let api_key = self.require_api_key()?;

        match query.item_type {
            MediaItemType::Movie => {
                let year_string = query.year.map(|y| y.to_string());
                let mut params = vec![("api_key", api_key), ("query", query.title.as_str())];
                if let Some(year) = year_string.as_deref() {
                    params.push(("year", year));
                }
                let url = format!("{}/search/movie", self.base_url);
                let response: TmdbSearchResponse<TmdbMovieSearchResult> =
                    self.get_json(&url, &params).await?;
                Ok(response
                    .results
                    .into_iter()
                    .map(normalize_movie_search_result)
                    .collect())
            }
            MediaItemType::Show => {
                let year_string = query.year.map(|y| y.to_string());
                let mut params = vec![("api_key", api_key), ("query", query.title.as_str())];
                if let Some(year) = year_string.as_deref() {
                    params.push(("first_air_date_year", year));
                }
                let url = format!("{}/search/tv", self.base_url);
                let response: TmdbSearchResponse<TmdbTvSearchResult> =
                    self.get_json(&url, &params).await?;
                Ok(response
                    .results
                    .into_iter()
                    .map(normalize_tv_search_result)
                    .collect())
            }
            // `supports()` already excludes both `Season`/`Episode` (nested
            // under a show, not this provider's `search` contract) and
            // `Game` (no provider supports game metadata), so these arms
            // should be unreachable in practice — stay exhaustive anyway.
            MediaItemType::Season | MediaItemType::Episode => Err(MetadataError::UnsupportedItemType),
            MediaItemType::Game => Err(MetadataError::UnsupportedItemType),
        }
    }

    async fn fetch(
        &self,
        external_id: &str,
        item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata> {
        let api_key = self.require_api_key()?;
        let params = [("api_key", api_key), ("append_to_response", "credits")];

        match item_type {
            MediaItemType::Movie => {
                let url = format!("{}/movie/{}", self.base_url, external_id);
                let detail: TmdbMovieDetail = self.get_json(&url, &params).await?;
                Ok(normalize_movie_detail(detail))
            }
            MediaItemType::Show => {
                let url = format!("{}/tv/{}", self.base_url, external_id);
                let detail: TmdbTvDetail = self.get_json(&url, &params).await?;
                Ok(normalize_tv_detail(detail))
            }
            MediaItemType::Season | MediaItemType::Episode => Err(MetadataError::UnsupportedItemType),
            MediaItemType::Game => Err(MetadataError::UnsupportedItemType),
        }
    }
}

fn poster_url(path: &Option<String>) -> Option<Artwork> {
    path.as_ref().map(|p| Artwork {
        image_type: ArtworkType::Poster,
        url: format!("{IMAGE_BASE_URL}{p}"),
        width: None,
        height: None,
    })
}

fn backdrop_url(path: &Option<String>) -> Option<Artwork> {
    path.as_ref().map(|p| Artwork {
        image_type: ArtworkType::Backdrop,
        url: format!("{IMAGE_BASE_URL}{p}"),
        width: None,
        height: None,
    })
}

fn parse_year(date: &Option<String>) -> Option<i32> {
    date.as_deref()
        .and_then(|d| d.get(0..4))
        .and_then(|y| y.parse().ok())
}

fn credits_to_people(credits: Option<TmdbCredits>) -> Vec<Person> {
    let Some(credits) = credits else {
        return Vec::new();
    };
    let cast = credits.cast.into_iter().map(|c| Person {
        name: c.name,
        role: PersonRole::Cast {
            character: c.character,
            order: c.order,
        },
        profile_image_url: c.profile_path.map(|p| format!("{IMAGE_BASE_URL}{p}")),
    });
    let crew = credits.crew.into_iter().map(|c| Person {
        name: c.name,
        role: PersonRole::Crew {
            job: c.job,
            department: c.department,
        },
        profile_image_url: c.profile_path.map(|p| format!("{IMAGE_BASE_URL}{p}")),
    });
    cast.chain(crew).collect()
}

fn normalize_movie_search_result(result: TmdbMovieSearchResult) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: result.id.to_string(),
        item_type: MediaItemType::Movie,
        title: result.title,
        original_title: result.original_title,
        overview: non_empty(result.overview),
        year: parse_year(&result.release_date),
        runtime_minutes: None,
        genres: Vec::new(),
        people: Vec::new(),
        artwork: [poster_url(&result.poster_path), backdrop_url(&result.backdrop_path)]
            .into_iter()
            .flatten()
            .collect(),
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn normalize_tv_search_result(result: TmdbTvSearchResult) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: result.id.to_string(),
        item_type: MediaItemType::Show,
        title: result.name,
        original_title: result.original_name,
        overview: non_empty(result.overview),
        year: parse_year(&result.first_air_date),
        runtime_minutes: None,
        genres: Vec::new(),
        people: Vec::new(),
        artwork: [poster_url(&result.poster_path), backdrop_url(&result.backdrop_path)]
            .into_iter()
            .flatten()
            .collect(),
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn normalize_movie_detail(detail: TmdbMovieDetail) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: detail.id.to_string(),
        item_type: MediaItemType::Movie,
        title: detail.title,
        original_title: detail.original_title,
        overview: non_empty(detail.overview),
        year: parse_year(&detail.release_date),
        runtime_minutes: detail.runtime,
        genres: detail.genres.into_iter().map(|g| g.name).collect(),
        people: credits_to_people(detail.credits),
        artwork: [poster_url(&detail.poster_path), backdrop_url(&detail.backdrop_path)]
            .into_iter()
            .flatten()
            .collect(),
        external_ids: detail
            .imdb_id
            .map(|id| ExternalId {
                source_key: "imdb".to_string(),
                external_id: id,
            })
            .into_iter()
            .collect(),
    ratings: tmdb_rating(detail.vote_average, detail.vote_count),
    }
}

fn normalize_tv_detail(detail: TmdbTvDetail) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: detail.id.to_string(),
        item_type: MediaItemType::Show,
        title: detail.name,
        original_title: detail.original_name,
        overview: non_empty(detail.overview),
        year: parse_year(&detail.first_air_date),
        runtime_minutes: detail.episode_run_time.into_iter().next(),
        genres: detail.genres.into_iter().map(|g| g.name).collect(),
        people: credits_to_people(detail.credits),
        artwork: [poster_url(&detail.poster_path), backdrop_url(&detail.backdrop_path)]
            .into_iter()
            .flatten()
            .collect(),
        external_ids: Vec::new(),
        ratings: tmdb_rating(detail.vote_average, detail.vote_count),
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

#[derive(Debug, Deserialize)]
struct TmdbSearchResponse<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct TmdbMovieSearchResult {
    id: i64,
    title: String,
    original_title: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbTvSearchResult {
    id: i64,
    name: String,
    original_name: Option<String>,
    overview: Option<String>,
    first_air_date: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbGenre {
    name: String,
}

#[derive(Debug, Deserialize)]
struct TmdbCastMember {
    name: String,
    character: Option<String>,
    order: Option<i32>,
    profile_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbCrewMember {
    name: String,
    job: String,
    department: Option<String>,
    profile_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbCredits {
    #[serde(default)]
    cast: Vec<TmdbCastMember>,
    #[serde(default)]
    crew: Vec<TmdbCrewMember>,
}

#[derive(Debug, Deserialize)]
struct TmdbMovieDetail {
    #[serde(default)]
    vote_average: Option<f32>,
    #[serde(default)]
    vote_count: Option<i64>,
    id: i64,
    title: String,
    original_title: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    runtime: Option<i32>,
    imdb_id: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<TmdbCredits>,
}

#[derive(Debug, Deserialize)]
struct TmdbTvDetail {
    #[serde(default)]
    vote_average: Option<f32>,
    #[serde(default)]
    vote_count: Option<i64>,
    id: i64,
    name: String,
    original_name: Option<String>,
    overview: Option<String>,
    first_air_date: Option<String>,
    #[serde(default)]
    episode_run_time: Vec<i32>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<TmdbCredits>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn search_without_api_key_returns_clear_error() {
        let provider = TmdbProvider::with_base_url(None, DEFAULT_BASE_URL.to_string());
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie);
        let err = provider.search(&query).await.unwrap_err();
        assert!(matches!(err, MetadataError::MissingApiKey { provider, env_var }
            if provider == PROVIDER_KEY && env_var == API_KEY_ENV_VAR));
    }

    #[test]
    fn parses_year_from_release_date() {
        assert_eq!(parse_year(&Some("1999-03-31".to_string())), Some(1999));
        assert_eq!(parse_year(&None), None);
    }
}

/// TMDB's own user score, as a normalised [`Rating`].
///
/// TMDB publishes 0-10; `Rating::parse` turns "7.5/10" into 75%. Absent or
/// zero means nobody has voted, which is not a score and is omitted rather
/// than shown as 0%.
fn tmdb_rating(vote_average: Option<f32>, vote_count: Option<i64>) -> Vec<Rating> {
    let Some(average) = vote_average.filter(|value| *value > 0.0) else {
        return Vec::new();
    };
    match Rating::parse("tmdb", &format!("{average:.1}/10")) {
        Some(mut rating) => {
            rating.votes = vote_count;
            vec![rating]
        }
        None => Vec::new(),
    }
}
