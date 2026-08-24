//! `api_types::MediaItemType` <-> the `TEXT` values stored in
//! `media_items.item_type` / `provider_matches.item_type`
//! (`CHECK (... IN ('movie','show','season','episode'))`) plus
//! `libraries.item_type` (`CHECK (... IN ('movie','show','game'))` as of the
//! migration that added `'game'`). `Game` round-trips through this mapping
//! like any other variant even though nothing yet writes a `media_items` row
//! with it — ROM scanning is deferred to a future phase.

use api_types::{MediaItemType, StereoFormat};

pub fn item_type_to_str(item_type: MediaItemType) -> &'static str {
    match item_type {
        MediaItemType::Movie => "movie",
        MediaItemType::Show => "show",
        MediaItemType::Season => "season",
        MediaItemType::Episode => "episode",
        MediaItemType::Game => "game",
    }
}

pub fn str_to_item_type(value: &str) -> Option<MediaItemType> {
    match value {
        "movie" => Some(MediaItemType::Movie),
        "show" => Some(MediaItemType::Show),
        "season" => Some(MediaItemType::Season),
        "episode" => Some(MediaItemType::Episode),
        "game" => Some(MediaItemType::Game),
        _ => None,
    }
}

/// `api_types::StereoFormat` <-> `media_files.stereo_format`'s
/// `CHECK (... IN ('sbs','hsbs'))` TEXT values. `NULL` ("not 3D") is the
/// outer `Option` at every call site — there's no string for it here.
pub fn stereo_format_to_str(stereo_format: StereoFormat) -> &'static str {
    match stereo_format {
        StereoFormat::Sbs => "sbs",
        StereoFormat::Hsbs => "hsbs",
    }
}

pub fn str_to_stereo_format(value: &str) -> Option<StereoFormat> {
    match value {
        "sbs" => Some(StereoFormat::Sbs),
        "hsbs" => Some(StereoFormat::Hsbs),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_variant() {
        for item_type in [
            MediaItemType::Movie,
            MediaItemType::Show,
            MediaItemType::Season,
            MediaItemType::Episode,
            MediaItemType::Game,
        ] {
            let s = item_type_to_str(item_type);
            assert_eq!(str_to_item_type(s), Some(item_type));
        }
    }

    #[test]
    fn unknown_string_maps_to_none() {
        assert_eq!(str_to_item_type("documentary_short"), None);
    }

    #[test]
    fn stereo_format_round_trips_every_variant() {
        for stereo_format in [StereoFormat::Sbs, StereoFormat::Hsbs] {
            let s = stereo_format_to_str(stereo_format);
            assert_eq!(str_to_stereo_format(s), Some(stereo_format));
        }
    }

    #[test]
    fn unknown_stereo_format_string_maps_to_none() {
        assert_eq!(str_to_stereo_format("anaglyph"), None);
    }
}
