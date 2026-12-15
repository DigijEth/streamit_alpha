//! Session control for PS4/PS5 (spec §2.1): the `/sess/init` and
//! `/sess/ctrl` HTTP requests on TCP 9295, then the binary control channel
//! the same connection carries.
//!
//! 1. `GET /sie/<ps5|ps4>/rp/sess/init` with the registration key; the reply
//!    carries `RP-Nonce`. The nonce and the pairing's companion key give the
//!    session keys ([`crate::control::session_keys`]).
//! 2. `GET …/sess/ctrl` (keep-alive) with the encrypted fields: `RP-Auth`,
//!    `RP-Did`, `RP-OSType`, `RP-StartBitrate`, and on PS5 `RP-StreamingType`,
//!    at field counters 0–4.
//! 3. The connection then carries control frames: `be32 length ‖ be16 kind ‖
//!    00 00 ‖ payload`. Payloads are field-encrypted; ours continue the
//!    counter from the `/sess/ctrl` fields (5 on PS5, 4 on PS4), the
//!    console's start at 1. Heartbeats carry no payload and spend nothing,
//!    and must be answered or the console drops the session after ~37 s.
//!
//! Sans-IO: the functions build and parse bytes; [`connect`] does the
//! blocking network part.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;

use crate::constants::InteropConstants;
use crate::control::{
    context_key, field_iv, rp_auth_plaintext, rp_did_plaintext, rp_os_type_plaintext, session_keys, ContextKey,
    SessionKeys,
};
use crate::discovery::ConsoleFamily;
use crate::primitives::{cfb_decrypt, cfb_encrypt};
use crate::Error;

/// TCP port of the session-control listener.
pub const CONTROL_PORT: u16 = 9295;
/// The codec selector the console negotiates on a normal session.
pub const CODEC_SELECTOR: i32 = 2;

/// `Host` as the vendor client writes it: octets right-aligned in three
/// columns (`192.  0.  2.104:9295`).
pub fn padded_host(ip: [u8; 4], port: u16) -> String {
    format!("{:3}.{:3}.{:3}.{:3}:{port}", ip[0], ip[1], ip[2], ip[3])
}

fn path(family: ConsoleFamily, leaf: &str) -> String {
    format!("/sie/{}/rp/sess/{leaf}", family.url_segment())
}

fn http_request(path: &str, headers: &[(&str, String)]) -> Vec<u8> {
    let mut out = format!("GET {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// `GET …/sess/init`. `registkey` is the registration key as stored (the
/// ASCII hex digits); the header carries those bytes hex-encoded.
pub fn init_request(family: ConsoleFamily, host: &str, registkey: &[u8]) -> Vec<u8> {
    let hex: String = registkey.iter().map(|b| format!("{b:02x}")).collect();
    http_request(
        &path(family, "init"),
        &[
            ("Host", host.to_string()),
            ("User-Agent", "remoteplay Windows".to_string()),
            ("Connection", "close".to_string()),
            ("RP-Registkey", hex),
            ("Rp-Version", family.rp_version().to_string()),
        ],
    )
}

/// A parsed HTTP response head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Bytes after the blank line, already received.
    pub rest: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Parses a response once its blank line has arrived; `None` until then.
    pub fn parse(data: &[u8]) -> Option<Response> {
        let end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&data[..end]).ok()?;
        let mut lines = head.split("\r\n");
        let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
            .collect();
        Some(Response { status, headers, rest: data[end + 4..].to_vec() })
    }
}

/// Why a session could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// The console refused, with its `RP-Application-Reason` if it gave one.
    Refused { status: u16, reason: Option<String> },
    /// `/sess/init` gave no usable `RP-Nonce`.
    NoNonce,
    /// The constants lack this console family's tables.
    NoTables,
    Io(String),
}

/// The session's field crypto, from the `/sess/init` reply and the
/// pairing's companion key.
pub fn open_init(
    family: ConsoleFamily,
    reply: &Response,
    companion: &[u8; 16],
    constants: &InteropConstants,
) -> Result<(SessionKeys, ContextKey), SessionError> {
    if !(200..300).contains(&reply.status) {
        return Err(SessionError::Refused {
            status: reply.status,
            reason: reply.header("RP-Application-Reason").map(str::to_string),
        });
    }
    let nonce: [u8; 16] = reply
        .header("RP-Nonce")
        .and_then(|n| B64.decode(n).ok())
        .and_then(|n| n.try_into().ok())
        .ok_or(SessionError::NoNonce)?;
    let keys = session_keys(family, &nonce, companion, constants).ok_or(SessionError::NoTables)?;
    let ctx = context_key(CODEC_SELECTOR, family, constants).ok_or(SessionError::NoTables)?;
    Ok((keys, ctx))
}

/// What the `/sess/ctrl` fields say about this client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    /// The registration key's 8 bytes (as stored).
    pub registkey: [u8; 8],
    /// The client's machine id (a GUID string).
    pub machine_guid: String,
    pub os_major: u32,
    pub os_minor: u32,
    pub start_bitrate_kbps: i32,
    pub streaming_type: i32,
}

fn encrypt_field(keys: &SessionKeys, ctx: &ContextKey, counter: u64, plain: &[u8]) -> String {
    let mut data = plain.to_vec();
    cfb_encrypt(&keys.out1, &field_iv(ctx, &keys.out2, counter), &mut data);
    B64.encode(data)
}

/// `GET …/sess/ctrl` with the encrypted fields. PS4 sends four (its fifth
/// goes later, as a frame); PS5 five.
pub fn ctrl_request(
    family: ConsoleFamily,
    host: &str,
    keys: &SessionKeys,
    ctx: &ContextKey,
    info: &ClientInfo,
) -> Result<Vec<u8>, Error> {
    let did = rp_did_plaintext(&info.machine_guid)?;
    let mut headers = vec![
        ("Host", host.to_string()),
        ("User-Agent", "remoteplay Windows".to_string()),
        ("Connection", "keep-alive".to_string()),
        ("RP-Version", family.rp_version().to_string()),
        ("RP-ControllerType", "0".to_string()),
        ("RP-ClientType", "11".to_string()),
        ("RP-ConPath", "1".to_string()),
        ("RP-PadProcNo", "2".to_string()),
        ("RP-SupportCmd", "060000".to_string()),
        ("RP-Auth", encrypt_field(keys, ctx, 0, &rp_auth_plaintext(&info.registkey))),
        ("RP-Did", encrypt_field(keys, ctx, 1, &did)),
        ("RP-OSType", encrypt_field(keys, ctx, 2, &rp_os_type_plaintext(info.os_major, info.os_minor))),
        ("RP-StartBitrate", encrypt_field(keys, ctx, 3, &info.start_bitrate_kbps.to_le_bytes())),
    ];
    if family == ConsoleFamily::Ps5 {
        headers.push(("RP-StreamingType", encrypt_field(keys, ctx, 4, &info.streaming_type.to_le_bytes())));
    }
    Ok(http_request(&path(family, "ctrl"), &headers))
}

// ---------------------------------------------------------------------------
// The control channel
// ---------------------------------------------------------------------------

/// Control frame kinds.
pub mod kind {
    pub const LOGIN_PROMPT: u16 = 0x0004;
    pub const LOGIN_SUBMIT: u16 = 0x8004;
    pub const LOGIN_RESULT: u16 = 0x0005;
    pub const SESSION_ID: u16 = 0x0033;
    pub const STREAM_READY: u16 = 0x0034;
    pub const REST_MODE: u16 = 0x0050;
    pub const HEARTBEAT_REQ: u16 = 0x00fe;
    pub const HEARTBEAT_REP: u16 = 0x01fe;
}

const FRAME_HEADER: usize = 8;
/// A header claiming more than this means the stream is out of step.
pub const MAX_FRAME: usize = 4096;

/// `be32 length ‖ be16 kind ‖ 00 00 ‖ payload`.
pub fn build_frame(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(payload);
    out
}

/// What the console said on the control channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    /// A heartbeat, already answered.
    Heartbeat,
    /// The console's user is locked: answer with [`ControlChannel::submit_login`].
    LoginPrompt,
    LoginResult { accepted: bool },
    /// The console is willing to stream.
    SessionReady,
    StreamReady,
    /// Anything else, decrypted when it carried a payload.
    Other { kind: u16, plaintext: Vec<u8> },
}

/// The control channel after `/sess/ctrl`. Feed it what the connection
/// delivers, send what [`poll_transmit`](Self::poll_transmit) returns.
pub struct ControlChannel {
    keys: SessionKeys,
    ctx: ContextKey,
    send_counter: u64,
    recv_counter: u64,
    inbound: Vec<u8>,
    outbox: VecDeque<Vec<u8>>,
    session_ready: bool,
}

impl ControlChannel {
    /// `leftover` is whatever followed the `/sess/ctrl` response.
    pub fn new(family: ConsoleFamily, keys: SessionKeys, ctx: ContextKey, leftover: &[u8]) -> Self {
        Self {
            keys,
            ctx,
            send_counter: if family == ConsoleFamily::Ps5 { 5 } else { 4 },
            recv_counter: 1,
            inbound: leftover.to_vec(),
            outbox: VecDeque::new(),
            session_ready: false,
        }
    }

    pub fn session_ready(&self) -> bool {
        self.session_ready
    }

    /// The counter our next encrypted payload takes.
    pub fn next_send_counter(&self) -> u64 {
        self.send_counter
    }

    /// The session keys, for the streaminfo cipher.
    pub fn keys(&self) -> (&SessionKeys, &ContextKey) {
        (&self.keys, &self.ctx)
    }

    pub fn on_bytes(&mut self, data: &[u8]) {
        self.inbound.extend_from_slice(data);
    }

    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.outbox.pop_front()
    }

    /// Answers the console's sign-in prompt with the user's passcode
    /// (digits only, up to 32). Each try spends a counter.
    pub fn submit_login(&mut self, pin: &str) -> bool {
        if pin.is_empty() || pin.len() > 32 || !pin.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let mut payload = pin.as_bytes().to_vec();
        cfb_encrypt(&self.keys.out1, &field_iv(&self.ctx, &self.keys.out2, self.send_counter), &mut payload);
        self.send_counter += 1;
        self.outbox.push_back(build_frame(kind::LOGIN_SUBMIT, &payload));
        true
    }

    /// Puts the console into rest mode.
    pub fn request_rest(&mut self) {
        self.outbox.push_back(build_frame(kind::REST_MODE, &[]));
    }

    /// The next complete event, or `None` until more bytes arrive.
    pub fn poll_event(&mut self) -> Option<ControlEvent> {
        self.resync();
        let head = self.inbound.get(..FRAME_HEADER)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let kind_value = u16::from_be_bytes([head[4], head[5]]);
        let end = FRAME_HEADER + len;
        if self.inbound.len() < end {
            return None;
        }
        let mut payload = self.inbound[FRAME_HEADER..end].to_vec();
        self.inbound.drain(..end);
        if !payload.is_empty() {
            cfb_decrypt(&self.keys.out1, &field_iv(&self.ctx, &self.keys.out2, self.recv_counter), &mut payload);
            self.recv_counter += 1;
        }
        Some(match kind_value {
            kind::HEARTBEAT_REQ => {
                self.outbox.push_back(build_frame(kind::HEARTBEAT_REP, &[]));
                ControlEvent::Heartbeat
            }
            kind::LOGIN_PROMPT => ControlEvent::LoginPrompt,
            kind::LOGIN_RESULT if !payload.is_empty() => ControlEvent::LoginResult { accepted: payload[0] == 0 },
            kind::SESSION_ID => {
                self.session_ready = true;
                ControlEvent::SessionReady
            }
            kind::STREAM_READY => ControlEvent::StreamReady,
            other => ControlEvent::Other { kind: other, plaintext: payload },
        })
    }

    /// A header claiming an impossible length means we are out of step:
    /// skip to the next plausible header (zero reserved bytes, sane length).
    fn resync(&mut self) {
        let claimed = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        if self.inbound.len() < FRAME_HEADER || claimed(&self.inbound) <= MAX_FRAME {
            return;
        }
        let skip = (1..=self.inbound.len() - FRAME_HEADER).find(|&s| {
            self.inbound[s + 6] == 0 && self.inbound[s + 7] == 0 && claimed(&self.inbound[s..]) <= MAX_FRAME
        });
        if let Some(skip) = skip {
            self.inbound.drain(..skip);
        }
    }
}

// ---------------------------------------------------------------------------
// Blocking connect
// ---------------------------------------------------------------------------

/// What a paired console needs to open a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    pub family: ConsoleFamily,
    /// The registration key as stored: its 8 ASCII hex digits.
    pub registkey: [u8; 8],
    /// The companion key (`RP-Key`).
    pub companion: [u8; 16],
}

fn read_response(stream: &mut TcpStream) -> Result<Response, SessionError> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(resp) = Response::parse(&data) {
            return Ok(resp);
        }
        let n = stream.read(&mut buf).map_err(|e| SessionError::Io(e.to_string()))?;
        if n == 0 {
            return Response::parse(&data).ok_or(SessionError::Io("the console closed the connection".into()));
        }
        data.extend_from_slice(&buf[..n]);
    }
}

/// Opens a session: `/sess/init` on one connection, `/sess/ctrl` on a
/// second that stays open. Returns that connection and its control channel.
pub fn connect(
    console: SocketAddr,
    pairing: &Pairing,
    info: &ClientInfo,
    constants: &InteropConstants,
    timeout: Duration,
) -> Result<(TcpStream, ControlChannel), SessionError> {
    let ip = match console.ip() {
        std::net::IpAddr::V4(v4) => v4.octets(),
        std::net::IpAddr::V6(_) => return Err(SessionError::Io("IPv6 consoles are not supported yet".into())),
    };
    let host = padded_host(ip, console.port());
    let io = |e: std::io::Error| SessionError::Io(e.to_string());

    let mut init = TcpStream::connect_timeout(&console, timeout).map_err(io)?;
    init.set_read_timeout(Some(timeout)).map_err(io)?;
    init.write_all(&init_request(pairing.family, &host, &pairing.registkey)).map_err(io)?;
    let reply = read_response(&mut init)?;
    let (keys, ctx) = open_init(pairing.family, &reply, &pairing.companion, constants)?;
    drop(init);

    let mut ctrl = TcpStream::connect_timeout(&console, timeout).map_err(io)?;
    ctrl.set_read_timeout(Some(timeout)).map_err(io)?;
    let request = ctrl_request(pairing.family, &host, &keys, &ctx, info).map_err(|e| SessionError::Io(e.to_string()))?;
    ctrl.write_all(&request).map_err(io)?;
    let reply = read_response(&mut ctrl)?;
    if !(200..300).contains(&reply.status) {
        return Err(SessionError::Refused {
            status: reply.status,
            reason: reply.header("RP-Application-Reason").map(str::to_string),
        });
    }
    let channel = ControlChannel::new(pairing.family, keys, ctx, &reply.rest);
    Ok((ctrl, channel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn constants() -> InteropConstants {
        crate::constants::tests::synthetic()
    }

    #[test]
    fn requests_have_the_documented_shape() {
        assert_eq!(padded_host([192, 0, 2, 104], 9295), "192.  0.  2.104:9295");
        let init = String::from_utf8(init_request(ConsoleFamily::Ps5, "h", b"a1b2c3d4")).unwrap();
        assert!(init.starts_with("GET /sie/ps5/rp/sess/init HTTP/1.1\r\n"));
        assert!(init.contains("RP-Registkey: 6131623263336434\r\n"), "{init}");
        assert!(init.contains("Rp-Version: 1.0\r\n"));
        assert!(init.ends_with("\r\n\r\n"));
        assert!(String::from_utf8(init_request(ConsoleFamily::Ps4, "h", b"x")).unwrap().contains("/sie/ps4/"));
    }

    fn info() -> ClientInfo {
        ClientInfo {
            registkey: *b"a1b2c3d4",
            machine_guid: "00112233-4455-6677-8899-aabbccddeeff".into(),
            os_major: 10,
            os_minor: 0,
            start_bitrate_kbps: 15000,
            streaming_type: 1,
        }
    }

    #[test]
    fn ctrl_fields_decrypt_at_their_counters_and_ps4_sends_four() {
        let c = constants();
        let keys = SessionKeys { out1: [1; 16], out2: [2; 16] };
        let ctx = context_key(CODEC_SELECTOR, ConsoleFamily::Ps5, &c).unwrap();
        let text = String::from_utf8(ctrl_request(ConsoleFamily::Ps5, "h", &keys, &ctx, &info()).unwrap()).unwrap();
        let field = |name: &str| -> Vec<u8> {
            let line = text.lines().find(|l| l.starts_with(&format!("{name}: "))).unwrap();
            B64.decode(&line[name.len() + 2..]).unwrap()
        };
        let decrypt = |counter: u64, mut data: Vec<u8>| {
            cfb_decrypt(&keys.out1, &field_iv(&ctx, &keys.out2, counter), &mut data);
            data
        };
        assert_eq!(decrypt(0, field("RP-Auth")), rp_auth_plaintext(b"a1b2c3d4").to_vec());
        assert_eq!(decrypt(2, field("RP-OSType")), b"Win10.0\0");
        assert_eq!(decrypt(3, field("RP-StartBitrate")), 15000i32.to_le_bytes());
        assert_eq!(decrypt(4, field("RP-StreamingType")), 1i32.to_le_bytes());
        assert!(text.contains("RP-ConPath: 1\r\n"));

        let ps4 = String::from_utf8(ctrl_request(ConsoleFamily::Ps4, "h", &keys, &ctx, &info()).unwrap()).unwrap();
        assert!(!ps4.contains("RP-StreamingType"));
        assert!(ps4.contains("RP-Version: 10.0"));
    }

    #[test]
    fn a_refusal_or_missing_nonce_is_reported() {
        let c = constants();
        let refused = Response::parse(b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b13\r\n\r\n").unwrap();
        assert_eq!(
            open_init(ConsoleFamily::Ps5, &refused, &[0; 16], &c),
            Err(SessionError::Refused { status: 403, reason: Some("80108b13".into()) })
        );
        let no_nonce = Response::parse(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        assert_eq!(open_init(ConsoleFamily::Ps5, &no_nonce, &[0; 16], &c), Err(SessionError::NoNonce));
        let ok = Response::parse(b"HTTP/1.1 200 OK\r\nRP-Nonce: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n").unwrap();
        assert!(open_init(ConsoleFamily::Ps5, &ok, &[0; 16], &c).is_ok());
        assert_eq!(
            open_init(ConsoleFamily::Ps5, &ok, &[0; 16], &InteropConstants::default()),
            Err(SessionError::NoTables)
        );
    }

    fn console_frame(keys: &SessionKeys, ctx: &ContextKey, kind: u16, plain: &[u8], counter: u64) -> Vec<u8> {
        let mut p = plain.to_vec();
        cfb_encrypt(&keys.out1, &field_iv(ctx, &keys.out2, counter), &mut p);
        build_frame(kind, &p)
    }

    #[test]
    fn the_control_channel_answers_heartbeats_and_tracks_counters() {
        let keys = SessionKeys { out1: [3; 16], out2: [4; 16] };
        let ctx = ContextKey([5; 16]);
        let mut ch = ControlChannel::new(ConsoleFamily::Ps5, keys, ctx, &build_frame(kind::HEARTBEAT_REQ, &[]));
        assert_eq!(ch.poll_event(), Some(ControlEvent::Heartbeat));
        assert_eq!(ch.poll_transmit(), Some(build_frame(kind::HEARTBEAT_REP, &[])));

        ch.on_bytes(&console_frame(&keys, &ctx, kind::LOGIN_RESULT, &[1], 1));
        assert_eq!(ch.poll_event(), Some(ControlEvent::LoginResult { accepted: false }));
        let session = console_frame(&keys, &ctx, kind::SESSION_ID, b"\x10InvalidSessionId", 2);
        ch.on_bytes(&session[..5]);
        assert_eq!(ch.poll_event(), None, "waits for the whole frame");
        ch.on_bytes(&session[5..]);
        assert_eq!(ch.poll_event(), Some(ControlEvent::SessionReady));
        assert!(ch.session_ready());

        assert_eq!(ch.next_send_counter(), 5);
        assert!(!ch.submit_login("12a4"));
        assert!(ch.submit_login("1234"));
        let frame = ch.poll_transmit().unwrap();
        let mut pin = frame[8..].to_vec();
        cfb_decrypt(&keys.out1, &field_iv(&ctx, &keys.out2, 5), &mut pin);
        assert_eq!(pin, b"1234");
        assert_eq!(ControlChannel::new(ConsoleFamily::Ps4, keys, ctx, &[]).next_send_counter(), 4);
    }

    #[test]
    fn an_out_of_step_channel_resynchronises() {
        let mut junk = vec![0xff; 8];
        junk.extend(build_frame(kind::HEARTBEAT_REQ, &[]));
        let mut ch = ControlChannel::new(ConsoleFamily::Ps5, SessionKeys { out1: [0; 16], out2: [0; 16] }, ContextKey([0; 16]), &junk);
        assert_eq!(ch.poll_event(), Some(ControlEvent::Heartbeat));
    }

    /// The whole handshake against a simulated console on loopback: it
    /// checks the client's requests the way the console would, decrypting
    /// `RP-Auth` with the session keys, then opens the control channel.
    #[test]
    fn connects_to_a_simulated_console() {
        let c = constants();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let pairing = Pairing { family: ConsoleFamily::Ps5, registkey: *b"a1b2c3d4", companion: [9; 16] };
        let nonce = [0x42u8; 16];
        let console_c = c.clone();

        let console = std::thread::spawn(move || {
            let read_head = |s: &mut TcpStream| {
                let mut data = Vec::new();
                let mut buf = [0u8; 2048];
                while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).unwrap();
                    data.extend_from_slice(&buf[..n]);
                }
                String::from_utf8(data).unwrap()
            };
            let (mut init, _) = listener.accept().unwrap();
            let req = read_head(&mut init);
            assert!(req.contains("RP-Registkey: 6131623263336434"));
            write!(init, "HTTP/1.1 200 OK\r\nRP-Nonce: {}\r\nConnection: close\r\n\r\n", B64.encode(nonce)).unwrap();
            drop(init);

            let (mut ctrl, _) = listener.accept().unwrap();
            let req = read_head(&mut ctrl);
            let keys = session_keys(ConsoleFamily::Ps5, &nonce, &[9; 16], &console_c).unwrap();
            let ctx = context_key(CODEC_SELECTOR, ConsoleFamily::Ps5, &console_c).unwrap();
            let auth_line = req.lines().find(|l| l.starts_with("RP-Auth: ")).unwrap();
            let mut auth = B64.decode(&auth_line[9..]).unwrap();
            cfb_decrypt(&keys.out1, &field_iv(&ctx, &keys.out2, 0), &mut auth);
            assert_eq!(&auth[..8], b"a1b2c3d4", "the console reads the client's key");
            ctrl.write_all(b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\n\r\n").unwrap();
            ctrl.write_all(&console_frame(&keys, &ctx, kind::SESSION_ID, b"session", 1)).unwrap();
            ctrl.flush().unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });

        let (mut stream, mut channel) = connect(addr, &pairing, &info(), &c, Duration::from_secs(5)).unwrap();
        let mut buf = [0u8; 256];
        while !channel.session_ready() {
            if let Some(event) = channel.poll_event() {
                if event == ControlEvent::SessionReady {
                    break;
                }
                continue;
            }
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "the console closed before SESSION_ID");
            channel.on_bytes(&buf[..n]);
        }
        assert!(channel.session_ready());
        console.join().unwrap();
    }
}
