//! `/admin/streaming` — server-wide streaming defaults: preferred audio/
//! subtitle languages, the direct-play/transcode policy, hardware encoding,
//! quality caps, and audio channel handling.
//!
//! Backs onto `GET`/`PATCH /api/v1/admin/settings/streaming`
//! (`client_api::ApiClient::get_streaming_settings` /
//! `update_streaming_settings`, wire types `api_types::StreamingSettings` /
//! `UpdateStreamingSettingsRequest`). The `PATCH` is sparse and returns the
//! merged result, so a save needs no follow-up read.
//!
//! These are *server* defaults, not per-user preferences (`/account`) and
//! not per-session client capabilities — where all three have an opinion,
//! client capability wins over user preference wins over these.
//!
//! Two deliberate shape choices:
//!
//! - The form edits a local `draft` copy and only sends the fields that
//!   actually differ from the `saved` baseline, rather than PATCHing the
//!   whole struct. The endpoint is sparse precisely so two admin tabs open
//!   at once can't blank each other's untouched fields, and sending
//!   everything back would throw that away.
//! - A setting that cannot take effect given the rest of the form is
//!   *disabled* with a note saying why, not silently accepted. The hardware
//!   encoder choice with hardware encoding off, or any quality/audio target
//!   with transcoding off, would otherwise look like a stored preference
//!   while doing nothing at playback time.

use dioxus::prelude::*;

use api_types::{HardwareAccelMethod, StreamingSettings, UpdateStreamingSettingsRequest};

use crate::auth::use_auth;

/// Suggestions for the language fields, as ISO 639-2/B codes — the codes
/// FFmpeg reports in a stream's `language` tag, which is what the matcher
/// on the server compares against. 639-2/B is the *bibliographic* set, so
/// the codes here are `fre`/`ger`/`dut`/`chi`/`cze`/`gre` rather than the
/// terminological `fra`/`deu`/`nld`/`zho`/`ces`/`ell`.
///
/// Offered through a `datalist` rather than a `select`: this list is a
/// convenience, not the allowed set — a library can legitimately contain any
/// of the several hundred 639-2 codes, and the field must stay typeable.
const LANGUAGE_CHOICES: &[(&str, &str)] = &[
    ("eng", "English"),
    ("spa", "Spanish"),
    ("fre", "French"),
    ("ger", "German"),
    ("ita", "Italian"),
    ("por", "Portuguese"),
    ("dut", "Dutch"),
    ("swe", "Swedish"),
    ("nor", "Norwegian"),
    ("dan", "Danish"),
    ("fin", "Finnish"),
    ("pol", "Polish"),
    ("rus", "Russian"),
    ("ukr", "Ukrainian"),
    ("cze", "Czech"),
    ("hun", "Hungarian"),
    ("gre", "Greek"),
    ("tur", "Turkish"),
    ("heb", "Hebrew"),
    ("ara", "Arabic"),
    ("hin", "Hindi"),
    ("jpn", "Japanese"),
    ("kor", "Korean"),
    ("chi", "Chinese"),
    ("tha", "Thai"),
    ("vie", "Vietnamese"),
];

/// Vertical resolutions offered in the quality dropdowns. `0` ("source" /
/// "no cap") is rendered separately because its label differs between the
/// default and the ceiling.
const HEIGHT_CHOICES: &[u32] = &[480, 720, 1080, 1440, 2160];

/// Channel counts the transcoder can actually target — the same `1 | 2 | 6 |
/// 8` set `routes::admin_settings::validate_streaming_settings` enforces, so
/// the dropdown can never produce a value the server rejects.
const CHANNEL_CHOICES: &[(u8, &str)] = &[
    (1, "Mono (1.0)"),
    (2, "Stereo (2.0)"),
    (6, "5.1 surround (6 channels)"),
    (8, "7.1 surround (8 channels)"),
];

const HWACCEL_CHOICES: &[HardwareAccelMethod] = &[
    HardwareAccelMethod::Auto,
    HardwareAccelMethod::None,
    HardwareAccelMethod::Nvenc,
    HardwareAccelMethod::Qsv,
    HardwareAccelMethod::Vaapi,
    HardwareAccelMethod::Amf,
    HardwareAccelMethod::VideoToolbox,
    HardwareAccelMethod::V4l2m2m,
];

fn height_label(h: u32) -> String {
    match h {
        480 => "480p (SD)".to_string(),
        720 => "720p (HD)".to_string(),
        1080 => "1080p (Full HD)".to_string(),
        1440 => "1440p (QHD)".to_string(),
        2160 => "2160p (4K UHD)".to_string(),
        other => format!("{other}p"),
    }
}

/// The offered heights plus `current`, so a value written by some other
/// route (the setup wizard, a hand-edited `app_settings` row) still shows as
/// the selected option instead of the dropdown silently snapping to the
/// first entry and the next save quietly changing it.
fn height_options(current: u32) -> Vec<u32> {
    let mut opts = HEIGHT_CHOICES.to_vec();
    if current != 0 && !opts.contains(&current) {
        opts.push(current);
        opts.sort_unstable();
    }
    opts
}

/// Wire value, i.e. exactly what `HardwareAccelMethod`'s
/// `#[serde(rename_all = "snake_case")]` produces. Written out rather than
/// derived through `serde_json` so the `<option value>` and the value parsed
/// back out of the `change` event are the same literal by construction.
fn hwaccel_value(method: HardwareAccelMethod) -> &'static str {
    match method {
        HardwareAccelMethod::Auto => "auto",
        HardwareAccelMethod::None => "none",
        HardwareAccelMethod::Nvenc => "nvenc",
        HardwareAccelMethod::Qsv => "qsv",
        HardwareAccelMethod::Vaapi => "vaapi",
        HardwareAccelMethod::Amf => "amf",
        HardwareAccelMethod::VideoToolbox => "video_toolbox",
        HardwareAccelMethod::V4l2m2m => "v4l2m2m",
    }
}

fn hwaccel_from_value(value: &str) -> Option<HardwareAccelMethod> {
    HWACCEL_CHOICES
        .iter()
        .copied()
        .find(|m| hwaccel_value(*m) == value)
}

fn hwaccel_label(method: HardwareAccelMethod) -> &'static str {
    match method {
        HardwareAccelMethod::Auto => "Auto — probe this machine and use what it has",
        HardwareAccelMethod::None => "Software only — never use an accelerator",
        HardwareAccelMethod::Nvenc => "NVIDIA NVENC / NVDEC",
        HardwareAccelMethod::Qsv => "Intel Quick Sync Video",
        HardwareAccelMethod::Vaapi => "VA-API (Linux, Intel/AMD)",
        HardwareAccelMethod::Amf => "AMD AMF (Windows)",
        HardwareAccelMethod::VideoToolbox => "Apple VideoToolbox (macOS)",
        HardwareAccelMethod::V4l2m2m => "V4L2 M2M (Raspberry Pi / Orange Pi class)",
    }
}

fn hwaccel_hint(method: HardwareAccelMethod) -> &'static str {
    match method {
        HardwareAccelMethod::Auto => {
            "The only choice that is safe on unknown hardware: the transcoder probes at \
             startup and falls back to software if nothing usable is found."
        }
        HardwareAccelMethod::None => {
            "Identical in effect to turning hardware encoding off above — kept as an \
             explicit choice for drivers that advertise support and then produce broken \
             output."
        }
        _ => {
            "Pinned to one backend. If this machine does not actually have it, transcodes \
             fall back to software encoding rather than failing."
        }
    }
}

/// The same combinations `routes::admin_settings::validate_streaming_settings`
/// refuses, checked locally so the form can say so before a round trip. The
/// server remains authoritative — a failed `PATCH` still surfaces its own
/// message; this only spares the user a pointless request.
fn local_error(s: &StreamingSettings) -> Option<String> {
    if !s.transcoding_enabled && !s.direct_play_enabled {
        return Some(
            "Direct play and transcoding cannot both be off — the server would have no way \
             to start any playback session."
                .to_string(),
        );
    }
    if !matches!(s.max_audio_channels, 1 | 2 | 6 | 8) {
        return Some(format!(
            "Maximum audio channels must be 1, 2, 6, or 8 (currently {}).",
            s.max_audio_channels
        ));
    }
    // `0` means "no cap" on the ceiling and "match the source" on the
    // default, so it can't take part in the ordering comparison.
    if s.max_quality_height != 0
        && s.default_quality_height != 0
        && s.default_quality_height > s.max_quality_height
    {
        return Some(format!(
            "Default resolution ({}p) is above the maximum this server will serve ({}p).",
            s.default_quality_height, s.max_quality_height
        ));
    }
    if s.max_quality_bitrate_kbps != 0
        && s.default_quality_bitrate_kbps != 0
        && s.default_quality_bitrate_kbps > s.max_quality_bitrate_kbps
    {
        return Some(format!(
            "Default bitrate ({} kbps) is above the maximum this server will serve ({} kbps).",
            s.default_quality_bitrate_kbps, s.max_quality_bitrate_kbps
        ));
    }
    None
}

/// Builds the sparse patch: only fields the admin actually changed. See this
/// module's doc comment for why the whole struct is deliberately not sent.
fn diff(base: &StreamingSettings, next: &StreamingSettings) -> UpdateStreamingSettingsRequest {
    UpdateStreamingSettingsRequest {
        default_audio_language: (next.default_audio_language != base.default_audio_language)
            .then(|| next.default_audio_language.clone()),
        default_subtitle_language: (next.default_subtitle_language
            != base.default_subtitle_language)
            .then(|| next.default_subtitle_language.clone()),
        subtitles_enabled_by_default: (next.subtitles_enabled_by_default
            != base.subtitles_enabled_by_default)
            .then_some(next.subtitles_enabled_by_default),
        transcoding_enabled: (next.transcoding_enabled != base.transcoding_enabled)
            .then_some(next.transcoding_enabled),
        direct_play_enabled: (next.direct_play_enabled != base.direct_play_enabled)
            .then_some(next.direct_play_enabled),
        hardware_acceleration_enabled: (next.hardware_acceleration_enabled
            != base.hardware_acceleration_enabled)
            .then_some(next.hardware_acceleration_enabled),
        hardware_acceleration_method: (next.hardware_acceleration_method
            != base.hardware_acceleration_method)
            .then_some(next.hardware_acceleration_method),
        default_quality_height: (next.default_quality_height != base.default_quality_height)
            .then_some(next.default_quality_height),
        default_quality_bitrate_kbps: (next.default_quality_bitrate_kbps
            != base.default_quality_bitrate_kbps)
            .then_some(next.default_quality_bitrate_kbps),
        max_quality_height: (next.max_quality_height != base.max_quality_height)
            .then_some(next.max_quality_height),
        max_quality_bitrate_kbps: (next.max_quality_bitrate_kbps != base.max_quality_bitrate_kbps)
            .then_some(next.max_quality_bitrate_kbps),
        max_audio_channels: (next.max_audio_channels != base.max_audio_channels)
            .then_some(next.max_audio_channels),
        downmix_to_stereo: (next.downmix_to_stereo != base.downmix_to_stereo)
            .then_some(next.downmix_to_stereo),
    }
}

/// A number field that treats a cleared box as `0`. Every numeric setting
/// here uses `0` as its "unset/no limit" sentinel, so blanking the field and
/// meaning "no limit" is the natural gesture; without this the value would
/// silently keep its old number while showing empty.
fn parse_u32_field(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    trimmed.parse::<u32>().ok()
}

#[component]
pub fn AdminStreamingPage() -> Element {
    let auth = use_auth();

    // `saved` is the server's last known state and the baseline every patch
    // is diffed against; `draft` is what the form edits. They are equal
    // exactly when there is nothing to save.
    let mut saved = use_signal(|| None::<StreamingSettings>);
    let mut draft = use_signal(StreamingSettings::default);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut saving = use_signal(|| false);
    let mut save_error = use_signal(|| None::<String>);
    let mut save_ok = use_signal(|| false);

    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.get_streaming_settings().await {
                Ok(settings) => {
                    draft.set(settings.clone());
                    saved.set(Some(settings));
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            loading.set(false);
        });
    });

    // Snapshot once per render: every control below reads from this plain
    // local instead of holding a `draft.read()` guard, which would otherwise
    // still be alive when an event handler in the same subtree calls
    // `draft.write()`.
    let cur = draft.read().clone();
    let loaded = saved.read().is_some();
    let dirty = saved
        .read()
        .as_ref()
        .map(|base| base != &cur)
        .unwrap_or(false);
    let validation = local_error(&cur);
    let can_save = loaded && dirty && validation.is_none() && !*saving.read();

    // Copies for use inside `for` bodies and attribute expressions.
    let transcode_on = cur.transcoding_enabled;
    let direct_play_on = cur.direct_play_enabled;
    let hw_on = cur.hardware_acceleration_enabled;
    let hw_method = cur.hardware_acceleration_method;
    let default_height = cur.default_quality_height;
    let max_height = cur.max_quality_height;
    let channels = cur.max_audio_channels;
    // Downmixing is a *preference* on top of the channel ceiling, so with
    // the ceiling already at stereo or mono there is nothing left for it to
    // do — see `StreamingSettings::downmix_to_stereo`'s own doc comment on
    // the distinction.
    let downmix_inert = !transcode_on || channels <= 2;

    rsx! {
        div { class: "page page-admin-streaming",
            h1 { "Streaming" }
            p { class: "page-subtitle",
                "Server-wide defaults for how media is delivered. Client apps read these "
                "values and show them as the starting point for each user's own playback "
                "settings."
            }
            p { class: "page-subtitle admin-streaming-caveat", role: "note",
                "The ceilings below are enforced by the server: a client is clamped to them "
                "before the direct-play-vs-transcode decision is made, so it cannot request "
                "more than you allow here. Audio downmixing and channel limits apply to "
                "transcoded playback only, since a direct-played file is sent byte-for-byte."
            }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load streaming settings: {err}" }
            }

            if *loading.read() && !loaded {
                p { class: "loading", "Loading…" }
            } else if loaded {
                section { class: "admin-card",
                    h2 { "Languages" }
                    p { class: "hint",
                        "Which track is picked when a file has several. Leave blank for "
                        "\"no preference\", which uses whichever track the file itself marks "
                        "as default."
                    }

                    div { class: "form-row",
                        label { r#for: "strm-audio-lang", "Default audio language" }
                        input {
                            id: "strm-audio-lang",
                            r#type: "text",
                            list: "strm-language-list",
                            class: "strm-lang-input",
                            placeholder: "No preference",
                            value: "{cur.default_audio_language}",
                            oninput: move |evt| {
                                draft.write().default_audio_language =
                                    evt.value().trim().to_ascii_lowercase();
                            },
                        }
                        span { class: "hint", "ISO 639-2/B code, e.g. \"eng\", \"jpn\", \"ger\"." }
                    }

                    div { class: "form-row",
                        label { r#for: "strm-sub-lang", "Default subtitle language" }
                        input {
                            id: "strm-sub-lang",
                            r#type: "text",
                            list: "strm-language-list",
                            class: "strm-lang-input",
                            placeholder: "No preference",
                            value: "{cur.default_subtitle_language}",
                            oninput: move |evt| {
                                draft.write().default_subtitle_language =
                                    evt.value().trim().to_ascii_lowercase();
                            },
                        }
                        span { class: "hint",
                            "Used both for the \"always on\" case below and for auto-enabling "
                            "subtitles when the audio track is in another language."
                        }
                    }

                    datalist { id: "strm-language-list",
                        for (code, name) in LANGUAGE_CHOICES.iter() {
                            option { key: "{code}", value: "{code}", "{name}" }
                        }
                    }

                    div { class: "form-row",
                        label {
                            input {
                                r#type: "checkbox",
                                checked: cur.subtitles_enabled_by_default,
                                onchange: move |evt| {
                                    draft.write().subtitles_enabled_by_default = evt.checked();
                                },
                            }
                            " Turn subtitles on by default"
                        }
                        span { class: "hint",
                            "On: a subtitle track is selected at playback start even when the "
                            "audio is already in the preferred language."
                        }
                    }
                }

                section { class: "admin-card",
                    h2 { "Delivery method" }
                    p { class: "hint",
                        "Direct play streams the original file untouched — no CPU cost, but "
                        "the client has to be able to decode it. Transcoding re-encodes on "
                        "the fly for clients that can't, at real CPU/GPU cost."
                    }

                    div { class: "form-row",
                        label {
                            input {
                                r#type: "checkbox",
                                checked: direct_play_on,
                                onchange: move |evt| {
                                    draft.write().direct_play_enabled = evt.checked();
                                },
                            }
                            " Allow direct play"
                        }
                        span { class: "hint",
                            "Off forces every session through the transcoder, even when the "
                            "client could have played the file as-is."
                        }
                    }

                    div { class: "form-row",
                        label {
                            input {
                                r#type: "checkbox",
                                checked: transcode_on,
                                onchange: move |evt| {
                                    draft.write().transcoding_enabled = evt.checked();
                                },
                            }
                            " Allow transcoding"
                        }
                        span { class: "hint",
                            "Off means a file the client cannot direct-play simply fails to "
                            "start — the right call on a server with no CPU headroom."
                        }
                    }
                }

                section { class: "admin-card",
                    h2 { "Hardware-accelerated encoding" }
                    if !transcode_on {
                        p { class: "strm-inert-note",
                            "Transcoding is off, so nothing on this server is being encoded "
                            "and hardware acceleration has nothing to accelerate."
                        }
                    }

                    div { class: "form-row",
                        label {
                            input {
                                r#type: "checkbox",
                                disabled: !transcode_on,
                                checked: hw_on,
                                onchange: move |evt| {
                                    draft.write().hardware_acceleration_enabled = evt.checked();
                                },
                            }
                            " Use a hardware encoder when one is available"
                        }
                        span { class: "hint",
                            "Off means every transcode is done in software. Slower and far "
                            "more CPU, but works identically everywhere."
                        }
                    }

                    div { class: "form-row",
                        label { r#for: "strm-hwaccel", "Hardware backend" }
                        select {
                            id: "strm-hwaccel",
                            disabled: !transcode_on || !hw_on,
                            onchange: move |evt| {
                                if let Some(method) = hwaccel_from_value(&evt.value()) {
                                    draft.write().hardware_acceleration_method = method;
                                }
                            },
                            for method in HWACCEL_CHOICES.iter().copied() {
                                option {
                                    key: "{hwaccel_value(method)}",
                                    value: "{hwaccel_value(method)}",
                                    selected: hw_method == method,
                                    "{hwaccel_label(method)}"
                                }
                            }
                        }
                        if transcode_on && hw_on {
                            span { class: "hint", "{hwaccel_hint(hw_method)}" }
                        } else {
                            span { class: "strm-inert-note",
                                "Only used while hardware encoding is on above."
                            }
                        }
                    }
                }

                section { class: "admin-card",
                    h2 { "Quality" }
                    p { class: "hint",
                        "\"Default\" is what a transcode targets when the client expresses no "
                        "preference. \"Maximum\" is a hard ceiling applied afterwards — a "
                        "client or user asking for more gets clamped to it."
                    }
                    if !transcode_on {
                        p { class: "strm-inert-note",
                            "These only apply to transcoded sessions, and transcoding is off. "
                            "A direct-played file is streamed at its original resolution and "
                            "bitrate by definition."
                        }
                    }

                    div { class: "strm-grid",
                        div { class: "form-row",
                            label { r#for: "strm-default-height", "Default resolution" }
                            select {
                                id: "strm-default-height",
                                disabled: !transcode_on,
                                onchange: move |evt| {
                                    if let Some(n) = parse_u32_field(&evt.value()) {
                                        draft.write().default_quality_height = n;
                                    }
                                },
                                option { value: "0", selected: default_height == 0, "Match the source" }
                                for h in height_options(default_height) {
                                    option {
                                        key: "{h}",
                                        value: "{h}",
                                        selected: default_height == h,
                                        "{height_label(h)}"
                                    }
                                }
                            }
                        }

                        div { class: "form-row",
                            label { r#for: "strm-max-height", "Maximum resolution" }
                            select {
                                id: "strm-max-height",
                                disabled: !transcode_on,
                                onchange: move |evt| {
                                    if let Some(n) = parse_u32_field(&evt.value()) {
                                        draft.write().max_quality_height = n;
                                    }
                                },
                                option { value: "0", selected: max_height == 0, "No limit" }
                                for h in height_options(max_height) {
                                    option {
                                        key: "{h}",
                                        value: "{h}",
                                        selected: max_height == h,
                                        "{height_label(h)}"
                                    }
                                }
                            }
                        }

                        div { class: "form-row",
                            label { r#for: "strm-default-bitrate", "Default video bitrate" }
                            div { class: "strm-unit-input",
                                input {
                                    id: "strm-default-bitrate",
                                    r#type: "number",
                                    min: "0",
                                    step: "500",
                                    disabled: !transcode_on,
                                    value: "{cur.default_quality_bitrate_kbps}",
                                    oninput: move |evt| {
                                        if let Some(n) = parse_u32_field(&evt.value()) {
                                            draft.write().default_quality_bitrate_kbps = n;
                                        }
                                    },
                                }
                                span { class: "strm-unit", "kbps" }
                            }
                            span { class: "hint", "0 lets the encoder pick from the resolution." }
                        }

                        div { class: "form-row",
                            label { r#for: "strm-max-bitrate", "Maximum video bitrate" }
                            div { class: "strm-unit-input",
                                input {
                                    id: "strm-max-bitrate",
                                    r#type: "number",
                                    min: "0",
                                    step: "500",
                                    disabled: !transcode_on,
                                    value: "{cur.max_quality_bitrate_kbps}",
                                    oninput: move |evt| {
                                        if let Some(n) = parse_u32_field(&evt.value()) {
                                            draft.write().max_quality_bitrate_kbps = n;
                                        }
                                    },
                                }
                                span { class: "strm-unit", "kbps" }
                            }
                            span { class: "hint", "0 means no ceiling." }
                        }
                    }
                }

                section { class: "admin-card",
                    h2 { "Audio" }
                    if !transcode_on {
                        p { class: "strm-inert-note",
                            "Channel handling needs the audio to be re-encoded, and "
                            "transcoding is off — direct-played files keep their original "
                            "audio track untouched."
                        }
                    }

                    div { class: "form-row",
                        label { r#for: "strm-channels", "Maximum audio channels" }
                        select {
                            id: "strm-channels",
                            disabled: !transcode_on,
                            onchange: move |evt| {
                                if let Ok(n) = evt.value().parse::<u8>() {
                                    draft.write().max_audio_channels = n;
                                }
                            },
                            for (count, label) in CHANNEL_CHOICES.iter().copied() {
                                option {
                                    key: "{count}",
                                    value: "{count}",
                                    selected: channels == count,
                                    "{label}"
                                }
                            }
                        }
                        span { class: "hint",
                            "A hard cap. Anything wider than this in the source is downmixed "
                            "before it leaves the server."
                        }
                    }

                    div { class: "form-row",
                        label {
                            input {
                                r#type: "checkbox",
                                disabled: downmix_inert,
                                checked: cur.downmix_to_stereo,
                                onchange: move |evt| {
                                    draft.write().downmix_to_stereo = evt.checked();
                                },
                            }
                            " Prefer a stereo downmix even for multichannel-capable clients"
                        }
                        if downmix_inert && transcode_on {
                            span { class: "strm-inert-note",
                                "The channel cap above is already stereo or mono, so there is "
                                "nothing left to downmix."
                            }
                        } else {
                            span { class: "hint",
                                "For setups where the client's own downmix sounds worse than "
                                "one done server-side. Unlike the cap above, this is a "
                                "preference a client can still override."
                            }
                        }
                    }
                }

                section { class: "admin-card strm-drm-card",
                    h2 { "Widevine and other DRM" }
                    p { class: "strm-drm-lead",
                        "StreamIt does not implement DRM, and there is no setting on this "
                        "page that changes that."
                    }
                    p {
                        "Widevine is Google's proprietary DRM. Supporting it requires a "
                        "commercial license agreement with Google plus a hardened, "
                        "closed-source CDM binary that Google distributes only to licensees "
                        "under NDA. It cannot be implemented in open-source Rust — the "
                        "security model depends specifically on the code not being auditable "
                        "or modifiable, which is the opposite of how this project is built."
                    }
                    p {
                        "Widevine (or Apple's FairPlay, or Microsoft's PlayReady) is what "
                        "commercial streaming services use to protect their catalogues. "
                        "Without a licensed CDM, DRM-protected content from those services "
                        "will not play in StreamIt — not today, and not in a future release."
                    }
                    p {
                        "What StreamIt does play is your own media files, which are not "
                        "encrypted. Everything above — direct play, transcoding, hardware "
                        "encoding, quality caps — applies to those files only."
                    }
                }

                div { class: "strm-actions",
                    if let Some(err) = validation.as_ref() {
                        div { class: "banner banner-error", "{err}" }
                    }
                    if let Some(err) = save_error.read().as_ref() {
                        div { class: "banner banner-error", "Save failed: {err}" }
                    }
                    if *save_ok.read() && !dirty {
                        div { class: "banner banner-ok", "Streaming defaults saved." }
                    }
                    div { class: "strm-actions-row",
                        button {
                            r#type: "button",
                            class: "strm-save",
                            disabled: !can_save,
                            onclick: move |_| {
                                let Some(base) = saved.read().clone() else { return };
                                let next = draft.read().clone();
                                let patch = diff(&base, &next);
                                let client = auth.client.read().clone();
                                saving.set(true);
                                save_error.set(None);
                                save_ok.set(false);
                                spawn(async move {
                                    match client.update_streaming_settings(&patch).await {
                                        Ok(merged) => {
                                            // The PATCH returns the merged
                                            // result, so this is the server's
                                            // own view — adopt it as both the
                                            // new baseline and the form state
                                            // rather than assuming the draft
                                            // survived unchanged.
                                            draft.set(merged.clone());
                                            saved.set(Some(merged));
                                            save_ok.set(true);
                                        }
                                        Err(e) => save_error.set(Some(e.to_string())),
                                    }
                                    saving.set(false);
                                });
                            },
                            if *saving.read() { "Saving…" } else { "Save changes" }
                        }
                        button {
                            r#type: "button",
                            disabled: !dirty || *saving.read(),
                            onclick: move |_| {
                                if let Some(base) = saved.read().clone() {
                                    draft.set(base);
                                }
                                save_error.set(None);
                                save_ok.set(false);
                            },
                            "Discard changes"
                        }
                        if !dirty && save_error.read().is_none() {
                            span { class: "hint", "No unsaved changes." }
                        }
                    }
                }
            }
        }
    }
}
