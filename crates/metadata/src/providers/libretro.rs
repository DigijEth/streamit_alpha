//! libretro thumbnail provider — box art with no API key, no account, and
//! no registration of any kind.
//!
//! # What this is and why it is registered by default
//!
//! The libretro project publishes a thumbnail set for every system its
//! database covers, served as plain static files from
//! <https://thumbnails.libretro.com>. There is no API: the URL *is* the
//! query. A file lives at
//!
//! ```text
//! /{system directory}/{Named_Boxarts|Named_Snaps|Named_Titles}/{release name}.png
//! ```
//!
//! where the system directory and the release name are the libretro
//! database's own spellings — which are the No-Intro (cartridge) and Redump
//! (disc) catalogue names, the same names ROM files themselves almost always
//! carry.
//!
//! That makes this the artwork floor for a fresh install. IGDB
//! ([`crate::providers::igdb`]) is the richer source but needs an operator
//! to register a Twitch application first; until they do, a ROM library
//! would otherwise be a wall of blank tiles. This provider needs nothing
//! configured, so it is registered enabled out of the box, exactly like
//! TVmaze on the TV side.
//!
//! # What it cannot do
//!
//! Images only. There is no summary, no release year, no genre and no
//! player count to be had here — the repository holds nothing but pictures.
//! Results from this provider therefore carry a title (the cleaned filename
//! title the query already had) and artwork, and every descriptive field is
//! left empty so that a match applied from here cannot overwrite text a
//! richer provider supplied. It is a complement to IGDB, never a
//! replacement.
//!
//! # Matching, and why it is probing rather than searching
//!
//! A static file server cannot be searched, so the name has to be guessed
//! and checked. Release names differ from a bare title only by their
//! parenthesised region tag, so the candidate list is the cleaned title with
//! each plausible tag appended, ordered by the region the ROM's own serial
//! reports (see [`crate::game`]) — a USA disc gets asked for the USA cover
//! first. Each candidate costs one `HEAD`, and the list is capped at
//! [`MAX_CANDIDATES`]; the first hit wins and the rest are never requested.
//!
//! Downloading and indexing the repository listings was ruled out: the full
//! index is tens of thousands of entries per system and would need its own
//! storage, refresh schedule and invalidation — a local artwork mirror is a
//! different feature from a metadata provider, and this crate has no place
//! to put one.
//!
//! # Artwork handling
//!
//! Like every other provider here, this one returns image *URLs* in
//! [`Artwork`] and nothing more. Fetching bytes, caching them on disk and
//! filling in `artwork.local_path` is the server's job, done identically for
//! TMDB posters and these, so there is deliberately no download or cache
//! path in this module to diverge from it.

use async_trait::async_trait;

use api_types::{ArtworkType, MediaItemType};

use crate::error::{MetadataError, Result};
use crate::game::{GameLookup, GameRegion, GameSystem};
use crate::provider::MetadataProvider;
use crate::types::{Artwork, ExternalId, NormalizedMediaMetadata, SearchQuery};

const PROVIDER_KEY: &str = "libretro";
const DEFAULT_BASE_URL: &str = "https://thumbnails.libretro.com";

const BOXART_DIR: &str = "Named_Boxarts";
const SNAP_DIR: &str = "Named_Snaps";

/// Ceiling on `HEAD` requests spent looking for one game's cover. Five
/// covers the serial-derived region plus the four tags that account for
/// essentially every entry in the repository; going further would trade a
/// steadily worse hit rate for a linear increase in requests against a
/// volunteer-hosted server.
const MAX_CANDIDATES: usize = 5;

pub struct LibretroThumbnailsProvider {
    client: reqwest::Client,
    base_url: String,
    /// Release names per system directory, fetched once and kept.
    ///
    /// Guessing names region by region only ever finds titles whose catalogue
    /// name is the plain title plus one region — `AeroGauge (USA)`. It cannot
    /// find `1080 Snowboarding (Japan, USA) (En,Ja)`, and multi-region and
    /// language-suffixed names are common enough that guessing misses a large
    /// part of a real library. The server publishes a plain directory listing,
    /// so the actual names can simply be read: about 1,100 entries and 300 KB
    /// for the Nintendo 64, fetched once per system per process.
    index: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<NameIndex>>>,
}

/// The release names one system directory holds, keyed for matching.
#[derive(Default)]
struct NameIndex {
    /// Normalised name to the real release names carrying it. A title usually
    /// has several — one per region — so the value is a list.
    by_normalised: std::collections::HashMap<String, Vec<String>>,
}

impl NameIndex {
    /// Strips what differs between a ROM filename and a catalogue name —
    /// bracketed and parenthesised tags, punctuation, case — leaving the words
    /// themselves. `007 - The World is Not Enough` and
    /// `007 - The World Is Not Enough (Europe) (En,Fr,De)` normalise to the
    /// same key, which is the whole point: an exact-name requirement is what
    /// made a GoodTools-named library match nothing.
    fn normalise(name: &str) -> String {
        let mut out = String::with_capacity(name.len());
        let mut depth = 0usize;
        for ch in name.chars() {
            match ch {
                '(' | '[' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                _ if depth > 0 => {}
                c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
                _ => {
                    if !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
            }
        }
        out.trim().to_string()
    }

    fn parse(html: &str) -> NameIndex {
        let mut by_normalised: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        // The listing is a plain Apache index: one `href` per file.
        for raw in html.split("href=\"").skip(1) {
            let Some(end) = raw.find('"') else { continue };
            let href = &raw[..end];
            let Some(stem) = href.strip_suffix(".png") else {
                continue;
            };
            let name = percent_decode(stem);
            by_normalised
                .entry(Self::normalise(&name))
                .or_default()
                .push(name);
        }
        NameIndex { by_normalised }
    }

    /// The best release name for a title, preferring one whose tags mention
    /// the region the ROM claims.
    fn best(&self, title: &str, region: Option<GameRegion>) -> Option<String> {
        let key = Self::normalise(title);

        let exact = self.by_normalised.get(&key);
        let candidates = match exact {
            Some(found) => found.clone(),
            None => {
                // Nothing matched word for word. A close match is still worth
                // taking — subtitle punctuation and articles differ between
                // catalogues — but only a close one: a loose threshold puts
                // the wrong cover on a game, which is worse than no cover.
                const MIN_SIMILARITY: f64 = 0.92;
                let mut best: Option<(f64, &Vec<String>)> = None;
                for (candidate, names) in &self.by_normalised {
                    let score = strsim::jaro_winkler(&key, candidate);
                    if score >= MIN_SIMILARITY
                        && best.as_ref().is_none_or(|(current, _)| score > *current)
                    {
                        best = Some((score, names));
                    }
                }
                best.map(|(_, names)| names.clone())?
            }
        };

        if let Some(region) = region {
            let token = region.as_str();
            if let Some(matching) = candidates.iter().find(|name| name.contains(token)) {
                return Some(matching.clone());
            }
        }
        candidates.into_iter().next()
    }
}

impl Default for LibretroThumbnailsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LibretroThumbnailsProvider {
    /// No credential resolution to do — see this module's opening comment.
    /// Always succeeds, like every other provider's constructor.
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: DEFAULT_BASE_URL.to_string(),
            index: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Named to match the other providers' `from_env` even though there is
    /// no environment variable to read, so provider construction call sites
    /// stay uniform regardless of whether a given provider needs
    /// credentials.
    pub fn from_env() -> Self {
        Self::new()
    }

    #[cfg(test)]
    fn with_base_url(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            index: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn url_for(&self, relative_path: &str) -> String {
        let encoded = relative_path
            .split('/')
            .map(encode_path_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{}", self.base_url, encoded)
    }

    /// One `HEAD`. A transport error is reported as "not present" rather
    /// than aborting the whole lookup: the next candidate may well be on a
    /// healthy connection, and a provider that cannot reach the thumbnail
    /// host at all should degrade to no artwork, not to a failed scan.
    async fn exists(&self, relative_path: &str) -> bool {
        match self.client.head(self.url_for(relative_path)).send().await {
            Ok(response) => response.status().is_success(),
            Err(err) => {
                tracing::debug!(
                    provider = PROVIDER_KEY,
                    path = relative_path,
                    error = %err,
                    "thumbnail probe failed; treating as absent"
                );
                false
            }
        }
    }


    /// The name index for one system directory, fetched once and kept.
    ///
    /// A failure here is not an error: the listing is an optimisation over
    /// guessing, so a server that will not serve it simply means the guessed
    /// candidates are all there is.
    async fn index_for(&self, directory: &str) -> Option<std::sync::Arc<NameIndex>> {
        if let Ok(cache) = self.index.lock() {
            if let Some(found) = cache.get(directory) {
                return Some(std::sync::Arc::clone(found));
            }
        }

        let url = format!(
            "{}/{}/{}/",
            self.base_url.trim_end_matches('/'),
            encode_path_segment(directory),
            BOXART_DIR
        );
        let response = self.client.get(&url).send().await.ok()?;
        if !response.status().is_success() {
            tracing::debug!(
                provider = PROVIDER_KEY,
                %url,
                status = response.status().as_u16(),
                "no name listing for this system; falling back to guessed names"
            );
            return None;
        }
        let html = response.text().await.ok()?;
        let index = std::sync::Arc::new(NameIndex::parse(&html));
        tracing::debug!(
            provider = PROVIDER_KEY,
            directory,
            entries = index.by_normalised.len(),
            "loaded libretro name index"
        );

        if let Ok(mut cache) = self.index.lock() {
            cache.insert(directory.to_string(), std::sync::Arc::clone(&index));
        }
        Some(index)
    }

    /// Probes the box-art candidates in order and builds a result from the
    /// first that exists, adding the matching in-game snap as a backdrop
    /// when that exists too.
    async fn resolve(&self, lookup: &GameLookup) -> Option<NormalizedMediaMetadata> {
        let system = lookup.system.as_ref()?;
        let directory = libretro_system_directory(system)?;

        // Guessed names first: a single HEAD that hits costs far less than
        // fetching a whole listing, and the common case — a title carrying one
        // region tag — is answered immediately.
        let mut names = candidate_names(&lookup.title, lookup.region);

        // Then the real names. Everything the guesses cannot reach lives here:
        // multi-region releases, language suffixes, and the punctuation and
        // capitalisation differences between a ROM filename and a catalogue
        // entry.
        if let Some(index) = self.index_for(directory).await {
            if let Some(matched) = index.best(&lookup.title, lookup.region) {
                if !names.contains(&matched) {
                    names.push(matched);
                }
            }
        }

        for name in names {
            let boxart = format!("{directory}/{BOXART_DIR}/{name}.png");
            if !self.exists(&boxart).await {
                continue;
            }

            let mut artwork = vec![Artwork {
                image_type: ArtworkType::Poster,
                url: self.url_for(&boxart),
                width: None,
                height: None,
            }];
            let snap = format!("{directory}/{SNAP_DIR}/{name}.png");
            if self.exists(&snap).await {
                artwork.push(Artwork {
                    image_type: ArtworkType::Backdrop,
                    url: self.url_for(&snap),
                    width: None,
                    height: None,
                });
            }

            return Some(self.normalize(lookup, boxart, artwork));
        }
        None
    }

    fn normalize(
        &self,
        lookup: &GameLookup,
        boxart_path: String,
        artwork: Vec<Artwork>,
    ) -> NormalizedMediaMetadata {
        let external_ids = match (&lookup.game_id, &lookup.system) {
            (Some(game_id), Some(system)) => vec![ExternalId {
                source_key: format!("{}-game-id", system.as_str()),
                external_id: game_id.clone(),
            }],
            _ => Vec::new(),
        };

        NormalizedMediaMetadata {
            source_key: PROVIDER_KEY.to_string(),
            // The repository path is the identity here — there is no id
            // namespace to speak of — so `fetch` can rebuild the exact same
            // result from it without re-probing the candidate list.
            external_id: boxart_path,
            item_type: MediaItemType::Game,
            title: lookup.title.clone(),
            original_title: None,
            // Everything below is empty because the repository holds no such
            // data, not because it was not requested. Leaving them empty is
            // what stops a match applied from here overwriting a richer
            // provider's text — `apply_metadata_to_storage` skips fields a
            // provider left unpopulated.
            overview: None,
            year: None,
            runtime_minutes: None,
            genres: Vec::new(),
            people: Vec::new(),
            artwork,
            external_ids,
        ratings: Vec::new(),
        }
    }
}

#[async_trait]
impl MetadataProvider for LibretroThumbnailsProvider {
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
        let lookup = GameLookup::from_query(query);
        if lookup.title.trim().is_empty() {
            return Ok(Vec::new());
        }
        // A miss is an empty candidate list, never an error: most libraries
        // will contain some ROM the repository has no cover for, and that is
        // an ordinary outcome rather than a fault worth logging per file.
        Ok(self.resolve(&lookup).await.into_iter().collect())
    }

    async fn fetch(&self, external_id: &str, item_type: MediaItemType) -> Result<NormalizedMediaMetadata> {
        if !self.supports(item_type) {
            return Err(MetadataError::UnsupportedItemType);
        }
        if !self.exists(external_id).await {
            return Err(MetadataError::NotFound {
                provider: PROVIDER_KEY,
                external_id: external_id.to_string(),
            });
        }

        let title = title_from_path(external_id).ok_or_else(|| MetadataError::NotFound {
            provider: PROVIDER_KEY,
            external_id: external_id.to_string(),
        })?;

        let mut artwork = vec![Artwork {
            image_type: ArtworkType::Poster,
            url: self.url_for(external_id),
            width: None,
            height: None,
        }];
        let snap = external_id.replace(&format!("/{BOXART_DIR}/"), &format!("/{SNAP_DIR}/"));
        if snap != external_id && self.exists(&snap).await {
            artwork.push(Artwork {
                image_type: ArtworkType::Backdrop,
                url: self.url_for(&snap),
                width: None,
                height: None,
            });
        }

        Ok(NormalizedMediaMetadata {
            source_key: PROVIDER_KEY.to_string(),
            external_id: external_id.to_string(),
            item_type: MediaItemType::Game,
            title,
            original_title: None,
            overview: None,
            year: None,
            runtime_minutes: None,
            genres: Vec::new(),
            people: Vec::new(),
            artwork,
            external_ids: Vec::new(),
            ratings: Vec::new(),
        })
    }
}

/// The libretro-database system directory a console's thumbnails live under.
///
/// These are fixed strings in libretro's own namespace, and one directory can
/// cover both of a console's regional names (`"Sega - Mega Drive - Genesis"`),
/// so, like IGDB's platform ids, they have to be a table rather than anything
/// derived from the console name. A system with no directory (or one this
/// server does not recognise) simply has no artwork here.
fn libretro_system_directory(system: &GameSystem) -> Option<&'static str> {
    Some(match system {
        GameSystem::Nes => "Nintendo - Nintendo Entertainment System",
        GameSystem::Snes => "Nintendo - Super Nintendo Entertainment System",
        GameSystem::N64 => "Nintendo - Nintendo 64",
        GameSystem::GameBoy => "Nintendo - Game Boy",
        GameSystem::GameBoyColor => "Nintendo - Game Boy Color",
        GameSystem::GameBoyAdvance => "Nintendo - Game Boy Advance",
        GameSystem::GameCube => "Nintendo - GameCube",
        GameSystem::Wii => "Nintendo - Wii",
        GameSystem::Ps1 => "Sony - PlayStation",
        GameSystem::Ps2 => "Sony - PlayStation 2",
        GameSystem::Psp => "Sony - PlayStation Portable",
        GameSystem::Genesis => "Sega - Mega Drive - Genesis",
        GameSystem::MasterSystem => "Sega - Master System - Mark III",
        GameSystem::Saturn => "Sega - Saturn",
        GameSystem::Dreamcast => "Sega - Dreamcast",
        GameSystem::Atari2600 => "Atari - 2600",
        GameSystem::Other(_) => return None,
    })
}

/// Region tags to try, in order, when the ROM's own id did not name one.
/// USA and Europe lead because the repository is densest there; World is a
/// real No-Intro tag for simultaneous worldwide releases.
const FALLBACK_REGIONS: [GameRegion; 4] = [
    GameRegion::Usa,
    GameRegion::Europe,
    GameRegion::Japan,
    GameRegion::World,
];

/// Builds the ordered, deduplicated, capped candidate filename list for a
/// title.
///
/// The bare title (no region tag) is tried last rather than first: nearly
/// every catalogued release carries a tag, so leading with the untagged form
/// would spend a request on the least likely candidate every time.
fn candidate_names(title: &str, region: Option<GameRegion>) -> Vec<String> {
    let sanitized = sanitize_release_name(title);
    let mut names: Vec<String> = Vec::with_capacity(MAX_CANDIDATES);

    let ordered_regions = region
        .into_iter()
        .chain(FALLBACK_REGIONS.iter().copied())
        .collect::<Vec<_>>();

    for region in ordered_regions {
        let candidate = format!("{sanitized} ({})", region.as_str());
        if !names.contains(&candidate) {
            names.push(candidate);
        }
    }
    if !names.contains(&sanitized) {
        names.push(sanitized);
    }
    names.truncate(MAX_CANDIDATES);
    names
}

/// Applies libretro's own filename sanitisation, which replaces the
/// characters that are illegal or awkward in a filename on some supported
/// platform — `&*/:` `` ` `` `<>?\|` — with an underscore. RetroArch writes
/// thumbnails to disk through the same rule, so a title containing any of
/// them must be transformed identically here or the URL will never match.
fn sanitize_release_name(title: &str) -> String {
    const REPLACED: [char; 10] = ['&', '*', '/', ':', '`', '<', '>', '?', '\\', '|'];
    title
        .chars()
        .map(|c| if REPLACED.contains(&c) { '_' } else { c })
        .collect()
}

/// Percent-encodes one path segment. Written out rather than pulled from a
/// dependency because the requirement is narrow and fixed: the segments are
/// catalogue names, so everything outside the unreserved set plus a few
/// characters HTTP servers accept literally has to be escaped, and spaces
/// must become `%20` (not `+`, which is a query-string convention and would
/// be served as a literal plus here).
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Reverses [`encode_path_segment`] for names read out of a directory
/// listing, where the server has already escaped them.
fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    // A name the server escaped is valid UTF-8 once unescaped; a malformed
    // one is still worth listing under a lossy spelling rather than dropped.
    String::from_utf8_lossy(&out).into_owned()
}

/// Recovers the release name from a repository path, dropping the `.png`
/// suffix and the region/revision tags. Used by `fetch`, which is handed a
/// path and has no query to take a title from.
fn title_from_path(path: &str) -> Option<String> {
    let file = path.rsplit('/').next()?;
    let stem = file.strip_suffix(".png").unwrap_or(file);
    let cleaned = crate::game::clean_game_title(stem);
    (!cleaned.trim().is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> LibretroThumbnailsProvider {
        LibretroThumbnailsProvider::with_base_url("http://127.0.0.1:1/thumbnails".to_string())
    }

    #[test]
    fn supports_games_only() {
        let provider = provider();
        assert!(provider.supports(MediaItemType::Game));
        assert!(!provider.supports(MediaItemType::Movie));
        assert!(!provider.supports(MediaItemType::Show));
    }

    #[tokio::test]
    async fn search_rejects_non_game_item_types_without_any_network_call() {
        let query = SearchQuery::new("Arrow", MediaItemType::Show);
        assert!(matches!(
            provider().search(&query).await.unwrap_err(),
            MetadataError::UnsupportedItemType
        ));
    }

    #[tokio::test]
    async fn search_without_a_system_yields_nothing_and_makes_no_request() {
        // Base URL points at a closed port: if this reached the network the
        // test would still pass, but slowly and flakily. It returns before
        // that because there is no system to build a directory from.
        let query = SearchQuery::new("Super Mario World", MediaItemType::Game);
        let results = provider().search(&query).await.expect("a miss is not an error");
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn search_for_an_unmapped_system_yields_nothing() {
        let query =
            SearchQuery::new("Metal Slug", MediaItemType::Game).with_system(Some("Neo Geo".into()));
        let results = provider().search(&query).await.expect("a miss is not an error");
        assert!(results.is_empty());
    }

    #[test]
    fn every_mapped_system_has_a_directory() {
        for system in [
            GameSystem::Nes,
            GameSystem::Snes,
            GameSystem::N64,
            GameSystem::GameBoy,
            GameSystem::GameBoyColor,
            GameSystem::GameBoyAdvance,
            GameSystem::GameCube,
            GameSystem::Wii,
            GameSystem::Ps1,
            GameSystem::Ps2,
            GameSystem::Psp,
            GameSystem::Genesis,
            GameSystem::MasterSystem,
            GameSystem::Saturn,
            GameSystem::Dreamcast,
            GameSystem::Atari2600,
        ] {
            assert!(
                libretro_system_directory(&system).is_some(),
                "{} has no thumbnail directory",
                system.as_str()
            );
        }
        assert_eq!(libretro_system_directory(&GameSystem::Other("x".into())), None);
    }

    #[test]
    fn the_serial_derived_region_is_probed_first() {
        let names = candidate_names("Final Fantasy VII", Some(GameRegion::Japan));
        assert_eq!(names[0], "Final Fantasy VII (Japan)");
        assert_eq!(names[1], "Final Fantasy VII (USA)");
        assert!(
            names.iter().filter(|n| n.contains("(Japan)")).count() == 1,
            "the preferred region must not be probed twice: {names:?}"
        );
    }

    #[test]
    fn candidates_fall_back_to_the_common_regions_then_the_bare_title() {
        let names = candidate_names("Chrono Trigger", None);
        assert_eq!(
            names,
            [
                "Chrono Trigger (USA)",
                "Chrono Trigger (Europe)",
                "Chrono Trigger (Japan)",
                "Chrono Trigger (World)",
                "Chrono Trigger",
            ]
        );
        assert!(names.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn candidate_names_are_capped() {
        assert!(candidate_names("X", Some(GameRegion::Korea)).len() <= MAX_CANDIDATES);
    }

    #[test]
    fn release_names_are_sanitized_the_way_retroarch_sanitizes_them() {
        assert_eq!(
            sanitize_release_name("Ratchet & Clank"),
            "Ratchet _ Clank",
            "ampersand is one of the characters RetroArch replaces"
        );
        assert_eq!(sanitize_release_name("Where/When?"), "Where_When_");
        assert_eq!(sanitize_release_name("Mega Man X4"), "Mega Man X4");
    }

    #[test]
    fn path_segments_are_percent_encoded_with_literal_spaces_escaped() {
        assert_eq!(encode_path_segment("Sony - PlayStation"), "Sony%20-%20PlayStation");
        assert_eq!(
            encode_path_segment("Final Fantasy VII (USA).png"),
            "Final%20Fantasy%20VII%20%28USA%29.png"
        );
        // Non-ASCII is encoded per UTF-8 byte, which is what the server
        // expects.
        assert_eq!(encode_path_segment("Pokémon"), "Pok%C3%A9mon");
    }

    #[test]
    fn url_building_encodes_each_segment_but_keeps_the_separators() {
        let url = provider().url_for("Sony - PlayStation/Named_Boxarts/Final Fantasy VII (USA).png");
        assert_eq!(
            url,
            "http://127.0.0.1:1/thumbnails/Sony%20-%20PlayStation/Named_Boxarts/Final%20Fantasy%20VII%20%28USA%29.png"
        );
    }

    #[test]
    fn a_title_is_recoverable_from_a_repository_path() {
        assert_eq!(
            title_from_path("Sony - PlayStation/Named_Boxarts/Final Fantasy VII (USA) (Disc 1).png")
                .as_deref(),
            Some("Final Fantasy VII")
        );
        assert_eq!(title_from_path("Nintendo - Wii/Named_Boxarts/(USA).png"), None);
    }

    #[test]
    fn a_result_carries_artwork_and_the_serial_but_no_descriptive_fields() {
        let query = SearchQuery::new("Final Fantasy VII (USA)", MediaItemType::Game)
            .with_system(Some("ps1".into()))
            .with_game_id(Some("SCUS_941.63".into()));
        let lookup = GameLookup::from_query(&query);
        let path = "Sony - PlayStation/Named_Boxarts/Final Fantasy VII (USA).png".to_string();
        let artwork = vec![Artwork {
            image_type: ArtworkType::Poster,
            url: provider().url_for(&path),
            width: None,
            height: None,
        }];

        let normalized = provider().normalize(&lookup, path.clone(), artwork);

        assert_eq!(normalized.source_key, "libretro");
        assert_eq!(normalized.external_id, path);
        assert_eq!(normalized.title, "Final Fantasy VII");
        assert_eq!(normalized.artwork_of(ArtworkType::Poster).count(), 1);
        assert_eq!(normalized.overview, None, "the repository holds no text");
        assert_eq!(normalized.year, None);
        assert!(normalized.genres.is_empty());
        assert_eq!(normalized.external_ids[0].source_key, "ps1-game-id");
        assert_eq!(normalized.external_ids[0].external_id, "SCUS-94163");
    }
}

#[cfg(test)]
mod name_index_tests {
    use super::*;

    /// The listing this parses is a plain Apache index.
    fn index() -> NameIndex {
        NameIndex::parse(
            r#"<html><body>
            <a href="1080%20Snowboarding%20%28Japan%2C%20USA%29%20%28En%2CJa%29.png">x</a>
            <a href="AeroGauge%20%28USA%29.png">x</a>
            <a href="AeroGauge%20%28Europe%29%20%28En%2CFr%2CDe%29.png">x</a>
            <a href="007%20-%20The%20World%20Is%20Not%20Enough%20%28Europe%29.png">x</a>
            </body></html>"#,
        )
    }

    /// The case that failed in the field: a multi-region, language-suffixed
    /// release that no amount of region guessing reaches.
    #[test]
    fn a_multi_region_release_is_found_from_the_bare_title() {
        assert_eq!(
            index().best("1080 Snowboarding", None).as_deref(),
            Some("1080 Snowboarding (Japan, USA) (En,Ja)")
        );
    }

    /// Catalogues capitalise differently — "is" against "Is" — and a filename
    /// carries its own tags. Neither may prevent a match.
    #[test]
    fn capitalisation_and_tags_do_not_prevent_a_match() {
        assert_eq!(
            index().best("007 - The World is Not Enough", None).as_deref(),
            Some("007 - The World Is Not Enough (Europe)")
        );
    }

    /// With several regions available, the one the ROM claims wins.
    #[test]
    fn the_roms_own_region_is_preferred() {
        assert_eq!(
            index().best("AeroGauge", Some(GameRegion::Usa)).as_deref(),
            Some("AeroGauge (USA)")
        );
        assert_eq!(
            index().best("AeroGauge", Some(GameRegion::Europe)).as_deref(),
            Some("AeroGauge (Europe) (En,Fr,De)")
        );
    }

    /// A wrong cover is worse than no cover, so a loose match is refused.
    #[test]
    fn an_unrelated_title_matches_nothing() {
        assert_eq!(index().best("Super Mario Kart", None), None);
    }

    #[test]
    fn normalisation_drops_tags_punctuation_and_case() {
        assert_eq!(
            NameIndex::normalise("007 - The World Is Not Enough (Europe) (En,Fr,De)"),
            NameIndex::normalise("007 - The World is Not Enough (U) [!]")
        );
    }
}
