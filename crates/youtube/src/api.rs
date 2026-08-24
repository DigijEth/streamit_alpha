//! Minimal YouTube Data API v3 client — just the two calls this crate needs
//! (`search`, and the `channels`/`playlistItems` pair
//! [`crate::YouTubeService::resolve_channel_latest_upload`] chains together).
//! Deliberately not a full API wrapper — add endpoints here as later crates
//! (ChannelNow) need them.

use linked_accounts::LinkedAccountsError;
use serde::Deserialize;

use crate::config::YOUTUBE_DATA_API_BASE;

/// `GET /search?part=snippet&type=video&q=...` — one hit per matched video.
#[derive(Debug, Deserialize)]
pub struct SearchListResponse {
    #[serde(default)]
    pub items: Vec<SearchResultItem>,
}

#[derive(Debug, Deserialize)]
pub struct SearchResultItem {
    pub id: SearchResultId,
    pub snippet: SearchResultSnippet,
}

#[derive(Debug, Deserialize)]
pub struct SearchResultId {
    #[serde(rename = "videoId")]
    pub video_id: String,
}

#[derive(Debug, Deserialize)]
pub struct SearchResultSnippet {
    pub title: String,
    #[serde(rename = "channelTitle")]
    pub channel_title: String,
    #[serde(default)]
    pub thumbnails: Thumbnails,
}

#[derive(Debug, Default, Deserialize)]
pub struct Thumbnails {
    pub default: Option<Thumbnail>,
    pub medium: Option<Thumbnail>,
    pub high: Option<Thumbnail>,
}

#[derive(Debug, Deserialize)]
pub struct Thumbnail {
    pub url: String,
}

/// `GET /channels?part=contentDetails&id=...` — only the field
/// [`crate::YouTubeService::resolve_channel_latest_upload`] needs: the
/// channel's auto-generated "uploads" playlist id.
#[derive(Debug, Deserialize)]
pub struct ChannelListResponse {
    #[serde(default)]
    pub items: Vec<ChannelListItem>,
}

#[derive(Debug, Deserialize)]
pub struct ChannelListItem {
    #[serde(rename = "contentDetails")]
    pub content_details: ChannelContentDetails,
}

#[derive(Debug, Deserialize)]
pub struct ChannelContentDetails {
    #[serde(rename = "relatedPlaylists")]
    pub related_playlists: RelatedPlaylists,
}

#[derive(Debug, Deserialize)]
pub struct RelatedPlaylists {
    pub uploads: String,
}

/// `GET /playlistItems?part=snippet&playlistId=...&maxResults=1` — the
/// uploads playlist is always ordered newest-first, so the first item is the
/// channel's latest upload.
#[derive(Debug, Deserialize)]
pub struct PlaylistItemsResponse {
    #[serde(default)]
    pub items: Vec<PlaylistItem>,
}

#[derive(Debug, Deserialize)]
pub struct PlaylistItem {
    pub snippet: PlaylistItemSnippet,
}

#[derive(Debug, Deserialize)]
pub struct PlaylistItemSnippet {
    #[serde(rename = "resourceId")]
    pub resource_id: PlaylistItemResourceId,
}

#[derive(Debug, Deserialize)]
pub struct PlaylistItemResourceId {
    #[serde(rename = "videoId")]
    pub video_id: String,
}

/// The shape of a YouTube Data API v3 error body:
/// `{"error": {"code": 403, "message": "..."}}`. Only `message` is surfaced
/// today (`code` duplicates the HTTP status this crate already has), kept
/// here so it's one edit to start including it in the formatted error.
#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    error: ApiErrorDetail,
}

#[derive(Debug, Deserialize)]
struct ApiErrorDetail {
    #[allow(dead_code)]
    code: i32,
    message: String,
}

/// Issues `GET base?query&key/access_token`, and on a non-2xx status tries
/// to surface the API's own `error.message` rather than just the HTTP
/// status. Shared by every call in this module.
async fn get_json<T: for<'de> Deserialize<'de>>(
    http: &reqwest::Client,
    url: &str,
    bearer_token: Option<&str>,
) -> Result<T, LinkedAccountsError> {
    let mut request = http.get(url);
    if let Some(token) = bearer_token {
        request = request.bearer_auth(token);
    }

    let response = request
        .send()
        .await
        .map_err(|e| LinkedAccountsError::ApiRequest(format!("request failed: {e}")))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| LinkedAccountsError::ApiRequest(format!("reading response body: {e}")))?;

    if !status.is_success() {
        let message = serde_json::from_str::<ApiErrorBody>(&body)
            .map(|e| e.error.message)
            .unwrap_or(body);
        return Err(LinkedAccountsError::ApiRequest(format!(
            "YouTube Data API returned {status}: {message}"
        )));
    }

    serde_json::from_str(&body)
        .map_err(|e| LinkedAccountsError::ApiRequest(format!("parsing response: {e}")))
}

/// `search.list` — `type=video` so every hit is embeddable via the YouTube
/// IFrame Player API, authenticated as the linked account (its own quota,
/// its own region/restriction view).
pub async fn search_videos(
    http: &reqwest::Client,
    access_token: &str,
    query: &str,
) -> Result<Vec<SearchResultItem>, LinkedAccountsError> {
    let url = format!(
        "{base}/search?part=snippet&type=video&maxResults=25&q={query}",
        base = YOUTUBE_DATA_API_BASE,
        query = urlencoding_encode(query),
    );
    let parsed: SearchListResponse = get_json(http, &url, Some(access_token)).await?;
    Ok(parsed.items)
}

/// `channels.list(part=contentDetails)` — resolves `channel_id` to its
/// uploads playlist id. Authenticated with the app-level API key: a
/// channel's upload list is public data, not tied to any one linked user.
pub async fn uploads_playlist_id(
    http: &reqwest::Client,
    api_key: &str,
    channel_id: &str,
) -> Result<String, LinkedAccountsError> {
    let url = format!(
        "{base}/channels?part=contentDetails&id={id}&key={key}",
        base = YOUTUBE_DATA_API_BASE,
        id = urlencoding_encode(channel_id),
        key = urlencoding_encode(api_key),
    );
    let parsed: ChannelListResponse = get_json(http, &url, None).await?;
    parsed
        .items
        .into_iter()
        .next()
        .map(|item| item.content_details.related_playlists.uploads)
        .ok_or_else(|| LinkedAccountsError::ApiRequest(format!("channel not found: {channel_id}")))
}

/// `playlistItems.list(part=snippet, maxResults=1)` — the newest video id in
/// `playlist_id` (the uploads playlist is always newest-first).
pub async fn latest_playlist_video_id(
    http: &reqwest::Client,
    api_key: &str,
    playlist_id: &str,
) -> Result<String, LinkedAccountsError> {
    let url = format!(
        "{base}/playlistItems?part=snippet&maxResults=1&playlistId={id}&key={key}",
        base = YOUTUBE_DATA_API_BASE,
        id = urlencoding_encode(playlist_id),
        key = urlencoding_encode(api_key),
    );
    let parsed: PlaylistItemsResponse = get_json(http, &url, None).await?;
    parsed
        .items
        .into_iter()
        .next()
        .map(|item| item.snippet.resource_id.video_id)
        .ok_or_else(|| {
            LinkedAccountsError::ApiRequest(format!("playlist has no items: {playlist_id}"))
        })
}

/// Tiny percent-encoder for query params — avoids pulling in the `url` or
/// `percent-encoding` crates for the handful of query strings this module
/// builds. Encodes everything outside the RFC 3986 unreserved set.
fn urlencoding_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed-down but realistic `search.list` response body — two hits,
    /// one with all three thumbnail sizes present, one with the
    /// `thumbnails` object omitted entirely (so `#[serde(default)]` has to
    /// kick in), matching the variance the real API's response shows.
    const SEARCH_RESPONSE_FIXTURE: &str = r#"{
      "items": [
        {
          "id": { "videoId": "dQw4w9WgXcQ" },
          "snippet": {
            "title": "Never Gonna Give You Up",
            "channelTitle": "Rick Astley",
            "thumbnails": {
              "default": { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg" },
              "medium": { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg" },
              "high": { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg" }
            }
          }
        },
        {
          "id": { "videoId": "abc123XYZ00" },
          "snippet": {
            "title": "Some Other Video",
            "channelTitle": "Another Channel"
          }
        }
      ]
    }"#;

    #[test]
    fn parses_search_list_response_fixture() {
        let parsed: SearchListResponse =
            serde_json::from_str(SEARCH_RESPONSE_FIXTURE).expect("valid fixture parses");

        assert_eq!(parsed.items.len(), 2);

        let first = &parsed.items[0];
        assert_eq!(first.id.video_id, "dQw4w9WgXcQ");
        assert_eq!(first.snippet.title, "Never Gonna Give You Up");
        assert_eq!(first.snippet.channel_title, "Rick Astley");
        assert_eq!(
            first.snippet.thumbnails.high.as_ref().map(|t| t.url.as_str()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg")
        );
        assert_eq!(
            first
                .snippet
                .thumbnails
                .medium
                .as_ref()
                .map(|t| t.url.as_str()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert_eq!(
            first
                .snippet
                .thumbnails
                .default
                .as_ref()
                .map(|t| t.url.as_str()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg")
        );

        let second = &parsed.items[1];
        assert_eq!(second.id.video_id, "abc123XYZ00");
        assert_eq!(second.snippet.title, "Some Other Video");
        assert_eq!(second.snippet.channel_title, "Another Channel");
        assert!(second.snippet.thumbnails.high.is_none());
        assert!(second.snippet.thumbnails.medium.is_none());
        assert!(second.snippet.thumbnails.default.is_none());
    }

    #[test]
    fn parses_empty_items_array() {
        let parsed: SearchListResponse =
            serde_json::from_str(r#"{"items": []}"#).expect("valid empty fixture parses");
        assert!(parsed.items.is_empty());
    }

    #[test]
    fn missing_items_field_defaults_to_empty_vec() {
        // `items` is `#[serde(default)]` — a response shape lacking the key
        // entirely should still parse rather than error.
        let parsed: SearchListResponse =
            serde_json::from_str("{}").expect("missing items field defaults to empty vec");
        assert!(parsed.items.is_empty());
    }

    #[test]
    fn rejects_item_missing_required_video_id() {
        // `videoId` (unlike `thumbnails`) has no `#[serde(default)]` — a
        // response item missing it is a parse error, not a silently empty
        // string.
        let bad = r#"{"items": [{"id": {}, "snippet": {"title": "x", "channelTitle": "y"}}]}"#;
        let result: Result<SearchListResponse, _> = serde_json::from_str(bad);
        assert!(result.is_err());
    }

    #[test]
    fn parses_api_error_body() {
        let body = r#"{"error": {"code": 403, "message": "quotaExceeded: The request cannot be completed because you have exceeded your quota."}}"#;
        let parsed: ApiErrorBody = serde_json::from_str(body).expect("valid error body parses");
        assert_eq!(parsed.error.code, 403);
        assert_eq!(
            parsed.error.message,
            "quotaExceeded: The request cannot be completed because you have exceeded your quota."
        );
    }

    #[test]
    fn urlencoding_encode_percent_encodes_reserved_characters() {
        assert_eq!(urlencoding_encode("hello world"), "hello%20world");
        assert_eq!(urlencoding_encode("a/b?c=d&e"), "a%2Fb%3Fc%3Dd%26e");
        assert_eq!(
            urlencoding_encode("unreserved-._~AZaz09"),
            "unreserved-._~AZaz09"
        );
    }
}
