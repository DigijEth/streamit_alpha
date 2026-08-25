//! IGDB (Internet Game Database) provider — the descriptive half of game
//! metadata: title, summary, release year, genres, player count, cover art.
//!
//! # Why IGDB
//!
//! Three sources were on the table for game metadata, and the split between
//! them is not close:
//!
//! * **IGDB** covers every console this server scans, back to the Atari
//!   2600, with the fields a library page actually needs — `summary`,
//!   `first_release_date`, `genres`, `game_modes`, `multiplayer_modes` (the
//!   only one of the three with a real player count) and cover art at
//!   several resolutions. Its query language lets one request return the
//!   whole record instead of a search followed by N detail fetches. The
//!   cost is authentication: IGDB moved to Twitch OAuth, so an operator has
//!   to register a Twitch application and supply a client id and secret.
//! * **TheGamesDB** is free and has decent art, but still requires a key
//!   (issued by hand on their forum, with a monthly request allowance), and
//!   its coverage of non-US releases and of anything past the sixth
//!   generation is patchy. Paying the same "operator must obtain a key"
//!   cost for a thinner database is the wrong trade.
//! * **libretro's thumbnail repositories** need no key at all, but they are
//!   images and nothing else — no summary, no year, no genre, no player
//!   count. They cannot be the descriptive source; they are exactly right
//!   as the keyless artwork floor, which is why they are implemented
//!   separately in [`crate::providers::libretro`].
//!
//! So: IGDB for text and rich art when an operator configures it, libretro
//! thumbnails for box art always. A fresh install with nothing configured
//! still shows covers rather than a wall of blank tiles.
//!
//! # What an operator has to do to enable this
//!
//! 1. Register an application at <https://dev.twitch.tv/console/apps> —
//!    a Twitch account is required, an IGDB account is not.
//! 2. Copy the client id and client secret it issues.
//! 3. Paste both into the server's provider settings (Admin → API
//!    management), which writes them to `app_settings` and hot-reloads the
//!    registry. `IGDB_CLIENT_ID` / `IGDB_CLIENT_SECRET` environment
//!    variables work too, as the lower-precedence fallback every provider
//!    credential has.
//!
//! No key is compiled in, and none ever will be. This project ships no
//! credentials.
//!
//! # Degrading without credentials
//!
//! Unconfigured, [`IgdbProvider::search`] returns an empty candidate list
//! rather than [`MetadataError::MissingApiKey`]. That differs from
//! TMDB/OMDb on purpose: those are the *only* source for their item type,
//! so a missing key there is a configuration problem worth surfacing
//! loudly. Here a second, keyless provider is registered alongside and will
//! answer the same query, so an error from this one would be noise on every
//! single ROM in the library for a deployment that has simply chosen not to
//! configure IGDB. `fetch` still errors, because reaching it means a
//! candidate this provider produced was selected, which cannot happen
//! unless it was configured.
//!
//! # Authentication mechanics
//!
//! Twitch client-credentials tokens last about 60 days. One is fetched on
//! the first call that needs it and cached in memory until shortly before
//! it expires; the cache is per-provider-instance, so a credential change
//! (which rebuilds the whole registry — see `plugin_api::providers`) throws
//! the old token away with the old instance. A 401 from IGDB drops the
//! cached token and retries once, which is what covers a token revoked
//! server-side before its stated expiry.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use time::OffsetDateTime;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::game::{GameFacts, GameLookup, GameSystem};
use crate::provider::MetadataProvider;
use crate::types::{Artwork, ExternalId, NormalizedMediaMetadata, SearchQuery};

const PROVIDER_KEY: &str = "igdb";
const CLIENT_ID_ENV_VAR: &str = "IGDB_CLIENT_ID";
const DEFAULT_BASE_URL: &str = "https://api.igdb.com/v4";
const DEFAULT_TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";

/// IGDB's image CDN takes a size token in the path. `t_cover_big_2x` is the
/// largest size the cover endpoint serves (528x748) — big enough for a
/// detail page, still a fraction of the original upload.
const COVER_IMAGE_TEMPLATE: &str = "https://images.igdb.com/igdb/image/upload/t_cover_big_2x";
/// Artworks and screenshots are landscape, and back a detail-page backdrop.
const BACKDROP_IMAGE_TEMPLATE: &str = "https://images.igdb.com/igdb/image/upload/t_1080p";

/// Refresh a token this long before its stated expiry, so a request that
/// starts just under the wire doesn't arrive just over it.
const TOKEN_EXPIRY_SLACK: Duration = Duration::from_secs(300);

/// How many candidates one search returns. IGDB's default limit is 10 and
/// its maximum is 500; 25 is enough for the confidence scorer to have real
/// alternatives on an ambiguous title without paying for a long tail nobody
/// reads.
const SEARCH_LIMIT: u32 = 25;

struct Credentials {
    client_id: String,
    client_secret: String,
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

pub struct IgdbProvider {
    client: reqwest::Client,
    /// `Some` only when *both* halves resolved — a client id without a
    /// secret cannot authenticate, so it is treated as unconfigured rather
    /// than as a half-working state that fails at the token endpoint.
    credentials: Option<Credentials>,
    /// Guarded by a plain `std::sync::Mutex`: every access is a clone-out or
    /// a store, never held across an `.await`, so there is no reason to pull
    /// an async mutex (and a tokio dependency) into this crate for it.
    token: Mutex<Option<CachedToken>>,
    base_url: String,
    token_url: String,
}

impl IgdbProvider {
    /// Builds a provider from already-resolved credentials (the DB-first,
    /// env-fallback chain in `plugin_api::providers` does the resolving).
    /// Never fails, matching every other provider's "construction always
    /// succeeds, configuration problems surface at call time" contract.
    pub fn new(client_id: Option<String>, client_secret: Option<String>) -> Self {
        let credentials = match (
            client_id.filter(|v| !v.trim().is_empty()),
            client_secret.filter(|v| !v.trim().is_empty()),
        ) {
            (Some(client_id), Some(client_secret)) => Some(Credentials {
                client_id,
                client_secret,
            }),
            _ => None,
        };
        Self {
            client: reqwest::Client::new(),
            credentials,
            token: Mutex::new(None),
            base_url: DEFAULT_BASE_URL.to_string(),
            token_url: DEFAULT_TOKEN_URL.to_string(),
        }
    }

    /// Reads both credentials straight from the environment, bypassing the
    /// DB-first chain. Same purpose as the other providers' `from_env` —
    /// callers outside `plugin_api::providers` (tests, tools) that just want
    /// env-only behaviour.
    pub fn from_env() -> Self {
        Self::new(
            std::env::var(CLIENT_ID_ENV_VAR).ok(),
            std::env::var("IGDB_CLIENT_SECRET").ok(),
        )
    }

    pub fn is_configured(&self) -> bool {
        self.credentials.is_some()
    }

    #[cfg(test)]
    fn with_urls(
        client_id: Option<String>,
        client_secret: Option<String>,
        base_url: String,
        token_url: String,
    ) -> Self {
        let mut provider = Self::new(client_id, client_secret);
        provider.base_url = base_url;
        provider.token_url = token_url;
        provider
    }

    fn cached_token(&self) -> Option<String> {
        let guard = self.token.lock().ok()?;
        let cached = guard.as_ref()?;
        (cached.expires_at > Instant::now()).then(|| cached.access_token.clone())
    }

    fn store_token(&self, access_token: String, expires_in: u64) {
        if let Ok(mut guard) = self.token.lock() {
            let lifetime = Duration::from_secs(expires_in).saturating_sub(TOKEN_EXPIRY_SLACK);
            *guard = Some(CachedToken {
                access_token,
                expires_at: Instant::now() + lifetime,
            });
        }
    }

    fn clear_token(&self) {
        if let Ok(mut guard) = self.token.lock() {
            *guard = None;
        }
    }

    fn require_credentials(&self) -> Result<&Credentials> {
        self.credentials.as_ref().ok_or(MetadataError::MissingApiKey {
            provider: PROVIDER_KEY,
            env_var: CLIENT_ID_ENV_VAR,
        })
    }

    /// Returns a usable bearer token, minting one if the cache is empty or
    /// stale.
    async fn access_token(&self) -> Result<String> {
        if let Some(token) = self.cached_token() {
            return Ok(token);
        }
        let credentials = self.require_credentials()?;

        let response = self
            .client
            .post(&self.token_url)
            .query(&[
                ("client_id", credentials.client_id.as_str()),
                ("client_secret", credentials.client_secret.as_str()),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .map_err(|source| MetadataError::Http {
                provider: PROVIDER_KEY,
                source,
            })?;

        let status = response.status();
        if !status.is_success() {
            // Deliberately does not echo the response body: a bad-credential
            // response from the token endpoint can quote the client id back,
            // and this message reaches logs.
            return Err(MetadataError::Api {
                provider: PROVIDER_KEY,
                status: status.as_u16(),
                message: "Twitch rejected the IGDB client credentials".to_string(),
            });
        }

        let token: TwitchTokenResponse = response.json().await.map_err(|source| MetadataError::Http {
            provider: PROVIDER_KEY,
            source,
        })?;
        self.store_token(token.access_token.clone(), token.expires_in);
        Ok(token.access_token)
    }

    /// Posts one Apicalypse query to an IGDB endpoint. A 401 clears the
    /// cached token and retries exactly once — see this module's comment on
    /// tokens revoked ahead of their stated expiry. One retry, not a loop:
    /// a second 401 means the credentials themselves are wrong, and
    /// hammering the token endpoint would not fix that.
    async fn query<T: for<'de> Deserialize<'de>>(&self, endpoint: &str, body: String) -> Result<Vec<T>> {
        match self.query_once(endpoint, body.clone()).await {
            Err(MetadataError::Api { status: 401, .. }) => {
                self.clear_token();
                self.query_once(endpoint, body).await
            }
            other => other,
        }
    }

    async fn query_once<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        body: String,
    ) -> Result<Vec<T>> {
        let client_id = self.require_credentials()?.client_id.clone();
        let token = self.access_token().await?;

        let response = self
            .client
            .post(format!("{}/{}", self.base_url, endpoint))
            .header("Client-ID", client_id)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .body(body)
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

        response.json::<Vec<T>>().await.map_err(|source| MetadataError::Http {
            provider: PROVIDER_KEY,
            source,
        })
    }
}

#[async_trait]
impl MetadataProvider for IgdbProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        matches!(item_type, MediaItemType::Game)
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>> {
        if !self.supports(query.item_type) {
            return Err(MetadataError::UnsupportedItemType);
        }
        if self.credentials.is_none() {
            // Not an error — see this module's "Degrading without
            // credentials" section.
            tracing::debug!(
                provider = PROVIDER_KEY,
                "no IGDB credentials configured; returning no candidates"
            );
            return Ok(Vec::new());
        }

        let lookup = GameLookup::from_query(query);
        if lookup.title.trim().is_empty() {
            return Ok(Vec::new());
        }

        let results: Vec<IgdbGame> = self.query("games", search_body(&lookup)).await?;
        Ok(results
            .into_iter()
            .map(|game| normalize_game(game, lookup.game_id.as_deref(), lookup.system.as_ref()))
            .collect())
    }

    async fn fetch(&self, external_id: &str, item_type: MediaItemType) -> Result<NormalizedMediaMetadata> {
        if !self.supports(item_type) {
            return Err(MetadataError::UnsupportedItemType);
        }
        let id = parse_external_id(external_id)?;

        let mut results: Vec<IgdbGame> = self.query("games", detail_body(id)).await?;
        if results.is_empty() {
            return Err(MetadataError::NotFound {
                provider: PROVIDER_KEY,
                external_id: external_id.to_string(),
            });
        }
        Ok(normalize_game(results.remove(0), None, None))
    }

    async fn game_facts(&self, external_id: &str) -> Result<GameFacts> {
        if self.credentials.is_none() {
            return Ok(GameFacts::default());
        }
        let id = parse_external_id(external_id)?;
        let mut results: Vec<IgdbGame> = self.query("games", detail_body(id)).await?;
        if results.is_empty() {
            return Err(MetadataError::NotFound {
                provider: PROVIDER_KEY,
                external_id: external_id.to_string(),
            });
        }
        Ok(game_facts_from(&results.remove(0)))
    }
}

/// IGDB's platform ids, which are stable numeric keys in its own namespace
/// rather than anything derivable from the name — so they have to be a
/// table. A system missing from here (or an unrecognised one) simply
/// contributes no `where platforms` clause: a slightly noisier candidate
/// list is better than a filter that excludes the right game.
fn igdb_platform_id(system: &GameSystem) -> Option<u32> {
    Some(match system {
        GameSystem::Nes => 18,
        GameSystem::Snes => 19,
        GameSystem::N64 => 4,
        GameSystem::GameBoy => 33,
        GameSystem::GameBoyColor => 22,
        GameSystem::GameBoyAdvance => 24,
        GameSystem::GameCube => 21,
        GameSystem::Wii => 5,
        GameSystem::Ps1 => 7,
        GameSystem::Ps2 => 8,
        GameSystem::Psp => 38,
        GameSystem::Genesis => 29,
        GameSystem::MasterSystem => 64,
        GameSystem::Saturn => 32,
        GameSystem::Dreamcast => 23,
        GameSystem::Atari2600 => 59,
        GameSystem::Other(_) => return None,
    })
}

/// The field list every query asks for. One request returns the whole
/// record — IGDB expands related tables inline with dotted paths, so there
/// is no search-then-N-detail-fetches round trip to pay for.
const FIELDS: &str = "fields name,summary,storyline,first_release_date,genres.name,\
cover.image_id,artworks.image_id,screenshots.image_id,game_modes.name,\
multiplayer_modes.onlinemax,multiplayer_modes.offlinemax,multiplayer_modes.splitscreen,\
platforms.id,platforms.name";

/// Builds the Apicalypse body for a title search.
///
/// The quotes around the search term are escaped rather than the term being
/// rejected: game titles legitimately contain quotes and backslashes
/// (`Zone of the Enders: The 2nd Runner`, fan-translated titles), and an
/// unescaped one would end the string literal mid-query.
fn search_body(lookup: &GameLookup) -> String {
    let mut body = format!("search \"{}\";\n{FIELDS};\n", escape_apicalypse(&lookup.title));
    if let Some(platform) = lookup.system.as_ref().and_then(igdb_platform_id) {
        body.push_str(&format!("where platforms = ({platform});\n"));
    }
    body.push_str(&format!("limit {SEARCH_LIMIT};\n"));
    body
}

fn detail_body(id: i64) -> String {
    format!("{FIELDS};\nwhere id = {id};\nlimit 1;\n")
}

fn escape_apicalypse(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_external_id(external_id: &str) -> Result<i64> {
    external_id
        .trim()
        .parse::<i64>()
        .map_err(|_| MetadataError::NotFound {
            provider: PROVIDER_KEY,
            external_id: external_id.to_string(),
        })
}

/// `first_release_date` is a Unix timestamp of the earliest release on any
/// platform. Converted in UTC: a release date is a calendar fact about the
/// game, not about the viewer, so applying a server-local offset would move
/// some January-1st releases into the previous year depending on where the
/// server sits.
fn release_year(timestamp: Option<i64>) -> Option<i32> {
    OffsetDateTime::from_unix_timestamp(timestamp?)
        .ok()
        .map(|dt| dt.year())
}

fn game_facts_from(game: &IgdbGame) -> GameFacts {
    // `multiplayer_modes` is per-platform, so a game can carry several rows
    // with different caps. The maximum across them is the honest answer to
    // "how many people can play this" for a library listing; narrowing it to
    // the exact platform row would need the platform id the ROM came from,
    // which is not part of this endpoint's key.
    let players = game
        .multiplayer_modes
        .iter()
        .flat_map(|mode| [mode.offlinemax, mode.onlinemax])
        .flatten()
        .filter(|n| *n > 0)
        .max()
        .or_else(|| {
            // No multiplayer row at all, but a "Single player" mode listed,
            // is a positive one-player answer rather than "unknown".
            game.game_modes
                .iter()
                .any(|m| m.name.eq_ignore_ascii_case("Single player"))
                .then_some(1)
        });

    GameFacts {
        players,
        game_modes: game.game_modes.iter().map(|m| m.name.clone()).collect(),
    }
}

/// Maps one IGDB record onto the shared normalized shape.
///
/// `game_id` is the console-assigned serial the query carried, echoed back
/// as a cross-reference so the persisted match records which physical disc
/// it was made against — IGDB itself has no field for it (see
/// [`crate::game`]'s comment on why serials cannot be queried).
fn normalize_game(
    game: IgdbGame,
    game_id: Option<&str>,
    system: Option<&GameSystem>,
) -> NormalizedMediaMetadata {
    let mut artwork = Vec::new();
    if let Some(cover) = &game.cover {
        artwork.push(Artwork {
            image_type: ArtworkType::Poster,
            url: format!("{COVER_IMAGE_TEMPLATE}/{}.jpg", cover.image_id),
            width: None,
            height: None,
        });
    }
    // Artworks are curated key art; screenshots are the fallback when a game
    // has none. Both land as backdrops, artworks first so the curated image
    // wins the "primary backdrop" slot.
    for image in game.artworks.iter().chain(game.screenshots.iter()) {
        artwork.push(Artwork {
            image_type: ArtworkType::Backdrop,
            url: format!("{BACKDROP_IMAGE_TEMPLATE}/{}.jpg", image.image_id),
            width: None,
            height: None,
        });
    }

    let external_ids = match (game_id, system) {
        (Some(game_id), Some(system)) => vec![ExternalId {
            source_key: format!("{}-game-id", system.as_str()),
            external_id: game_id.to_string(),
        }],
        (Some(game_id), None) => vec![ExternalId {
            source_key: "game-id".to_string(),
            external_id: game_id.to_string(),
        }],
        _ => Vec::new(),
    };

    NormalizedMediaMetadata {
        source_key: PROVIDER_KEY.to_string(),
        external_id: game.id.to_string(),
        item_type: MediaItemType::Game,
        title: game.name,
        original_title: None,
        // `storyline` is the longer, spoiler-tolerant text; `summary` is the
        // blurb a library page wants. Storyline is only used where a game
        // has no summary at all.
        overview: non_empty(game.summary).or_else(|| non_empty(game.storyline)),
        year: release_year(game.first_release_date),
        // A game's length is not a fixed runtime, so this field stays empty
        // rather than being filled with a playtime estimate that would be
        // rendered as a duration next to films.
        runtime_minutes: None,
        genres: game.genres.into_iter().map(|g| g.name).collect(),
        people: Vec::new(),
        artwork,
        external_ids,
    ratings: Vec::new(),
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

#[derive(Debug, Deserialize)]
struct TwitchTokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct IgdbGame {
    id: i64,
    name: String,
    summary: Option<String>,
    storyline: Option<String>,
    first_release_date: Option<i64>,
    #[serde(default)]
    genres: Vec<IgdbNamed>,
    cover: Option<IgdbImage>,
    #[serde(default)]
    artworks: Vec<IgdbImage>,
    #[serde(default)]
    screenshots: Vec<IgdbImage>,
    #[serde(default)]
    game_modes: Vec<IgdbNamed>,
    #[serde(default)]
    multiplayer_modes: Vec<IgdbMultiplayerMode>,
}

#[derive(Debug, Deserialize)]
struct IgdbNamed {
    name: String,
}

#[derive(Debug, Deserialize)]
struct IgdbImage {
    image_id: String,
}

#[derive(Debug, Deserialize)]
struct IgdbMultiplayerMode {
    onlinemax: Option<i32>,
    offlinemax: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a real `POST /v4/games` response for Final Fantasy VII,
    /// keeping one of every shape the normalizer reads plus the null and
    /// missing-key cases IGDB actually emits.
    const GAME_FIXTURE: &str = r#"[
      {
        "id": 427,
        "name": "Final Fantasy VII",
        "summary": "Final Fantasy VII follows the mercenary Cloud Strife as he joins an eco-terrorist group.",
        "storyline": "Cloud Strife, a former member of SOLDIER, joins AVALANCHE.",
        "first_release_date": 855360000,
        "genres": [{ "name": "Role-playing (RPG)" }, { "name": "Adventure" }],
        "cover": { "image_id": "co1r7f" },
        "artworks": [{ "image_id": "ar5rt" }],
        "screenshots": [{ "image_id": "sc8kq" }],
        "game_modes": [{ "name": "Single player" }],
        "multiplayer_modes": [
          { "onlinemax": null, "offlinemax": 2, "splitscreen": true },
          { "onlinemax": 4, "offlinemax": null, "splitscreen": false }
        ],
        "platforms": [{ "id": 7, "name": "PlayStation" }]
      },
      {
        "id": 1000,
        "name": "A Game With Almost Nothing",
        "platforms": [{ "id": 7, "name": "PlayStation" }]
      }
    ]"#;

    fn unconfigured() -> IgdbProvider {
        IgdbProvider::with_urls(
            None,
            None,
            DEFAULT_BASE_URL.to_string(),
            DEFAULT_TOKEN_URL.to_string(),
        )
    }

    fn configured() -> IgdbProvider {
        IgdbProvider::with_urls(
            Some("client".to_string()),
            Some("secret".to_string()),
            DEFAULT_BASE_URL.to_string(),
            DEFAULT_TOKEN_URL.to_string(),
        )
    }

    fn ps1_query(title: &str) -> SearchQuery {
        SearchQuery::new(title, MediaItemType::Game).with_system(Some("ps1".to_string()))
    }

    #[test]
    fn supports_games_only() {
        let provider = unconfigured();
        assert!(provider.supports(MediaItemType::Game));
        assert!(!provider.supports(MediaItemType::Movie));
        assert!(!provider.supports(MediaItemType::Show));
        assert!(!provider.supports(MediaItemType::Season));
        assert!(!provider.supports(MediaItemType::Episode));
    }

    #[test]
    fn both_credential_halves_are_required_to_count_as_configured() {
        assert!(!IgdbProvider::new(None, None).is_configured());
        assert!(!IgdbProvider::new(Some("id".into()), None).is_configured());
        assert!(!IgdbProvider::new(None, Some("secret".into())).is_configured());
        assert!(!IgdbProvider::new(Some("  ".into()), Some("secret".into())).is_configured());
        assert!(IgdbProvider::new(Some("id".into()), Some("secret".into())).is_configured());
    }

    #[tokio::test]
    async fn search_without_credentials_returns_no_candidates_instead_of_an_error() {
        let provider = unconfigured();
        let results = provider
            .search(&ps1_query("Final Fantasy VII"))
            .await
            .expect("keyless search must not error");
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn game_facts_without_credentials_are_empty_rather_than_an_error() {
        let facts = unconfigured().game_facts("427").await.expect("must not error");
        assert!(facts.is_empty());
    }

    #[tokio::test]
    async fn search_rejects_non_game_item_types_without_any_network_call() {
        let provider = configured();
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie);
        assert!(matches!(
            provider.search(&query).await.unwrap_err(),
            MetadataError::UnsupportedItemType
        ));
    }

    #[tokio::test]
    async fn fetch_rejects_a_non_numeric_id_without_any_network_call() {
        let provider = configured();
        let err = provider
            .fetch("not-an-igdb-id", MediaItemType::Game)
            .await
            .unwrap_err();
        assert!(matches!(err, MetadataError::NotFound { external_id, .. }
            if external_id == "not-an-igdb-id"));
    }

    #[test]
    fn search_body_filters_by_platform_when_the_system_is_known() {
        let lookup = GameLookup::from_query(&ps1_query("Final Fantasy VII (USA) (Disc 1)"));
        let body = search_body(&lookup);
        assert!(body.starts_with("search \"Final Fantasy VII\";"), "body was: {body}");
        assert!(body.contains("where platforms = (7);"));
        assert!(body.contains("limit 25;"));
    }

    #[test]
    fn search_body_omits_the_platform_filter_for_an_unmapped_system() {
        let query =
            SearchQuery::new("Metal Slug", MediaItemType::Game).with_system(Some("Neo Geo".into()));
        let body = search_body(&GameLookup::from_query(&query));
        assert!(!body.contains("where platforms"), "body was: {body}");
    }

    #[test]
    fn search_body_escapes_quotes_in_a_title() {
        let query = SearchQuery::new("Say \"Hello\"", MediaItemType::Game);
        let body = search_body(&GameLookup::from_query(&query));
        assert!(body.starts_with("search \"Say \\\"Hello\\\"\";"), "body was: {body}");
    }

    #[test]
    fn parses_a_realistic_games_payload() {
        let games: Vec<IgdbGame> = serde_json::from_str(GAME_FIXTURE).unwrap();
        assert_eq!(games.len(), 2);

        let normalized = normalize_game(
            games.into_iter().next().unwrap(),
            Some("SCUS-94163"),
            Some(&GameSystem::Ps1),
        );

        assert_eq!(normalized.source_key, "igdb");
        assert_eq!(normalized.external_id, "427");
        assert_eq!(normalized.title, "Final Fantasy VII");
        assert_eq!(normalized.item_type, MediaItemType::Game);
        assert_eq!(normalized.year, Some(1997));
        assert_eq!(normalized.genres, ["Role-playing (RPG)", "Adventure"]);
        assert!(normalized
            .overview
            .as_deref()
            .unwrap()
            .starts_with("Final Fantasy VII follows"));

        let posters: Vec<_> = normalized.artwork_of(ArtworkType::Poster).collect();
        assert_eq!(posters.len(), 1);
        assert_eq!(
            posters[0].url,
            "https://images.igdb.com/igdb/image/upload/t_cover_big_2x/co1r7f.jpg"
        );
        let backdrops: Vec<_> = normalized.artwork_of(ArtworkType::Backdrop).collect();
        assert_eq!(backdrops.len(), 2, "artwork then screenshot");
        assert!(backdrops[0].url.ends_with("/ar5rt.jpg"), "curated artwork ranks first");

        assert_eq!(
            normalized.external_ids[0].source_key, "ps1-game-id",
            "the serial the query carried is echoed back as provenance"
        );
        assert_eq!(normalized.external_ids[0].external_id, "SCUS-94163");
    }

    #[test]
    fn a_sparse_record_normalizes_without_panicking() {
        let games: Vec<IgdbGame> = serde_json::from_str(GAME_FIXTURE).unwrap();
        let normalized = normalize_game(games.into_iter().nth(1).unwrap(), None, None);

        assert_eq!(normalized.title, "A Game With Almost Nothing");
        assert_eq!(normalized.overview, None);
        assert_eq!(normalized.year, None);
        assert!(normalized.genres.is_empty());
        assert!(normalized.artwork.is_empty());
        assert!(normalized.external_ids.is_empty());
    }

    #[test]
    fn overview_falls_back_to_storyline_when_there_is_no_summary() {
        let json = r#"[{ "id": 1, "name": "X", "summary": "   ", "storyline": "A long tale." }]"#;
        let games: Vec<IgdbGame> = serde_json::from_str(json).unwrap();
        let normalized = normalize_game(games.into_iter().next().unwrap(), None, None);
        assert_eq!(normalized.overview.as_deref(), Some("A long tale."));
    }

    #[test]
    fn player_count_is_the_maximum_across_per_platform_multiplayer_rows() {
        let games: Vec<IgdbGame> = serde_json::from_str(GAME_FIXTURE).unwrap();
        let facts = game_facts_from(&games[0]);
        assert_eq!(facts.players, Some(4), "offline 2 vs online 4");
        assert_eq!(facts.game_modes, ["Single player"]);
    }

    #[test]
    fn a_single_player_only_game_reports_one_player_not_unknown() {
        let json = r#"[{ "id": 1, "name": "X", "game_modes": [{ "name": "Single player" }] }]"#;
        let games: Vec<IgdbGame> = serde_json::from_str(json).unwrap();
        assert_eq!(game_facts_from(&games[0]).players, Some(1));
    }

    #[test]
    fn a_game_with_no_mode_information_reports_an_unknown_player_count() {
        let json = r#"[{ "id": 1, "name": "X" }]"#;
        let games: Vec<IgdbGame> = serde_json::from_str(json).unwrap();
        assert_eq!(game_facts_from(&games[0]).players, None);
    }

    #[test]
    fn parses_the_twitch_token_response() {
        let json = r#"{"access_token":"abc123","expires_in":5184000,"token_type":"bearer"}"#;
        let token: TwitchTokenResponse = serde_json::from_str(json).unwrap();
        assert_eq!(token.access_token, "abc123");
        assert_eq!(token.expires_in, 5_184_000);
    }

    #[test]
    fn a_cached_token_is_reused_until_it_nears_expiry() {
        let provider = configured();
        assert_eq!(provider.cached_token(), None);

        provider.store_token("token-a".to_string(), 5_184_000);
        assert_eq!(provider.cached_token().as_deref(), Some("token-a"));

        // A token whose remaining life is inside the refresh slack is
        // treated as already gone.
        provider.store_token("token-b".to_string(), TOKEN_EXPIRY_SLACK.as_secs());
        assert_eq!(provider.cached_token(), None);

        provider.store_token("token-c".to_string(), 5_184_000);
        provider.clear_token();
        assert_eq!(provider.cached_token(), None);
    }

    #[test]
    fn release_year_reads_the_timestamp_in_utc() {
        // 1997-02-07, Final Fantasy VII's Japanese release.
        assert_eq!(release_year(Some(855_360_000)), Some(1997));
        assert_eq!(release_year(None), None);
    }
}
