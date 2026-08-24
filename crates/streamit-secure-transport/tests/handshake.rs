//! End-to-end proof over a real loopback socket.
//!
//! The unit tests exercise the pinning *decision* directly, which is fast and
//! precise but stops short of proving the pieces actually fit together: that
//! the `ServerConfig` and `ClientConfig` this crate builds can complete a
//! handshake with each other, that the negotiated version really is TLS 1.3,
//! that ALPN agrees, and — the important one — that a server whose identity
//! changed is rejected by rustls itself rather than merely by a helper
//! function that happens to be called from the right place.
//!
//! This binds `127.0.0.1:0` (an ephemeral loopback port). That is an ordinary
//! socket, not network configuration — nothing here creates an interface,
//! touches a routing table, or needs elevated privileges.

use std::sync::Arc;

use streamit_secure_transport::{
    client_config_for, IdentityOptions, PinStore, ServerIdentity, PIN_STORE_FILE_NAME,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

const GREETING: &[u8] = b"hello from the client";
const REPLY: &[u8] = b"hello from the server";

/// Serves exactly one TLS connection from `identity` and echoes a fixed
/// reply, then returns.
async fn serve_once(identity: &ServerIdentity, listener: &TcpListener) {
    let acceptor = identity.tls_acceptor().expect("acceptor");
    let (tcp, _) = listener.accept().await.expect("accept");
    // A failed handshake here is the expected outcome in the mismatch test,
    // so this must not panic on error.
    if let Ok(mut tls) = acceptor.accept(tcp).await {
        let mut buffer = vec![0u8; GREETING.len()];
        if tls.read_exact(&mut buffer).await.is_ok() {
            let _ = tls.write_all(REPLY).await;
            let _ = tls.flush().await;
        }
    }
}

/// Connects, exchanges the fixed greeting/reply, and returns the negotiated
/// (protocol version, ALPN) pair.
async fn connect_and_talk(
    config: rustls::ClientConfig,
    port: u16,
) -> std::io::Result<(Option<rustls::ProtocolVersion>, Option<Vec<u8>>)> {
    let connector = TlsConnector::from(Arc::new(config));
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    let name = rustls::pki_types::ServerName::try_from("127.0.0.1").expect("server name");
    let mut tls = connector.connect(name, tcp).await?;

    tls.write_all(GREETING).await?;
    tls.flush().await?;
    let mut buffer = vec![0u8; REPLY.len()];
    tls.read_exact(&mut buffer).await?;
    assert_eq!(buffer, REPLY);

    let (_, connection) = tls.get_ref();
    Ok((
        connection.protocol_version(),
        connection.alpn_protocol().map(|p| p.to_vec()),
    ))
}

#[tokio::test]
async fn first_connection_pins_then_a_rotated_identity_is_rejected() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let client_dir = tempfile::tempdir().expect("client dir");
    let pin_path = client_dir.path().join(PIN_STORE_FILE_NAME);
    let tls_dir = server_dir.path().join("tls");

    // ---- first connection: trust on first use ----
    let identity = ServerIdentity::load_or_generate(&tls_dir).expect("identity");
    let original_fingerprint = identity.fingerprint();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move { serve_once(&identity, &listener).await });

    let pins = PinStore::load(&pin_path).expect("load pins").shared();
    let (config, verifier) = client_config_for("test-server", pins).expect("client config");
    let (version, alpn) = connect_and_talk(config, port)
        .await
        .expect("the first connection should succeed");
    server.await.expect("server task");

    assert_eq!(
        version,
        Some(rustls::ProtocolVersion::TLSv1_3),
        "the configs this crate builds must never negotiate anything but TLS 1.3"
    );
    assert_eq!(
        alpn.as_deref(),
        Some(&b"h2"[..]),
        "both ends must agree on ALPN or hyper will mis-serve the connection"
    );
    assert_eq!(
        verifier.newly_pinned(),
        Some(original_fingerprint),
        "the first connection should report the fingerprint it just trusted"
    );
    assert_eq!(
        PinStore::load(&pin_path)
            .expect("reload pins")
            .get("test-server")
            .expect("pinned")
            .fingerprint,
        original_fingerprint
    );

    // ---- second connection to the same identity: accepted ----
    let identity = ServerIdentity::load_or_generate(&tls_dir).expect("reload identity");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move { serve_once(&identity, &listener).await });

    let pins = PinStore::load(&pin_path).expect("load pins").shared();
    let (config, verifier) = client_config_for("test-server", pins).expect("client config");
    connect_and_talk(config, port)
        .await
        .expect("a server that kept its identity must still be trusted");
    server.await.expect("server task");

    assert!(verifier.newly_pinned().is_none());
    assert!(verifier.last_mismatch().is_none());

    // ---- the server's identity is replaced: rejected ----
    let rotated = ServerIdentity::regenerate(&tls_dir, &IdentityOptions::default())
        .expect("rotate the server identity");
    let rotated_fingerprint = rotated.fingerprint();
    assert_ne!(original_fingerprint, rotated_fingerprint);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move { serve_once(&rotated, &listener).await });

    let pins = PinStore::load(&pin_path).expect("load pins").shared();
    let (config, verifier) = client_config_for("test-server", pins).expect("client config");
    let outcome = connect_and_talk(config, port).await;
    server.await.expect("server task");

    assert!(
        outcome.is_err(),
        "a server presenting a different certificate must not complete a handshake"
    );
    let mismatch = verifier
        .last_mismatch()
        .expect("the mismatch must be recorded so the UI can shout about it");
    assert_eq!(mismatch.server_id, "test-server");
    assert_eq!(mismatch.pinned, original_fingerprint);
    assert_eq!(mismatch.presented, rotated_fingerprint);

    // The good pin survived the rejected handshake.
    assert_eq!(
        PinStore::load(&pin_path)
            .expect("reload pins")
            .get("test-server")
            .expect("pinned")
            .fingerprint,
        original_fingerprint
    );
}
