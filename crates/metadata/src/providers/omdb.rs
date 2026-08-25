//! OMDb (Open Movie Database) provider — configurable fallback per
//! PHASE1_DESIGN.md decision #7. Reads its API key from `OMDB_API_KEY` at
//! call time; a missing key is a normal error, not a panic.
//!
//! OMDb's own search (`s=`) only returns title/year/id/poster — no
//! plot/genre/cast — so [`OmdbProvider::search`] normalizes those thin
//! rows directly (confidence scoring only needs title/year/item-type
//! anyway); the full record is fetched by id (`i=`) in
//! [`OmdbProvider::fetch`], which is what actually runs once a candidate is
//! selected.

use async_trait::async_trait;
use serde::Deserialize;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::provider::MetadataProvider;
use crate::types::{Rating, RatingSource, Artwork, NormalizedMediaMetadata, Person, PersonRole, SearchQuery};

const PROVIDER_KEY: &str = "omdb";
const API_KEY_ENV_VAR: &str = "OMDB_API_KEY";
const DEFAULT_BASE_URL: &str = "https://www.omdbapi.com/";

pub struct OmdbProvider {
    client: reqwest::Client,
    api_key: Option<String>,
    base_url: String,
}

impl OmdbProvider {
    /// Builds a provider with an explicit (possibly absent) API key —
    /// used once the credential-resolution chain (`app_settings` DB row
    /// first, `OMDB_API_KEY` env fallback second) has already picked a
    /// value.
    pub fn new(api_key: Option<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key,
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Reads `OMDB_API_KEY` from the environment directly, bypassing the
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

    fn item_type_param(item_type: MediaItemType) -> Result<&'static str> {
        match item_type {
            MediaItemType::Movie => Ok("movie"),
            MediaItemType::Show => Ok("series"),
            // OMDb has no per-season/per-episode search of its own outside
            // a show's context; that's a media-scanner-level concern.
            MediaItemType::Season | MediaItemType::Episode => Err(MetadataError::UnsupportedItemType),
            // No provider currently supports game metadata — `supports()`
            // below already excludes `Game`, so this arm should be
            // unreachable in practice, but stay exhaustive.
            MediaItemType::Game => Err(MetadataError::UnsupportedItemType),
        }
    }

    async fn get(&self, params: &[(&str, &str)]) -> Result<OmdbEnvelope> {
        let response = self
            .client
            .get(&self.base_url)
            .query(params)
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

        let text = response.text().await.map_err(|source| MetadataError::Http {
            provider: PROVIDER_KEY,
            source,
        })?;

        // OMDb always answers 200 OK and signals failure via
        // `Response: "False"` + an `Error` message in the body, so a
        // successful HTTP status doesn't mean a successful lookup.
        serde_json::from_str::<OmdbEnvelope>(&text).map_err(|_| MetadataError::Api {
            provider: PROVIDER_KEY,
            status: status.as_u16(),
            message: text,
        })
    }
}

#[async_trait]
impl MetadataProvider for OmdbProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        matches!(item_type, MediaItemType::Movie | MediaItemType::Show)
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        let api_key = self.require_api_key()?;
        let type_param = Self::item_type_param(query.item_type)?;
        let year_string = query.year.map(|y| y.to_string());

        let mut params = vec![
            ("apikey", api_key),
            ("s", query.title.as_str()),
            ("type", type_param),
        ];
        if let Some(year) = year_string.as_deref() {
            params.push(("y", year));
        }

        let envelope = self.get(&params).await?;
        match envelope {
            OmdbEnvelope::Search { search, .. } => {
                Ok(search.into_iter().map(normalize_search_result).collect())
            }
            OmdbEnvelope::Detail(_) => Ok(Vec::new()),
            OmdbEnvelope::Error { error } => Err(MetadataError::Api {
                provider: PROVIDER_KEY,
                status: 200,
                message: error,
            }),
        }
    }

    async fn fetch(
        &self,
        external_id: &str,
        item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata> {
        let api_key = self.require_api_key()?;
        // item_type isn't sent to OMDb (`i=` is unambiguous on its own) but
        // is validated so a Season/Episode caller gets a clear error
        // instead of a silently-wrong movie/series lookup.
        Self::item_type_param(item_type)?;

        let params = [("apikey", api_key), ("i", external_id), ("plot", "full")];
        let envelope = self.get(&params).await?;
        match envelope {
            OmdbEnvelope::Detail(detail) => Ok(normalize_detail(detail)),
            OmdbEnvelope::Search { .. } => Err(MetadataError::NotFound {
                provider: PROVIDER_KEY,
                external_id: external_id.to_string(),
            }),
            OmdbEnvelope::Error { error } => Err(MetadataError::Api {
                provider: PROVIDER_KEY,
                status: 200,
                message: error,
            }),
        }
    }
}

fn item_type_from_omdb(kind: &str) -> MediaItemType {
    match kind {
        "series" => MediaItemType::Show,
        _ => MediaItemType::Movie,
    }
}

/// Turns OMDb's scores into normalised [`Rating`]s.
///
/// The `Ratings` array carries Rotten Tomatoes and Metacritic alongside IMDb;
/// `imdbRating` repeats IMDb on its own scale with a vote count, so it is used
/// for the votes and skipped as a duplicate score. Anything unparseable is
/// dropped rather than guessed at — a wrong score is worse than no score.
fn collect_ratings(detail: &OmdbDetail) -> Vec<Rating> {
    let mut out: Vec<Rating> = Vec::new();

    for entry in &detail.ratings {
        if let Some(rating) = Rating::parse(&entry.source, &entry.value) {
            out.push(rating);
        }
    }

    // `imdbVotes` arrives as "1,234,567".
    let votes = detail.imdb_votes.as_deref().and_then(|raw| {
        let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
        digits.parse::<i64>().ok()
    });
    if let Some(imdb) = out
        .iter_mut()
        .find(|rating| rating.source == RatingSource::Imdb)
    {
        imdb.votes = votes;
    } else if let Some(raw) = detail.imdb_rating.as_deref() {
        if let Some(mut rating) = Rating::parse("imdb", &format!("{raw}/10")) {
            rating.votes = votes;
            out.push(rating);
        }
    }

    out
}

fn parse_year(raw: &str) -> Option<i32> {
    raw.get(0..4).and_then(|y| y.parse().ok())
}

fn parse_runtime_minutes(raw: &str) -> Option<i32> {
    raw.split_whitespace().next()?.parse().ok()
}

fn split_list(raw: &str) -> Vec<String> {
    if raw == "N/A" {
        return Vec::new();
    }
    raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

fn non_empty(raw: String) -> Option<String> {
    if raw.is_empty() || raw == "N/A" {
        None
    } else {
        Some(raw)
    }
}

fn normalize_search_result(result: OmdbSearchResult) -> NormalizedMediaMetadata {
    let item_type = item_type_from_omdb(&result.kind);
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: result.imdb_id,
        item_type,
        title: result.title,
        original_title: None,
        overview: None,
        year: parse_year(&result.year),
        runtime_minutes: None,
        genres: Vec::new(),
        people: Vec::new(),
        artwork: non_empty(result.poster)
            .map(|url| Artwork {
                image_type: ArtworkType::Poster,
                url,
                width: None,
                height: None,
            })
            .into_iter()
            .collect(),
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn normalize_detail(detail: OmdbDetail) -> NormalizedMediaMetadata {
    let item_type = item_type_from_omdb(&detail.kind);

    let cast = split_list(&detail.actors)
        .into_iter()
        .enumerate()
        .map(|(order, name)| Person {
            name,
            role: PersonRole::Cast {
                character: None,
                order: Some(order as i32),
            },
            profile_image_url: None,
        });
    let crew = split_list(&detail.director)
        .into_iter()
        .map(|name| Person {
            name,
            role: PersonRole::Crew {
                job: "Director".to_string(),
                department: Some("Directing".to_string()),
            },
            profile_image_url: None,
        })
        .chain(split_list(&detail.writer).into_iter().map(|name| Person {
            name,
            role: PersonRole::Crew {
                job: "Writer".to_string(),
                department: Some("Writing".to_string()),
            },
            profile_image_url: None,
        }));

    // Computed before the literal below consumes `detail`.
    let ratings = collect_ratings(&detail);
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: detail.imdb_id,
        item_type,
        title: detail.title,
        original_title: None,
        overview: non_empty(detail.plot),
        year: parse_year(&detail.year),
        runtime_minutes: parse_runtime_minutes(&detail.runtime),
        genres: split_list(&detail.genre),
        people: cast.chain(crew).collect(),
        artwork: non_empty(detail.poster)
            .map(|url| Artwork {
                image_type: ArtworkType::Poster,
                url,
                width: None,
                height: None,
            })
            .into_iter()
            .collect(),
        external_ids: Vec::new(),
        // OMDb's own `Ratings` array plus its IMDb score. This is where
        // the Tomatometer comes from; nothing else in this project has it.
        ratings,
    }
}

/// OMDb answers every request `200 OK`; success/failure and search-vs-detail
/// shape are only distinguishable from the body's fields, so this is
/// untagged and tried in order.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OmdbEnvelope {
    Search {
        #[serde(rename = "Search")]
        search: Vec<OmdbSearchResult>,
    },
    Detail(OmdbDetail),
    Error {
        #[serde(rename = "Error")]
        error: String,
    },
}

#[derive(Debug, Deserialize)]
struct OmdbSearchResult {
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Year")]
    year: String,
    #[serde(rename = "imdbID")]
    imdb_id: String,
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Poster")]
    poster: String,
}

/// One entry of OMDb's `Ratings` array: `{"Source": "Rotten Tomatoes",
/// "Value": "65%"}`.
#[derive(Debug, Deserialize)]
struct OmdbRating {
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Value")]
    value: String,
}

#[derive(Debug, Deserialize)]
struct OmdbDetail {
    /// OMDb republishes other critics' scores here. This is the ONLY route by
    /// which Rotten Tomatoes reaches this project — TMDB's API does not carry
    /// the Tomatometer.
    #[serde(rename = "Ratings", default)]
    ratings: Vec<OmdbRating>,
    #[serde(rename = "imdbRating", default)]
    imdb_rating: Option<String>,
    #[serde(rename = "imdbVotes", default)]
    imdb_votes: Option<String>,
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Year")]
    year: String,
    #[serde(rename = "Runtime")]
    runtime: String,
    #[serde(rename = "Genre")]
    genre: String,
    #[serde(rename = "Director")]
    director: String,
    #[serde(rename = "Writer")]
    writer: String,
    #[serde(rename = "Actors")]
    actors: String,
    #[serde(rename = "Plot")]
    plot: String,
    #[serde(rename = "Poster")]
    poster: String,
    #[serde(rename = "imdbID")]
    imdb_id: String,
    #[serde(rename = "Type")]
    kind: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn search_without_api_key_returns_clear_error() {
        let provider = OmdbProvider::with_base_url(None, DEFAULT_BASE_URL.to_string());
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie);
        let err = provider.search(&query).await.unwrap_err();
        assert!(matches!(err, MetadataError::MissingApiKey { provider, env_var }
            if provider == PROVIDER_KEY && env_var == API_KEY_ENV_VAR));
    }

    #[test]
    fn parses_runtime_and_year() {
        assert_eq!(parse_runtime_minutes("136 min"), Some(136));
        assert_eq!(parse_year("1999"), Some(1999));
        assert_eq!(parse_year("1999–2007"), Some(1999));
    }

    #[test]
    fn splits_comma_lists_and_treats_na_as_empty() {
        assert_eq!(split_list("A, B, C"), vec!["A", "B", "C"]);
        assert_eq!(split_list("N/A"), Vec::<String>::new());
    }
}
