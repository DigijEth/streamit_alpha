//! Typed access to the server-wide streaming defaults, stored in the
//! existing `app_settings` key/value table under the `streaming.*`
//! namespace.
//!
//! Why typed methods rather than letting callers use
//! [`crate::SettingsRepository`] directly: `app_settings` is deliberately
//! stringly-typed (it has to be — it also holds provider credentials and
//! anything else added later), so without this layer every call site would
//! repeat both the literal key *and* the JSON decode, and a typo in either
//! would silently read back the default instead of failing. The key strings
//! exist in exactly one place, [`keys`], and nowhere else in the codebase.
//!
//! Why `api_types::StreamingSettings` rather than a storage-local mirror:
//! this struct is a flat bag of scalars with no server-internal fields, and
//! the `storage` crate already depends on `api-types`. Duplicating it would
//! mean two definitions that must be kept in lockstep by hand — the exact
//! drift the mirroring rule exists to avoid elsewhere, where the server type
//! genuinely carries things the wire must not see. Nothing here flows the
//! other way: `api-types` still depends on no server crate.
//!
//! Decoding is deliberately lenient — an unset key, or a value that fails to
//! parse (hand-edited database, a setting whose type changed across
//! versions), resolves to that field's default rather than erroring. A
//! malformed row must never make the whole settings page, and with it every
//! playback decision, unavailable.

use std::collections::HashMap;

use api_types::StreamingSettings;
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::{Result, StorageError};
use crate::repos::settings::SettingsRepository;
use crate::StreamitStorage;

/// The literal `app_settings` keys backing [`StreamingSettings`]. Every
/// field of that struct has exactly one key here, and these strings appear
/// nowhere else.
pub mod keys {
    /// Shared prefix — one `get_all_with_prefix` reads the whole group.
    pub const PREFIX: &str = "streaming.";

    /// JSON string, ISO 639-2/B (`"eng"`); `""` = no preference.
    pub const DEFAULT_AUDIO_LANGUAGE: &str = "streaming.default_audio_language";
    /// JSON string, ISO 639-2/B (`"eng"`); `""` = no preference.
    pub const DEFAULT_SUBTITLE_LANGUAGE: &str = "streaming.default_subtitle_language";
    /// JSON bool.
    pub const SUBTITLES_ENABLED_BY_DEFAULT: &str = "streaming.subtitles_enabled_by_default";
    /// JSON bool — master switch for transcoding.
    pub const TRANSCODING_ENABLED: &str = "streaming.transcoding_enabled";
    /// JSON bool — master switch for direct play.
    pub const DIRECT_PLAY_ENABLED: &str = "streaming.direct_play_enabled";
    /// JSON bool.
    pub const HARDWARE_ACCELERATION_ENABLED: &str = "streaming.hardware_acceleration_enabled";
    /// JSON string, one of `api_types::HardwareAccelMethod`'s snake_case
    /// spellings (`"auto"`, `"none"`, `"nvenc"`, `"qsv"`, `"vaapi"`,
    /// `"amf"`, `"video_toolbox"`, `"v4l2m2m"`).
    pub const HARDWARE_ACCELERATION_METHOD: &str = "streaming.hardware_acceleration_method";
    /// JSON number (u32); `0` = match source.
    pub const DEFAULT_QUALITY_HEIGHT: &str = "streaming.default_quality_height";
    /// JSON number (u32), kbps; `0` = encoder's choice.
    pub const DEFAULT_QUALITY_BITRATE_KBPS: &str = "streaming.default_quality_bitrate_kbps";
    /// JSON number (u32); `0` = no cap.
    pub const MAX_QUALITY_HEIGHT: &str = "streaming.max_quality_height";
    /// JSON number (u32), kbps; `0` = no cap.
    pub const MAX_QUALITY_BITRATE_KBPS: &str = "streaming.max_quality_bitrate_kbps";
    /// JSON number (u8) — `2`, `6`, or `8`.
    pub const MAX_AUDIO_CHANNELS: &str = "streaming.max_audio_channels";
    /// JSON bool.
    pub const DOWNMIX_TO_STEREO: &str = "streaming.downmix_to_stereo";
}

#[async_trait]
pub trait StreamingSettingsRepository {
    /// Every `streaming.*` setting, with each unset or unparseable key
    /// resolved to its default (see this module's doc comment). Never fails
    /// on bad stored data — only on a database error.
    async fn get_streaming_settings(&self) -> Result<StreamingSettings>;

    /// Writes every field. Callers applying a partial update should read,
    /// merge (`api_types::UpdateStreamingSettingsRequest::apply_to`), then
    /// write — this repo has no partial-write method on purpose, so the
    /// merge rules live in exactly one place instead of being re-derived per
    /// call site.
    async fn set_streaming_settings(&self, settings: &StreamingSettings) -> Result<()>;
}

/// Decodes one key out of an already-fetched key/value map, falling back to
/// `default` for both "absent" and "present but unparseable".
fn decode_or<T: DeserializeOwned>(values: &HashMap<String, String>, key: &str, default: T) -> T {
    values
        .get(key)
        .and_then(|raw| serde_json::from_str::<T>(raw).ok())
        .unwrap_or(default)
}

fn encode<T: Serialize>(key: &str, value: &T) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|e| StorageError::InvalidInput(format!("failed to encode {key}: {e}")))
}

#[async_trait]
impl StreamingSettingsRepository for StreamitStorage {
    async fn get_streaming_settings(&self) -> Result<StreamingSettings> {
        // One prefix scan rather than thirteen point reads — the whole group
        // is always wanted together.
        let values: HashMap<String, String> = self
            .get_all_with_prefix(keys::PREFIX)
            .await?
            .into_iter()
            .map(|row| (row.key, row.value))
            .collect();

        let defaults = StreamingSettings::default();

        Ok(StreamingSettings {
            default_audio_language: decode_or(
                &values,
                keys::DEFAULT_AUDIO_LANGUAGE,
                defaults.default_audio_language,
            ),
            default_subtitle_language: decode_or(
                &values,
                keys::DEFAULT_SUBTITLE_LANGUAGE,
                defaults.default_subtitle_language,
            ),
            subtitles_enabled_by_default: decode_or(
                &values,
                keys::SUBTITLES_ENABLED_BY_DEFAULT,
                defaults.subtitles_enabled_by_default,
            ),
            transcoding_enabled: decode_or(
                &values,
                keys::TRANSCODING_ENABLED,
                defaults.transcoding_enabled,
            ),
            direct_play_enabled: decode_or(
                &values,
                keys::DIRECT_PLAY_ENABLED,
                defaults.direct_play_enabled,
            ),
            hardware_acceleration_enabled: decode_or(
                &values,
                keys::HARDWARE_ACCELERATION_ENABLED,
                defaults.hardware_acceleration_enabled,
            ),
            hardware_acceleration_method: decode_or(
                &values,
                keys::HARDWARE_ACCELERATION_METHOD,
                defaults.hardware_acceleration_method,
            ),
            default_quality_height: decode_or(
                &values,
                keys::DEFAULT_QUALITY_HEIGHT,
                defaults.default_quality_height,
            ),
            default_quality_bitrate_kbps: decode_or(
                &values,
                keys::DEFAULT_QUALITY_BITRATE_KBPS,
                defaults.default_quality_bitrate_kbps,
            ),
            max_quality_height: decode_or(
                &values,
                keys::MAX_QUALITY_HEIGHT,
                defaults.max_quality_height,
            ),
            max_quality_bitrate_kbps: decode_or(
                &values,
                keys::MAX_QUALITY_BITRATE_KBPS,
                defaults.max_quality_bitrate_kbps,
            ),
            max_audio_channels: decode_or(
                &values,
                keys::MAX_AUDIO_CHANNELS,
                defaults.max_audio_channels,
            ),
            downmix_to_stereo: decode_or(
                &values,
                keys::DOWNMIX_TO_STEREO,
                defaults.downmix_to_stereo,
            ),
        })
    }

    async fn set_streaming_settings(&self, settings: &StreamingSettings) -> Result<()> {
        let writes: [(&str, String); 13] = [
            (
                keys::DEFAULT_AUDIO_LANGUAGE,
                encode(keys::DEFAULT_AUDIO_LANGUAGE, &settings.default_audio_language)?,
            ),
            (
                keys::DEFAULT_SUBTITLE_LANGUAGE,
                encode(
                    keys::DEFAULT_SUBTITLE_LANGUAGE,
                    &settings.default_subtitle_language,
                )?,
            ),
            (
                keys::SUBTITLES_ENABLED_BY_DEFAULT,
                encode(
                    keys::SUBTITLES_ENABLED_BY_DEFAULT,
                    &settings.subtitles_enabled_by_default,
                )?,
            ),
            (
                keys::TRANSCODING_ENABLED,
                encode(keys::TRANSCODING_ENABLED, &settings.transcoding_enabled)?,
            ),
            (
                keys::DIRECT_PLAY_ENABLED,
                encode(keys::DIRECT_PLAY_ENABLED, &settings.direct_play_enabled)?,
            ),
            (
                keys::HARDWARE_ACCELERATION_ENABLED,
                encode(
                    keys::HARDWARE_ACCELERATION_ENABLED,
                    &settings.hardware_acceleration_enabled,
                )?,
            ),
            (
                keys::HARDWARE_ACCELERATION_METHOD,
                encode(
                    keys::HARDWARE_ACCELERATION_METHOD,
                    &settings.hardware_acceleration_method,
                )?,
            ),
            (
                keys::DEFAULT_QUALITY_HEIGHT,
                encode(keys::DEFAULT_QUALITY_HEIGHT, &settings.default_quality_height)?,
            ),
            (
                keys::DEFAULT_QUALITY_BITRATE_KBPS,
                encode(
                    keys::DEFAULT_QUALITY_BITRATE_KBPS,
                    &settings.default_quality_bitrate_kbps,
                )?,
            ),
            (
                keys::MAX_QUALITY_HEIGHT,
                encode(keys::MAX_QUALITY_HEIGHT, &settings.max_quality_height)?,
            ),
            (
                keys::MAX_QUALITY_BITRATE_KBPS,
                encode(
                    keys::MAX_QUALITY_BITRATE_KBPS,
                    &settings.max_quality_bitrate_kbps,
                )?,
            ),
            (
                keys::MAX_AUDIO_CHANNELS,
                encode(keys::MAX_AUDIO_CHANNELS, &settings.max_audio_channels)?,
            ),
            (
                keys::DOWNMIX_TO_STEREO,
                encode(keys::DOWNMIX_TO_STEREO, &settings.downmix_to_stereo)?,
            ),
        ];

        for (key, value) in &writes {
            self.set(key, value).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use api_types::HardwareAccelMethod;

    use super::*;

    async fn test_storage() -> StreamitStorage {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("connect to in-memory sqlite");
        storage.migrate().await.expect("run migrations");
        storage
    }

    /// A database nobody has touched must report exactly the documented
    /// defaults — this is what every playback decision falls back to on a
    /// fresh install.
    #[tokio::test]
    async fn unset_keys_resolve_to_defaults() {
        let storage = test_storage().await;
        let settings = storage.get_streaming_settings().await.expect("get");
        assert_eq!(settings, StreamingSettings::default());
    }

    #[tokio::test]
    async fn set_then_get_round_trips_every_field() {
        let storage = test_storage().await;

        let written = StreamingSettings {
            default_audio_language: "jpn".to_string(),
            default_subtitle_language: "eng".to_string(),
            subtitles_enabled_by_default: true,
            transcoding_enabled: false,
            direct_play_enabled: false,
            hardware_acceleration_enabled: true,
            hardware_acceleration_method: HardwareAccelMethod::Vaapi,
            default_quality_height: 1080,
            default_quality_bitrate_kbps: 8000,
            max_quality_height: 2160,
            max_quality_bitrate_kbps: 40000,
            max_audio_channels: 6,
            downmix_to_stereo: true,
        };
        storage.set_streaming_settings(&written).await.expect("set");

        let read_back = storage.get_streaming_settings().await.expect("get");
        assert_eq!(read_back, written);
    }

    /// A hand-edited/corrupt value must degrade to that one field's default,
    /// not fail the whole read — otherwise one bad row takes the settings
    /// page and playback down with it.
    #[tokio::test]
    async fn an_unparseable_value_falls_back_to_that_fields_default() {
        let storage = test_storage().await;

        storage
            .set(keys::MAX_AUDIO_CHANNELS, "\"not a number\"")
            .await
            .expect("write a deliberately malformed value");
        storage
            .set(keys::DIRECT_PLAY_ENABLED, "false")
            .await
            .expect("write a valid neighbour");

        let settings = storage.get_streaming_settings().await.expect("get");
        assert_eq!(
            settings.max_audio_channels,
            StreamingSettings::default().max_audio_channels
        );
        assert!(
            !settings.direct_play_enabled,
            "a malformed neighbour must not swallow a valid value"
        );
    }
}
