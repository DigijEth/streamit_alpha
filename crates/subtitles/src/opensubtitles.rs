//! [`SubtitleProvider`] implementation backed by the OpenSubtitles REST API
//! (`https://api.opensubtitles.com/api/v1`).
//!
//! The API key is read from an env var (`OPENSUBTITLES_API_KEY` by
//! default) at construction time via [`OpenSubtitlesProvider::from_env`].
//! Per the task requirements, a missing key does not panic — it's stored as
//! `None` and turned into a [`SubtitlesError::MissingApiKey`] the first time
//! `search`/`download` is actually called, so a server can start up fine
//! with this provider registered-but-unconfigured.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use api_types::{SubtitleCandidate, SubtitleFile, SubtitleQuery};
use serde::Deserialize;

use crate::error::{Result, SubtitlesError};
use crate::provider::SubtitleProvider;

pub const PROVIDER_KEY: &str = "opensubtitles";

/// Default env var this provider reads its API key from. Overridable via
/// [`OpenSubtitlesProvider::new`] for tests / alternate deployments.
pub const DEFAULT_API_KEY_ENV_VAR: &str = "OPENSUBTITLES_API_KEY";

const DEFAULT_BASE_URL: &str = "https://api.opensubtitles.com/api/v1";
const USER_AGENT: &str = concat!("streamit/", env!("CARGO_PKG_VERSION"));

pub struct OpenSubtitlesProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    /// Directory downloaded subtitle files are written into. Configurable —
    /// never hardcoded — per the task requirements.
    download_dir: PathBuf,
}

impl OpenSubtitlesProvider {
    /// Builds a provider with an explicit (possibly absent) API key and
    /// download directory. Does not touch the filesystem or environment;
    /// use [`Self::from_env`] to read the key from `OPENSUBTITLES_API_KEY`.
    pub fn new(api_key: Option<String>, download_dir: impl Into<PathBuf>) -> Self {
        Self::with_base_url(api_key, download_dir, DEFAULT_BASE_URL.to_owned())
    }

    /// Same as [`Self::new`] but pointed at an alternate base URL — useful
    /// for pointing at a mock server in tests.
    pub fn with_base_url(
        api_key: Option<String>,
        download_dir: impl Into<PathBuf>,
        base_url: String,
    ) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            base_url,
            api_key,
            download_dir: download_dir.into(),
        }
    }

    /// Reads the API key from `OPENSUBTITLES_API_KEY` (or `env_var`, if
    /// given) if it's set. Never panics or errors if the variable is
    /// absent or invalid — the resulting provider simply has no key until
    /// one is supplied, and `search`/`download` will report that clearly
    /// at call time instead.
    pub fn from_env(download_dir: impl Into<PathBuf>, env_var: Option<&str>) -> Self {
        let key = std::env::var(env_var.unwrap_or(DEFAULT_API_KEY_ENV_VAR)).ok();
        Self::new(key, download_dir)
    }

    fn require_api_key(&self) -> Result<&str> {
        self.api_key
            .as_deref()
            .ok_or(SubtitlesError::MissingApiKey {
                provider: PROVIDER_KEY,
                env_var: DEFAULT_API_KEY_ENV_VAR,
            })
    }
}

#[async_trait::async_trait]
impl SubtitleProvider for OpenSubtitlesProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    async fn search(&self, query: SubtitleQuery) -> Result<Vec<SubtitleCandidate>> {
        let api_key = self.require_api_key()?;

        let mut params: Vec<(&str, String)> = Vec::new();
        params.push(("query", query.title.clone()));
        if let Some(year) = query.year {
            params.push(("year", year.to_string()));
        }
        if let Some(season) = query.season_number {
            params.push(("season_number", season.to_string()));
        }
        if let Some(episode) = query.episode_number {
            params.push(("episode_number", episode.to_string()));
        }
        if let Some(imdb_id) = &query.imdb_id {
            params.push(("imdb_id", imdb_id.clone()));
        }
        if !query.languages.is_empty() {
            params.push(("languages", query.languages.join(",")));
        }
        params.push((
            "type",
            match query.item_type {
                api_types::MediaItemType::Episode => "episode".to_owned(),
                _ => "movie".to_owned(),
            },
        ));

        let response = self
            .client
            .get(format!("{}/subtitles", self.base_url))
            .header("Api-Key", api_key)
            .query(&params)
            .send()
            .await
            .map_err(|source| SubtitlesError::Request {
                provider: PROVIDER_KEY,
                source,
            })?;

        let response = error_for_status(response).await?;

        let body: OsSearchResponse =
            response
                .json()
                .await
                .map_err(|source| SubtitlesError::Request {
                    provider: PROVIDER_KEY,
                    source,
                })?;

        Ok(body
            .data
            .into_iter()
            .filter_map(|item| item.into_candidate())
            .collect())
    }

    async fn download(&self, candidate: &SubtitleCandidate) -> Result<SubtitleFile> {
        if candidate.provider_key != PROVIDER_KEY {
            return Err(SubtitlesError::ProviderMismatch {
                expected: PROVIDER_KEY,
                actual: candidate.provider_key.clone(),
            });
        }
        let api_key = self.require_api_key()?;

        let file_id: i64 = candidate
            .provider_external_id
            .parse()
            .map_err(|_| SubtitlesError::Provider {
                provider: PROVIDER_KEY,
                message: format!(
                    "candidate external id {:?} is not a numeric OpenSubtitles file_id",
                    candidate.provider_external_id
                ),
            })?;

        let response = self
            .client
            .post(format!("{}/download", self.base_url))
            .header("Api-Key", api_key)
            .json(&serde_json::json!({ "file_id": file_id }))
            .send()
            .await
            .map_err(|source| SubtitlesError::Request {
                provider: PROVIDER_KEY,
                source,
            })?;

        let response = error_for_status(response).await?;

        let download: OsDownloadResponse =
            response
                .json()
                .await
                .map_err(|source| SubtitlesError::Request {
                    provider: PROVIDER_KEY,
                    source,
                })?;

        let file_response = self
            .client
            .get(&download.link)
            .send()
            .await
            .map_err(|source| SubtitlesError::Request {
                provider: PROVIDER_KEY,
                source,
            })?;
        let file_response = error_for_status(file_response).await?;

        let bytes = file_response
            .bytes()
            .await
            .map_err(|source| SubtitlesError::Request {
                provider: PROVIDER_KEY,
                source,
            })?;

        let format = candidate
            .format
            .clone()
            .or_else(|| {
                download
                    .file_name
                    .as_deref()
                    .and_then(extension_of)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "srt".to_owned());

        let download_hash = content_hash(&bytes);

        tokio::fs::create_dir_all(&self.download_dir)
            .await
            .map_err(|source| SubtitlesError::Io {
                path: self.download_dir.display().to_string(),
                source,
            })?;

        let file_name = format!(
            "{}-{}-{}.{}",
            PROVIDER_KEY, candidate.provider_external_id, candidate.language, format
        );
        let file_path = self.download_dir.join(&file_name);

        tokio::fs::write(&file_path, &bytes)
            .await
            .map_err(|source| SubtitlesError::Io {
                path: file_path.display().to_string(),
                source,
            })?;

        Ok(SubtitleFile {
            provider_key: PROVIDER_KEY.to_owned(),
            provider_external_id: candidate.provider_external_id.clone(),
            language: candidate.language.clone(),
            is_forced: candidate.is_forced,
            is_sdh: candidate.is_sdh,
            format,
            download_hash,
            file_path: file_path.display().to_string(),
            file_size_bytes: bytes.len() as u64,
        })
    }
}

async fn error_for_status(response: reqwest::Response) -> Result<reqwest::Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(SubtitlesError::ApiStatus {
        provider: PROVIDER_KEY,
        status,
        body,
    })
}

fn extension_of(file_name: &str) -> Option<&str> {
    Path::new(file_name).extension().and_then(|e| e.to_str())
}

/// Cheap, dependency-free content hash used for `download_hash` /
/// de-duplication. OpenSubtitles' REST v1 search response doesn't expose a
/// stable subtitle-content hash the way the legacy XML-RPC API's
/// `SubHash` did, so this hashes the bytes actually downloaded instead of
/// relying on an upstream field that may not be present.
fn content_hash(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[derive(Debug, Deserialize, Default)]
struct OsSearchResponse {
    #[serde(default)]
    data: Vec<OsSearchResultItem>,
}

#[derive(Debug, Deserialize)]
struct OsSearchResultItem {
    #[serde(default)]
    attributes: OsSearchResultAttributes,
}

impl OsSearchResultItem {
    /// One OpenSubtitles "subtitle" can bundle multiple release files
    /// (multi-CD releases); we surface the first file as the downloadable
    /// candidate. Items with no files at all (shouldn't normally happen)
    /// are dropped rather than producing an undownloadable candidate.
    fn into_candidate(self) -> Option<SubtitleCandidate> {
        let attrs = self.attributes;
        let first_file = attrs.files.into_iter().next()?;
        let format = first_file.file_name.as_deref().and_then(extension_of);

        Some(SubtitleCandidate {
            provider_key: PROVIDER_KEY.to_owned(),
            provider_external_id: first_file.file_id.to_string(),
            language: attrs.language.unwrap_or_default(),
            is_forced: attrs.foreign_parts_only.unwrap_or(false),
            is_sdh: attrs.hearing_impaired.unwrap_or(false),
            format: format.map(str::to_owned),
            download_hash: None,
            release_name: attrs.release,
            download_count: attrs.download_count,
            rating: attrs.ratings,
        })
    }
}

#[derive(Debug, Deserialize, Default)]
struct OsSearchResultAttributes {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    download_count: Option<i64>,
    #[serde(default)]
    ratings: Option<f64>,
    #[serde(default)]
    hearing_impaired: Option<bool>,
    #[serde(default)]
    foreign_parts_only: Option<bool>,
    #[serde(default)]
    release: Option<String>,
    #[serde(default)]
    files: Vec<OsSubtitleFileAttr>,
}

#[derive(Debug, Deserialize)]
struct OsSubtitleFileAttr {
    file_id: i64,
    #[serde(default)]
    file_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OsDownloadResponse {
    link: String,
    #[serde(default)]
    file_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use api_types::MediaItemType;
    use uuid::Uuid;

    use super::*;

    fn sample_query() -> SubtitleQuery {
        SubtitleQuery {
            media_item_id: Uuid::new_v4(),
            item_type: MediaItemType::Movie,
            title: "Arrival".to_owned(),
            year: Some(2016),
            season_number: None,
            episode_number: None,
            imdb_id: None,
            languages: vec!["en".to_owned()],
            file_name: None,
        }
    }

    // ---- OsSearchResponse / OsSearchResultItem parsing -------------------
    //
    // These exercise the real Deserialize impls plus `into_candidate()`
    // against fixture JSON strings shaped like OpenSubtitles' actual REST
    // v1 `/subtitles` response — no network access involved.

    const FULL_SEARCH_FIXTURE: &str = r#"
    {
        "total_pages": 1,
        "total_count": 2,
        "data": [
            {
                "id": "1234",
                "type": "subtitle",
                "attributes": {
                    "subtitle_id": "1234",
                    "language": "en",
                    "download_count": 98765,
                    "ratings": 8.5,
                    "hearing_impaired": true,
                    "foreign_parts_only": false,
                    "release": "Arrival.2016.1080p.WEB-DL",
                    "files": [
                        { "file_id": 555111, "file_name": "arrival.2016.en.srt" },
                        { "file_id": 555112, "file_name": "arrival.2016.en.cd2.srt" }
                    ]
                }
            },
            {
                "id": "5678",
                "type": "subtitle",
                "attributes": {
                    "subtitle_id": "5678",
                    "language": "es",
                    "files": []
                }
            }
        ]
    }
    "#;

    #[test]
    fn parses_full_fixture_into_expected_candidates() {
        let parsed: OsSearchResponse =
            serde_json::from_str(FULL_SEARCH_FIXTURE).expect("fixture should parse");
        assert_eq!(parsed.data.len(), 2);

        let candidates: Vec<SubtitleCandidate> = parsed
            .data
            .into_iter()
            .filter_map(|item| item.into_candidate())
            .collect();

        // The second item has no `files`, so it must be dropped rather than
        // producing an undownloadable candidate.
        assert_eq!(candidates.len(), 1);

        let candidate = &candidates[0];
        assert_eq!(candidate.provider_key, PROVIDER_KEY);
        // Only the first bundled file becomes the candidate.
        assert_eq!(candidate.provider_external_id, "555111");
        assert_eq!(candidate.language, "en");
        assert_eq!(candidate.format.as_deref(), Some("srt"));
        assert!(candidate.is_sdh);
        assert!(!candidate.is_forced);
        assert_eq!(
            candidate.release_name.as_deref(),
            Some("Arrival.2016.1080p.WEB-DL")
        );
        assert_eq!(candidate.download_count, Some(98765));
        assert_eq!(candidate.rating, Some(8.5));
        assert_eq!(candidate.download_hash, None);
    }

    #[test]
    fn parses_minimal_fixture_with_defaults() {
        let minimal = r#"{ "data": [ { "attributes": { "files": [ { "file_id": 42 } ] } } ] }"#;

        let parsed: OsSearchResponse =
            serde_json::from_str(minimal).expect("minimal fixture should parse");
        let candidates: Vec<SubtitleCandidate> = parsed
            .data
            .into_iter()
            .filter_map(|item| item.into_candidate())
            .collect();

        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.provider_external_id, "42");
        // Missing optional attributes fall back to their defaults rather
        // than failing to parse.
        assert_eq!(candidate.language, "");
        assert_eq!(candidate.format, None, "no file_name means no extension");
        assert!(!candidate.is_forced);
        assert!(!candidate.is_sdh);
        assert_eq!(candidate.release_name, None);
        assert_eq!(candidate.download_count, None);
        assert_eq!(candidate.rating, None);
    }

    #[test]
    fn empty_data_array_yields_no_candidates() {
        let parsed: OsSearchResponse =
            serde_json::from_str(r#"{ "data": [] }"#).expect("empty data array should parse");
        assert!(parsed.data.is_empty());
    }

    #[test]
    fn missing_data_field_defaults_to_empty() {
        // `data` is `#[serde(default)]`, so a response missing the field
        // entirely (rather than an empty array) must still parse cleanly.
        let parsed: OsSearchResponse =
            serde_json::from_str("{}").expect("response with no `data` field should parse");
        assert!(parsed.data.is_empty());
    }

    #[test]
    fn item_with_no_files_is_dropped_not_errored() {
        let item: OsSearchResultItem =
            serde_json::from_str(r#"{ "attributes": { "language": "en", "files": [] } }"#)
                .unwrap();
        assert!(item.into_candidate().is_none());
    }

    #[test]
    fn malformed_json_fails_to_parse() {
        let err = serde_json::from_str::<OsSearchResponse>("not json at all").unwrap_err();
        // Just asserting it's an error (not a panic) and stays a
        // serde_json::Error, matching what `SubtitlesError::Decode` wraps.
        let _: serde_json::Error = err;
    }

    #[test]
    fn file_id_wrong_type_fails_to_parse() {
        // `file_id` must be numeric; a string in its place should fail
        // deserialization rather than silently coercing.
        let bad = r#"{ "data": [ { "attributes": { "files": [ { "file_id": "not-a-number" } ] } } ] }"#;
        assert!(serde_json::from_str::<OsSearchResponse>(bad).is_err());
    }

    // ---- OsDownloadResponse parsing ---------------------------------------

    #[test]
    fn parses_download_response_with_file_name() {
        let body = r#"{ "link": "https://example.com/dl/abc.srt", "file_name": "abc.srt" }"#;
        let parsed: OsDownloadResponse = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.link, "https://example.com/dl/abc.srt");
        assert_eq!(parsed.file_name.as_deref(), Some("abc.srt"));
    }

    #[test]
    fn parses_download_response_without_file_name() {
        let body = r#"{ "link": "https://example.com/dl/abc.srt" }"#;
        let parsed: OsDownloadResponse = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.file_name, None);
    }

    // ---- Missing API key handling ------------------------------------

    #[tokio::test]
    async fn search_without_api_key_errors_clearly_instead_of_panicking() {
        let provider = OpenSubtitlesProvider::new(None, std::env::temp_dir());

        let err = provider
            .search(sample_query())
            .await
            .expect_err("search with no API key must error, not panic");

        match err {
            SubtitlesError::MissingApiKey { provider, env_var } => {
                assert_eq!(provider, PROVIDER_KEY);
                assert_eq!(env_var, DEFAULT_API_KEY_ENV_VAR);
            }
            other => panic!("expected MissingApiKey, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn download_without_api_key_errors_clearly_instead_of_panicking() {
        let provider = OpenSubtitlesProvider::new(None, std::env::temp_dir());
        let candidate = SubtitleCandidate {
            provider_key: PROVIDER_KEY.to_owned(),
            provider_external_id: "555111".to_owned(),
            language: "en".to_owned(),
            is_forced: false,
            is_sdh: false,
            format: Some("srt".to_owned()),
            download_hash: None,
            release_name: None,
            download_count: None,
            rating: None,
        };

        let err = provider
            .download(&candidate)
            .await
            .expect_err("download with no API key must error, not panic");

        match err {
            SubtitlesError::MissingApiKey { provider, env_var } => {
                assert_eq!(provider, PROVIDER_KEY);
                assert_eq!(env_var, DEFAULT_API_KEY_ENV_VAR);
            }
            other => panic!("expected MissingApiKey, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn download_rejects_candidate_from_a_different_provider_before_touching_key() {
        // Provider mismatch is checked ahead of the API key, so this must
        // report ProviderMismatch even though no key is configured either.
        let provider = OpenSubtitlesProvider::new(None, std::env::temp_dir());
        let candidate = SubtitleCandidate {
            provider_key: "some-other-provider".to_owned(),
            provider_external_id: "1".to_owned(),
            language: "en".to_owned(),
            is_forced: false,
            is_sdh: false,
            format: None,
            download_hash: None,
            release_name: None,
            download_count: None,
            rating: None,
        };

        let err = provider.download(&candidate).await.unwrap_err();
        match err {
            SubtitlesError::ProviderMismatch { expected, actual } => {
                assert_eq!(expected, PROVIDER_KEY);
                assert_eq!(actual, "some-other-provider");
            }
            other => panic!("expected ProviderMismatch, got {other:?}"),
        }
    }

    #[test]
    fn from_env_has_no_key_when_var_is_unset() {
        let provider =
            OpenSubtitlesProvider::from_env(std::env::temp_dir(), Some("STREAMIT_TEST_UNSET_OS_KEY"));
        assert!(provider.require_api_key().is_err());
    }

    #[test]
    fn from_env_picks_up_the_configured_var() {
        let var_name = "STREAMIT_TEST_SET_OS_KEY";
        // SAFETY: this test owns a var name unique to it, so concurrent
        // tests reading/writing other env vars are unaffected.
        unsafe {
            std::env::set_var(var_name, "sekret-123");
        }
        let provider = OpenSubtitlesProvider::from_env(std::env::temp_dir(), Some(var_name));
        unsafe {
            std::env::remove_var(var_name);
        }

        assert_eq!(provider.require_api_key().unwrap(), "sekret-123");
    }
}
