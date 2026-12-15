//! This desktop install's own streaming preferences — the client-side layer
//! that sits *on top of* the server-wide defaults an admin sets on
//! `/admin/streaming` (`api_types::StreamingSettings`), plus per-title
//! overrides on top of that.
//!
//! **Desktop-only, deliberately.** Playback only happens in the desktop app
//! (see `pages::watch`'s doc comment), so a per-client playback preference
//! has nothing to mean in the browser-hosted admin UI, and there is no
//! browser storage backend here at all — unlike `server_config`, which
//! genuinely needs one on both targets. `main.rs` gates the whole module.
//!
//! **Three layers, and `None` is the load-bearing value.** Every field of
//! [`StreamingPrefs`] is an `Option`, and `None` means exactly "I have no
//! opinion — inherit". That is why this file stores `Option`s rather than
//! copying the server's values down into the client at first run: a
//! duplicated concrete value silently stops tracking the server the moment
//! an admin changes it, and the user would have no way to tell the two
//! apart afterwards. Resolution order is per-item override > this install's
//! own preference > the server default ([`resolve`] reports *which* layer
//! each value came from, via [`PrefSource`], so the UI can label it rather
//! than presenting an inherited value as if the user had chosen it).
//!
//! **What actually reaches the server.** At playback time the client has no
//! access to the server defaults — `GET /admin/settings/streaming` is
//! `AdminUser`-gated and a non-admin profile gets a `403` — so
//! [`capabilities`] deliberately announces *only* the layers the client
//! itself set, leaving anything still unset as `None`
//! (`ClientPlaybackCapabilities`'s own "no cap"). The server then applies
//! its own defaults and its own hard ceilings on top. That is the same
//! inheritance the UI draws, expressed in the wire format that already
//! exists, rather than a second copy of the precedence rules that could
//! disagree with `crates/transcode/src/decision.rs`.
//!
//! Persisted as one JSON file under the same per-user config directory
//! `server_config`'s desktop backend and `pages::watch::stereo_mode` already
//! write to (`dirs::config_dir()`), for the same reason: it is per-user,
//! per-machine, survives reinstalls of the server, and needs no schema.

use std::collections::BTreeMap;
use std::path::PathBuf;

use api_types::{ClientPlaybackCapabilities, StreamingSettings};
use serde::{Deserialize, Serialize};

/// How a session should be delivered when the client gets a choice.
///
/// Only two states because only two are actually expressible on the wire:
/// `POST /playback/sessions` carries a capability announcement, not a
/// "please transcode" flag, so "always transcode" is implemented by
/// announcing a capability set the server cannot satisfy directly (see
/// [`capabilities`]). Anything finer-grained would be a preference the
/// server has no field to receive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    /// Play the source file as-is whenever it fits the quality cap. The
    /// server only transcodes when it has to.
    DirectPlay,
    /// Always take the server-normalised HLS stream, even for a file this
    /// machine could have played untouched — the "my link to the server is
    /// the bottleneck, not my CPU" case.
    AlwaysTranscode,
}

impl PlaybackMode {
    pub fn label(self) -> &'static str {
        match self {
            PlaybackMode::DirectPlay => "Direct play when possible",
            PlaybackMode::AlwaysTranscode => "Always transcode",
        }
    }
}

/// One layer of streaming preferences. `None` on a field means "inherit
/// from the layer below" — never "off", never "zero". See the module doc.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamingPrefs {
    /// ISO 639-2/B code (`"eng"`). `Some("")` is a real choice meaning "no
    /// language preference — use the file's default track", distinct from
    /// `None` ("use whatever the server prefers").
    pub audio_language: Option<String>,
    pub subtitle_language: Option<String>,
    pub subtitles_enabled: Option<bool>,
    /// Vertical resolution ceiling. `Some(0)` is an explicit "no cap"
    /// choice, matching `StreamingSettings`' own `0 == unlimited`
    /// convention so the two layers compare without a translation step.
    pub max_height: Option<u32>,
    pub max_bitrate_kbps: Option<u32>,
    pub playback_mode: Option<PlaybackMode>,
    pub downmix_to_stereo: Option<bool>,
}

impl StreamingPrefs {
    /// Whether every field is still inheriting — i.e. this layer would
    /// change nothing and can be dropped rather than persisted. Used to
    /// keep a per-item entry from lingering in the file after the user
    /// resets each of its fields individually instead of hitting Reset.
    pub fn is_empty(&self) -> bool {
        *self == StreamingPrefs::default()
    }

    /// Field-wise `self` over `base` — every `Some` here wins, every `None`
    /// falls through. The single place layering happens, shared by
    /// [`resolve`] (which also tracks provenance) and [`merged_for_item`]
    /// (which doesn't need it).
    #[must_use]
    pub fn over(&self, base: &StreamingPrefs) -> StreamingPrefs {
        StreamingPrefs {
            audio_language: self.audio_language.clone().or_else(|| base.audio_language.clone()),
            subtitle_language: self
                .subtitle_language
                .clone()
                .or_else(|| base.subtitle_language.clone()),
            subtitles_enabled: self.subtitles_enabled.or(base.subtitles_enabled),
            max_height: self.max_height.or(base.max_height),
            max_bitrate_kbps: self.max_bitrate_kbps.or(base.max_bitrate_kbps),
            playback_mode: self.playback_mode.or(base.playback_mode),
            downmix_to_stereo: self.downmix_to_stereo.or(base.downmix_to_stereo),
        }
    }
}

/// Everything this install persists about itself. One file, one read, one
/// write — a per-setting file would multiply the "config directory isn't
/// writable" failure modes for no benefit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientPrefs {
    /// Set once the first-run wizard reaches its final step. Kept here
    /// rather than in its own file because it is the same kind of state
    /// (per-user, per-install, cosmetic if lost) written to the same
    /// directory — and because a user who wipes their preferences almost
    /// certainly *does* want the wizard again.
    pub first_run_completed: bool,

    /// Whether to list the games this machine already has installed —
    /// Steam and the other PC storefronts — alongside the server's ROMs.
    ///
    /// Off by default: it reads the storefronts' install manifests, and that
    /// is not something to start doing to someone's machine without being
    /// asked. Turning it on is what makes the app usable as a full-screen
    /// launcher on a handheld.
    #[serde(default)]
    pub local_game_library: bool,
    /// **Experimental.** Stream direct-play video over HTTP/3 (QUIC) when
    /// the server offers it (its `server.http3` option), falling back to
    /// HTTPS whenever QUIC can't connect. Off by default.
    #[serde(default)]
    pub http3_experimental: bool,
    /// This install's own preferences — "my settings" on the settings page.
    pub global: StreamingPrefs,
    /// Per-title overrides, keyed by `MediaItem` UUID rendered as a string
    /// (a `Uuid` key would force a non-string JSON map key and make the
    /// file harder to hand-edit, which is the whole point of storing it as
    /// readable JSON).
    pub per_item: BTreeMap<String, StreamingPrefs>,
}

/// `%APPDATA%\StreamIt\client_prefs.json` on Windows, `~/.config/streamit/
/// client_prefs.json` on Linux, `~/Library/Application Support/StreamIt/…`
/// on macOS — wherever `dirs::config_dir()` resolves for this user, exactly
/// like `server_config`'s `server.json` next to it.
pub fn storage_path() -> Option<PathBuf> {
    let mut dir = dirs::config_dir()?;
    dir.push("StreamIt");
    Some(dir.join("client_prefs.json"))
}

/// Reads the persisted preferences, falling back to all-inherit defaults
/// for a missing *or corrupt* file. Corruption is deliberately not an error
/// the caller has to handle: the worst case is a user re-picking a few
/// preferences, and refusing to start the app over an unparsable
/// preferences file would be a far worse outcome than losing them.
pub fn load() -> ClientPrefs {
    storage_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Persists `prefs`. Returns the OS error as a string on failure so the
/// settings page can actually tell the user their change didn't stick
/// (unlike `stereo_mode::save`, which swallows it — losing a 3D-mode toggle
/// is invisible; losing a bandwidth cap on a metered connection isn't).
pub fn save(prefs: &ClientPrefs) -> Result<(), String> {
    let path = storage_path()
        .ok_or_else(|| "couldn't resolve a per-user config directory on this system".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(prefs).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| err.to_string())
}

/// Whether the first-run wizard has already been completed on this install.
/// Read once at the app root (`app::App`) to decide whether to show it.
pub fn first_run_completed() -> bool {
    load().first_run_completed
}

/// The preferences that apply to one title: its override layered over this
/// install's own. Anything still `None` afterwards is left for the server to
/// decide — see the module doc on why the server defaults are *not* folded
/// in here.
#[must_use]
pub fn merged_for_item(prefs: &ClientPrefs, item_id: Option<&str>) -> StreamingPrefs {
    match item_id.and_then(|id| prefs.per_item.get(id)) {
        Some(item) => item.over(&prefs.global),
        None => prefs.global.clone(),
    }
}

/// Which layer a resolved value actually came from — what the UI labels a
/// field with so an inherited value never reads as a chosen one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefSource {
    /// Set for this one title.
    Item,
    /// Set in this install's own settings.
    Client,
    /// Not set anywhere on the client — the server's default.
    Server,
}

impl PrefSource {
    pub fn label(self) -> &'static str {
        match self {
            PrefSource::Item => "This title",
            PrefSource::Client => "My settings",
            PrefSource::Server => "Server default",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: PrefSource,
}

impl<T> Resolved<T> {
    fn pick(item: Option<T>, client: Option<T>, server: T) -> Self {
        match (item, client) {
            (Some(value), _) => Resolved { value, source: PrefSource::Item },
            (None, Some(value)) => Resolved { value, source: PrefSource::Client },
            (None, None) => Resolved { value: server, source: PrefSource::Server },
        }
    }
}

/// Every preference resolved to a concrete value plus where it came from.
/// This is what both the settings page and the per-item panel render: the
/// control shows `value`, the badge next to it shows `source`.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectivePrefs {
    pub audio_language: Resolved<String>,
    pub subtitle_language: Resolved<String>,
    pub subtitles_enabled: Resolved<bool>,
    pub max_height: Resolved<u32>,
    pub max_bitrate_kbps: Resolved<u32>,
    pub playback_mode: Resolved<PlaybackMode>,
    pub downmix_to_stereo: Resolved<bool>,
}

/// Layers `item` over `client` over `server`, keeping track of which layer
/// won each field.
///
/// `server` is the *fully resolved* `StreamingSettings` the server hands
/// back (every field concrete — see that type's doc comment), so this never
/// has to reimplement the server's own defaulting. When the client can't
/// read it at all (non-admin profile, `403`), callers pass
/// `StreamingSettings::default()`: the values shown for still-inherited
/// fields are then a documented guess rather than the live server state, and
/// the settings page says so instead of pretending otherwise.
#[must_use]
pub fn resolve(
    server: &StreamingSettings,
    client: &StreamingPrefs,
    item: Option<&StreamingPrefs>,
) -> EffectivePrefs {
    let empty = StreamingPrefs::default();
    let item = item.unwrap_or(&empty);
    EffectivePrefs {
        audio_language: Resolved::pick(
            item.audio_language.clone(),
            client.audio_language.clone(),
            server.default_audio_language.clone(),
        ),
        subtitle_language: Resolved::pick(
            item.subtitle_language.clone(),
            client.subtitle_language.clone(),
            server.default_subtitle_language.clone(),
        ),
        subtitles_enabled: Resolved::pick(
            item.subtitles_enabled,
            client.subtitles_enabled,
            server.subtitles_enabled_by_default,
        ),
        max_height: Resolved::pick(item.max_height, client.max_height, server.max_quality_height),
        max_bitrate_kbps: Resolved::pick(
            item.max_bitrate_kbps,
            client.max_bitrate_kbps,
            server.max_quality_bitrate_kbps,
        ),
        playback_mode: Resolved::pick(
            item.playback_mode,
            client.playback_mode,
            if server.direct_play_enabled {
                PlaybackMode::DirectPlay
            } else {
                PlaybackMode::AlwaysTranscode
            },
        ),
        downmix_to_stereo: Resolved::pick(
            item.downmix_to_stereo,
            client.downmix_to_stereo,
            server.downmix_to_stereo,
        ),
    }
}

/// What this client announces on `POST /playback/sessions` given `merged`
/// (the output of [`merged_for_item`]).
///
/// Starts from `ClientPlaybackCapabilities::native_desktop()` — everything
/// FFmpeg decodes, no ceiling — and narrows it:
///
/// * A quality cap becomes `max_height`/`max_bitrate_kbps`, which
///   `crates/transcode/src/decision.rs` treats as a direct-play
///   disqualifier and then as the ceiling it picks a transcode preset
///   under. A cap the user hasn't set stays `None`.
///
///   NOTE: `None` currently means *no ceiling at all*, not "fall back to the
///   server's `max_quality_*`". `crates/server/src/routes/playback.rs`
///   builds its `ClientCapabilities` purely from this announcement and never
///   reads `StreamingSettings`, so nothing server-side re-applies the
///   admin's ceiling. Until `start_session` clamps the announced caps
///   against `storage.get_streaming_settings()`, the server-wide
///   `max_quality_*` values are advisory display defaults only.
/// * [`PlaybackMode::AlwaysTranscode`] clears the *container* list only.
///   That is enough to fail `is_directly_playable`'s first check for every
///   file, and it is the least destructive way to say "transcode this":
///   the codec lists stay populated, so `pick_profile` still picks an
///   encoder this machine can actually decode instead of falling back to
///   its generic H.264/AAC pair.
#[must_use]
pub fn capabilities(merged: &StreamingPrefs) -> ClientPlaybackCapabilities {
    let mut caps = ClientPlaybackCapabilities::native_desktop();

    if merged.playback_mode == Some(PlaybackMode::AlwaysTranscode) {
        caps.supported_containers.clear();
    }

    // `Some(0)` is the explicit "no cap" choice — the same sentinel
    // `StreamingSettings` uses — so it maps to `None` on the wire, not to a
    // literal zero-pixel ceiling that would fail every direct-play check.
    caps.max_height = merged.max_height.filter(|h| *h > 0).map(|h| h as i32);
    caps.max_bitrate_kbps = merged.max_bitrate_kbps.filter(|b| *b > 0).map(|b| b as i64);
    caps
}

/// Picks the index of the track whose language tag best matches
/// `preferred`, for the player's initial audio/subtitle selection.
///
/// Takes `(index, language)` pairs rather than `streamit_media_player::
/// TrackInfo` so it stays testable without opening a media file (and so
/// this module needs no dependency on the player engine at all). `index` is
/// the engine's own track index, which is what `Player::select_audio_track`
/// expects — never the position in the slice.
///
/// Matching is deliberately loose in exactly one way: a 2-letter tag and a
/// 3-letter tag that agree on their first two characters count as a match
/// (`"en"` vs `"eng"`). Files in the wild carry both spellings for the same
/// language and refusing to match them would make the preference silently
/// do nothing on half a library. It is *not* loose about anything else — no
/// substring search, no "und" fallback.
#[must_use]
pub fn pick_language_track(tracks: &[(usize, Option<String>)], preferred: &str) -> Option<usize> {
    let preferred = preferred.trim().to_ascii_lowercase();
    if preferred.is_empty() {
        return None;
    }
    tracks.iter().find_map(|(index, language)| {
        let language = language.as_deref()?.trim().to_ascii_lowercase();
        languages_match(&language, &preferred).then_some(*index)
    })
}

fn languages_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    // Only the 2-vs-3-letter case (see `pick_language_track`) — two
    // 3-letter tags sharing a prefix ("fre"/"fra" aside, which this does
    // not attempt to unify) must not match on prefix alone.
    let short_long = (a.len() == 2 && b.len() == 3) || (a.len() == 3 && b.len() == 2);
    short_long && a.as_bytes()[..2] == b.as_bytes()[..2]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_defaults() -> StreamingSettings {
        StreamingSettings {
            default_audio_language: "eng".to_string(),
            max_quality_height: 1080,
            ..StreamingSettings::default()
        }
    }

    #[test]
    fn unset_fields_resolve_to_the_server_default() {
        let effective = resolve(&server_defaults(), &StreamingPrefs::default(), None);
        assert_eq!(effective.audio_language.value, "eng");
        assert_eq!(effective.audio_language.source, PrefSource::Server);
        assert_eq!(effective.max_height.value, 1080);
        assert_eq!(effective.max_height.source, PrefSource::Server);
    }

    #[test]
    fn client_layer_beats_server_and_item_layer_beats_client() {
        let client = StreamingPrefs { max_height: Some(720), ..StreamingPrefs::default() };
        let item = StreamingPrefs { max_height: Some(2160), ..StreamingPrefs::default() };

        let without_item = resolve(&server_defaults(), &client, None);
        assert_eq!(without_item.max_height.value, 720);
        assert_eq!(without_item.max_height.source, PrefSource::Client);

        let with_item = resolve(&server_defaults(), &client, Some(&item));
        assert_eq!(with_item.max_height.value, 2160);
        assert_eq!(with_item.max_height.source, PrefSource::Item);
    }

    #[test]
    fn an_item_override_only_replaces_the_fields_it_sets() {
        let client = StreamingPrefs {
            max_height: Some(720),
            audio_language: Some("jpn".to_string()),
            ..StreamingPrefs::default()
        };
        let item = StreamingPrefs { max_height: Some(2160), ..StreamingPrefs::default() };
        let effective = resolve(&server_defaults(), &client, Some(&item));
        assert_eq!(effective.max_height.source, PrefSource::Item);
        assert_eq!(effective.audio_language.value, "jpn");
        assert_eq!(effective.audio_language.source, PrefSource::Client);
    }

    #[test]
    fn explicit_no_preference_is_distinct_from_inheriting() {
        // `Some("")` is the user saying "use the file's own default track",
        // which must not fall through to the server's "eng".
        let client = StreamingPrefs {
            audio_language: Some(String::new()),
            ..StreamingPrefs::default()
        };
        let effective = resolve(&server_defaults(), &client, None);
        assert_eq!(effective.audio_language.value, "");
        assert_eq!(effective.audio_language.source, PrefSource::Client);
    }

    #[test]
    fn unset_caps_are_announced_as_no_cap_so_the_server_still_applies_its_own() {
        let caps = capabilities(&StreamingPrefs::default());
        assert_eq!(caps.max_height, None);
        assert_eq!(caps.max_bitrate_kbps, None);
        assert!(!caps.supported_containers.is_empty());
    }

    #[test]
    fn a_client_cap_reaches_the_capability_announcement() {
        let merged = StreamingPrefs {
            max_height: Some(720),
            max_bitrate_kbps: Some(4000),
            ..StreamingPrefs::default()
        };
        let caps = capabilities(&merged);
        assert_eq!(caps.max_height, Some(720));
        assert_eq!(caps.max_bitrate_kbps, Some(4000));
    }

    #[test]
    fn an_explicit_no_cap_choice_announces_no_ceiling_rather_than_zero() {
        let merged = StreamingPrefs { max_height: Some(0), ..StreamingPrefs::default() };
        assert_eq!(capabilities(&merged).max_height, None);
    }

    #[test]
    fn always_transcode_clears_containers_but_keeps_codecs() {
        let merged = StreamingPrefs {
            playback_mode: Some(PlaybackMode::AlwaysTranscode),
            ..StreamingPrefs::default()
        };
        let caps = capabilities(&merged);
        assert!(caps.supported_containers.is_empty());
        assert!(!caps.supported_video_codecs.is_empty());
    }

    #[test]
    fn per_item_capabilities_layer_over_the_global_ones() {
        let prefs = ClientPrefs {
            local_game_library: false,
            global: StreamingPrefs { max_height: Some(1080), ..StreamingPrefs::default() },
            per_item: BTreeMap::from([(
                "abc".to_string(),
                StreamingPrefs { max_height: Some(480), ..StreamingPrefs::default() },
            )]),
            ..ClientPrefs::default()
        };
        assert_eq!(capabilities(&merged_for_item(&prefs, Some("abc"))).max_height, Some(480));
        assert_eq!(capabilities(&merged_for_item(&prefs, Some("xyz"))).max_height, Some(1080));
        assert_eq!(capabilities(&merged_for_item(&prefs, None)).max_height, Some(1080));
    }

    #[test]
    fn language_matching_accepts_two_letter_and_three_letter_spellings() {
        let tracks = vec![
            (0, Some("jpn".to_string())),
            (1, Some("en".to_string())),
            (2, None),
        ];
        assert_eq!(pick_language_track(&tracks, "eng"), Some(1));
        assert_eq!(pick_language_track(&tracks, "JPN"), Some(0));
        assert_eq!(pick_language_track(&tracks, "fra"), None);
        assert_eq!(pick_language_track(&tracks, ""), None);
    }

    #[test]
    fn language_matching_does_not_treat_a_shared_prefix_as_a_match() {
        let tracks = vec![(0, Some("fre".to_string()))];
        assert_eq!(pick_language_track(&tracks, "fra"), None);
    }

    #[test]
    fn a_fully_inheriting_layer_reads_as_empty_so_it_can_be_dropped() {
        assert!(StreamingPrefs::default().is_empty());
        assert!(!StreamingPrefs { subtitles_enabled: Some(false), ..StreamingPrefs::default() }
            .is_empty());
    }

    #[test]
    fn prefs_round_trip_through_json() {
        let prefs = ClientPrefs {
            first_run_completed: true,
            local_game_library: false,
            global: StreamingPrefs {
                audio_language: Some("eng".to_string()),
                playback_mode: Some(PlaybackMode::AlwaysTranscode),
                ..StreamingPrefs::default()
            },
            per_item: BTreeMap::from([(
                "id".to_string(),
                StreamingPrefs { subtitles_enabled: Some(true), ..StreamingPrefs::default() },
            )]),
        };
        let text = serde_json::to_string(&prefs).expect("serialize");
        assert_eq!(serde_json::from_str::<ClientPrefs>(&text).expect("deserialize"), prefs);
    }

    #[test]
    fn an_older_file_missing_newer_fields_still_loads() {
        // `#[serde(default)]` on both structs is what makes this true —
        // without it, adding a preference would make every existing
        // install's file unparsable and silently reset everyone.
        let prefs: ClientPrefs =
            serde_json::from_str(r#"{"first_run_completed":true}"#).expect("deserialize");
        assert!(prefs.first_run_completed);
        assert!(prefs.global.is_empty());
    }
}
