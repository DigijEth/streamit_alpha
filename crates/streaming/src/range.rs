//! HTTP `Range` header parsing and `206 Partial Content` response building
//! for axum — direct-play (byte-for-byte) serving per
//! `transcode::DirectPlayDecision::DirectPlay`. Only single-range requests
//! are supported (`bytes=start-end`); the small minority of clients that
//! send a multi-range request (`bytes=0-10,20-30`) get treated as if no
//! `Range` header were sent at all (whole-file `200 OK`), which is
//! conservative-but-correct per RFC 7233 §3.1 ("a server ... MAY ignore the
//! Range header field").

use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::error::{Result, StreamingError};

/// A single, inclusive-both-ends byte range, already clamped to fit a known
/// resource size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    /// Number of bytes covered, inclusive of both `start` and `end`.
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Parses an HTTP `Range` header (`bytes=start-end`, `bytes=start-`, or
/// `bytes=-suffix_len`) against a known resource size in bytes.
///
/// Returns `Ok(None)` when there's no `Range` header, or a multi-range
/// header (treated as "serve the whole thing"). Returns
/// [`StreamingError::RangeNotSatisfiable`] for a well-formed but
/// out-of-bounds range (e.g. `start >= total_len`), and
/// [`StreamingError::InvalidRange`] for malformed syntax.
pub fn parse_range_header(headers: &HeaderMap, total_len: u64) -> Result<Option<ByteRange>> {
    let Some(raw) = headers.get(header::RANGE) else {
        return Ok(None);
    };
    let raw = raw
        .to_str()
        .map_err(|_| StreamingError::InvalidRange("non-UTF8 Range header".to_string()))?;

    let Some(spec) = raw.strip_prefix("bytes=") else {
        // Not a byte-range unit we understand — behave as if absent.
        return Ok(None);
    };

    if spec.contains(',') {
        // Multi-range request — treated as absent per RFC 7233 §3.1.
        return Ok(None);
    }

    if total_len == 0 {
        return Err(StreamingError::RangeNotSatisfiable { total_len });
    }

    let (start_s, end_s) = spec
        .split_once('-')
        .ok_or_else(|| StreamingError::InvalidRange(raw.to_string()))?;

    let range = if start_s.is_empty() {
        // Suffix range, e.g. "-500" -> the last 500 bytes.
        let suffix_len: u64 = end_s
            .parse()
            .map_err(|_| StreamingError::InvalidRange(raw.to_string()))?;
        if suffix_len == 0 {
            return Err(StreamingError::RangeNotSatisfiable { total_len });
        }
        let suffix_len = suffix_len.min(total_len);
        ByteRange {
            start: total_len - suffix_len,
            end: total_len - 1,
        }
    } else {
        let start: u64 = start_s
            .parse()
            .map_err(|_| StreamingError::InvalidRange(raw.to_string()))?;
        if start >= total_len {
            return Err(StreamingError::RangeNotSatisfiable { total_len });
        }
        let end: u64 = if end_s.is_empty() {
            total_len - 1
        } else {
            let end: u64 = end_s
                .parse()
                .map_err(|_| StreamingError::InvalidRange(raw.to_string()))?;
            if end < start {
                return Err(StreamingError::RangeNotSatisfiable { total_len });
            }
            end.min(total_len - 1)
        };
        ByteRange { start, end }
    };

    Ok(Some(range))
}

/// Serves `path` as a direct-play response: a whole-file `200 OK` when the
/// request has no (usable) `Range` header, or a `206 Partial Content`
/// response streaming only the requested byte range. Always sends
/// `Accept-Ranges: bytes` so clients know range requests are supported for
/// subsequent seeks.
pub async fn serve_file(path: &Path, headers: &HeaderMap, content_type: &str) -> Result<Response> {
    let file = File::open(path).await?;
    let total_len = file.metadata().await?.len();
    let range = parse_range_header(headers, total_len)?;
    build_response(file, total_len, range, content_type).await
}

async fn build_response(
    mut file: File,
    total_len: u64,
    range: Option<ByteRange>,
    content_type: &str,
) -> Result<Response> {
    let content_type_value = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));

    let Some(range) = range else {
        let body = Body::from_stream(ReaderStream::new(file));
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::OK;
        let h = response.headers_mut();
        h.insert(header::CONTENT_TYPE, content_type_value);
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(total_len));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(response);
    };

    file.seek(std::io::SeekFrom::Start(range.start)).await?;
    let limited = file.take(range.len());
    let body = Body::from_stream(ReaderStream::new(limited));

    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, content_type_value);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(range.len()));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes {}-{}/{}", range.start, range.end, total_len))
            .expect("formatted Content-Range is always valid ASCII"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_range(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn no_range_header_returns_none() {
        let headers = HeaderMap::new();
        assert_eq!(parse_range_header(&headers, 1000).unwrap(), None);
    }

    #[test]
    fn parses_start_end_range() {
        let headers = headers_with_range("bytes=0-499");
        let range = parse_range_header(&headers, 1000).unwrap().unwrap();
        assert_eq!(range, ByteRange { start: 0, end: 499 });
        assert_eq!(range.len(), 500);
    }

    #[test]
    fn parses_open_ended_range() {
        let headers = headers_with_range("bytes=500-");
        let range = parse_range_header(&headers, 1000).unwrap().unwrap();
        assert_eq!(range, ByteRange { start: 500, end: 999 });
    }

    #[test]
    fn parses_suffix_range() {
        let headers = headers_with_range("bytes=-500");
        let range = parse_range_header(&headers, 1000).unwrap().unwrap();
        assert_eq!(range, ByteRange { start: 500, end: 999 });
    }

    #[test]
    fn suffix_range_longer_than_resource_clamps_to_whole_resource() {
        let headers = headers_with_range("bytes=-5000");
        let range = parse_range_header(&headers, 1000).unwrap().unwrap();
        assert_eq!(range, ByteRange { start: 0, end: 999 });
    }

    #[test]
    fn end_beyond_resource_clamps_to_last_byte() {
        let headers = headers_with_range("bytes=0-5000");
        let range = parse_range_header(&headers, 1000).unwrap().unwrap();
        assert_eq!(range, ByteRange { start: 0, end: 999 });
    }

    #[test]
    fn start_past_end_of_resource_is_not_satisfiable() {
        let headers = headers_with_range("bytes=1000-1999");
        let err = parse_range_header(&headers, 1000).unwrap_err();
        assert!(matches!(err, StreamingError::RangeNotSatisfiable { total_len: 1000 }));
    }

    #[test]
    fn end_before_start_is_not_satisfiable() {
        let headers = headers_with_range("bytes=500-100");
        let err = parse_range_header(&headers, 1000).unwrap_err();
        assert!(matches!(err, StreamingError::RangeNotSatisfiable { .. }));
    }

    #[test]
    fn zero_length_suffix_is_not_satisfiable() {
        let headers = headers_with_range("bytes=-0");
        let err = parse_range_header(&headers, 1000).unwrap_err();
        assert!(matches!(err, StreamingError::RangeNotSatisfiable { .. }));
    }

    #[test]
    fn multi_range_request_is_treated_as_absent() {
        let headers = headers_with_range("bytes=0-100,200-300");
        assert_eq!(parse_range_header(&headers, 1000).unwrap(), None);
    }

    #[test]
    fn non_bytes_unit_is_treated_as_absent() {
        let headers = headers_with_range("items=0-5");
        assert_eq!(parse_range_header(&headers, 1000).unwrap(), None);
    }

    #[test]
    fn malformed_range_is_invalid() {
        let headers = headers_with_range("bytes=abc");
        assert!(matches!(
            parse_range_header(&headers, 1000).unwrap_err(),
            StreamingError::InvalidRange(_)
        ));
    }

    #[test]
    fn empty_resource_is_never_satisfiable() {
        let headers = headers_with_range("bytes=0-0");
        assert!(matches!(
            parse_range_header(&headers, 0).unwrap_err(),
            StreamingError::RangeNotSatisfiable { total_len: 0 }
        ));
    }

    #[tokio::test]
    async fn serve_file_without_range_returns_whole_body_as_200() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.mp4");
        tokio::fs::write(&path, b"0123456789").await.unwrap();

        let headers = HeaderMap::new();
        let response = serve_file(&path, &headers, "video/mp4").await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_LENGTH).unwrap(),
            "10"
        );
    }

    #[tokio::test]
    async fn serve_file_with_range_returns_206_with_content_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.mp4");
        tokio::fs::write(&path, b"0123456789").await.unwrap();

        let headers = headers_with_range("bytes=2-5");
        let response = serve_file(&path, &headers, "video/mp4").await.unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 2-5/10"
        );
        assert_eq!(response.headers().get(header::CONTENT_LENGTH).unwrap(), "4");
    }
}
