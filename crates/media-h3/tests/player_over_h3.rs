//! End to end: a real video served by the server's HTTP/3 listener, opened
//! in StreamIt's player through `RangeReader` (FFmpeg reading via a custom
//! AVIOContext, seeking with HTTP/3 range requests).
//!
//! Needs `ffmpeg.exe` to make the test video: `installer/bundled-deps` or
//! `PATH`. Skipped (with a note) when it isn't there.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use media_h3::H3Connection;
use streamit_media_player::{Player, Source, TrackKind};

fn ffmpeg_exe() -> Option<PathBuf> {
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../installer/bundled-deps/ffmpeg.exe");
    if bundled.is_file() {
        return Some(bundled);
    }
    Command::new("ffmpeg").arg("-version").output().ok().map(|_| PathBuf::from("ffmpeg"))
}

#[test]
fn the_player_opens_a_video_over_http3() {
    let Some(ffmpeg) = ffmpeg_exe() else {
        eprintln!("ffmpeg.exe not found; skipping");
        return;
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    // No faststart: the index (moov) goes at the END of the file, so FFmpeg
    // must seek to the end and back over HTTP/3 to open it.
    let status = Command::new(&ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=160x120:rate=25"])
        .args(["-c:v", "mpeg4", "-q:v", "5", "-y"])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success(), "making the test video");

    let identity = streamit_secure_transport::ServerIdentity::load_or_generate(dir.path().join("tls")).unwrap();
    let quic = server::net_setup::http3::quic_server_config(&identity.server_config().unwrap()).unwrap();
    let app = axum::Router::new().route_service("/clip", tower_http::services::ServeFile::new(&video));
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let server_rt = tokio::runtime::Runtime::new().unwrap();
    server_rt.spawn(server::net_setup::http3::serve(app, addr, quic));
    std::thread::sleep(Duration::from_millis(200));

    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut identity.certificate_pem().as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    let tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let conn = Arc::new(H3Connection::connect("127.0.0.1", addr.port(), tls, Duration::from_secs(5)).unwrap());
    let reader = conn.reader("/clip", Vec::new());

    let player = Player::open_source(Source::Stream { stream: Box::new(reader), name: "clip.mp4".into() })
        .expect("the player opens the video over HTTP/3");
    let video_tracks: Vec<_> = player.tracks().into_iter().filter(|t| t.kind == TrackKind::Video).collect();
    assert_eq!(video_tracks.len(), 1, "{:?}", player.tracks());
    assert_eq!(video_tracks[0].codec_name, "mpeg4");
    drop(player);
}
