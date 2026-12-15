//! The stream connect sequence on top of Takion (spec §4.1, §4.2, §4.3, §5,
//! §8.2): protocol version, SESSION_REQUEST / SESSION_REPLY key agreement,
//! STREAM_INFO, then the live stream with heartbeats, loss reports and
//! recovery requests.
//!
//! ```text
//! (Takion INIT / COOKIE handshake, see takion)
//! client -> console  PROTOCOL_VERSION_REQUEST  versions offered     DATA, channel 0x15
//! console -> client  PROTOCOL_VERSION_ACK      version chosen       DATA, channel 0
//! client -> console  SESSION_REQUEST           key, launch spec     DATA, channel 1
//! console -> client  SESSION_REPLY             key, signature       DATA, channel 0
//!         both sides now hold the per-direction keys; from here every
//!         control packet either way carries a GMAC tag (spec §5.5b)
//! console -> client  STREAM_INFO               parameter sets, ...
//! client -> console  STREAM_INFO_ACK                                DATA, channel 9
//!         video, audio and loss reports flow outside DATA chunks
//! ```
//!
//! [`StreamSession`] is sans-IO like the association under it; it
//! implements [`Endpoint`](crate::takion::Endpoint), so the blocking
//! [`UdpDriver`](crate::takion::UdpDriver) runs it unchanged.
//!
//! # Choices where the spec is silent or unconfirmed
//!
//! * The version request is sent as DATA on channel `0x15` once Takion is
//!   established, which is what the captured DATA packets of spec §8 show
//!   (first TSN, channel `0x15`, payload `08 1f fa 01 02 08 09`). The 88/96
//!   byte `0x06`/`0x07` datagrams the spec places "before the INIT" are the
//!   endpoint-token framing of the same exchange; the spec calls that step
//!   skippable and gives no wire layout for it, so it is not sent. If the
//!   console does not answer within [`VERSION_REPLY_TIMEOUT`] the session
//!   assumes [`DEFAULT_VERSION`], as the spec allows.
//! * STREAM_INFO_ACK goes out on channel 9 ([`CHANNEL_STREAM_INFO`]).
//! * The stream's parameter sets are taken from the first `resolution`
//!   entry of STREAM_INFO. Which entry the console means when it lists
//!   several is unconfirmed.
//! * `lossReportInterval` in STREAM_INFO is not applied: its unit is not in
//!   the spec, and the interval measured on the wire is 200 ms
//!   ([`LOSS_REPORT_INTERVAL`], `[V]`).
//! * Packets either way are authenticated strictly once keys exist: an
//!   unsealed control packet after SESSION_REPLY is dropped.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rand_core::{OsRng, RngCore};

use crate::av::{AvEvent, AvReceiver};
use crate::control::{streaminfo_crypt, ContextKey, SessionKeys};
use crate::proto::{
    self, ControlMessage, EventCode, MessageType, SessionReplyPayload, SessionRequestPayload, StreamInfoPayload,
};
use crate::stream::{
    derive_direction, ecdh_signature, verify_ecdh_signature, Curve, Direction, DirectionKeys, EphemeralKey,
    PacketClass,
};
use crate::takion::{
    classify, Association, Endpoint, Event, Message, PacketKind, CHANNEL_PROTOCOL_VERSION, CHANNEL_SESSION,
    CHANNEL_STREAM_INFO,
};
use crate::Error;

/// The protocol versions offered in PROTOCOL_VERSION_REQUEST (spec §3: the
/// vendor client supports 7 to 17; 12 is left out because its curve is not
/// validated).
pub const OFFERED_VERSIONS: [u32; 8] = [9, 10, 11, 13, 14, 15, 16, 17];
/// The version assumed when the console never answers the version request;
/// it selects P-521 (spec §5.2).
pub const DEFAULT_VERSION: u32 = 17;
/// `sessionKey` of a LAN SESSION_REQUEST: a literal (spec §4.3).
pub const SESSION_KEY: &str = "InvalidSessionId";

/// The loss report cadence, measured on the wire (spec §3, `[V]`).
pub const LOSS_REPORT_INTERVAL: Duration = Duration::from_millis(200);
/// How long to wait for PROTOCOL_VERSION_ACK before assuming a version.
/// **Unconfirmed.**
pub const VERSION_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// How long to wait for SESSION_REPLY and then for STREAM_INFO. The spec
/// gives no figure; these are **unconfirmed**.
pub const SESSION_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
pub const STREAM_INFO_TIMEOUT: Duration = Duration::from_secs(10);
/// A live stream that hears nothing for this long has failed. The console's
/// HEARTBEAT period is 0.2 to 1.1 s (spec §4); 5 s is **unconfirmed**.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// At most one IDR request per this long, so a burst of losses asks once.
/// **Unconfirmed.**
pub const IDR_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

/// The control-session secrets the launch spec is encrypted with: `out1`,
/// `out2` and the context key of the `/sess/ctrl` session (spec §4.3, §2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlSecrets {
    pub keys: SessionKeys,
    pub context_key: ContextKey,
}

/// What we ask the console to stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// `network.mtu`, as measured or assumed.
    pub mtu: u32,
    /// `network.rtt` in milliseconds; 0 when not measured.
    pub rtt_ms: u32,
    pub hevc: bool,
    pub hdr: bool,
}

impl Default for StreamParams {
    fn default() -> Self {
        Self { width: 1280, height: 720, fps: 60, bitrate_kbps: 10_000, mtu: 1454, rtt_ms: 0, hevc: false, hdr: false }
    }
}

// ---------------------------------------------------------------------------
// The launch spec (spec §4.3)
// ---------------------------------------------------------------------------

/// The standard resolution ladder; the requested resolution is listed after
/// every rung below it, scored 1, 2, ...
const LADDER: [(u32, u32); 4] = [(640, 360), (960, 540), (1280, 720), (1920, 1080)];

fn resolution_entry(width: u32, height: u32, fps: u32, score: usize) -> String {
    format!(r#"{{"resolution":{{"width":{width},"height":{height}}},"maxFps":{fps},"score":{score}}}"#)
}

/// `streamResolutions`: every ladder rung below the requested height, then
/// the requested one.
pub fn stream_resolutions(width: u32, height: u32, fps: u32) -> String {
    let mut entries: Vec<String> = LADDER
        .iter()
        .filter(|&&(_, h)| h < height)
        .enumerate()
        .map(|(i, &(w, h))| resolution_entry(w, h, fps, i + 1))
        .collect();
    entries.push(resolution_entry(width, height, fps, entries.len() + 1));
    entries.join(",")
}

/// The `launchSpecJson` document (spec §4.3) from the static template, with a
/// fresh `handshakeKey` (base64 of 16 random bytes, spec §5.1). Fixed values
/// are copied as the template writes them, including `bwLoss` as `0.001`.
pub fn build_launch_spec(params: &StreamParams, handshake_key: &[u8; 16]) -> String {
    format!(
        concat!(
            r#"{{"sessionId":"sessionId4321","streamResolutions":[{ladder}],"network":{{"bwKbpsSent":{bitrate},"#,
            r#""bwLoss":0.001,"mtu":{mtu},"rtt":{rtt},"ports":[53,2053]}},"slotId":1,"appSpecification":{{"#,
            r#""minFps":{fps},"minBandwidth":0,"extTitleId":"ps3","version":1,"timeLimit":1,"startTimeout":100,"#,
            r#""afkTimeout":100,"afkTimeoutDisconnect":100}},"konan":{{"ps3AccessToken":"accessToken","#,
            r#""ps3RefreshToken":"refreshToken"}},"requestGameSpecification":{{"model":"bravia_tv","#,
            r#""platform":"android","audioChannels":"5.1","language":"sp","acceptButton":"X","#,
            r#""connectedControllers":["xinput","ds3","ds4"],"yuvCoefficient":"bt601","#,
            r#""videoEncoderProfile":"hw4.1","audioEncoderProfile":"audio1","adaptiveStreamMode":"resize"}},"#,
            r#""userProfile":{{"onlineId":"psnId","npId":"npId","region":"US","languagesUsed":["en","jp"]}},"#,
            r#""videoCodec":"{codec}","dynamicRange":"{range}","handshakeKey":"{key}","audioChannels":{{"#,
            r#""name":"default","encoderType":"opus","audioChannelSettings":[{{"audioChannelType":0,"#,
            r#""isSigned":false,"sampleRate":48000,"sampleSize":2,"channels":2,"maxFrameDataSize":1920,"#,
            r#""samplesPerFrame":480,"bitrate":64,"isRawPcm":false,"fecMode":2}}]}}}}"#
        ),
        ladder = stream_resolutions(params.width, params.height, params.fps),
        bitrate = params.bitrate_kbps,
        mtu = params.mtu,
        rtt = params.rtt_ms,
        fps = params.fps,
        codec = if params.hevc { "hevc" } else { "avc" },
        range = if params.hdr { "HDR" } else { "SDR" },
        key = B64.encode(handshake_key),
    )
}

/// The launch spec as it travels in `launchSpecJson`: AES-128-OFB under the
/// control session's streaminfo cipher at counter 0 (spec §4.3, wire-confirmed
/// at counter 0), then base64.
pub fn seal_launch_spec(spec: &str, secrets: &ControlSecrets) -> String {
    let mut bytes = spec.as_bytes().to_vec();
    streaminfo_crypt(&secrets.keys, &secrets.context_key, 0, &mut bytes);
    B64.encode(bytes)
}

/// The reverse of [`seal_launch_spec`]: what a console does.
pub fn open_launch_spec(sealed: &str, secrets: &ControlSecrets) -> Result<String, Error> {
    let mut bytes = B64.decode(sealed.trim()).map_err(|_| Error::BadBase64)?;
    streaminfo_crypt(&secrets.keys, &secrets.context_key, 0, &mut bytes);
    String::from_utf8(bytes).map_err(|_| Error::BadMessage)
}

/// The `handshakeKey` of a launch spec, decoded.
pub fn launch_spec_handshake_key(spec: &str) -> Result<[u8; 16], Error> {
    let value: serde_json::Value = serde_json::from_str(spec).map_err(|_| Error::BadMessage)?;
    let key = value.get("handshakeKey").and_then(|k| k.as_str()).ok_or(Error::BadMessage)?;
    B64.decode(key).map_err(|_| Error::BadBase64)?.try_into().map_err(|_| Error::BadMessage)
}

// ---------------------------------------------------------------------------
// Key agreement (spec §5)
// ---------------------------------------------------------------------------

/// Both directions' keys of an agreed stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamKeys {
    /// Client to console (direction 2).
    pub send: DirectionKeys,
    /// Console to client (direction 3).
    pub receive: DirectionKeys,
}

impl StreamKeys {
    /// Derives both directions from the ECDH shared X and the handshake key
    /// (spec §5.3). Both ends compute the same pair.
    pub fn derive(shared_x: &[u8], handshake_key: &[u8; 16]) -> Self {
        Self {
            send: derive_direction(shared_x, Direction::ClientToConsole, handshake_key),
            receive: derive_direction(shared_x, Direction::ConsoleToClient, handshake_key),
        }
    }
}

fn describe(info: &Option<EventCode>) -> String {
    match info {
        Some(code) => match (&code.name, &code.description) {
            (Some(name), _) => format!("{} ({})", name, code.event_code),
            (None, Some(desc)) => format!("{} ({})", desc, code.event_code),
            (None, None) => code.event_code.clone(),
        },
        None => "no reason given".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

/// What a [`StreamSession`] reports.
#[derive(Debug, PartialEq)]
pub enum StreamEvent {
    /// SESSION_REPLY verified and both directions' keys derived.
    KeysAgreed { protocol_version: u32 },
    /// The console described the stream; the session has acknowledged it.
    StreamInfo(StreamInfoPayload),
    /// Decoded media: video frames, audio frames, video loss.
    Media(AvEvent),
    /// A control message the session does not consume itself (bandwidth,
    /// connection quality, server messages, ...).
    Control(ControlMessage),
    /// The console ended the session.
    Disconnected(String),
    /// The session failed and is closed.
    Failed(Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Connecting,
    Version(Instant),
    Reply(Instant),
    Info(Instant),
    Live,
    Closed,
}

/// The client side of a stream connect and the live stream after it.
pub struct StreamSession {
    assoc: Association,
    step: Step,
    params: StreamParams,
    secrets: ControlSecrets,

    ephemeral: Option<EphemeralKey>,
    handshake_key: [u8; 16],
    version: u32,
    keys: Option<StreamKeys>,
    av: Option<AvReceiver>,

    events: VecDeque<StreamEvent>,
    /// Datagrams that do not travel in DATA chunks (loss reports).
    extra_out: VecDeque<Vec<u8>>,
    next_loss_report: Option<Instant>,
    last_rx: Instant,
    last_idr: Option<Instant>,

    /// Heartbeats answered, loss reports sent: for diagnostics.
    pub heartbeats_answered: u64,
    pub loss_reports_sent: u64,
}

impl StreamSession {
    /// Starts the Takion handshake with a fresh random connection tag.
    pub fn new(now: Instant, params: StreamParams, secrets: ControlSecrets) -> Self {
        Self::with_tag(now, OsRng.next_u32(), params, secrets)
    }

    /// Like [`new`](Self::new) with a chosen tag (for tests).
    pub fn with_tag(now: Instant, tag: u32, params: StreamParams, secrets: ControlSecrets) -> Self {
        Self {
            assoc: Association::connect_at(tag, now),
            step: Step::Connecting,
            params,
            secrets,
            ephemeral: None,
            handshake_key: [0; 16],
            version: DEFAULT_VERSION,
            keys: None,
            av: None,
            events: VecDeque::new(),
            extra_out: VecDeque::new(),
            next_loss_report: None,
            last_rx: now,
            last_idr: None,
            heartbeats_answered: 0,
            loss_reports_sent: 0,
        }
    }

    /// The agreed keys, once SESSION_REPLY has been verified.
    pub fn keys(&self) -> Option<StreamKeys> {
        self.keys
    }

    /// The protocol version in use (the default until one is negotiated).
    pub fn protocol_version(&self) -> u32 {
        self.version
    }

    /// Whether STREAM_INFO has been acknowledged and media is flowing.
    pub fn is_live(&self) -> bool {
        self.step == Step::Live
    }

    pub fn is_closed(&self) -> bool {
        self.step == Step::Closed
    }

    pub fn association(&self) -> &Association {
        &self.assoc
    }

    pub fn av(&self) -> Option<&AvReceiver> {
        self.av.as_ref()
    }

    pub fn poll_event(&mut self) -> Option<StreamEvent> {
        self.events.pop_front()
    }

    /// Says goodbye (DISCONNECT, spec §4) and closes. The message is queued:
    /// flush before dropping the socket.
    pub fn disconnect(&mut self, now: Instant, reason: &str) {
        if self.assoc.is_established() && self.step != Step::Closed {
            let _ = self.assoc.send(now, CHANNEL_SESSION, &ControlMessage::disconnect(reason).encode());
        }
        self.step = Step::Closed;
    }

    /// Asks the console for a fresh IDR frame (IDR_REQUEST, spec §4).
    pub fn request_idr(&mut self, now: Instant) {
        if self.step == Step::Live {
            let _ = self.assoc.send(now, CHANNEL_SESSION, &ControlMessage::bare(MessageType::IdrRequest).encode());
            self.last_idr = Some(now);
        }
    }

    fn fail(&mut self, error: Error) {
        if self.step != Step::Closed {
            self.step = Step::Closed;
            self.events.push_back(StreamEvent::Failed(error));
        }
    }

    // -- input -----------------------------------------------------------------

    fn pump_association(&mut self, now: Instant) {
        while let Some(event) = self.assoc.poll_event() {
            match event {
                Event::Established => self.on_established(now),
                Event::Message(message) => self.on_message(now, message),
                Event::Closed(error) => self.fail(error),
            }
        }
    }

    fn on_established(&mut self, now: Instant) {
        if self.step != Step::Connecting {
            return;
        }
        let request = ControlMessage::protocol_version_request(&OFFERED_VERSIONS).encode();
        match self.assoc.send(now, CHANNEL_PROTOCOL_VERSION, &request) {
            Ok(()) => self.step = Step::Version(now + VERSION_REPLY_TIMEOUT),
            Err(e) => self.fail(e),
        }
    }

    fn on_message(&mut self, now: Instant, message: Message) {
        let Ok(msg) = ControlMessage::decode_bytes(&message.payload) else { return };
        match (self.step, msg.kind()) {
            (Step::Version(_), Some(MessageType::ProtocolVersionAck)) => {
                let chosen = msg.protocol_version_ack.as_ref().and_then(|a| a.protocol_version);
                match chosen {
                    Some(v) if OFFERED_VERSIONS.contains(&v) => self.send_session_request(now, v),
                    Some(v) => self.fail(Error::Refused(format!("the console chose protocol version {v}, which was not offered"))),
                    None => self.send_session_request(now, DEFAULT_VERSION),
                }
            }
            (Step::Reply(_), Some(MessageType::SessionReply)) => self.on_session_reply(now, &message.payload, msg),
            (Step::Info(_) | Step::Live, Some(MessageType::StreamInfo)) => self.on_stream_info(now, msg),
            (Step::Info(_) | Step::Live, Some(MessageType::Heartbeat)) => {
                let _ = self.assoc.send(now, CHANNEL_SESSION, &ControlMessage::bare(MessageType::Heartbeat).encode());
                self.heartbeats_answered += 1;
            }
            (_, Some(MessageType::Disconnect)) => {
                let reason = msg.disconnect_payload.map(|d| d.reason).unwrap_or_default();
                self.step = Step::Closed;
                self.events.push_back(StreamEvent::Disconnected(reason));
            }
            (Step::Live, _) => self.events.push_back(StreamEvent::Control(msg)),
            _ => {}
        }
    }

    // -- the key agreement -----------------------------------------------------------

    /// Builds and sends SESSION_REQUEST (spec §4.2): a fresh handshake key
    /// sealed into the launch spec, our ephemeral ECDH key and its signature.
    fn send_session_request(&mut self, now: Instant, version: u32) {
        self.version = version;
        let curve = Curve::for_protocol_version(version);
        let ephemeral = EphemeralKey::generate(curve);
        OsRng.fill_bytes(&mut self.handshake_key);
        let spec = build_launch_spec(&self.params, &self.handshake_key);
        let signature = ecdh_signature(&self.handshake_key, ephemeral.public_key());
        let request = ControlMessage::session_request(SessionRequestPayload {
            client_version: version,
            session_key: SESSION_KEY.to_owned(),
            launch_spec_json: seal_launch_spec(&spec, &self.secrets),
            // Present and zero-length, as the vendor client sends it (spec §5.2).
            encrypted_key: Vec::new(),
            ecdh_public_key: Some(ephemeral.public_key().to_vec()),
            ecdh_signature: Some(signature.to_vec()),
            session_id: None,
        });
        self.ephemeral = Some(ephemeral);
        match self.assoc.send(now, CHANNEL_SESSION, &request.encode()) {
            Ok(()) => self.step = Step::Reply(now + SESSION_REPLY_TIMEOUT),
            Err(e) => self.fail(e),
        }
    }

    /// Checks SESSION_REPLY and switches both directions to sealed packets.
    /// The signature check is the one that matters: without it anything able
    /// to inject a DATA chunk could substitute its own key.
    fn on_session_reply(&mut self, now: Instant, raw_message: &[u8], msg: ControlMessage) {
        match self.accept_reply(raw_message, msg) {
            Ok(keys) => {
                // From here everything sent is sealed (the SACK owed for this
                // very reply included) and everything received is checked.
                self.assoc.enable_sealing(keys.send, true);
                self.assoc.enable_verification(keys.receive, true, true);
                self.av = Some(AvReceiver::new(keys.receive, true));
                self.keys = Some(keys);
                self.handshake_key = [0; 16];
                self.ephemeral = None;
                self.last_rx = now;
                self.step = Step::Info(now + STREAM_INFO_TIMEOUT);
                self.events.push_back(StreamEvent::KeysAgreed { protocol_version: self.version });
            }
            Err(e) => self.fail(e),
        }
    }

    fn accept_reply(&self, raw_message: &[u8], msg: ControlMessage) -> Result<StreamKeys, Error> {
        let reply: SessionReplyPayload = msg.session_reply_payload.ok_or(Error::BadMessage)?;
        let raw_payload = proto::length_delimited_field(raw_message, 3)?.ok_or(Error::BadMessage)?;
        if !SessionReplyPayload::has_required_fields(raw_payload) {
            return Err(Error::BadMessage);
        }
        if !reply.version_accepted {
            return Err(Error::Refused(format!("protocol version refused: {}", describe(&reply.extended_info))));
        }
        let (Some(peer), Some(signature)) = (&reply.ecdh_public_key, &reply.ecdh_signature) else {
            return Err(Error::Refused(format!("the console sent no key: {}", describe(&reply.extended_info))));
        };
        verify_ecdh_signature(&self.handshake_key, peer, signature)?;
        let ephemeral = self.ephemeral.as_ref().ok_or(Error::NotEstablished)?;
        if peer.len() != Curve::for_protocol_version(self.version).public_key_len() {
            return Err(Error::BadPublicKey);
        }
        let shared = ephemeral.shared_x(peer)?;
        Ok(StreamKeys::derive(&shared, &self.handshake_key))
    }

    fn on_stream_info(&mut self, now: Instant, msg: ControlMessage) {
        let Some(info) = msg.stream_info_payload else { return };
        if let (Some(av), Some(first)) = (self.av.as_mut(), info.resolution.first()) {
            av.set_parameter_sets(&first.video_header);
        }
        let ack = ControlMessage::bare(MessageType::StreamInfoAck).encode();
        let _ = self.assoc.send(now, CHANNEL_STREAM_INFO, &ack);
        if matches!(self.step, Step::Info(_)) {
            self.step = Step::Live;
            self.next_loss_report = Some(now + LOSS_REPORT_INTERVAL);
            self.last_rx = now;
        }
        self.events.push_back(StreamEvent::StreamInfo(info));
    }

    // -- media and feedback ------------------------------------------------------------

    fn on_media(&mut self, now: Instant, events: Vec<AvEvent>) {
        let mut loss: Option<(u16, u16)> = None;
        for event in events {
            if let AvEvent::VideoLoss { first, last } = &event {
                loss = Some(loss.map_or((*first, *last), |(f, _)| (f, *last)));
            }
            self.events.push_back(StreamEvent::Media(event));
        }
        // Frames that did not arrive whole: tell the console which, and ask
        // for a fresh IDR so the picture does not stay corrupt.
        if let Some((first, last)) = loss {
            let _ = self.assoc.send(
                now,
                CHANNEL_SESSION,
                &ControlMessage::corrupt_frame(u32::from(first), u32::from(last)).encode(),
            );
            if self.last_idr.is_none_or(|t| now.saturating_duration_since(t) >= IDR_REQUEST_INTERVAL) {
                self.request_idr(now);
            }
        }
    }

    /// The loss report (spec §3, §8.2): base type 5, `{received u16, lost
    /// u16}` big-endian at 3 and 5, the tag at 7 and the keystream offset
    /// at 11. What `lost` counts exactly is `[X]`.
    fn send_loss_report(&mut self) {
        let Some(av) = self.av.as_mut() else { return };
        let (received, lost) = av.take_loss_counts();
        let mut packet = [0u8; 15];
        packet[0] = 0x05;
        packet[3..5].copy_from_slice(&(received.min(0xffff) as u16).to_be_bytes());
        packet[5..7].copy_from_slice(&(lost.min(0xffff) as u16).to_be_bytes());
        if self.assoc.seal_packet(&mut packet, PacketClass::LossReport, 15..15).is_ok() {
            self.extra_out.push_back(packet.to_vec());
            self.loss_reports_sent += 1;
        }
    }
}

impl Endpoint for StreamSession {
    fn handle_datagram(&mut self, now: Instant, datagram: &[u8]) {
        if self.step == Step::Closed {
            return;
        }
        match classify(datagram) {
            Some(PacketKind::Control) => {
                let failures = self.assoc.verify_failures();
                self.assoc.handle_datagram(now, datagram);
                if self.assoc.verify_failures() == failures {
                    self.last_rx = now;
                }
                self.pump_association(now);
            }
            Some(PacketKind::Av) => {
                if let Some(av) = self.av.as_mut() {
                    let before = (av.auth_failures, av.malformed);
                    let mut out = Vec::new();
                    av.ingest(datagram, &mut out);
                    if (av.auth_failures, av.malformed) == before {
                        self.last_rx = now;
                    }
                    self.on_media(now, out);
                }
            }
            _ => {}
        }
    }

    fn handle_timeout(&mut self, now: Instant) {
        if self.step == Step::Closed {
            return;
        }
        self.assoc.handle_timeout(now);
        self.pump_association(now);
        match self.step {
            Step::Version(deadline) if now >= deadline => self.send_session_request(now, DEFAULT_VERSION),
            Step::Reply(deadline) if now >= deadline => self.fail(Error::Timeout("the console did not answer SESSION_REQUEST")),
            Step::Info(deadline) if now >= deadline => self.fail(Error::Timeout("the console sent no STREAM_INFO")),
            Step::Live => {
                if now.saturating_duration_since(self.last_rx) >= IDLE_TIMEOUT {
                    self.fail(Error::Timeout("nothing heard from the console"));
                } else if self.next_loss_report.is_some_and(|t| now >= t) {
                    self.next_loss_report = Some(now + LOSS_REPORT_INTERVAL);
                    self.send_loss_report();
                }
            }
            _ => {}
        }
    }

    fn poll_timeout(&self) -> Option<Instant> {
        let step = match self.step {
            Step::Version(t) | Step::Reply(t) | Step::Info(t) => Some(t),
            Step::Live => Some(self.last_rx + IDLE_TIMEOUT),
            Step::Connecting | Step::Closed => None,
        };
        [self.assoc.poll_timeout(), step, self.next_loss_report.filter(|_| self.step == Step::Live)]
            .into_iter()
            .flatten()
            .min()
    }

    fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.extra_out.pop_front().or_else(|| self.assoc.poll_transmit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::av::{seal_packet, AvHeader, Media};
    use crate::fec;
    use crate::stream::PacketCrypto;
    use crate::takion::{
        OffsetTracker, Role, UdpDriver, CHANNEL_CONSOLE_REPLY, COOKIE_LEN,
    };
    use std::net::UdpSocket;
    use std::sync::{Arc, Mutex};

    fn secrets() -> ControlSecrets {
        ControlSecrets {
            keys: SessionKeys { out1: [0x31; 16], out2: [0x32; 16] },
            context_key: ContextKey([0x33; 16]),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    // -- the launch spec ----------------------------------------------------------------

    #[test]
    fn the_launch_spec_is_valid_json_with_the_documented_fields() {
        let hk = [7u8; 16];
        let spec = build_launch_spec(&StreamParams::default(), &hk);
        let v: serde_json::Value = serde_json::from_str(&spec).expect("valid JSON");
        assert_eq!(v["sessionId"], "sessionId4321");
        assert_eq!(v["videoCodec"], "avc");
        assert_eq!(v["dynamicRange"], "SDR");
        assert_eq!(v["handshakeKey"], B64.encode(hk));
        assert_eq!(v["network"]["mtu"], 1454);
        assert_eq!(v["network"]["bwKbpsSent"], 10_000);
        assert_eq!(v["appSpecification"]["minFps"], 60);
        assert_eq!(v["audioChannels"]["encoderType"], "opus");
        let audio = &v["audioChannels"]["audioChannelSettings"][0];
        assert_eq!((audio["sampleRate"].as_i64(), audio["samplesPerFrame"].as_i64()), (Some(48000), Some(480)));
        assert_eq!(v["requestGameSpecification"]["adaptiveStreamMode"], "resize");
        assert!(spec.contains(r#""bwLoss":0.001"#), "fixed template values keep their text form");
        let ladder = v["streamResolutions"].as_array().unwrap();
        assert_eq!(ladder.len(), 3, "360p, 540p, then the requested 720p");
        assert_eq!(ladder[2]["resolution"]["height"], 720);
        assert_eq!(ladder[2]["score"], 3);
        let hevc = build_launch_spec(&StreamParams { hevc: true, hdr: true, ..Default::default() }, &hk);
        assert!(hevc.contains(r#""videoCodec":"hevc""#) && hevc.contains(r#""dynamicRange":"HDR""#));
        assert_eq!(stream_resolutions(640, 360, 30).matches("resolution").count(), 1);
    }

    #[test]
    fn the_launch_spec_round_trips_through_its_cipher() {
        let hk = [0x99u8; 16];
        let spec = build_launch_spec(&StreamParams::default(), &hk);
        let sealed = seal_launch_spec(&spec, &secrets());
        assert!(!sealed.contains("sessionId"), "encrypted");
        assert_eq!(open_launch_spec(&sealed, &secrets()).unwrap(), spec);
        assert_eq!(launch_spec_handshake_key(&spec).unwrap(), hk);
        let other = ControlSecrets { context_key: ContextKey([1; 16]), ..secrets() };
        assert_ne!(open_launch_spec(&sealed, &other).ok(), Some(spec));
        assert_eq!(open_launch_spec("not base64!!", &secrets()), Err(Error::BadBase64));
        assert_eq!(launch_spec_handshake_key("{}"), Err(Error::BadMessage));
    }

    #[test]
    fn both_ends_derive_the_same_keys() {
        let hk = [5u8; 16];
        let client = EphemeralKey::generate(Curve::P521);
        let console = EphemeralKey::generate(Curve::P521);
        let a = StreamKeys::derive(&client.shared_x(console.public_key()).unwrap(), &hk);
        let b = StreamKeys::derive(&console.shared_x(client.public_key()).unwrap(), &hk);
        assert_eq!(a, b);
        assert_ne!(a.send, a.receive);
    }

    // -- a simulated console --------------------------------------------------------------

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Tamper {
        None,
        BadSignature,
        VersionRefused,
        NoKey,
        WrongKeyLength,
        /// Never answer the version request.
        NoVersionAck,
        /// Never send STREAM_INFO.
        NoStreamInfo,
        /// Answer SESSION_REQUEST with a reply lacking required fields.
        EmptyReply,
    }

    #[derive(Default, Debug)]
    struct Seen {
        versions_offered: Vec<u32>,
        request: Option<SessionRequestPayload>,
        launch_spec: Option<String>,
        signature_ok: bool,
        stream_info_acked: bool,
        heartbeats_back: u32,
        loss_reports_ok: u32,
        loss_reports_bad: u32,
        last_loss_report: Option<(u16, u16)>,
        idr_requests: u32,
        corrupt_frames: Vec<(u32, u32)>,
        disconnect: Option<String>,
        /// (console send, console receive) keys.
        keys: Option<(DirectionKeys, DirectionKeys)>,
    }

    /// The console's side of everything: Takion responder, version ack,
    /// SESSION_REPLY, STREAM_INFO, sealed A/V, heartbeats.
    struct SimConsole {
        assoc: Association,
        secrets: ControlSecrets,
        tamper: Tamper,
        seen: Seen,
        av_crypto: Option<PacketCrypto>,
        av_offset: u64,
        loss_crypto: Option<PacketCrypto>,
        loss_offsets: OffsetTracker,
        out: VecDeque<Vec<u8>>,
        next_packet_index: u16,
    }

    const VIDEO_HEADER: [u8; 6] = [0, 0, 0, 1, 0x67, 0x42];

    impl SimConsole {
        fn new(tamper: Tamper) -> Self {
            Self {
                assoc: Association::listen(0x00b1_8ccf, [0xc0; COOKIE_LEN]),
                secrets: secrets(),
                tamper,
                seen: Seen::default(),
                av_crypto: None,
                av_offset: 0,
                loss_crypto: None,
                loss_offsets: OffsetTracker::default(),
                out: VecDeque::new(),
                next_packet_index: 0,
            }
        }

        fn send(&mut self, now: Instant, channel: u16, msg: ControlMessage) {
            self.assoc.send(now, channel, &msg.encode()).unwrap();
        }

        fn drain(&mut self, now: Instant) {
            while let Some(event) = self.assoc.poll_event() {
                if let Event::Message(m) = event {
                    self.on_message(now, m);
                }
            }
        }

        fn on_message(&mut self, now: Instant, m: Message) {
            let Ok(msg) = ControlMessage::decode_bytes(&m.payload) else { return };
            match msg.kind() {
                Some(MessageType::ProtocolVersionRequest) => {
                    let versions = msg.protocol_version_request.unwrap().supported_versions;
                    self.seen.versions_offered = versions.clone();
                    if self.tamper != Tamper::NoVersionAck {
                        let chosen = *versions.iter().max().unwrap();
                        self.send(now, CHANNEL_CONSOLE_REPLY, ControlMessage::protocol_version_ack(chosen));
                    }
                }
                Some(MessageType::SessionRequest) => {
                    let request = msg.session_request_payload.unwrap();
                    self.answer_session_request(now, request);
                }
                Some(MessageType::StreamInfoAck) => self.seen.stream_info_acked = true,
                Some(MessageType::Heartbeat) => self.seen.heartbeats_back += 1,
                Some(MessageType::IdrRequest) => self.seen.idr_requests += 1,
                Some(MessageType::CorruptFrame) => {
                    let c = msg.corrupt_payload.unwrap();
                    self.seen.corrupt_frames.push((c.start, c.end));
                }
                Some(MessageType::Disconnect) => {
                    self.seen.disconnect = Some(msg.disconnect_payload.unwrap().reason);
                }
                _ => {}
            }
        }

        fn answer_session_request(&mut self, now: Instant, request: SessionRequestPayload) {
            let spec = open_launch_spec(&request.launch_spec_json, &self.secrets).expect("launch spec decrypts");
            let handshake_key = launch_spec_handshake_key(&spec).expect("handshake key present");
            let client_public = request.ecdh_public_key.clone().expect("a key");
            self.seen.signature_ok =
                verify_ecdh_signature(&handshake_key, &client_public, request.ecdh_signature.as_deref().unwrap_or(&[]))
                    .is_ok();
            self.seen.launch_spec = Some(spec);
            let curve = Curve::for_protocol_version(request.client_version);
            self.seen.request = Some(request);

            let ephemeral = EphemeralKey::generate(curve);
            let mut public = ephemeral.public_key().to_vec();
            let mut signature = ecdh_signature(&handshake_key, &public).to_vec();
            let mut accepted = true;
            let mut key_field = true;
            match self.tamper {
                Tamper::BadSignature => signature[0] ^= 1,
                Tamper::VersionRefused => {
                    accepted = false;
                    key_field = false;
                }
                Tamper::NoKey => key_field = false,
                Tamper::WrongKeyLength => {
                    public.truncate(65);
                    signature = ecdh_signature(&handshake_key, &public).to_vec();
                }
                Tamper::EmptyReply => {
                    let bare = ControlMessage { r#type: MessageType::SessionReply as i32, ..Default::default() };
                    let mut raw = bare.encode();
                    // A reply envelope whose payload carries only serverVersion.
                    raw.extend_from_slice(&[0x1a, 0x02, 0x08, 0x11]);
                    // Deliver the raw bytes through the association directly.
                    self.assoc.send(now, CHANNEL_CONSOLE_REPLY, &raw).unwrap();
                    return;
                }
                _ => {}
            }
            let reply = SessionReplyPayload {
                server_version: request_version(&self.seen),
                token: 1,
                encrypted_key_accepted: true,
                version_accepted: accepted,
                session_key: SESSION_KEY.to_owned(),
                extended_info: (!accepted).then(|| EventCode {
                    event_code: "version".into(),
                    name: Some("VERSION_NOT_SUPPORTED".into()),
                    description: None,
                }),
                server_version_string: Some("test".into()),
                ecdh_public_key: key_field.then(|| public.clone()),
                ecdh_signature: key_field.then(|| signature.clone()),
            };
            self.send(now, CHANNEL_CONSOLE_REPLY, ControlMessage::session_reply(reply));
            if !key_field || !accepted {
                return;
            }
            let shared = ephemeral.shared_x(&client_public).unwrap();
            let keys = StreamKeys::derive(&shared, &handshake_key);
            // Console's send direction is direction 3, which the client receives.
            self.seen.keys = Some((keys.receive, keys.send));
            // The reply above went out unsealed; everything after is sealed.
            self.assoc.enable_sealing(keys.receive, true);
            self.assoc.enable_verification(keys.send, true, true);
            self.av_crypto = Some(PacketCrypto::new(keys.receive, true));
            self.loss_crypto = Some(PacketCrypto::new(keys.send, true));
            if self.tamper != Tamper::NoStreamInfo {
                let info = StreamInfoPayload {
                    resolution: vec![proto::ResolutionPayload {
                        width: 1280,
                        height: 720,
                        video_header: VIDEO_HEADER.to_vec(),
                    }],
                    audio_header: vec![1, 2, 3, 4],
                    loss_report_interval: Some(200),
                    ..Default::default()
                };
                self.send(now, CHANNEL_CONSOLE_REPLY, ControlMessage::stream_info(info));
            }
        }

        /// Queues one video frame of `slices` as sealed datagrams, with `m`
        /// parity units, skipping the units listed in `drop`.
        fn send_video_frame(&mut self, frame: u16, slices: &[Vec<u8>], m: usize, drop: &[usize]) {
            let coded_len = (slices.iter().map(|s| s.len()).max().unwrap() + 2).next_multiple_of(4);
            let padded: Vec<Vec<u8>> = slices
                .iter()
                .map(|s| {
                    let mut u = ((coded_len - 2 - s.len()) as u16).to_be_bytes().to_vec();
                    u.extend_from_slice(s);
                    u.resize(coded_len, 0);
                    u
                })
                .collect();
            let refs: Vec<&[u8]> = padded.iter().map(Vec::as_slice).collect();
            let parity = fec::encode(&refs, m).unwrap();
            let k = slices.len();
            let units: Vec<Vec<u8>> = padded
                .iter()
                .zip(slices)
                .map(|(p, s)| p[..2 + s.len()].to_vec())
                .chain(parity)
                .collect();
            for (i, unit) in units.iter().enumerate() {
                let index = self.next_packet_index;
                self.next_packet_index = index.wrapping_add(1);
                if drop.contains(&i) {
                    continue;
                }
                let header = AvHeader {
                    media: Media::Video,
                    extended: false,
                    packet_index: index,
                    frame_index: frame,
                    unit_index: i as u16,
                    total_units: (k + m) as u16,
                    parity_units: m as u16,
                    codec: 6,
                    gmac_tag: 0,
                    keystream_offset: 0,
                };
                let offset = self.av_offset;
                self.av_offset += unit.len().next_multiple_of(16) as u64;
                let wire =
                    seal_packet(self.av_crypto.as_mut().unwrap(), &header, &[0, 0, 0], unit, offset).unwrap();
                self.out.push_back(wire);
            }
        }

        fn on_loss_report(&mut self, datagram: &[u8]) {
            let Some(crypto) = self.loss_crypto.as_mut() else { return };
            let class = PacketClass::LossReport;
            if datagram.len() < class.min_len() {
                self.seen.loss_reports_bad += 1;
                return;
            }
            let wire = u32::from_be_bytes(datagram[11..15].try_into().unwrap());
            let offset = self.loss_offsets.extend(wire);
            let mut copy = datagram.to_vec();
            let len = copy.len();
            if crypto.open(&mut copy, class, offset, len..len).is_ok() {
                self.loss_offsets.commit(offset);
                self.seen.loss_reports_ok += 1;
                self.seen.last_loss_report = Some((
                    u16::from_be_bytes([datagram[3], datagram[4]]),
                    u16::from_be_bytes([datagram[5], datagram[6]]),
                ));
            } else {
                self.seen.loss_reports_bad += 1;
            }
        }
    }

    fn request_version(seen: &Seen) -> u32 {
        seen.request.as_ref().map_or(17, |r| r.client_version)
    }

    impl Endpoint for SimConsole {
        fn handle_datagram(&mut self, now: Instant, datagram: &[u8]) {
            match classify(datagram) {
                Some(PacketKind::Control) => {
                    self.assoc.handle_datagram(now, datagram);
                    self.drain(now);
                }
                Some(PacketKind::LossReport) => self.on_loss_report(datagram),
                _ => {}
            }
        }
        fn handle_timeout(&mut self, now: Instant) {
            self.assoc.handle_timeout(now);
        }
        fn poll_timeout(&self) -> Option<Instant> {
            self.assoc.poll_timeout()
        }
        fn poll_transmit(&mut self) -> Option<Vec<u8>> {
            self.out.pop_front().or_else(|| self.assoc.poll_transmit())
        }
    }

    /// Moves datagrams between the two until neither has more to say.
    fn shuttle(session: &mut StreamSession, console: &mut SimConsole, now: Instant) {
        for _ in 0..200 {
            let mut moved = false;
            while let Some(d) = session.poll_transmit() {
                console.handle_datagram(now, &d);
                moved = true;
            }
            while let Some(d) = console.poll_transmit() {
                session.handle_datagram(now, &d);
                moved = true;
            }
            if !moved {
                return;
            }
        }
        panic!("the exchange did not settle");
    }

    fn events(session: &mut StreamSession) -> Vec<StreamEvent> {
        std::iter::from_fn(|| session.poll_event()).collect()
    }

    fn slices() -> Vec<Vec<u8>> {
        vec![
            vec![0, 0, 0, 1, 0x65, 1, 2, 3, 4, 5, 6, 7],
            vec![8, 9, 10, 11, 12, 13, 14, 15, 16, 17],
            vec![18, 19, 20, 21, 22],
        ]
    }

    fn connected(tamper: Tamper, now: Instant) -> (StreamSession, SimConsole) {
        let mut session = StreamSession::with_tag(now, 0x0000_4823, StreamParams::default(), secrets());
        let mut console = SimConsole::new(tamper);
        shuttle(&mut session, &mut console, now);
        (session, console)
    }

    // -- the connect sequence ----------------------------------------------------------

    #[test]
    fn the_full_connect_sequence_agrees_keys_and_goes_live() {
        let now = Instant::now();
        let (mut session, console) = connected(Tamper::None, now);
        assert!(session.is_live());
        assert_eq!(console.assoc.role(), Role::Responder);
        assert_eq!(console.seen.versions_offered, OFFERED_VERSIONS.to_vec());
        assert_eq!(session.protocol_version(), 17);

        let request = console.seen.request.as_ref().unwrap();
        assert_eq!(request.client_version, 17);
        assert_eq!(request.session_key, "InvalidSessionId");
        assert!(request.encrypted_key.is_empty());
        assert_eq!(request.ecdh_public_key.as_ref().unwrap().len(), 133, "P-521 for version 17");
        assert!(console.seen.signature_ok);
        let spec: serde_json::Value = serde_json::from_str(console.seen.launch_spec.as_ref().unwrap()).unwrap();
        assert_eq!(spec["sessionId"], "sessionId4321");

        // Both sides hold matching keys: what one sends the other receives.
        let ours = session.keys().unwrap();
        let (console_send, console_receive) = console.seen.keys.unwrap();
        assert_eq!(ours.receive, console_send);
        assert_eq!(ours.send, console_receive);

        let evs = events(&mut session);
        assert_eq!(evs[0], StreamEvent::KeysAgreed { protocol_version: 17 });
        let StreamEvent::StreamInfo(info) = &evs[1] else { panic!("{evs:?}") };
        assert_eq!(info.resolution[0].video_header, VIDEO_HEADER);
        assert!(console.seen.stream_info_acked, "STREAM_INFO_ACK reached the console, sealed");
        assert_eq!(console.assoc.verify_failures(), 0);
        assert_eq!(session.association().verify_failures(), 0);
    }

    #[test]
    fn the_handshake_key_is_fresh_per_session() {
        let (_, a) = connected(Tamper::None, Instant::now());
        let (_, b) = connected(Tamper::None, Instant::now());
        let key = |c: &SimConsole| launch_spec_handshake_key(c.seen.launch_spec.as_ref().unwrap()).unwrap();
        assert_ne!(key(&a), key(&b));
        assert_ne!(
            a.seen.request.as_ref().unwrap().ecdh_public_key,
            b.seen.request.as_ref().unwrap().ecdh_public_key
        );
    }

    #[test]
    fn a_console_that_never_acks_the_version_gets_the_default() {
        let start = Instant::now();
        let (mut session, console) = connected(Tamper::NoVersionAck, start);
        assert!(console.seen.request.is_none(), "still waiting for the ack");
        let deadline = session.poll_timeout().unwrap();
        assert!(deadline <= start + VERSION_REPLY_TIMEOUT + ms(1));
        let mut console = console;
        session.handle_timeout(start + VERSION_REPLY_TIMEOUT);
        shuttle(&mut session, &mut console, start + VERSION_REPLY_TIMEOUT);
        assert_eq!(console.seen.request.as_ref().unwrap().client_version, DEFAULT_VERSION);
        assert!(session.is_live());
    }

    fn failure(session: &mut StreamSession) -> Error {
        events(session)
            .into_iter()
            .find_map(|e| if let StreamEvent::Failed(e) = e { Some(e) } else { None })
            .expect("the session failed")
    }

    #[test]
    fn a_forged_reply_signature_fails_the_session() {
        let (mut session, _) = connected(Tamper::BadSignature, Instant::now());
        assert!(session.is_closed());
        assert_eq!(failure(&mut session), Error::BadSignature);
        assert!(session.keys().is_none());
    }

    #[test]
    fn a_refused_version_names_the_console_reason() {
        let (mut session, _) = connected(Tamper::VersionRefused, Instant::now());
        match failure(&mut session) {
            Error::Refused(why) => assert!(why.contains("VERSION_NOT_SUPPORTED"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_reply_without_a_key_a_wrong_sized_key_or_required_fields_is_refused() {
        let (mut s, _) = connected(Tamper::NoKey, Instant::now());
        assert!(matches!(failure(&mut s), Error::Refused(_)));
        let (mut s, _) = connected(Tamper::WrongKeyLength, Instant::now());
        assert_eq!(failure(&mut s), Error::BadPublicKey);
        let (mut s, _) = connected(Tamper::EmptyReply, Instant::now());
        assert_eq!(failure(&mut s), Error::BadMessage);
    }

    #[test]
    fn a_missing_stream_info_times_out() {
        let start = Instant::now();
        let (mut session, mut console) = connected(Tamper::NoStreamInfo, start);
        assert!(!session.is_live());
        let t = start + STREAM_INFO_TIMEOUT;
        session.handle_timeout(t);
        shuttle(&mut session, &mut console, t);
        assert!(matches!(failure(&mut session), Error::Timeout(_)));
    }

    // -- the live stream ---------------------------------------------------------------------

    #[test]
    fn a_sealed_video_frame_is_authenticated_decrypted_and_reassembled() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        console.send_video_frame(1, &slices(), 2, &[]);
        shuttle(&mut session, &mut console, now);
        let evs = events(&mut session);
        let Some(StreamEvent::Media(AvEvent::Video { frame_index, keyframe, data })) = evs.first() else {
            panic!("{evs:?}")
        };
        assert_eq!((*frame_index, *keyframe), (1, true));
        assert_eq!(data, &[&VIDEO_HEADER[..], &slices().concat()].concat(), "parameter sets lead the keyframe");
        assert_eq!(session.av().unwrap().auth_failures, 0);
    }

    #[test]
    fn a_frame_missing_units_is_recovered_by_fec_through_the_session() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        console.send_video_frame(2, &slices(), 2, &[0, 2]);
        shuttle(&mut session, &mut console, now);
        let evs = events(&mut session);
        assert!(matches!(&evs[0], StreamEvent::Media(AvEvent::Video { frame_index: 2, .. })), "{evs:?}");
        let StreamEvent::Media(AvEvent::Video { data, .. }) = &evs[0] else { unreachable!() };
        assert_eq!(&data[VIDEO_HEADER.len()..], &slices().concat()[..]);
    }

    #[test]
    fn an_unrecoverable_frame_asks_for_corrupt_frame_and_an_idr() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        console.send_video_frame(3, &slices(), 1, &[0, 1]);
        console.send_video_frame(4, &slices(), 1, &[]);
        shuttle(&mut session, &mut console, now);
        let evs = events(&mut session);
        assert!(evs.contains(&StreamEvent::Media(AvEvent::VideoLoss { first: 3, last: 3 })), "{evs:?}");
        assert_eq!(console.seen.corrupt_frames, vec![(3, 3)]);
        assert_eq!(console.seen.idr_requests, 1);
    }

    #[test]
    fn packets_with_a_bad_tag_are_counted_and_not_delivered() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        console.send_video_frame(5, &slices(), 1, &[]);
        let mut wire: Vec<Vec<u8>> = std::iter::from_fn(|| console.out.pop_front()).collect();
        wire[0][25] ^= 0x40;
        for d in &wire {
            session.handle_datagram(now, d);
        }
        assert_eq!(session.av().unwrap().auth_failures, 1);
        // Three source units sent, one corrupted: parity (1) rebuilds it.
        let evs = events(&mut session);
        assert!(matches!(&evs[0], StreamEvent::Media(AvEvent::Video { frame_index: 5, .. })), "{evs:?}");
    }

    #[test]
    fn heartbeats_are_answered() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        console.send(now, CHANNEL_SESSION, ControlMessage::bare(MessageType::Heartbeat));
        shuttle(&mut session, &mut console, now + ms(10));
        assert_eq!(console.seen.heartbeats_back, 1);
        assert_eq!(session.heartbeats_answered, 1);
    }

    #[test]
    fn unrelated_control_messages_surface_as_events() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        let quality = ControlMessage {
            connection_quality_payload: Some(proto::ConnectionQualityPayload { rtt: Some(0.004), ..Default::default() }),
            ..ControlMessage::bare(MessageType::ConnectionQuality)
        };
        console.send(now, CHANNEL_SESSION, quality.clone());
        shuttle(&mut session, &mut console, now);
        assert_eq!(events(&mut session), vec![StreamEvent::Control(quality)]);
    }

    #[test]
    fn loss_reports_go_out_every_200_ms_sealed_and_carry_the_counts() {
        let start = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, start);
        let _ = events(&mut session);
        // Eleven video packets over three frames, one lost on the wire.
        console.send_video_frame(7, &slices(), 2, &[]);
        console.send_video_frame(8, &slices(), 2, &[1]);
        shuttle(&mut session, &mut console, start);
        assert_eq!(console.seen.loss_reports_ok, 0, "nothing before the interval");
        assert!(session.poll_timeout().unwrap() <= start + LOSS_REPORT_INTERVAL);

        let t1 = start + LOSS_REPORT_INTERVAL;
        session.handle_timeout(t1);
        shuttle(&mut session, &mut console, t1);
        assert_eq!((console.seen.loss_reports_ok, console.seen.loss_reports_bad), (1, 0));
        assert_eq!(console.seen.last_loss_report, Some((9, 1)), "9 packets arrived of 10, one index skipped");
        let t2 = t1 + LOSS_REPORT_INTERVAL;
        session.handle_timeout(t2);
        shuttle(&mut session, &mut console, t2);
        assert_eq!(console.seen.loss_reports_ok, 2);
        assert_eq!(console.seen.last_loss_report, Some((0, 0)), "counts are per interval");
        assert_eq!(session.loss_reports_sent, 2);
    }

    #[test]
    fn a_silent_console_fails_the_session_after_the_idle_timeout() {
        let start = Instant::now();
        let (mut session, _console) = connected(Tamper::None, start);
        let _ = events(&mut session);
        session.handle_timeout(start + IDLE_TIMEOUT - ms(1));
        assert!(session.is_live());
        session.handle_timeout(start + IDLE_TIMEOUT);
        assert!(matches!(failure(&mut session), Error::Timeout(_)));
        assert!(session.is_closed());
    }

    #[test]
    fn disconnect_says_goodbye_and_the_console_s_goodbye_ends_the_session() {
        let now = Instant::now();
        let (mut session, mut console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        console.send(now, CHANNEL_SESSION, ControlMessage::disconnect("bye"));
        shuttle(&mut session, &mut console, now);
        assert_eq!(events(&mut session), vec![StreamEvent::Disconnected("bye".into())]);
        assert!(session.is_closed());

        let (mut session, mut console) = connected(Tamper::None, now);
        session.disconnect(now, "Client Disconnecting");
        shuttle(&mut session, &mut console, now);
        assert_eq!(console.seen.disconnect.as_deref(), Some("Client Disconnecting"));
    }

    #[test]
    fn an_unsealed_control_packet_after_key_agreement_is_dropped() {
        let now = Instant::now();
        let (mut session, _console) = connected(Tamper::None, now);
        let _ = events(&mut session);
        let heartbeat = crate::takion::build_data_first(
            0x00b1_8ccf + 5,
            1,
            true,
            &ControlMessage::bare(MessageType::Heartbeat).encode(),
        )
        .unwrap();
        let forged = crate::takion::Header::control(0x4823).build(&heartbeat);
        session.handle_datagram(now, &forged);
        assert_eq!(session.heartbeats_answered, 0);
        assert_eq!(session.association().verify_failures(), 1);
    }

    // -- the whole thing over real UDP --------------------------------------------------------

    /// The loopback test: a simulated console runs its side of the Takion
    /// handshake and SESSION_REQUEST/REPLY on a real UDP socket; the client
    /// runs on the blocking driver. Both end with matching keys and exchange
    /// sealed packets in both directions.
    #[test]
    fn loopback_over_real_udp_sockets() {
        let client_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let console_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (client_addr, console_addr) = (client_socket.local_addr().unwrap(), console_socket.local_addr().unwrap());

        let report = Arc::new(Mutex::new(None::<Seen>));
        let console_report = Arc::clone(&report);
        let console_thread = std::thread::spawn(move || {
            let mut driver = UdpDriver::from_socket(console_socket, client_addr);
            let mut console = SimConsole::new(Tamper::None);
            let mut sent_frame = false;
            let mut heartbeat_sent = false;
            // Run until the client says goodbye.
            let finished = driver
                .run_until(&mut console, Duration::from_secs(15), |c| {
                    if c.av_crypto.is_some() && !sent_frame {
                        sent_frame = true;
                        c.send_video_frame(1, &slices(), 2, &[1]);
                    }
                    if c.av_crypto.is_some() && !heartbeat_sent {
                        heartbeat_sent = true;
                        c.send(Instant::now(), CHANNEL_SESSION, ControlMessage::bare(MessageType::Heartbeat));
                    }
                    c.seen.disconnect.is_some()
                })
                .unwrap();
            assert!(finished, "the client never said goodbye");
            // Let the final SACKs drain.
            let _ = driver.run_until(&mut console, ms(100), |_| false);
            *console_report.lock().unwrap() = Some(std::mem::take(&mut console.seen));
        });

        let mut driver = UdpDriver::from_socket(client_socket, console_addr);
        let mut session = StreamSession::new(Instant::now(), StreamParams::default(), secrets());
        let mut collected = Vec::new();
        let mut frame_at = None;
        let ok = driver
            .run_until(&mut session, Duration::from_secs(15), |s| {
                collected.extend(events(s));
                if frame_at.is_none() && collected.iter().any(|e| matches!(e, StreamEvent::Media(AvEvent::Video { .. }))) {
                    frame_at = Some(Instant::now());
                }
                // Stay up long enough to answer a heartbeat and send a loss report.
                frame_at.is_some_and(|t| t.elapsed() > ms(500)) && s.heartbeats_answered >= 1 && s.loss_reports_sent >= 1
            })
            .unwrap();
        assert!(ok, "the client did not finish: {collected:?}");

        session.disconnect(Instant::now(), "done");
        driver.flush(&mut session).unwrap();
        console_thread.join().unwrap();
        let seen = report.lock().unwrap().take().unwrap();

        // Keys match, in the right directions.
        let ours = session.keys().unwrap();
        let (console_send, console_receive) = seen.keys.unwrap();
        assert_eq!((ours.receive, ours.send), (console_send, console_receive));
        assert!(seen.signature_ok);
        assert!(seen.stream_info_acked);
        // A sealed packet went each way and opened: video to us, loss reports and heartbeats back.
        let video: Vec<_> =
            collected.iter().filter_map(|e| if let StreamEvent::Media(AvEvent::Video { data, .. }) = e { Some(data) } else { None }).collect();
        assert_eq!(video.len(), 1);
        assert_eq!(&video[0][VIDEO_HEADER.len()..], &slices().concat()[..]);
        assert!(seen.loss_reports_ok >= 1 && seen.loss_reports_bad == 0, "{seen:?}");
        assert!(seen.heartbeats_back >= 1);
        assert_eq!(seen.disconnect.as_deref(), Some("done"));
    }
}
