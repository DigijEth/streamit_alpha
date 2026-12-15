//! Plain-HTTP-to-HTTPS redirect on the server's one port.
//!
//! The server listens on a single port and speaks TLS on it. Anything that
//! still arrives as plain HTTP — a browser bookmark from before HTTPS was the
//! default, someone typing `http://server:8080`, an older client with an
//! `http://` address saved — would otherwise hit a TLS listener and get a
//! connection reset, which looks exactly like "the server is down".
//!
//! [`HttpsRedirectAcceptor`] sits *inside* `axum_server`'s
//! `RustlsAcceptor`, so it sees each raw TCP connection before the TLS
//! handshake. It peeks at the first byte without consuming it: every TLS
//! connection starts with a handshake record, content type `0x16`. Those are
//! handed on untouched. Anything else is treated as plain HTTP: the request
//! head is read, a `308 Permanent Redirect` to the same host, port and path
//! over `https://` is written back, and the connection is closed.
//!
//! 308 rather than 301 so a redirected `POST` stays a `POST` with its body,
//! instead of silently becoming a `GET`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use axum_server::accept::Accept;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The first byte of every TLS connection: a handshake record.
const TLS_HANDSHAKE: u8 = 0x16;

/// The most of a plain-HTTP request head that is read before giving up.
/// A request line plus a `Host` header is all that's needed, and a real
/// browser's head is a few hundred bytes.
const MAX_HEAD: usize = 8 * 1024;

/// How long a plain-HTTP or silent connection gets before it is dropped.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Passes TLS connections through and answers plain HTTP with a redirect to
/// `https://`. See the module docs.
#[derive(Debug, Clone, Copy)]
pub struct HttpsRedirectAcceptor {
    /// The port the server listens on, used when a request has no `Host`
    /// header to redirect back to.
    port: u16,
}

impl HttpsRedirectAcceptor {
    pub fn new(port: u16) -> Self {
        Self { port }
    }
}

impl<S: Send + 'static> Accept<TcpStream, S> for HttpsRedirectAcceptor {
    type Stream = TcpStream;
    type Service = S;
    type Future = Pin<Box<dyn Future<Output = io::Result<(TcpStream, S)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let port = self.port;
        Box::pin(async move {
            let mut first = [0u8; 1];
            let peeked = tokio::time::timeout(READ_TIMEOUT, stream.peek(&mut first))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no data from client"))??;
            if peeked == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "client closed"));
            }
            if first[0] == TLS_HANDSHAKE {
                return Ok((stream, service));
            }
            redirect_plain_http(stream, port).await;
            // An error makes axum-server drop the connection without trying
            // a TLS handshake on it; the redirect has already been sent.
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "plain HTTP on the HTTPS port; redirected",
            ))
        })
    }
}

/// Reads a plain-HTTP request head and answers with a redirect to `https://`.
/// Best effort: a client that sends garbage or nothing just gets closed.
async fn redirect_plain_http(mut stream: TcpStream, port: u16) {
    let mut head = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    let read = tokio::time::timeout(READ_TIMEOUT, async {
        while head.len() < MAX_HEAD && !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await;
    if read.is_err() || head.is_empty() {
        return;
    }

    let response = match redirect_location(&head, port) {
        Some(location) => format!(
            "HTTP/1.1 308 Permanent Redirect\r\n\
             Location: {location}\r\n\
             Content-Length: 0\r\n\
             Connection: close\r\n\r\n"
        ),
        None => "HTTP/1.1 400 Bad Request\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            .to_string(),
    };
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The `https://` URL a plain-HTTP request head should be redirected to, or
/// `None` when the head isn't a usable HTTP request.
///
/// The host and path come from the client, so both are checked against a
/// strict character set before going anywhere near a response header —
/// otherwise a crafted `Host` could inject headers into the reply.
fn redirect_location(head: &[u8], port: u16) -> Option<String> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");

    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let _method = parts.next()?;
    let target = parts.next()?;
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    let path = if target.starts_with('/') && target.bytes().all(is_path_byte) {
        target
    } else {
        "/"
    };

    let host = lines
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("host").then(|| value.trim())
        })
        .filter(|host| !host.is_empty() && host.bytes().all(is_host_byte))
        .map(|host| {
            // A Host with no port means the client reached us on the
            // default port for its scheme, which is never this one.
            if has_port(host) { host.to_string() } else { format!("{host}:{port}") }
        })
        .unwrap_or_else(|| format!("localhost:{port}"));

    Some(format!("https://{host}{path}"))
}

/// Whether a `Host` value already carries a port, allowing for IPv6
/// literals (`[fd00::1]:8080` has one, `[fd00::1]` does not).
fn has_port(host: &str) -> bool {
    match host.rfind(']') {
        Some(end) => host[end..].contains(':'),
        None => host.contains(':'),
    }
}

fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
}

fn is_path_byte(b: u8) -> bool {
    // Printable ASCII with no spaces; anything else in a request target is
    // either already percent-encoded or not something to echo back.
    b.is_ascii_graphic()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_to_the_same_host_and_path() {
        let head = b"GET /admin/devices?x=1 HTTP/1.1\r\nHost: 192.168.1.20:8080\r\n\r\n";
        assert_eq!(
            redirect_location(head, 8080).as_deref(),
            Some("https://192.168.1.20:8080/admin/devices?x=1")
        );
    }

    #[test]
    fn adds_the_port_when_the_host_has_none() {
        let head = b"GET / HTTP/1.1\r\nhost: media-pc\r\n\r\n";
        assert_eq!(redirect_location(head, 8080).as_deref(), Some("https://media-pc:8080/"));
    }

    #[test]
    fn handles_ipv6_hosts() {
        let with_port = b"GET / HTTP/1.1\r\nHost: [fd00::1]:9000\r\n\r\n";
        assert_eq!(redirect_location(with_port, 8080).as_deref(), Some("https://[fd00::1]:9000/"));
        let without_port = b"GET / HTTP/1.1\r\nHost: [fd00::1]\r\n\r\n";
        assert_eq!(
            redirect_location(without_port, 8080).as_deref(),
            Some("https://[fd00::1]:8080/")
        );
    }

    #[test]
    fn a_missing_host_falls_back_to_localhost() {
        let head = b"GET /api/v1/health HTTP/1.0\r\n\r\n";
        assert_eq!(
            redirect_location(head, 8080).as_deref(),
            Some("https://localhost:8080/api/v1/health")
        );
    }

    #[test]
    fn a_crafted_host_cannot_inject_headers() {
        let head = b"GET / HTTP/1.1\r\nHost: evil.example\r\nSet-Cookie: x=1\r\n\r\n";
        // The Set-Cookie line is a separate header, not part of Host, and
        // only Host is echoed.
        assert_eq!(redirect_location(head, 8080).as_deref(), Some("https://evil.example:8080/"));
        let head = b"GET / HTTP/1.1\r\nHost: a b<script>\r\n\r\n";
        assert_eq!(redirect_location(head, 8080).as_deref(), Some("https://localhost:8080/"));
    }

    #[test]
    fn not_http_is_refused() {
        assert_eq!(redirect_location(b"\x00\x01garbage\r\n\r\n", 8080), None);
        assert_eq!(redirect_location(b"SSH-2.0-OpenSSH\r\n\r\n", 8080), None);
    }

    #[tokio::test]
    async fn plain_http_gets_a_redirect_and_tls_passes_through() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = HttpsRedirectAcceptor::new(addr.port());

        // Plain HTTP: redirected, and accept() reports an error so the
        // connection is never handed to TLS.
        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(b"GET /x HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
            let mut reply = String::new();
            s.read_to_string(&mut reply).await.unwrap();
            reply
        });
        let (server_side, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(server_side, ()).await.is_err());
        let reply = client.await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 308"), "{reply}");
        assert!(reply.contains(&format!("Location: https://localhost:{}/x", addr.port())), "{reply}");

        // A TLS ClientHello's first byte: passed through untouched, with the
        // byte still unread.
        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
            s
        });
        let (server_side, _) = listener.accept().await.unwrap();
        let _keep_open = client.await.unwrap();
        let (mut passed, ()) = acceptor.accept(server_side, ()).await.expect("tls passes");
        let mut first = [0u8; 1];
        passed.read_exact(&mut first).await.unwrap();
        assert_eq!(first[0], 0x16);
    }
}
