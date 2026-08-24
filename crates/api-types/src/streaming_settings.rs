//! `GET`/`PATCH /admin/settings/streaming` — the server-wide streaming
//! defaults every playback session starts from (language preferences,
//! direct-play/transcode policy, hardware encoding, quality caps, audio
//! channel policy).
//!
//! These are *server* defaults, not per-user preferences: a user's own
//! overrides live in `user_preferences` (`crate::preferences`), and a
//! client's per-session capabilities in `ClientPlaybackCapabilities`
//! (`crate::watch_state`). Where all three have an opinion the precedence is
//! client capability > user preference > these defaults — a client that
//! physically cannot decode 7.1 audio wins over any setting on this page.
//!
//! Persisted in the existing `app_settings` key/value table under the
//! `streaming.*` namespace (see `storage::repos::streaming_settings::keys`
//! for the literal key strings) rather than in dedicated columns, so adding
//! a setting later never needs a migration.

use serde::{Deserialize, Serialize};

/// Which hardware encoder/decoder the transcoder should try to use.
///
/// Mirrored here as a plain wire enum rather than re-exported from the
/// `transcode` crate: `api-types` must not depend on any server-side crate
/// (same rule and same precedent as `ClientPlaybackCapabilities`), so the
/// server maps this to its internal representation at the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HardwareAccelMethod {
    /// Probe at startup and use whatever this machine actually offers. The
    /// only value that is safe on an unknown host, hence the default.
    #[default]
    Auto,
    /// Explicitly software-only, even if an accelerator is present — the
    /// escape hatch for a driver that reports support and then produces
    /// broken output.
    None,
    /// NVIDIA NVENC/NVDEC.
    Nvenc,
    /// Intel Quick Sync Video.
    Qsv,
    /// Linux VA-API (Intel/AMD).
    Vaapi,
    /// AMD Advanced Media Framework (Windows).
    Amf,
    /// Apple VideoToolbox.
    VideoToolbox,
    /// Linux V4L2 stateful M2M — the Raspberry Pi / Orange Pi class of
    /// encoder, relevant to the ARM64 server target.
    V4l2m2m,
}

/// The fully-resolved streaming settings. Every field is concrete: unset
/// keys fall back to the documented default server-side, so a client never
/// has to reimplement the defaulting rules.
///
/// This is the `GET /admin/settings/streaming` response body, and also what
/// `PATCH` returns (the new state after the patch was applied).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamingSettings {
    /// ISO 639-2/B code, e.g. `"eng"`. Empty string means "no preference —
    /// use the file's default track".
    pub default_audio_language: String,
    /// ISO 639-2/B code, e.g. `"eng"`. Empty string means "no preference".
    pub default_subtitle_language: String,
    /// Whether a subtitle track is selected on playback start even when the
    /// audio is already in the preferred language.
    pub subtitles_enabled_by_default: bool,
    /// Intended master switch for transcoding: with this off, a file the
    /// client cannot direct-play should fail to start rather than being
    /// re-encoded — the correct behaviour on a server with no CPU/GPU
    /// headroom.
    ///
    /// Enforced in `routes::playback::start_session`: a session that would
    /// need transcoding is refused with an explanatory error rather than
    /// silently transcoded anyway.
    pub transcoding_enabled: bool,
    /// Intended master switch for direct play: with this off every session
    /// should be transcoded even when the client could play the file as-is.
    ///
    /// Enforced in `routes::playback::apply_server_policy`, which clears
    /// the client's announced containers so the decision necessarily comes
    /// back `Transcode`.
    pub direct_play_enabled: bool,
    /// Whether the transcoder may use a hardware encoder at all.
    ///
    /// Enforced via `routes::playback::apply_encode_settings`, which sets
    /// `TranscodeProfile::hw_accel`; `transcode::job::build_args` then
    /// emits the matching hardware encoder plus `-hwaccel auto`.
    pub hardware_acceleration_enabled: bool,
    /// Which one, when it may. Ignored while
    /// `hardware_acceleration_enabled` is `false`. `Auto` deliberately
    /// resolves to *software* rather than guessing a backend the machine
    /// may not have, see `routes::playback::hw_accel_from_wire`.
    pub hardware_acceleration_method: HardwareAccelMethod,
    /// Vertical resolution (e.g. `1080`) a transcode targets when the client
    /// expresses no preference. `0` means "match the source".
    pub default_quality_height: u32,
    /// Target video bitrate in kbps at `default_quality_height`. `0` means
    /// "let the encoder choose from the resolution".
    pub default_quality_bitrate_kbps: u32,
    /// Intended as a hard ceiling on vertical resolution. `0` means "no cap".
    ///
    /// Enforced in `routes::playback::apply_server_policy`, which clamps
    /// the client's announced ceiling down to this one before the
    /// direct-play-vs-transcode decision is made. Formerly it only reached
    /// users as the
    /// "(server default: …)" preview in the client's settings screens.
    pub max_quality_height: u32,
    /// Intended as a hard ceiling on video bitrate in kbps. `0` means "no
    /// cap". Enforced the same way as `max_quality_height`.
    pub max_quality_bitrate_kbps: u32,
    /// Intended ceiling on the number of audio channels served (`2` stereo,
    /// `6` for 5.1, `8` for 7.1).
    ///
    /// Enforced in `routes::playback::apply_encode_settings`, which caps
    /// `TranscodeProfile::audio_channels`. Applies to transcoded sessions;
    /// a direct-played file is served untouched by definition.
    pub max_audio_channels: u8,
    /// Prefer a stereo downmix even when the client claims multichannel
    /// support — the "my TV's downmix sounds bad, do it server-side"
    /// setting. Distinct from `max_audio_channels: 2`, which is meant as a
    /// hard cap; this is a preference.
    ///
    /// Enforced server-side for transcoded sessions
    /// (`routes::playback::apply_encode_settings` forces two channels, and
    /// it deliberately wins over a higher `max_audio_channels`). Still has
    /// no effect on a *direct-played* file, which is served byte-for-byte,
    /// since downmixing one would mean transcoding it.
    pub downmix_to_stereo: bool,
}

impl Default for StreamingSettings {
    /// The values a server that has never had this page touched behaves
    /// with. Chosen to be the least surprising on unknown hardware:
    /// direct play preferred, transcoding available as a fallback, hardware
    /// encoding probed rather than assumed, and no quality cap.
    fn default() -> Self {
        Self {
            default_audio_language: String::new(),
            default_subtitle_language: String::new(),
            subtitles_enabled_by_default: false,
            transcoding_enabled: true,
            direct_play_enabled: true,
            hardware_acceleration_enabled: false,
            hardware_acceleration_method: HardwareAccelMethod::Auto,
            default_quality_height: 0,
            default_quality_bitrate_kbps: 0,
            max_quality_height: 0,
            max_quality_bitrate_kbps: 0,
            max_audio_channels: 8,
            downmix_to_stereo: false,
        }
    }
}

/// `PATCH /admin/settings/streaming` — sparse update. Every field is
/// optional and `None` means "leave as-is"; there is deliberately no way to
/// express "reset to default" other than sending the default value, so a
/// partial write from one admin tab can never blank a field another tab set.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateStreamingSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_audio_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_subtitle_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles_enabled_by_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcoding_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_play_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_acceleration_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_acceleration_method: Option<HardwareAccelMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_quality_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_quality_bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_quality_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_quality_bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_audio_channels: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downmix_to_stereo: Option<bool>,
}

impl UpdateStreamingSettingsRequest {
    /// Applies this sparse patch onto `base`, returning the new full
    /// settings. Lives here rather than in the server so the desktop client
    /// can preview exactly what a patch will produce without a round trip.
    #[must_use]
    pub fn apply_to(&self, base: &StreamingSettings) -> StreamingSettings {
        let mut next = base.clone();
        if let Some(v) = &self.default_audio_language {
            next.default_audio_language = v.clone();
        }
        if let Some(v) = &self.default_subtitle_language {
            next.default_subtitle_language = v.clone();
        }
        if let Some(v) = self.subtitles_enabled_by_default {
            next.subtitles_enabled_by_default = v;
        }
        if let Some(v) = self.transcoding_enabled {
            next.transcoding_enabled = v;
        }
        if let Some(v) = self.direct_play_enabled {
            next.direct_play_enabled = v;
        }
        if let Some(v) = self.hardware_acceleration_enabled {
            next.hardware_acceleration_enabled = v;
        }
        if let Some(v) = self.hardware_acceleration_method {
            next.hardware_acceleration_method = v;
        }
        if let Some(v) = self.default_quality_height {
            next.default_quality_height = v;
        }
        if let Some(v) = self.default_quality_bitrate_kbps {
            next.default_quality_bitrate_kbps = v;
        }
        if let Some(v) = self.max_quality_height {
            next.max_quality_height = v;
        }
        if let Some(v) = self.max_quality_bitrate_kbps {
            next.max_quality_bitrate_kbps = v;
        }
        if let Some(v) = self.max_audio_channels {
            next.max_audio_channels = v;
        }
        if let Some(v) = self.downmix_to_stereo {
            next.downmix_to_stereo = v;
        }
        next
    }
}
