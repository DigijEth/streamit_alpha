//! **Experimental** HTTP/3: the same axum app over QUIC, on the same port
//! number as HTTPS but over UDP. Off unless `server.http3` is set.
//!
//! - **TLS:** the HTTPS listener's own rustls config (this server's
//!   certificate, TLS 1.3), with ALPN set to `h3`.
//! - **Transport:** `quinn` for QUIC, `h3` for HTTP/3 framing.
//! - **The bridge** ([`serve`]): each HTTP/3 request is read whole
//!   (bodies are small: this API takes JSON), handed to the axum router as
//!   an ordinary `http::Request`, and the response body is streamed back
//!   frame by frame, so media responses are not buffered.
//! - **Discovery:** HTTPS responses carry `Alt-Svc: h3=":<port>"`
//!   ([`alt_svc_value`]), which is how clients learn HTTP/3 is on offer.
//!   HTTP/2 over TCP stays, for browsers and networks that block UDP.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context as _;
use axum::body::Body;
use axum::Router;
use bytes::{Buf, Bytes, BytesMut};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// The largest request body accepted over HTTP/3. Requests to this API are
/// JSON; anything bigger is refused rather than buffered.
pub const MAX_REQUEST_BODY: usize = 16 * 1024 * 1024;

/// The `Alt-Svc` value advertising HTTP/3 on `port` for a day.
pub fn alt_svc_value(port: u16) -> String {
    format!("h3=\":{port}\"; ma=86400")
}

/// The QUIC server config: the HTTPS listener's rustls config with ALPN
/// `h3`.
pub fn quic_server_config(tls: &rustls::ServerConfig) -> anyhow::Result<quinn::ServerConfig> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    // QUIC rejects any 0-RTT size but 0 or the maximum; 0 keeps replay out.
    tls.max_early_data_size = 0;
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .context("the server's TLS config cannot be used for QUIC")?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(crypto)))
}

/// Serves `app` over HTTP/3 on `addr` (UDP) until the process ends.
pub async fn serve(app: Router, addr: SocketAddr, config: quinn::ServerConfig) -> anyhow::Result<()> {
    let endpoint = quinn::Endpoint::server(config, addr).with_context(|| format!("binding HTTP/3 on udp {addr}"))?;
    tracing::info!(%addr, "experimental HTTP/3 listening (UDP)");
    while let Some(incoming) = endpoint.accept().await {
        let app = app.clone();
        tokio::spawn(async move {
            match incoming.await {
                Ok(connection) => {
                    let peer = connection.remote_address();
                    if let Err(err) = serve_connection(app, connection, peer).await {
                        tracing::debug!(%peer, error = %err, "HTTP/3 connection ended");
                    }
                }
                Err(err) => tracing::debug!(error = %err, "HTTP/3 handshake failed"),
            }
        });
    }
    Ok(())
}

async fn serve_connection(app: Router, connection: quinn::Connection, peer: SocketAddr) -> anyhow::Result<()> {
    let mut h3: h3::server::Connection<h3_quinn::Connection, Bytes> =
        h3::server::Connection::new(h3_quinn::Connection::new(connection)).await?;
    loop {
        match h3.accept().await {
            Ok(Some(resolver)) => {
                let app = app.clone();
                tokio::spawn(async move {
                    match resolver.resolve_request().await {
                        Ok((request, stream)) => {
                            if let Err(err) = serve_request(app, request, stream, peer).await {
                                tracing::debug!(%peer, error = %err, "HTTP/3 request failed");
                            }
                        }
                        Err(err) => tracing::debug!(%peer, error = %err, "HTTP/3 request headers unreadable"),
                    }
                });
            }
            Ok(None) => return Ok(()),
            Err(err) => return Err(err.into()),
        }
    }
}

/// Headers HTTP/3 forbids (RFC 9114 §4.2): connection-specific ones.
fn is_connection_specific(name: &http::header::HeaderName) -> bool {
    matches!(name.as_str(), "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade")
}

async fn serve_request<S>(
    app: Router,
    request: http::Request<()>,
    mut stream: h3::server::RequestStream<S, Bytes>,
    peer: SocketAddr,
) -> anyhow::Result<()>
where
    S: h3::quic::BidiStream<Bytes>,
{
    let mut body = BytesMut::new();
    while let Some(mut chunk) = stream.recv_data().await? {
        if body.len() + chunk.remaining() > MAX_REQUEST_BODY {
            let refused = http::Response::builder().status(http::StatusCode::PAYLOAD_TOO_LARGE).body(())?;
            stream.send_response(refused).await?;
            stream.finish().await?;
            return Ok(());
        }
        while chunk.has_remaining() {
            let part = chunk.chunk();
            let n = part.len();
            body.extend_from_slice(part);
            chunk.advance(n);
        }
    }

    let (parts, ()) = request.into_parts();
    let mut request = http::Request::from_parts(parts, Body::from(body.freeze()));
    // Handlers read the peer address the same way as over TCP.
    request.extensions_mut().insert(axum::extract::ConnectInfo(peer));

    let response = app.oneshot(request).await.unwrap_or_else(|never| match never {});
    let (mut parts, mut body) = response.into_parts();
    let forbidden: Vec<_> = parts.headers.keys().filter(|n| is_connection_specific(n)).cloned().collect();
    for name in forbidden {
        parts.headers.remove(name);
    }
    stream.send_response(http::Response::from_parts(parts, ())).await?;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| anyhow::anyhow!("response body: {e}"))?;
        if let Ok(data) = frame.into_data() {
            if !data.is_empty() {
                stream.send_data(data).await?;
            }
        }
    }
    stream.finish().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_svc_names_the_port() {
        assert_eq!(alt_svc_value(8080), "h3=\":8080\"; ma=86400");
    }

    /// A real HTTP/3 round trip on loopback: this server's own kind of
    /// certificate, a QUIC client that trusts only that certificate, and a
    /// request through the bridge into an axum router.
    #[tokio::test]
    async fn serves_an_axum_router_over_http3() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::tempdir().unwrap();
        let identity = streamit_secure_transport::ServerIdentity::load_or_generate(dir.path()).unwrap();
        let server_tls = identity.server_config().unwrap();
        let quic = quic_server_config(&server_tls).unwrap();

        let app = Router::new()
            .route("/hello", axum::routing::get(|| async { "hello over h3" }))
            .route("/echo", axum::routing::post(|body: Bytes| async move { body }));
        // Bind first to learn a free port, then serve on it.
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        tokio::spawn(serve(app, addr, quic));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // The client trusts exactly this server's certificate.
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut identity.certificate_pem().as_bytes()) {
            roots.add(cert.unwrap()).unwrap();
        }
        let mut client_tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        client_tls.alpn_protocols = vec![b"h3".to_vec()];
        let client_quic = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls).unwrap();
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(client_quic)));
        let connection = endpoint.connect(addr, "localhost").unwrap().await.unwrap();

        let (mut driver, mut sender) = h3::client::new(h3_quinn::Connection::new(connection)).await.unwrap();
        tokio::spawn(async move {
            let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });

        let read_body = |mut stream: h3::client::RequestStream<_, Bytes>| async move {
            let mut out = Vec::new();
            while let Some(mut chunk) = stream.recv_data().await.unwrap() {
                while chunk.has_remaining() {
                    let part = chunk.chunk().to_vec();
                    chunk.advance(part.len());
                    out.extend(part);
                }
            }
            out
        };

        let request = http::Request::get("https://localhost/hello").body(()).unwrap();
        let mut stream = sender.send_request(request).await.unwrap();
        stream.finish().await.unwrap();
        let response = stream.recv_response().await.unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
        assert_eq!(read_body(stream).await, b"hello over h3");

        let request = http::Request::post("https://localhost/echo").body(()).unwrap();
        let mut stream = sender.send_request(request).await.unwrap();
        stream.send_data(Bytes::from_static(b"round trip")).await.unwrap();
        stream.finish().await.unwrap();
        let response = stream.recv_response().await.unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
        assert_eq!(read_body(stream).await, b"round trip");
    }

    #[test]
    fn connection_headers_are_dropped() {
        assert!(is_connection_specific(&http::header::CONNECTION));
        assert!(is_connection_specific(&http::header::TRANSFER_ENCODING));
        assert!(!is_connection_specific(&http::header::CONTENT_TYPE));
    }
}
