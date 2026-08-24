//! Raw Helix API response shapes (snake_case JSON, deserialized as-is) plus
//! the generic `{ "data": [...] }` envelope Helix wraps every endpoint in.
//! These are twitch-internal — `search()` maps `HelixChannel` into
//! `api_types::linked_account::StreamingSearchResult` for the
//! `StreamingAccountService` boundary; the rest (`FollowedChannel`,
//! `LiveStream`, `StreamScheduleSegment`) are returned as-is from the
//! `get_followed_channels` / `get_live_status` / `get_channel_stream_schedule`
//! helpers for `ChannelNow` to consume later.

use serde::Deserialize;

// `data` is deliberately not `#[serde(default)]`: Helix always includes the
// key (empty array when there are no results), and adding `default` here
// makes serde_derive infer a spurious `T: Default` bound on the generated
// `Deserialize` impl even though `Vec<T>: Default` doesn't actually need one.
#[derive(Debug, Clone, Deserialize)]
pub struct HelixResponse<T> {
    pub data: Vec<T>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HelixScheduleResponse {
    pub data: HelixScheduleData,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HelixScheduleData {
    pub segments: Option<Vec<StreamScheduleSegment>>,
    pub broadcaster_id: String,
    pub broadcaster_name: String,
}

/// One result from Helix "Search Channels"
/// (`GET /helix/search/channels`).
#[derive(Debug, Clone, Deserialize)]
pub struct HelixChannel {
    pub id: String,
    pub broadcaster_login: String,
    pub display_name: String,
    #[serde(default)]
    pub thumbnail_url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub is_live: bool,
}

/// One entry from Helix "Get Followed Channels"
/// (`GET /helix/channels/followed`).
#[derive(Debug, Clone, Deserialize)]
pub struct FollowedChannel {
    pub broadcaster_id: String,
    pub broadcaster_login: String,
    pub broadcaster_name: String,
    pub followed_at: String,
}

/// One entry from Helix "Get Streams" (`GET /helix/streams`) — live status
/// for a set of channel ids.
#[derive(Debug, Clone, Deserialize)]
pub struct LiveStream {
    pub id: String,
    pub user_id: String,
    pub user_login: String,
    pub user_name: String,
    pub game_name: String,
    pub title: String,
    pub viewer_count: u64,
    pub started_at: String,
    pub thumbnail_url: String,
}

/// One segment from Helix "Get Channel Stream Schedule"
/// (`GET /helix/schedule`).
#[derive(Debug, Clone, Deserialize)]
pub struct StreamScheduleSegment {
    pub id: String,
    pub start_time: String,
    pub end_time: Option<String>,
    pub title: String,
    pub canceled_until: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures below mirror the shapes documented for each Helix endpoint
    // (https://dev.twitch.tv/docs/api/reference), including fields this
    // crate doesn't model (`pagination`, `game_id`, `tags`, ...) to confirm
    // unknown fields don't break deserialization.

    #[test]
    fn parses_search_channels_response() {
        let body = r#"{
            "data": [
                {
                    "broadcaster_language": "en",
                    "broadcaster_login": "loserfruit",
                    "display_name": "loserfruit",
                    "game_id": "2379",
                    "game_name": "International",
                    "id": "41245072",
                    "is_live": true,
                    "tag_ids": [],
                    "tags": ["English"],
                    "thumbnail_url": "https://static-cdn.jtvnw.net/jtv_user_pictures/loserfruit-profile_image-41245072.png",
                    "title": "loserfruit",
                    "started_at": "2021-07-19T18:00:00Z"
                },
                {
                    "broadcaster_language": "en",
                    "broadcaster_login": "a_seagull",
                    "display_name": "A_Seagull",
                    "game_id": "506442",
                    "game_name": "DOOM Eternal",
                    "id": "19070311",
                    "is_live": false,
                    "tag_ids": [],
                    "tags": [],
                    "thumbnail_url": "https://static-cdn.jtvnw.net/jtv_user_pictures/a_seagull-profile_image.png",
                    "title": "",
                    "started_at": ""
                }
            ],
            "pagination": {}
        }"#;

        let parsed: HelixResponse<HelixChannel> =
            serde_json::from_str(body).expect("valid search/channels fixture");

        assert_eq!(parsed.data.len(), 2);

        let live = &parsed.data[0];
        assert_eq!(live.id, "41245072");
        assert_eq!(live.broadcaster_login, "loserfruit");
        assert_eq!(live.display_name, "loserfruit");
        assert_eq!(live.title, "loserfruit");
        assert!(live.is_live);
        assert_eq!(
            live.thumbnail_url,
            "https://static-cdn.jtvnw.net/jtv_user_pictures/loserfruit-profile_image-41245072.png"
        );

        let offline = &parsed.data[1];
        assert_eq!(offline.id, "19070311");
        assert_eq!(offline.title, "");
        assert!(!offline.is_live);
    }

    #[test]
    fn search_channels_defaults_missing_optional_fields() {
        // Helix always sends these, but the fields are `#[serde(default)]`
        // in `HelixChannel` — verify a payload that omits them still parses
        // instead of erroring.
        let body = r#"{
            "data": [
                { "id": "1", "broadcaster_login": "foo", "display_name": "Foo" }
            ]
        }"#;

        let parsed: HelixResponse<HelixChannel> =
            serde_json::from_str(body).expect("minimal channel fixture");

        let channel = &parsed.data[0];
        assert_eq!(channel.id, "1");
        assert_eq!(channel.thumbnail_url, "");
        assert_eq!(channel.title, "");
        assert!(!channel.is_live);
    }

    #[test]
    fn parses_empty_search_channels_response() {
        let body = r#"{ "data": [] }"#;
        let parsed: HelixResponse<HelixChannel> =
            serde_json::from_str(body).expect("empty data array is valid");
        assert!(parsed.data.is_empty());
    }

    #[test]
    fn parses_get_followed_channels_response() {
        let body = r#"{
            "total": 8,
            "data": [
                {
                    "broadcaster_id": "11111",
                    "broadcaster_login": "userloginname",
                    "broadcaster_name": "UserDisplayName",
                    "followed_at": "2022-05-24T22:22:08Z"
                },
                {
                    "broadcaster_id": "22222",
                    "broadcaster_login": "otherlogin",
                    "broadcaster_name": "OtherDisplayName",
                    "followed_at": "2023-01-01T00:00:00Z"
                }
            ],
            "pagination": { "cursor": "eyJiIjpudWxsfQ" }
        }"#;

        let parsed: HelixResponse<FollowedChannel> =
            serde_json::from_str(body).expect("valid channels/followed fixture");

        assert_eq!(parsed.data.len(), 2);
        assert_eq!(parsed.data[0].broadcaster_id, "11111");
        assert_eq!(parsed.data[0].broadcaster_login, "userloginname");
        assert_eq!(parsed.data[0].broadcaster_name, "UserDisplayName");
        assert_eq!(parsed.data[0].followed_at, "2022-05-24T22:22:08Z");
        assert_eq!(parsed.data[1].broadcaster_id, "22222");
    }

    #[test]
    fn parses_get_streams_response() {
        let body = r#"{
            "data": [
                {
                    "id": "42170724654",
                    "user_id": "132954738",
                    "user_login": "aws",
                    "user_name": "AWS",
                    "game_id": "417752",
                    "game_name": "Talk Shows & Podcasts",
                    "type": "live",
                    "title": "AWS Twitch Stream",
                    "viewer_count": 20,
                    "started_at": "2021-03-10T15:04:21Z",
                    "language": "en",
                    "thumbnail_url": "https://static-cdn.jtvnw.net/previews-ttv/live_user_aws-{width}x{height}.jpg",
                    "tag_ids": [],
                    "tags": ["English"],
                    "is_mature": false
                }
            ],
            "pagination": { "cursor": "eyJiIjpudWxsxRlUw" }
        }"#;

        let parsed: HelixResponse<LiveStream> =
            serde_json::from_str(body).expect("valid streams fixture");

        assert_eq!(parsed.data.len(), 1);
        let stream = &parsed.data[0];
        assert_eq!(stream.id, "42170724654");
        assert_eq!(stream.user_id, "132954738");
        assert_eq!(stream.user_login, "aws");
        assert_eq!(stream.user_name, "AWS");
        assert_eq!(stream.game_name, "Talk Shows & Podcasts");
        assert_eq!(stream.title, "AWS Twitch Stream");
        assert_eq!(stream.viewer_count, 20);
        assert_eq!(stream.started_at, "2021-03-10T15:04:21Z");
        assert_eq!(
            stream.thumbnail_url,
            "https://static-cdn.jtvnw.net/previews-ttv/live_user_aws-{width}x{height}.jpg"
        );
    }

    #[test]
    fn parses_empty_get_streams_response_as_offline() {
        let body = r#"{ "data": [], "pagination": {} }"#;
        let parsed: HelixResponse<LiveStream> =
            serde_json::from_str(body).expect("empty streams response is valid");
        assert!(parsed.data.is_empty());
    }

    #[test]
    fn parses_channel_stream_schedule_response() {
        let body = r#"{
            "data": {
                "segments": [
                    {
                        "id": "eyJzZWdtZW50SUQiOiJlNzU0YWM1My1lNDY2LTQxMWQtOTdlYy0yYzUzOTUzZmQ2ZTIifQ==",
                        "start_time": "2021-07-01T18:00:00Z",
                        "end_time": "2021-07-01T19:00:00Z",
                        "title": "TwitchDev Monthly Update // July 1, 2021",
                        "canceled_until": null,
                        "category": { "id": "509670", "name": "Science & Technology" },
                        "is_recurring": false
                    },
                    {
                        "id": "eyJzZWdtZW50SUQiOiJhYmMxMjMifQ==",
                        "start_time": "2021-07-08T18:00:00Z",
                        "end_time": "2021-07-08T19:00:00Z",
                        "title": "Cancelled episode",
                        "canceled_until": "2021-07-08T19:00:00Z",
                        "category": null,
                        "is_recurring": true
                    }
                ],
                "broadcaster_id": "141981764",
                "broadcaster_name": "TwitchDev",
                "broadcaster_login": "twitchdev",
                "vacation": null
            }
        }"#;

        let parsed: HelixScheduleResponse =
            serde_json::from_str(body).expect("valid schedule fixture");

        assert_eq!(parsed.data.broadcaster_id, "141981764");
        assert_eq!(parsed.data.broadcaster_name, "TwitchDev");

        let segments = parsed.data.segments.expect("segments present");
        assert_eq!(segments.len(), 2);

        assert_eq!(segments[0].title, "TwitchDev Monthly Update // July 1, 2021");
        assert_eq!(segments[0].end_time.as_deref(), Some("2021-07-01T19:00:00Z"));
        assert_eq!(segments[0].canceled_until, None);

        assert_eq!(segments[1].title, "Cancelled episode");
        assert_eq!(
            segments[1].canceled_until.as_deref(),
            Some("2021-07-08T19:00:00Z")
        );
    }

    #[test]
    fn parses_channel_stream_schedule_with_no_segments() {
        // Helix returns `segments: null` for a broadcaster who has a
        // schedule configured but no upcoming segments in it (distinct
        // from the 404 "no schedule at all" case handled at the HTTP
        // layer in `service::get_channel_stream_schedule`).
        let body = r#"{
            "data": {
                "segments": null,
                "broadcaster_id": "141981764",
                "broadcaster_name": "TwitchDev",
                "vacation": null
            }
        }"#;

        let parsed: HelixScheduleResponse =
            serde_json::from_str(body).expect("valid schedule fixture with null segments");
        assert!(parsed.data.segments.is_none());
    }

    #[test]
    fn segment_with_missing_optional_fields_parses() {
        let body = r#"{
            "id": "seg1",
            "start_time": "2021-07-01T18:00:00Z",
            "end_time": null,
            "title": "Untitled",
            "canceled_until": null
        }"#;
        let segment: StreamScheduleSegment =
            serde_json::from_str(body).expect("valid minimal segment");
        assert_eq!(segment.end_time, None);
        assert_eq!(segment.canceled_until, None);
    }
}
