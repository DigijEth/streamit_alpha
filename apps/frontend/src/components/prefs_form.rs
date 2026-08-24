//! The streaming-preferences form, shared by all three places the desktop
//! client lets a user express one: the first-run wizard's last step, the
//! Settings page, and the per-title gear panel on an item's detail page.
//!
//! One component rather than three near-copies specifically *because* of the
//! inheritance rules — the tricky part of this UI isn't the controls, it's
//! that every field has a fourth state ("not set here, inherited from
//! below") that must stay visible and reversible. Three implementations of
//! that would have drifted, and a field that silently stops inheriting is
//! exactly the bug a user can't diagnose.
//!
//! Every row renders the same way: a `<select>` whose first option is
//! "Use <the layer below> (<the value that layer resolves to>)", and a badge
//! naming the layer a value is currently coming from. Selecting that first
//! option writes `None` back into the edited layer — the reset — so there is
//! no separate "clear" affordance to miss.
//!
//! Desktop-only, like `crate::client_prefs` itself: playback happens in the
//! desktop app, so a per-client playback preference has nothing to mean in
//! the browser-hosted admin UI.

use dioxus::prelude::*;

use crate::client_prefs::{EffectivePrefs, PlaybackMode, PrefSource, StreamingPrefs};

/// One option in a preference `<select>`. `value` is the wire form written
/// into the edited layer; `label` is what the user reads.
#[derive(Clone, PartialEq)]
struct Choice {
    value: String,
    label: String,
}

fn choice(value: &str, label: &str) -> Choice {
    Choice { value: value.to_string(), label: label.to_string() }
}

/// The `<select>` value standing for "inherit". The empty string can't
/// collide with a real choice: the one preference whose real value *is* an
/// empty string (a language, meaning "no preference") is encoded as
/// `"none"`, see [`language_choices`].
const INHERIT: &str = "";

/// ISO 639-2/B codes, the same vocabulary `StreamingSettings`' language
/// fields use. Deliberately a short list of the languages a media library
/// actually carries rather than the full 500-entry register — a free-text
/// box invites typos that fail silently (a code no track carries just never
/// matches), and this preference is only useful when it matches.
fn language_choices() -> Vec<Choice> {
    let mut choices = vec![choice("none", "No preference — use the file's own default")];
    for (code, name) in [
        ("eng", "English"),
        ("spa", "Spanish"),
        ("fra", "French"),
        ("deu", "German"),
        ("ita", "Italian"),
        ("por", "Portuguese"),
        ("nld", "Dutch"),
        ("swe", "Swedish"),
        ("rus", "Russian"),
        ("jpn", "Japanese"),
        ("kor", "Korean"),
        ("zho", "Chinese"),
    ] {
        choices.push(choice(code, &format!("{name} ({code})")));
    }
    choices
}

fn language_label(code: &str) -> String {
    if code.trim().is_empty() {
        return "No preference".to_string();
    }
    language_choices()
        .into_iter()
        .find(|c| c.value == code)
        .map(|c| c.label)
        .unwrap_or_else(|| code.to_string())
}

fn height_choices() -> Vec<Choice> {
    vec![
        choice("0", "No limit — up to the source"),
        choice("2160", "4K (2160p)"),
        choice("1440", "1440p"),
        choice("1080", "1080p"),
        choice("720", "720p"),
        choice("480", "480p"),
    ]
}

fn height_label(height: u32) -> String {
    match height {
        0 => "No limit".to_string(),
        2160 => "4K (2160p)".to_string(),
        other => format!("{other}p"),
    }
}

/// Presets rather than a free number field: a bitrate cap is a bandwidth
/// judgement ("this link is about 10 Mbps"), not a precise figure, and a
/// typo'd 400 instead of 4000 turns every title into a slideshow with no
/// obvious cause.
fn bitrate_choices() -> Vec<Choice> {
    vec![
        choice("0", "No limit"),
        choice("20000", "20 Mbps"),
        choice("10000", "10 Mbps"),
        choice("8000", "8 Mbps"),
        choice("6000", "6 Mbps"),
        choice("4000", "4 Mbps"),
        choice("2000", "2 Mbps"),
        choice("1000", "1 Mbps"),
    ]
}

fn bitrate_label(kbps: u32) -> String {
    match kbps {
        0 => "No limit".to_string(),
        k if k % 1000 == 0 => format!("{} Mbps", k / 1000),
        k => format!("{k} kbps"),
    }
}

fn bool_choices(on: &str, off: &str) -> Vec<Choice> {
    vec![choice("true", on), choice("false", off)]
}

fn mode_choices() -> Vec<Choice> {
    vec![
        choice("direct_play", PlaybackMode::DirectPlay.label()),
        choice("always_transcode", PlaybackMode::AlwaysTranscode.label()),
    ]
}

/// One labelled row: the control, an explanatory line, and the badge saying
/// which layer the value in force is coming from.
#[component]
#[allow(clippy::too_many_arguments)]
fn PrefRow(
    id: String,
    label: String,
    hint: String,
    /// Text for the "inherit" option, already carrying the value that
    /// inheriting would produce — e.g. "Use server default (1080p)".
    inherit_option: String,
    choices: Vec<Choice>,
    /// `None` while this layer inherits.
    selected: Option<String>,
    /// Which layer the value actually in force comes from.
    source: PrefSource,
    on_pick: EventHandler<Option<String>>,
) -> Element {
    let inheriting = selected.is_none();
    let badge_class = match source {
        PrefSource::Item => "cs-source-badge cs-source-item",
        PrefSource::Client => "cs-source-badge cs-source-client",
        PrefSource::Server => "cs-source-badge cs-source-server",
    };

    rsx! {
        div { class: if inheriting { "cs-pref-row is-inherited" } else { "cs-pref-row" },
            div { class: "cs-pref-labels",
                label { r#for: "{id}", class: "cs-pref-label", "{label}" }
                span { class: "{badge_class}", "{source.label()}" }
            }
            select {
                id: "{id}",
                class: "cs-pref-select",
                onchange: move |evt| {
                    let value = evt.value();
                    on_pick.call(if value == INHERIT { None } else { Some(value) });
                },
                option { value: INHERIT, selected: inheriting, "{inherit_option}" }
                for c in choices.iter() {
                    option {
                        key: "{c.value}",
                        value: "{c.value}",
                        selected: selected.as_deref() == Some(c.value.as_str()),
                        "{c.label}"
                    }
                }
            }
            p { class: "cs-pref-hint", "{hint}" }
        }
    }
}

/// The full preferences form for one layer.
///
/// * `layer` — the values this form edits (this install's own preferences,
///   or one title's overrides). Every `None` is an inherited field.
/// * `below` — everything *underneath* this layer, already resolved, so each
///   row can say what inheriting would actually produce (and name the layer
///   it would come from). Deliberately excludes `layer` itself: showing a
///   field's own value as the thing it would inherit is the one way this UI
///   could lie outright.
/// * `layer_source` — what to call a value this layer does set
///   ("My settings" / "This title").
/// * `inherit_from` — what the layer below is called, for the reset option's
///   wording: "server default" on the Settings page, "my settings" in the
///   per-title panel.
/// * `id_prefix` — keeps `<label for>`/`id` pairs unique when two of these
///   render on one screen.
///
/// `on_change` fires with the whole updated layer on every edit; the caller
/// decides whether that means "persist now" (Settings page, per-item panel)
/// or "hold until the wizard's last step" (first-run wizard).
#[component]
pub fn StreamingPrefsForm(
    layer: StreamingPrefs,
    below: EffectivePrefs,
    layer_source: PrefSource,
    inherit_from: String,
    id_prefix: String,
    on_change: EventHandler<StreamingPrefs>,
) -> Element {
    // Cloned per row rather than borrowed: each `onchange` closure outlives
    // this render and needs its own copy of the layer to modify.
    let base = layer.clone();

    // A field this layer sets is attributed to this layer; a field it
    // doesn't comes from wherever `below` resolved it.
    let source_of = |set: bool, inherited: PrefSource| if set { layer_source } else { inherited };

    rsx! {
        div { class: "cs-prefs-form",
            PrefRow {
                id: "{id_prefix}-audio-language",
                label: "Preferred audio language".to_string(),
                hint: "The audio track the player selects when a title has more than one."
                    .to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    language_label(&below.audio_language.value),
                ),
                choices: language_choices(),
                selected: base.audio_language.clone().map(|value| {
                    if value.is_empty() { "none".to_string() } else { value }
                }),
                source: source_of(base.audio_language.is_some(), below.audio_language.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.audio_language = picked
                            .map(|code| if code == "none" { String::new() } else { code });
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-subtitle-language",
                label: "Preferred subtitle language".to_string(),
                hint: "Which subtitle track to pick when subtitles are shown.".to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    language_label(&below.subtitle_language.value),
                ),
                choices: language_choices(),
                selected: base.subtitle_language.clone().map(|value| {
                    if value.is_empty() { "none".to_string() } else { value }
                }),
                source: source_of(base.subtitle_language.is_some(), below.subtitle_language.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.subtitle_language = picked
                            .map(|code| if code == "none" { String::new() } else { code });
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-subtitles-enabled",
                label: "Subtitles on by default".to_string(),
                hint: "Turn subtitles on at the start of playback without asking.".to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    if below.subtitles_enabled.value { "on" } else { "off" },
                ),
                choices: bool_choices("On", "Off"),
                selected: base.subtitles_enabled.map(|on| on.to_string()),
                source: source_of(base.subtitles_enabled.is_some(), below.subtitles_enabled.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.subtitles_enabled = picked.map(|value| value == "true");
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-max-height",
                label: "Quality limit".to_string(),
                hint: "Anything above this is transcoded down before it reaches you. \
                       The server may enforce a lower ceiling of its own."
                    .to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    height_label(below.max_height.value),
                ),
                choices: height_choices(),
                selected: base.max_height.map(|h| h.to_string()),
                source: source_of(base.max_height.is_some(), below.max_height.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.max_height = picked.and_then(|value| value.parse().ok());
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-max-bitrate",
                label: "Bandwidth limit".to_string(),
                hint: "Useful away from home, or on a link that can't keep up with the \
                       original file."
                    .to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    bitrate_label(below.max_bitrate_kbps.value),
                ),
                choices: bitrate_choices(),
                selected: base.max_bitrate_kbps.map(|b| b.to_string()),
                source: source_of(base.max_bitrate_kbps.is_some(), below.max_bitrate_kbps.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.max_bitrate_kbps = picked.and_then(|value| value.parse().ok());
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-playback-mode",
                label: "Playback method".to_string(),
                hint: "This app decodes almost anything, so direct play is normally best. \
                       Always transcode makes the server re-encode every stream — pick it \
                       when the link to the server is the bottleneck, not this machine."
                    .to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    below.playback_mode.value.label(),
                ),
                choices: mode_choices(),
                selected: base.playback_mode.map(|mode| {
                    match mode {
                        PlaybackMode::DirectPlay => "direct_play".to_string(),
                        PlaybackMode::AlwaysTranscode => "always_transcode".to_string(),
                    }
                }),
                source: source_of(base.playback_mode.is_some(), below.playback_mode.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.playback_mode = picked.map(|value| {
                            if value == "always_transcode" {
                                PlaybackMode::AlwaysTranscode
                            } else {
                                PlaybackMode::DirectPlay
                            }
                        });
                        on_change.call(next);
                    }
                },
            }

            PrefRow {
                id: "{id_prefix}-downmix",
                label: "Downmix surround to stereo".to_string(),
                hint: "For headphones and TV speakers, where a 5.1 track's dialogue can \
                       end up too quiet."
                    .to_string(),
                inherit_option: format!(
                    "Use {inherit_from} ({})",
                    if below.downmix_to_stereo.value { "on" } else { "off" },
                ),
                choices: bool_choices("On", "Off"),
                selected: base.downmix_to_stereo.map(|on| on.to_string()),
                source: source_of(base.downmix_to_stereo.is_some(), below.downmix_to_stereo.source),
                on_pick: {
                    let base = base.clone();
                    move |picked: Option<String>| {
                        let mut next = base.clone();
                        next.downmix_to_stereo = picked.map(|value| value == "true");
                        on_change.call(next);
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inherit_sentinel_cannot_collide_with_a_real_choice() {
        let all: Vec<Choice> = language_choices()
            .into_iter()
            .chain(height_choices())
            .chain(bitrate_choices())
            .chain(mode_choices())
            .chain(bool_choices("On", "Off"))
            .collect();
        assert!(all.iter().all(|c| c.value != INHERIT));
    }

    #[test]
    fn no_preference_is_a_real_choice_not_the_inherit_sentinel() {
        // The one language whose stored value is `""` — it must still round
        // trip as an explicit choice, or "use the file's own track" would be
        // indistinguishable from "inherit".
        assert_eq!(language_choices()[0].value, "none");
        assert_eq!(language_label(""), "No preference");
    }

    #[test]
    fn labels_read_as_units_not_raw_numbers() {
        assert_eq!(height_label(0), "No limit");
        assert_eq!(height_label(1080), "1080p");
        assert_eq!(bitrate_label(0), "No limit");
        assert_eq!(bitrate_label(10_000), "10 Mbps");
        assert_eq!(bitrate_label(1500), "1500 kbps");
    }

    #[test]
    fn every_offered_numeric_choice_parses_back_to_the_stored_type() {
        assert!(height_choices().iter().all(|c| c.value.parse::<u32>().is_ok()));
        assert!(bitrate_choices().iter().all(|c| c.value.parse::<u32>().is_ok()));
    }
}
