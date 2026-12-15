//! End to end: the server's real HTTP/3 listener (`server::net_setup::http3`)
//! serving a file with range support, read through `RangeReader`.

use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::Duration;

use media_h3::H3Connection;

fn file_bytes() -> Vec<u8> {
    // 700 KB of non-repeating bytes, so any off-by-one shows.
    (0..700_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect()
}

#[test]
fn reads_and_seeks_a_file_over_http3() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let data = file_bytes();
    let file = dir.path().join("movie.bin");
    std::fs::write(&file, &data).unwrap();

    let identity = streamit_secure_transport::ServerIdentity::load_or_generate(dir.path().join("tls")).unwrap();
    let quic = server::net_setup::http3::quic_server_config(&identity.server_config().unwrap()).unwrap();
    let app = axum::Router::new().route_service("/media", tower_http::services::ServeFile::new(&file));
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let server_rt = tokio::runtime::Runtime::new().unwrap();
    server_rt.spawn(server::net_setup::http3::serve(app, addr, quic));
    std::thread::sleep(Duration::from_millis(200));

    // Trust exactly the server's certificate.
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut identity.certificate_pem().as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    let tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let conn = Arc::new(H3Connection::connect("127.0.0.1", addr.port(), tls, Duration::from_secs(5)).unwrap());
    let mut reader = conn.reader("/media", vec![("authorization".into(), "Bearer test".into())]);

    assert_eq!(reader.len().unwrap(), Some(data.len() as u64), "length from Content-Range");

    let mut all = Vec::new();
    reader.read_to_end(&mut all).unwrap();
    assert_eq!(all.len(), data.len());
    assert!(all == data, "the whole file arrives intact");

    reader.seek(SeekFrom::Start(350_123)).unwrap();
    let mut middle = vec![0u8; 10_000];
    reader.read_exact(&mut middle).unwrap();
    assert_eq!(&middle[..], &data[350_123..360_123], "a seek starts a new range request");

    reader.seek(SeekFrom::End(-10)).unwrap();
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).unwrap();
    assert_eq!(&tail[..], &data[data.len() - 10..]);

    reader.seek(SeekFrom::Start(5)).unwrap();
    let mut head = [0u8; 4];
    reader.read_exact(&mut head).unwrap();
    assert_eq!(&head, &data[5..9], "seeking backwards works too");
}
