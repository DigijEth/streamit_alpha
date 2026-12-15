//! **Experimental:** fetch media from a StreamIt server over HTTP/3.
//!
//! The player's decoder (FFmpeg) only speaks HTTP/1.1 itself, so to stream
//! video over QUIC StreamIt fetches the bytes and hands them to FFmpeg
//! through a reader. This crate is that reader:
//!
//! - [`H3Connection::connect`] opens one QUIC connection to the server's
//!   HTTP/3 listener (the server's `server.http3` option), using the
//!   caller's rustls config with ALPN `h3`, so certificate pinning works
//!   exactly as it does over HTTPS.
//! - [`RangeReader`] is a blocking `Read + Seek` over one URL. A seek drops
//!   the current response and the next read starts `Range: bytes=<pos>-`;
//!   reads take the response body as it streams in, so playback starts
//!   before the file is fetched.
//!
//! The connection runs on its own small tokio runtime, so the reader works
//! from any thread, including FFmpeg's decode thread.

use std::io::{self, Read, Seek, SeekFrom};
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, Bytes};
use tokio::sync::{mpsc, Mutex};

/// How many body chunks may wait between the network and the reader.
const CHUNK_QUEUE: usize = 32;

/// Why a connection or request failed.
#[derive(Debug, thiserror::Error)]
pub enum H3Error {
    #[error("not an https URL with a host: {0}")]
    BadUrl(String),
    #[error("couldn't resolve {0}")]
    Resolve(String),
    #[error("the TLS config can't be used for QUIC: {0}")]
    Tls(String),
    #[error("QUIC connection failed: {0}")]
    Connect(String),
    #[error("HTTP/3 setup failed: {0}")]
    Http3(String),
    #[error("timed out")]
    Timeout,
}

/// An `https://host:port/path` split into what a request needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl Target {
    pub fn parse(url: &str) -> Result<Target, H3Error> {
        let bad = || H3Error::BadUrl(url.to_string());
        let rest = url.strip_prefix("https://").ok_or_else(bad)?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, "/".to_string()),
        };
        let (host, port) = if let Some(end) = authority.strip_prefix('[').and_then(|_| authority.find(']')) {
            let port = authority[end + 1..].strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(443);
            (authority[1..end].to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p.parse().map_err(|_| bad())?),
                None => (authority.to_string(), 443),
            }
        };
        if host.is_empty() {
            return Err(bad());
        }
        Ok(Target { host, port, path })
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

type Sender = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

/// One HTTP/3 connection to a server, shareable across readers.
pub struct H3Connection {
    runtime: tokio::runtime::Runtime,
    sender: Arc<Mutex<Sender>>,
    authority: String,
}

impl H3Connection {
    /// Connects to `host:port` over QUIC. `tls` is the client's TLS config
    /// (its pinning verifier included); its ALPN is replaced with `h3`.
    pub fn connect(host: &str, port: u16, mut tls: rustls::ClientConfig, timeout: Duration) -> Result<H3Connection, H3Error> {
        let addr: SocketAddr = (host, port)
            .to_socket_addrs()
            .map_err(|_| H3Error::Resolve(host.to_string()))?
            .next()
            .ok_or_else(|| H3Error::Resolve(host.to_string()))?;
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls).map_err(|e| H3Error::Tls(e.to_string()))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("streamit-media-h3")
            .enable_all()
            .build()
            .map_err(|e| H3Error::Connect(e.to_string()))?;
        let server_name = host.to_string();
        let sender = runtime.block_on(async move {
            let bind: SocketAddr = if addr.is_ipv6() { "[::]:0".parse().unwrap() } else { "0.0.0.0:0".parse().unwrap() };
            let mut endpoint = quinn::Endpoint::client(bind).map_err(|e| H3Error::Connect(e.to_string()))?;
            endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic)));
            let connecting = endpoint.connect(addr, &server_name).map_err(|e| H3Error::Connect(e.to_string()))?;
            let connection = tokio::time::timeout(timeout, connecting)
                .await
                .map_err(|_| H3Error::Timeout)?
                .map_err(|e| H3Error::Connect(e.to_string()))?;
            let (mut driver, sender) = h3::client::new(h3_quinn::Connection::new(connection))
                .await
                .map_err(|e| H3Error::Http3(e.to_string()))?;
            tokio::spawn(async move {
                let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
            });
            Ok::<_, H3Error>(sender)
        })?;
        let authority = Target { host: host.to_string(), port, path: "/".into() }.authority();
        Ok(H3Connection { runtime, sender: Arc::new(Mutex::new(sender)), authority })
    }

    /// A seekable reader over `path` (path and query) with extra request
    /// headers such as `Authorization`.
    pub fn reader(self: &Arc<Self>, path: &str, headers: Vec<(String, String)>) -> RangeReader {
        RangeReader { conn: self.clone(), path: path.to_string(), headers, pos: 0, len: None, body: None, pending: Bytes::new() }
    }
}

/// One response body being received.
struct ActiveBody {
    chunks: mpsc::Receiver<io::Result<Bytes>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ActiveBody {
    fn drop(&mut self) {
        // A seek abandons the old response: stop receiving it.
        self.task.abort();
    }
}

/// A blocking `Read + Seek` over one URL, fetched with HTTP/3 range
/// requests.
pub struct RangeReader {
    conn: Arc<H3Connection>,
    path: String,
    headers: Vec<(String, String)>,
    pos: u64,
    /// The whole resource's length, once a response has said.
    len: Option<u64>,
    body: Option<ActiveBody>,
    /// Bytes received but not yet read.
    pending: Bytes,
}

/// `Content-Range: bytes a-b/total` → `total`.
fn total_from_content_range(value: &str) -> Option<u64> {
    value.trim().rsplit_once('/')?.1.trim().parse().ok()
}

impl RangeReader {
    /// The resource's length, fetching it with a one-byte request if no
    /// response has given it yet.
    pub fn len(&mut self) -> io::Result<Option<u64>> {
        if self.len.is_none() {
            let saved = self.pos;
            self.start(saved)?;
        }
        Ok(self.len)
    }

    /// Starts a request from `pos`; reads the status and length.
    fn start(&mut self, pos: u64) -> io::Result<()> {
        self.body = None;
        self.pending = Bytes::new();
        let mut request = http::Request::get(format!("https://{}{}", self.conn.authority, self.path))
            .header(http::header::RANGE, format!("bytes={pos}-"));
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let request = request.body(()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let sender = self.conn.sender.clone();
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let (head_tx, head_rx) = tokio::sync::oneshot::channel();
        let task = self.conn.runtime.spawn(async move {
            let mut stream = {
                let mut sender = sender.lock().await;
                match sender.send_request(request).await {
                    Ok(stream) => stream,
                    Err(e) => {
                        let _ = head_tx.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, e.to_string())));
                        return;
                    }
                }
            };
            if let Err(e) = stream.finish().await {
                let _ = head_tx.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, e.to_string())));
                return;
            }
            match stream.recv_response().await {
                Ok(response) => {
                    let _ = head_tx.send(Ok(response));
                }
                Err(e) => {
                    let _ = head_tx.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, e.to_string())));
                    return;
                }
            }
            loop {
                match stream.recv_data().await {
                    Ok(Some(mut chunk)) => {
                        let bytes = chunk.copy_to_bytes(chunk.remaining());
                        if tx.send(Ok(bytes)).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, e.to_string()))).await;
                        return;
                    }
                }
            }
        });
        let response = head_rx
            .blocking_recv()
            .map_err(|_| io::Error::new(io::ErrorKind::ConnectionAborted, "request ended before its response"))??;
        let status = response.status();
        let headers = response.headers();
        let header = |name| headers.get(name).and_then(|v: &http::HeaderValue| v.to_str().ok());
        match status.as_u16() {
            206 => {
                if let Some(total) = header(http::header::CONTENT_RANGE).and_then(total_from_content_range) {
                    self.len = Some(total);
                }
            }
            200 => {
                if pos != 0 {
                    return Err(io::Error::new(io::ErrorKind::Unsupported, "the server ignored the range request"));
                }
                if let Some(len) = header(http::header::CONTENT_LENGTH).and_then(|v| v.parse().ok()) {
                    self.len = Some(len);
                }
            }
            416 => {
                // Past the end: an empty body.
                drop(task);
                self.body = None;
                return Ok(());
            }
            other => {
                return Err(io::Error::other(format!("HTTP/3 request failed with status {other}")));
            }
        }
        self.body = Some(ActiveBody { chunks: rx, task });
        Ok(())
    }
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.len.is_some_and(|len| self.pos >= len) {
            return Ok(0);
        }
        if self.pending.is_empty() {
            if self.body.is_none() {
                self.start(self.pos)?;
            }
            let Some(body) = self.body.as_mut() else { return Ok(0) };
            match body.chunks.blocking_recv() {
                Some(Ok(bytes)) => self.pending = bytes,
                Some(Err(e)) => {
                    self.body = None;
                    return Err(e);
                }
                None => {
                    self.body = None;
                    return Ok(0);
                }
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.advance(n);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => {
                let len = self.len()?.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "length unknown"))?;
                len as i128 + d as i128
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"));
        }
        let target = target as u64;
        if target != self.pos {
            // A small forward skip within what is already buffered needs no
            // new request.
            let ahead = target.wrapping_sub(self.pos);
            if target > self.pos && (ahead as usize) <= self.pending.len() {
                self.pending.advance(ahead as usize);
            } else {
                self.body = None;
                self.pending = Bytes::new();
            }
            self.pos = target;
        }
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_into_host_port_and_path() {
        assert_eq!(
            Target::parse("https://192.0.2.5:8080/api/v1/stream/7?x=1").unwrap(),
            Target { host: "192.0.2.5".into(), port: 8080, path: "/api/v1/stream/7?x=1".into() }
        );
        assert_eq!(Target::parse("https://media.lan").unwrap().port, 443);
        assert_eq!(Target::parse("https://[::1]:9000/a").unwrap().host, "::1");
        assert!(Target::parse("http://x/").is_err());
        assert_eq!(Target::parse("https://[::1]:9000/a").unwrap().authority(), "[::1]:9000");
    }

    #[test]
    fn content_range_gives_the_total() {
        assert_eq!(total_from_content_range("bytes 0-99/1234"), Some(1234));
        assert_eq!(total_from_content_range("bytes */1234"), Some(1234));
        assert_eq!(total_from_content_range("bytes 0-99/*"), None);
    }
}
