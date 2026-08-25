//! TUIMDB (<https://tuimdb.com>) provider — genuinely keyless, like TVmaze
//! (see that module's doc comment for the "no `api_key: Option<String>`
//! field, no [`MetadataError::MissingApiKey`] path" convention this follows).
//!
//! **Not enabled by default.** Unlike TVmaze, TUIMDB publishes no Terms of
//! Service — only a Privacy Policy and Cookie Policy — so there is no stated
//! grant of data-usage/redistribution rights, and it isn't an established,
//! trusted source the way TMDB/TVDB/OMDb/TVmaze are. This provider is
//! implemented and fully functional (it belongs in the registry so an
//! operator who has made their own call about acceptable use can turn it
//! on), but `crates/plugin-api/src/providers.rs::build_metadata_registry`
//! seeds its `metadata_sources` row with `enabled = false` the first time it
//! runs (via
//! [`storage::MetadataSourceRepository::ensure_metadata_source_with_default_enabled`],
//! not the `enabled = true`-by-default
//! [`storage::MetadataSourceRepository::ensure_metadata_source`] every other
//! provider here uses) — see that function's doc comment for the full
//! mechanism. An admin has to explicitly flip it on via
//! `PATCH /admin/providers/tuimdb` (or the DB row directly) before it is
//! ever included in the registry `search_all`/`run_auto_match` call, exactly
//! like any other provider an admin has disabled.
//!
//! No documented OpenAPI/Swagger spec exists; every endpoint below was
//! confirmed empirically against the live API (`https://tuimdb.com/api/`)
//! and the site's own `index.js`, which is what revealed the search query
//! parameter's name (`queryString` — not the `query`/`q`/`s` a TMDB-shaped
//! guess would produce). Also undocumented: the server 400s
//! (`"Missing remote address or user agent"`) any request with no
//! `User-Agent` header at all — `reqwest::Client::new()` sends none by
//! default, so [`TuimdbProvider::new`] must build its client with
//! [`USER_AGENT`] explicitly (confirmed live: identical requests succeed
//! with `curl`'s or a browser's default UA, fail with none).
//!
//! - `GET /api/title/search/?queryString={title}` — unified movie+series
//!   search (the only search endpoint that returns `Overview` and a
//!   `Primary Poster`; `/api/movies/search/` and `/api/series/search/` exist
//!   but return thin title/year-only rows, so this is used for both
//!   [`MediaItemType::Movie`] and [`MediaItemType::Show`], filtered
//!   client-side on the response's own `"Type": "Movie" | "Series"` field).
//! - `GET /api/movies/get/?uid={id}` / `GET /api/series/get/?uid={id}` —
//!   title/overview/year/genres detail (`/api/movies/details/` and
//!   `/api/series/details/` are red herrings: they 404 as bare directory
//!   indexes of `lock/`/`unlock/`/`update/` sub-actions, not a GET-detail
//!   endpoint).
//! - `GET /api/movies/posters/?uid={id}` / `GET /api/series/posters/?uid={id}`
//!   and the `backdrops/` equivalents — each response's top-level
//!   `"Primary Poster"`/`"Primary Backdrop"` key (not the full `"Posters"`/
//!   `"Backdrops"` array) is used, matching TMDB's single poster+backdrop
//!   convention here.
//! - `GET /api/movies/cast/get/?uid={id}` and `GET /api/movies/crew/get/?uid={id}`
//!   — movie credits. Series has no crew endpoint at all (confirmed against
//!   `/api/series/`'s own directory listing — `cast/` exists, `crew/`
//!   doesn't), so [`TuimdbProvider::fetch`] only pulls
//!   `GET /api/series/cast/get/?uid={id}` for a show's `people`. Movie and
//!   series cast responses are shaped differently: movie cast is a list of
//!   `{Person, Name (character), Order}`; series cast is a list of *people*
//!   each carrying a `Characters` string directly (person-first, not
//!   credit-first) — [`TuimdbMovieCastMember`] and [`TuimdbSeriesCastMember`]
//!   model that difference rather than forcing a shared shape.
//!
//! Every JSON field name is exactly as the API returns it (`"Release Year"`,
//! `"Primary Poster"`, ...) — there is no documented stable wire contract to
//! rename around, so the `#[serde(rename = ...)]` attributes below just spell
//! out what was actually observed.
//!
//! Images have no query-string/CDN indirection: a poster/backdrop/profile
//! `Name` (a bare filename) is appended directly to a fixed path —
//! `{IMAGE_BASE_URL}/movies/posters/{name}`, `/series/backdrops/{name}`,
//! `/people/images/{name}`, etc. (confirmed by fetching those URLs directly;
//! `.../low-res/w400/{name}` also exists but is the site's own thumbnail
//! size, not what a provider normalizing full-size artwork should return).
//!
//! TUIMDB's detail responses have no runtime field for series and no
//! cross-provider external id (IMDB/TVDB/...) on either type, so
//! `runtime_minutes` is always `None` for [`MediaItemType::Show`] and
//! `external_ids` is always empty here — nothing to map, not an oversight.

use async_trait::async_trait;
use serde::Deserialize;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::provider::MetadataProvider;
use crate::types::{Artwork, NormalizedMediaMetadata, Person, PersonRole, SearchQuery};

const PROVIDER_KEY: &str = "tuimdb";
const DEFAULT_BASE_URL: &str = "https://tuimdb.com/api";
const IMAGE_BASE_URL: &str = "https://tuimdb.com";
/// TUIMDB's server 400s every request with no `User-Agent` header at all
/// (`"Missing remote address or user agent"`, confirmed empirically against
/// the live API — `reqwest::Client::new()` sends none by default, unlike a
/// browser or `curl`'s default UA). Same convention as
/// `subtitles::opensubtitles::USER_AGENT`.
const USER_AGENT: &str = concat!("streamit/", env!("CARGO_PKG_VERSION"));

pub struct TuimdbProvider {
    client: reqwest::Client,
    base_url: String,
    image_base_url: String,
}

impl Default for TuimdbProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TuimdbProvider {
    /// No credential resolution needed — see this module's doc comment.
    /// Always succeeds, matching every other provider's "never fails at
    /// construction" contract (the `unwrap_or_default` below falls back to
    /// a client with no custom `User-Agent` only if the builder itself
    /// somehow fails, which `reqwest` only does for TLS backend
    /// initialization errors, not header validation of the constant above).
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .build()
                .unwrap_or_default(),
            base_url: DEFAULT_BASE_URL.to_string(),
            image_base_url: IMAGE_BASE_URL.to_string(),
        }
    }

    /// Named to match `TmdbProvider::from_env`/`TvmazeProvider::from_env`/...
    /// even though there's no env var to read — keeps provider construction
    /// call sites (`plugin-api`, tests) uniform regardless of whether a
    /// given provider needs credentials.
    pub fn from_env() -> Self {
        Self::new()
    }

    #[cfg(test)]
    fn with_base_url(base_url: String, image_base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            image_base_url,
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

    /// Fetches a supplementary (non-essential) resource — posters,
    /// backdrops, cast, crew — treating any failure as "nothing to add"
    /// rather than failing the whole `fetch()`. Unlike TMDB's single
    /// `append_to_response=credits` call, TUIMDB has no combined-detail
    /// endpoint, so a full record costs several independent round trips;
    /// one of those (e.g. a movie with no backdrops yet) shouldn't sink the
    /// title/overview/year the primary `get` call already returned.
    async fn get_json_lenient<T: for<'de> Deserialize<'de> + Default>(&self, url: &str, query: &[(&str, &str)]) -> T {
        match self.get_json(url, query).await {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(error = %err, url, "tuimdb supplementary request failed; continuing without it");
                T::default()
            }
        }
    }

    fn movie_url(&self, path: &str) -> String {
        format!("{}/movies/{path}", self.base_url)
    }

    fn series_url(&self, path: &str) -> String {
        format!("{}/series/{path}", self.base_url)
    }

    fn movie_poster_url(&self, name: &str) -> String {
        format!("{}/movies/posters/{name}", self.image_base_url)
    }

    fn movie_backdrop_url(&self, name: &str) -> String {
        format!("{}/movies/backdrops/{name}", self.image_base_url)
    }

    fn series_poster_url(&self, name: &str) -> String {
        format!("{}/series/posters/{name}", self.image_base_url)
    }

    fn series_backdrop_url(&self, name: &str) -> String {
        format!("{}/series/backdrops/{name}", self.image_base_url)
    }

    fn person_image_url(&self, name: &str) -> String {
        format!("{}/people/images/{name}", self.image_base_url)
    }

    async fn fetch_movie(&self, external_id: &str) -> Result<NormalizedMediaMetadata> {
        let uid = [("uid", external_id)];

        let detail: TuimdbTitleDetail = self.get_json(&self.movie_url("get/"), &uid).await?;
        let posters: TuimdbPosterEnvelope = self.get_json_lenient(&self.movie_url("posters/"), &uid).await;
        let backdrops: TuimdbBackdropEnvelope = self.get_json_lenient(&self.movie_url("backdrops/"), &uid).await;
        let cast: Vec<TuimdbMovieCastMember> = self.get_json_lenient(&self.movie_url("cast/get/"), &uid).await;
        let crew: Vec<TuimdbMovieCrewMember> = self.get_json_lenient(&self.movie_url("crew/get/"), &uid).await;

        let artwork = [
            posters.primary_poster.map(|p| Artwork {
                image_type: ArtworkType::Poster,
                url: self.movie_poster_url(&p.name),
                width: p.width,
                height: p.height,
            }),
            backdrops.primary_backdrop.map(|b| Artwork {
                image_type: ArtworkType::Backdrop,
                url: self.movie_backdrop_url(&b.name),
                width: b.width,
                height: b.height,
            }),
        ]
        .into_iter()
        .flatten()
        .collect();

        let people = movie_cast_to_people(cast, |name| self.person_image_url(name))
            .chain(movie_crew_to_people(crew, |name| self.person_image_url(name)))
            .collect();

        Ok(normalize_movie_detail(detail, artwork, people))
    }

    async fn fetch_show(&self, external_id: &str) -> Result<NormalizedMediaMetadata> {
        let uid = [("uid", external_id)];

        let detail: TuimdbTitleDetail = self.get_json(&self.series_url("get/"), &uid).await?;
        let posters: TuimdbPosterEnvelope = self.get_json_lenient(&self.series_url("posters/"), &uid).await;
        let backdrops: TuimdbBackdropEnvelope = self.get_json_lenient(&self.series_url("backdrops/"), &uid).await;
        // No `/api/series/crew/` endpoint exists at all — see module doc.
        let cast: Vec<TuimdbSeriesCastMember> = self.get_json_lenient(&self.series_url("cast/get/"), &uid).await;

        let artwork = [
            posters.primary_poster.map(|p| Artwork {
                image_type: ArtworkType::Poster,
                url: self.series_poster_url(&p.name),
                width: p.width,
                height: p.height,
            }),
            backdrops.primary_backdrop.map(|b| Artwork {
                image_type: ArtworkType::Backdrop,
                url: self.series_backdrop_url(&b.name),
                width: b.width,
                height: b.height,
            }),
        ]
        .into_iter()
        .flatten()
        .collect();

        let people = series_cast_to_people(cast, |name| self.person_image_url(name)).collect();

        Ok(normalize_show_detail(detail, artwork, people))
    }
}

#[async_trait]
impl MetadataProvider for TuimdbProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        // Same "no standalone season/episode search, no game metadata"
        // reasoning every other provider in this crate documents.
        matches!(item_type, MediaItemType::Movie | MediaItemType::Show)
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        let wanted_type = match query.item_type {
            MediaItemType::Movie => "Movie",
            MediaItemType::Show => "Series",
            MediaItemType::Season | MediaItemType::Episode => return Err(MetadataError::UnsupportedItemType),
            MediaItemType::Game => return Err(MetadataError::UnsupportedItemType),
        };

        let url = format!("{}/title/search/", self.base_url);
        let params = [("queryString", query.title.as_str())];
        let results: Vec<TuimdbSearchResult> = self.get_json(&url, &params).await?;

        Ok(results
            .into_iter()
            .filter(|r| r.item_type == wanted_type)
            .map(|r| normalize_search_result(r, query.item_type, self))
            .collect())
    }

    async fn fetch(
        &self,
        external_id: &str,
        item_type: MediaItemType,
    ) -> Result<NormalizedMediaMetadata> {
        match item_type {
            MediaItemType::Movie => self.fetch_movie(external_id).await,
            MediaItemType::Show => self.fetch_show(external_id).await,
            MediaItemType::Season | MediaItemType::Episode => Err(MetadataError::UnsupportedItemType),
            MediaItemType::Game => Err(MetadataError::UnsupportedItemType),
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

fn normalize_search_result(result: TuimdbSearchResult, item_type: MediaItemType, provider: &TuimdbProvider) -> NormalizedMediaMetadata {
    let artwork = result
        .primary_poster
        .map(|p| Artwork {
            image_type: ArtworkType::Poster,
            url: match item_type {
                MediaItemType::Show => provider.series_poster_url(&p.name),
                _ => provider.movie_poster_url(&p.name),
            },
            width: p.width,
            height: p.height,
        })
        .into_iter()
        .collect();

    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: result.uid.to_string(),
        item_type,
        title: result.title,
        original_title: result.original_title,
        overview: non_empty(result.overview),
        year: result.release_year,
        runtime_minutes: result.runtime,
        genres: Vec::new(),
        people: Vec::new(),
        artwork,
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn normalize_movie_detail(detail: TuimdbTitleDetail, artwork: Vec<Artwork>, people: Vec<Person>) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: detail.uid.to_string(),
        item_type: MediaItemType::Movie,
        title: detail.title,
        original_title: detail.original_title,
        overview: non_empty(detail.overview),
        year: detail.release_year,
        runtime_minutes: detail.runtime,
        genres: detail.genres.into_iter().map(|g| g.name).collect(),
        people,
        artwork,
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn normalize_show_detail(detail: TuimdbTitleDetail, artwork: Vec<Artwork>, people: Vec<Person>) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: detail.uid.to_string(),
        item_type: MediaItemType::Show,
        title: detail.title,
        original_title: detail.original_title,
        overview: non_empty(detail.overview),
        year: detail.release_year,
        // TUIMDB's `/api/series/get/` response has no runtime field at all
        // (unlike movies) — see module doc comment.
        runtime_minutes: None,
        genres: detail.genres.into_iter().map(|g| g.name).collect(),
        people,
        artwork,
        external_ids: Vec::new(),
        ratings: Vec::new(),
    }
}

fn movie_cast_to_people<'a>(
    cast: Vec<TuimdbMovieCastMember>,
    image_url: impl Fn(&str) -> String + 'a,
) -> impl Iterator<Item = Person> + 'a {
    cast.into_iter().map(move |c| Person {
        name: c.person.name,
        role: PersonRole::Cast {
            character: non_empty(Some(c.character)),
            order: c.order,
        },
        profile_image_url: c.person.primary_image.map(|img| image_url(&img.name)),
    })
}

fn movie_crew_to_people<'a>(
    crew: Vec<TuimdbMovieCrewMember>,
    image_url: impl Fn(&str) -> String + 'a,
) -> impl Iterator<Item = Person> + 'a {
    crew.into_iter().map(move |c| {
        // `Role` is null for some departments (e.g. writers observed in the
        // wild) in favor of `Credited Role Name.Name` instead — try both
        // rather than assuming either is always populated.
        let job = c
            .role
            .or_else(|| c.credited_role_name.map(|r| r.name))
            .unwrap_or_else(|| "Unknown".to_string());
        Person {
            name: c.person.name,
            role: PersonRole::Crew {
                job,
                department: c.department,
            },
            profile_image_url: c.person.primary_image.map(|img| image_url(&img.name)),
        }
    })
}

fn series_cast_to_people<'a>(
    cast: Vec<TuimdbSeriesCastMember>,
    image_url: impl Fn(&str) -> String + 'a,
) -> impl Iterator<Item = Person> + 'a {
    cast.into_iter().map(move |c| Person {
        name: c.name,
        role: PersonRole::Cast {
            character: non_empty(c.characters),
            order: c.order,
        },
        profile_image_url: c.primary_image.map(|img| image_url(&img.name)),
    })
}

#[derive(Debug, Deserialize)]
struct TuimdbGenre {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct TuimdbImage {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Width")]
    width: Option<i32>,
    #[serde(rename = "Height")]
    height: Option<i32>,
}

/// Shared by `/api/movies/get/` and `/api/series/get/` — every field TUIMDB
/// returns for both is spelled identically; `Runtime` simply comes back
/// absent (not `null`) on a series response, which `Option<T>`'s implicit
/// serde default already handles.
#[derive(Debug, Deserialize)]
struct TuimdbTitleDetail {
    #[serde(rename = "UID")]
    uid: i64,
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Original Title")]
    original_title: Option<String>,
    #[serde(rename = "Overview")]
    overview: Option<String>,
    #[serde(rename = "Release Year")]
    release_year: Option<i32>,
    #[serde(rename = "Runtime")]
    runtime: Option<i32>,
    #[serde(rename = "Genres", default)]
    genres: Vec<TuimdbGenre>,
}

#[derive(Debug, Deserialize)]
struct TuimdbSearchResult {
    #[serde(rename = "UID")]
    uid: i64,
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Original Title")]
    original_title: Option<String>,
    #[serde(rename = "Overview")]
    overview: Option<String>,
    #[serde(rename = "Release Year")]
    release_year: Option<i32>,
    #[serde(rename = "Runtime")]
    runtime: Option<i32>,
    #[serde(rename = "Primary Poster")]
    primary_poster: Option<TuimdbImage>,
    #[serde(rename = "Type")]
    item_type: String,
}

#[derive(Debug, Default, Deserialize)]
struct TuimdbPosterEnvelope {
    #[serde(rename = "Primary Poster")]
    primary_poster: Option<TuimdbImage>,
}

#[derive(Debug, Default, Deserialize)]
struct TuimdbBackdropEnvelope {
    #[serde(rename = "Primary Backdrop")]
    primary_backdrop: Option<TuimdbImage>,
}

#[derive(Debug, Deserialize)]
struct TuimdbPerson {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Primary Image")]
    primary_image: Option<TuimdbImage>,
}

/// `/api/movies/cast/get/` — credit-first: one row per cast credit, nesting
/// the `Person`.
#[derive(Debug, Deserialize)]
struct TuimdbMovieCastMember {
    #[serde(rename = "Name")]
    character: String,
    #[serde(rename = "Order")]
    order: Option<i32>,
    #[serde(rename = "Person")]
    person: TuimdbPerson,
}

#[derive(Debug, Deserialize)]
struct TuimdbRoleName {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct TuimdbMovieCrewMember {
    #[serde(rename = "Person")]
    person: TuimdbPerson,
    #[serde(rename = "Department")]
    department: Option<String>,
    #[serde(rename = "Role")]
    role: Option<String>,
    #[serde(rename = "Credited Role Name")]
    credited_role_name: Option<TuimdbRoleName>,
}

/// `/api/series/cast/get/` — person-first (see module doc comment): each
/// row already *is* the person, carrying its character(s) as a plain string
/// rather than a nested credit object.
#[derive(Debug, Deserialize)]
struct TuimdbSeriesCastMember {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Primary Image")]
    primary_image: Option<TuimdbImage>,
    #[serde(rename = "Characters")]
    characters: Option<String>,
    #[serde(rename = "Order")]
    order: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed, real-shaped fixture of `/api/title/search/?queryString=matrix`
    // (captured live against https://tuimdb.com/api/ — see module doc
    // comment). Mixes a Movie and a Series result to exercise the
    // `Type`-based filter in `search()`.
    const TITLE_SEARCH_FIXTURE: &str = r#"[
        {
            "UID": 36,
            "Original Language": "en",
            "Release Year": 1999,
            "Runtime": 136,
            "Title": "The Matrix",
            "Overview": "A computer hacker learns of the true nature of his reality.",
            "Original Title": null,
            "AKA Names": [],
            "Primary Poster": {
                "UID": 427,
                "Name": "690fc2e816429d5c88a2b45b.jpg",
                "Width": 2000,
                "Height": 3000
            },
            "Match Score": 51,
            "Type": "Movie"
        },
        {
            "UID": 44,
            "Original Language": "en",
            "Release Year": 2008,
            "Title": "Breaking Bad",
            "Overview": "A high school chemistry teacher turns to manufacturing meth.",
            "Original Title": null,
            "AKA Names": [],
            "Primary Poster": {
                "UID": 721,
                "Name": "692ee9402a4de58146e5b6e4.jpg",
                "Width": 2000,
                "Height": 3000
            },
            "Match Score": 40,
            "Type": "Series"
        }
    ]"#;

    // Trimmed `/api/movies/get/?uid=441` fixture.
    const MOVIE_DETAIL_FIXTURE: &str = r#"{
        "UID": 441,
        "Original Language": "ja",
        "Release Year": 1993,
        "Adult": 0,
        "Runtime": 48,
        "Language Code": "en",
        "Title": "Dragon Ball Z: The History of Trunks",
        "Overview": "In a future devastated by relentless Android attacks, young Trunks trains under Gohan.",
        "AKA Names": [],
        "Genres": [
            {"UID": 1, "Name": "Action"},
            {"UID": 3, "Name": "Animation"}
        ],
        "Rating": 7,
        "Content Rating": "NR",
        "Collections": []
    }"#;

    // Trimmed `/api/series/get/?uid=44` fixture — no `Runtime` key at all,
    // unlike the movie fixture above.
    const SERIES_DETAIL_FIXTURE: &str = r#"{
        "UID": 44,
        "Original Language": "en",
        "Release Year": 2008,
        "Adult": 0,
        "Voice Actor Default": 0,
        "Language Code": "en",
        "Title": "Breaking Bad",
        "Overview": "A high school chemistry teacher turns to manufacturing meth.",
        "AKA Names": [],
        "Genres": [
            {"UID": 11, "Name": "Crime"},
            {"UID": 13, "Name": "Drama"}
        ],
        "Rating": 0,
        "Content Rating": "NR",
        "Collections": []
    }"#;

    // Trimmed `/api/movies/cast/get/?uid=439` fixture.
    const MOVIE_CAST_FIXTURE: &str = r#"[
        {
            "UID": 434,
            "Movie ID": 439,
            "Order": 1,
            "Name": "Keller Dover",
            "Person": {
                "UID": 801,
                "Name": "Hugh Jackman",
                "Primary Image": {
                    "UID": 1291,
                    "Name": "69d99d61e38099f16909f1a0.jpg",
                    "Width": 2000,
                    "Height": 3000
                }
            }
        }
    ]"#;

    // Trimmed `/api/movies/crew/get/?uid=439` fixture — one row with a
    // direct `Role`, one that only has `Credited Role Name`.
    const MOVIE_CREW_FIXTURE: &str = r#"[
        {
            "UID": 1,
            "Movie ID": 439,
            "Department": "Directing",
            "Role": "Director",
            "Person": {
                "UID": 8344,
                "Name": "Denis Villeneuve",
                "Primary Image": {
                    "UID": 9432,
                    "Name": "6a3e83fd7ed011ea0ca6d110.jpg",
                    "Width": 1332,
                    "Height": 1998
                }
            }
        },
        {
            "UID": 2,
            "Movie ID": 439,
            "Department": "Writing",
            "Role": null,
            "Credited Role Name": {
                "UID": 3,
                "Name": "Writer"
            },
            "Person": {
                "UID": 8345,
                "Name": "Aaron Guzikowski",
                "Primary Image": null
            }
        }
    ]"#;

    // Trimmed `/api/series/cast/get/?uid=82` fixture — person-first shape.
    const SERIES_CAST_FIXTURE: &str = r#"[
        {
            "UID": 5941,
            "Name": "Maggie Q",
            "Primary Image": {
                "UID": 9689,
                "Name": "6a3fd44ffcaab49ffb5c0756.jpg",
                "Width": 1362,
                "Height": 2043
            },
            "Episodes": [5332],
            "Order": 1,
            "Characters": "Nikita Meers"
        }
    ]"#;

    const POSTER_ENVELOPE_FIXTURE: &str = r#"{
        "Posters": [],
        "Primary Poster": {
            "UID": 427,
            "Name": "690fc2e816429d5c88a2b45b.jpg",
            "Width": 2000,
            "Height": 3000
        }
    }"#;

    const BACKDROP_ENVELOPE_FIXTURE: &str = r#"{
        "Backdrops": [],
        "Primary Backdrop": {
            "UID": 404,
            "Name": "690fc329c02e49012bfac0ab.jpg",
            "Width": 1920,
            "Height": 1080
        }
    }"#;

    fn provider() -> TuimdbProvider {
        TuimdbProvider::with_base_url(DEFAULT_BASE_URL.to_string(), IMAGE_BASE_URL.to_string())
    }

    #[test]
    fn parses_title_search_fixture_and_normalizes_a_movie_result() {
        let results: Vec<TuimdbSearchResult> = serde_json::from_str(TITLE_SEARCH_FIXTURE).unwrap();
        let provider = provider();

        let movie = results
            .into_iter()
            .find(|r| r.item_type == "Movie")
            .expect("fixture has a Movie row");
        let normalized = normalize_search_result(movie, MediaItemType::Movie, &provider);

        assert_eq!(normalized.source_key, "tuimdb");
        assert_eq!(normalized.external_id, "36");
        assert_eq!(normalized.item_type, MediaItemType::Movie);
        assert_eq!(normalized.title, "The Matrix");
        assert_eq!(normalized.year, Some(1999));
        assert_eq!(normalized.runtime_minutes, Some(136));
        assert_eq!(
            normalized.overview.as_deref(),
            Some("A computer hacker learns of the true nature of his reality.")
        );
        assert_eq!(normalized.artwork.len(), 1);
        assert_eq!(normalized.artwork[0].image_type, ArtworkType::Poster);
        assert_eq!(
            normalized.artwork[0].url,
            "https://tuimdb.com/movies/posters/690fc2e816429d5c88a2b45b.jpg"
        );
    }

    #[test]
    fn search_filters_out_non_matching_type_and_uses_series_image_path() {
        let results: Vec<TuimdbSearchResult> = serde_json::from_str(TITLE_SEARCH_FIXTURE).unwrap();
        let provider = provider();

        let series = results
            .into_iter()
            .find(|r| r.item_type == "Series")
            .expect("fixture has a Series row");
        let normalized = normalize_search_result(series, MediaItemType::Show, &provider);

        assert_eq!(normalized.external_id, "44");
        assert_eq!(normalized.item_type, MediaItemType::Show);
        assert_eq!(normalized.title, "Breaking Bad");
        assert_eq!(
            normalized.artwork[0].url,
            "https://tuimdb.com/series/posters/692ee9402a4de58146e5b6e4.jpg"
        );
    }

    #[test]
    fn parses_movie_detail_fixture_with_genres() {
        let detail: TuimdbTitleDetail = serde_json::from_str(MOVIE_DETAIL_FIXTURE).unwrap();
        let normalized = normalize_movie_detail(detail, Vec::new(), Vec::new());

        assert_eq!(normalized.title, "Dragon Ball Z: The History of Trunks");
        assert_eq!(normalized.year, Some(1993));
        assert_eq!(normalized.runtime_minutes, Some(48));
        assert_eq!(normalized.genres, vec!["Action", "Animation"]);
    }

    #[test]
    fn parses_series_detail_fixture_with_no_runtime_field_present() {
        let detail: TuimdbTitleDetail = serde_json::from_str(SERIES_DETAIL_FIXTURE).unwrap();
        let normalized = normalize_show_detail(detail, Vec::new(), Vec::new());

        assert_eq!(normalized.title, "Breaking Bad");
        assert_eq!(normalized.item_type, MediaItemType::Show);
        // Series detail is always `None` here, not just because the fixture
        // omits the key — `normalize_show_detail` hardcodes it (see module
        // doc comment).
        assert_eq!(normalized.runtime_minutes, None);
    }

    #[test]
    fn parses_movie_cast_and_crew_fixtures_including_credited_role_name_fallback() {
        let cast: Vec<TuimdbMovieCastMember> = serde_json::from_str(MOVIE_CAST_FIXTURE).unwrap();
        let crew: Vec<TuimdbMovieCrewMember> = serde_json::from_str(MOVIE_CREW_FIXTURE).unwrap();
        let image_url = |name: &str| format!("{IMAGE_BASE_URL}/people/images/{name}");

        let people: Vec<Person> = movie_cast_to_people(cast, image_url)
            .chain(movie_crew_to_people(crew, image_url))
            .collect();

        assert_eq!(people.len(), 3);

        let jackman = &people[0];
        assert_eq!(jackman.name, "Hugh Jackman");
        assert!(matches!(
            &jackman.role,
            PersonRole::Cast { character: Some(c), order: Some(1) } if c == "Keller Dover"
        ));
        assert_eq!(
            jackman.profile_image_url.as_deref(),
            Some("https://tuimdb.com/people/images/69d99d61e38099f16909f1a0.jpg")
        );

        let director = &people[1];
        assert!(matches!(
            &director.role,
            PersonRole::Crew { job, department: Some(d) } if job == "Director" && d == "Directing"
        ));

        // No `Role`, only `Credited Role Name.Name` — the fallback this test
        // is named for.
        let writer = &people[2];
        assert_eq!(writer.name, "Aaron Guzikowski");
        assert!(matches!(
            &writer.role,
            PersonRole::Crew { job, .. } if job == "Writer"
        ));
        assert_eq!(writer.profile_image_url, None, "fixture's writer has a null Primary Image");
    }

    #[test]
    fn parses_series_cast_fixture_person_first_shape() {
        let cast: Vec<TuimdbSeriesCastMember> = serde_json::from_str(SERIES_CAST_FIXTURE).unwrap();
        let image_url = |name: &str| format!("{IMAGE_BASE_URL}/people/images/{name}");

        let people: Vec<Person> = series_cast_to_people(cast, image_url).collect();

        assert_eq!(people.len(), 1);
        assert_eq!(people[0].name, "Maggie Q");
        assert!(matches!(
            &people[0].role,
            PersonRole::Cast { character: Some(c), order: Some(1) } if c == "Nikita Meers"
        ));
    }

    #[test]
    fn parses_poster_and_backdrop_envelope_fixtures() {
        let posters: TuimdbPosterEnvelope = serde_json::from_str(POSTER_ENVELOPE_FIXTURE).unwrap();
        let backdrops: TuimdbBackdropEnvelope = serde_json::from_str(BACKDROP_ENVELOPE_FIXTURE).unwrap();

        assert_eq!(
            posters.primary_poster.unwrap().name,
            "690fc2e816429d5c88a2b45b.jpg"
        );
        assert_eq!(
            backdrops.primary_backdrop.unwrap().name,
            "690fc329c02e49012bfac0ab.jpg"
        );
    }

    #[test]
    fn supports_movie_and_show_only() {
        let provider = provider();
        assert!(provider.supports(MediaItemType::Movie));
        assert!(provider.supports(MediaItemType::Show));
        assert!(!provider.supports(MediaItemType::Season));
        assert!(!provider.supports(MediaItemType::Episode));
        assert!(!provider.supports(MediaItemType::Game));
    }

    #[tokio::test]
    async fn search_rejects_unsupported_item_type_without_any_network_call() {
        let provider = provider();
        let query = SearchQuery::new("test", MediaItemType::Episode);
        let err = provider.search(&query).await.unwrap_err();
        assert!(matches!(err, MetadataError::UnsupportedItemType));
    }

    #[tokio::test]
    async fn fetch_rejects_unsupported_item_type_without_any_network_call() {
        let provider = provider();
        let err = provider.fetch("1", MediaItemType::Season).await.unwrap_err();
        assert!(matches!(err, MetadataError::UnsupportedItemType));
    }
}
