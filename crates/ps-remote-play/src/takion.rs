//! The Takion transport over UDP: packet framing, the INIT/COOKIE handshake
//! and reliable DATA with SACK and retransmission (spec §3, §8).
//!
//! Takion's reliable layer is SCTP (RFC 4960) carried in UDP, with a 13-byte
//! message header in front. Everything here is sans-IO: [`Association`] is a
//! state machine that is fed datagrams and clock readings and hands back
//! datagrams, events and the time it next wants to run. [`UdpDriver`] is the
//! thin blocking socket loop around any such machine.
//!
//! # Framing (spec §3, §8)
//!
//! One UDP socket carries everything; byte 0 (the *base type*) says what a
//! datagram is. Control traffic (base type `0x00`) is a 13-byte header
//! followed by one SCTP-style chunk:
//!
//! ```text
//! off 0      u8   base type (0 = control)
//! off 1..4   u32  the PEER's verification tag (0 before one is known)
//! off 5..8   u32  GMAC tag      (0 until stream keys exist, §5.5b)
//! off 9..12  u32  keystream offset (0 until stream keys exist)
//! off 13..        chunk: type u8, flags u8, length u16, value
//! ```
//!
//! Chunk types are SCTP's: `DATA 0x00`, `INIT 0x01`, `INIT_ACK 0x02`,
//! `SACK 0x03`, `COOKIE_ECHO 0x0a`, `COOKIE_ACK 0x0b`. All integers are
//! big-endian.
//!
//! # Handshake (spec §8)
//!
//! The client opens actively. Each side picks a random 32-bit tag, which the
//! peer echoes in the header of everything it sends, and which is also that
//! side's first TSN:
//!
//! ```text
//! client -> console  INIT        {tag, a_rwnd 0x19000, 0x64 out, 0x64 in, initial TSN = tag}
//! console -> client  INIT_ACK    {console tag, a_rwnd, streams, TSN, 32-byte cookie}
//! client -> console  COOKIE_ECHO {cookie}
//! console -> client  COOKIE_ACK
//! ```
//!
//! # Reliable DATA (spec §8)
//!
//! A DATA chunk's value is `TSN u32, channel u16, reserved`, then payload. The
//! **first** fragment of a message reserves 3 bytes after the channel (payload
//! at value offset 9), a **continuation** fragment 2 (offset 8); "first" is
//! positional, so the receiver tracks it per channel. Flag bit 0 is SCTP's
//! ending bit. Fragments of one message take consecutive TSNs.
//!
//! # Where the spec leaves things open
//!
//! The wire format is `[V]`; the *timing* is not specified (spec §8.2) and
//! every such value below is a named constant marked **unconfirmed**: the
//! retransmission timeout and its bounds, the handshake retry cadence, the
//! retry limits, the fragment size and the out-of-order window.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::stream::{DirectionKeys, PacketClass, PacketCrypto};
use crate::Error;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// The control message header: base type, verification tag, GMAC tag,
/// keystream offset.
pub const HEADER_LEN: usize = 13;

/// Base type of the control packets that carry the SCTP chunks.
pub const BASE_TYPE_CONTROL: u8 = 0x00;

pub const CHUNK_DATA: u8 = 0x00;
pub const CHUNK_INIT: u8 = 0x01;
pub const CHUNK_INIT_ACK: u8 = 0x02;
pub const CHUNK_SACK: u8 = 0x03;
pub const CHUNK_COOKIE_ECHO: u8 = 0x0a;
pub const CHUNK_COOKIE_ACK: u8 = 0x0b;

/// The advertised receive window, identical from both sides (spec §8 `[W]`).
pub const A_RWND: u32 = 0x0001_9000;
/// Outbound and inbound stream counts in INIT and INIT_ACK (spec §8 `[W]`).
pub const STREAMS: u16 = 0x0064;
/// The INIT_ACK cookie is 0x20 bytes (spec §8 `[W]`).
pub const COOKIE_LEN: usize = 32;
/// DATA flag bit 0: the last fragment of a message.
pub const DATA_FLAG_ENDING: u8 = 0x01;

/// Channel ids (spec §8 `[W]`): the client uses 0x15 for the version
/// exchange, 1 for session/control, 8 for the bandwidth probe; the console
/// replies on channel 0.
pub const CHANNEL_CONSOLE_REPLY: u16 = 0x0000;
pub const CHANNEL_SESSION: u16 = 0x0001;
pub const CHANNEL_BANDWIDTH_PROBE: u16 = 0x0008;
/// The channel STREAM_INFO_ACK goes out on. The spec does not name it;
/// 9 is what the vendor client uses. **Unconfirmed in the spec.**
pub const CHANNEL_STREAM_INFO: u16 = 0x0009;
pub const CHANNEL_PROTOCOL_VERSION: u16 = 0x0015;

const INIT_LEN: usize = 20;
const INIT_ACK_LEN: usize = 20 + COOKIE_LEN;
const COOKIE_ECHO_LEN: usize = 4 + COOKIE_LEN;
const COOKIE_ACK_LEN: usize = 4;
const SACK_FIXED_LEN: usize = 16;
/// Value offset of the payload in a first fragment (TSN 4, channel 2, 3
/// reserved) and in a continuation (TSN 4, channel 2, 2 reserved).
const FIRST_PREFIX: usize = 9;
const CONTINUATION_PREFIX: usize = 8;

/// Payload bytes per DATA chunk. **Unconfirmed**: chosen to keep a datagram
/// well inside a 1400-byte path MTU.
pub const MAX_PAYLOAD_PER_CHUNK: usize = 1000;
/// The largest message sent or reassembled. **Unconfirmed**; a bound against
/// hostile growth.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// How far ahead of the next expected TSN a DATA chunk is buffered. Anything
/// further is dropped unacknowledged. **Unconfirmed.**
pub const RECV_WINDOW: u32 = 256;

/// First retransmission timeout, before any round trip is measured.
/// **Unconfirmed** (spec §8.2 leaves timing open).
pub const INITIAL_RTO: Duration = Duration::from_millis(300);
/// Bounds on the computed retransmission timeout. **Unconfirmed.**
pub const MIN_RTO: Duration = Duration::from_millis(100);
pub const MAX_RTO: Duration = Duration::from_secs(3);
/// A chunk retransmitted this many times without an acknowledgement ends the
/// association. **Unconfirmed.**
pub const MAX_RETRANSMITS: u32 = 8;
/// Fast retransmit after this many SACKs report later TSNs received while a
/// chunk is still missing (SCTP's rule, RFC 4960 §7.2.4).
pub const FAST_RETRANSMIT_MISSES: u32 = 3;
/// Handshake retry cadence and attempts per phase. **Unconfirmed.**
pub const HANDSHAKE_RETRY: Duration = Duration::from_millis(500);
pub const HANDSHAKE_ATTEMPTS: u32 = 10;

// ---------------------------------------------------------------------------
// Packet classification
// ---------------------------------------------------------------------------

/// What a datagram is, from its base type (spec §3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    /// `0x00`, `0x08`: Takion control; reliable chunks.
    Control,
    /// `0x01`, `0x06`: controller input.
    Input,
    /// `0x02`, `0x03`: video and audio (`0x12` is video with the extended
    /// header bit set).
    Av,
    /// `0x04`: handshake-class message with no GMAC.
    Handshake,
    /// `0x05`: loss report.
    LossReport,
    /// Anything else (`0x07`, `0x09`, `0x0a`, `0x0b`, `0x0c`, ...).
    Other(u8),
}

/// Classifies a datagram by `byte0 & 0x0f`; `None` for an empty one.
pub fn classify(datagram: &[u8]) -> Option<PacketKind> {
    Some(match datagram.first()? & 0x0f {
        0x00 | 0x08 => PacketKind::Control,
        0x01 | 0x06 => PacketKind::Input,
        0x02 | 0x03 => PacketKind::Av,
        0x04 => PacketKind::Handshake,
        0x05 => PacketKind::LossReport,
        other => PacketKind::Other(other),
    })
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// The 13-byte control header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub base_type: u8,
    /// The verification tag of the *receiver* of this packet.
    pub verification_tag: u32,
    pub gmac_tag: u32,
    pub keystream_offset: u32,
}

impl Header {
    /// A control header addressed to the peer holding `verification_tag`.
    pub fn control(verification_tag: u32) -> Self {
        Self { base_type: BASE_TYPE_CONTROL, verification_tag, ..Default::default() }
    }

    /// The header followed by `chunk`.
    pub fn build(&self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + chunk.len());
        out.push(self.base_type);
        out.extend_from_slice(&self.verification_tag.to_be_bytes());
        out.extend_from_slice(&self.gmac_tag.to_be_bytes());
        out.extend_from_slice(&self.keystream_offset.to_be_bytes());
        out.extend_from_slice(chunk);
        out
    }

    /// The header and the bytes after it; `None` if shorter than the header.
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8])> {
        let h = data.get(..HEADER_LEN)?;
        Some((
            Self {
                base_type: h[0],
                verification_tag: be32(&h[1..]),
                gmac_tag: be32(&h[5..]),
                keystream_offset: be32(&h[9..]),
            },
            &data[HEADER_LEN..],
        ))
    }
}

// ---------------------------------------------------------------------------
// Chunks
// ---------------------------------------------------------------------------

fn chunk_header(kind: u8, flags: u8, length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&(length as u16).to_be_bytes());
    out
}

/// INIT and INIT_ACK share their first 16 value bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitParams {
    /// The sender's verification tag.
    pub tag: u32,
    pub a_rwnd: u32,
    pub out_streams: u16,
    pub in_streams: u16,
    /// The first TSN the sender will use; equal to its tag on the wire.
    pub initial_tsn: u32,
}

impl InitParams {
    /// The parameters both sides send: window, streams and TSN = tag.
    pub fn for_tag(tag: u32) -> Self {
        Self { tag, a_rwnd: A_RWND, out_streams: STREAMS, in_streams: STREAMS, initial_tsn: tag }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.tag.to_be_bytes());
        out.extend_from_slice(&self.a_rwnd.to_be_bytes());
        out.extend_from_slice(&self.out_streams.to_be_bytes());
        out.extend_from_slice(&self.in_streams.to_be_bytes());
        out.extend_from_slice(&self.initial_tsn.to_be_bytes());
    }

    fn read(value: &[u8]) -> Self {
        Self {
            tag: be32(value),
            a_rwnd: be32(&value[4..]),
            out_streams: be16(&value[8..]),
            in_streams: be16(&value[10..]),
            initial_tsn: be32(&value[12..]),
        }
    }
}

/// The 20-byte INIT chunk.
pub fn build_init(params: &InitParams) -> Vec<u8> {
    let mut c = chunk_header(CHUNK_INIT, 0, INIT_LEN);
    params.write(&mut c);
    c
}

/// The 52-byte INIT_ACK chunk.
pub fn build_init_ack(params: &InitParams, cookie: &[u8; COOKIE_LEN]) -> Vec<u8> {
    let mut c = chunk_header(CHUNK_INIT_ACK, 0, INIT_ACK_LEN);
    params.write(&mut c);
    c.extend_from_slice(cookie);
    c
}

pub fn build_cookie_echo(cookie: &[u8; COOKIE_LEN]) -> Vec<u8> {
    let mut c = chunk_header(CHUNK_COOKIE_ECHO, 0, COOKIE_ECHO_LEN);
    c.extend_from_slice(cookie);
    c
}

pub fn build_cookie_ack() -> Vec<u8> {
    chunk_header(CHUNK_COOKIE_ACK, 0, COOKIE_ACK_LEN)
}

/// A SACK: cumulative TSN, window, gap-ack blocks as `(start, end)` TSN
/// offsets from the cumulative ack (both inclusive), and duplicate TSNs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sack {
    pub cumulative_tsn_ack: u32,
    pub a_rwnd: u32,
    pub gaps: Vec<(u16, u16)>,
    pub duplicates: Vec<u32>,
}

impl Sack {
    pub fn build(&self) -> Vec<u8> {
        let len = SACK_FIXED_LEN + 4 * self.gaps.len() + 4 * self.duplicates.len();
        let mut c = chunk_header(CHUNK_SACK, 0, len);
        c.extend_from_slice(&self.cumulative_tsn_ack.to_be_bytes());
        c.extend_from_slice(&self.a_rwnd.to_be_bytes());
        c.extend_from_slice(&(self.gaps.len() as u16).to_be_bytes());
        c.extend_from_slice(&(self.duplicates.len() as u16).to_be_bytes());
        for (start, end) in &self.gaps {
            c.extend_from_slice(&start.to_be_bytes());
            c.extend_from_slice(&end.to_be_bytes());
        }
        for dup in &self.duplicates {
            c.extend_from_slice(&dup.to_be_bytes());
        }
        c
    }

    /// Parses a SACK chunk whose declared length covers its blocks exactly.
    pub fn parse(chunk: &[u8]) -> Option<Self> {
        if chunk.len() < SACK_FIXED_LEN || chunk[0] != CHUNK_SACK {
            return None;
        }
        let (gaps, dups) = (usize::from(be16(&chunk[12..])), usize::from(be16(&chunk[14..])));
        let expected = SACK_FIXED_LEN + 4 * gaps + 4 * dups;
        if usize::from(be16(&chunk[2..])) != expected || chunk.len() < expected {
            return None;
        }
        let gap_at = |i: usize| (be16(&chunk[SACK_FIXED_LEN + 4 * i..]), be16(&chunk[SACK_FIXED_LEN + 4 * i + 2..]));
        let dup_base = SACK_FIXED_LEN + 4 * gaps;
        Some(Self {
            cumulative_tsn_ack: be32(&chunk[4..]),
            a_rwnd: be32(&chunk[8..]),
            gaps: (0..gaps).map(gap_at).collect(),
            duplicates: (0..dups).map(|i| be32(&chunk[dup_base + 4 * i..])).collect(),
        })
    }
}

/// A parsed DATA chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Data<'a> {
    pub tsn: u32,
    pub channel: u16,
    pub ending: bool,
    pub payload: &'a [u8],
}

fn build_data(prefix: usize, tsn: u32, channel: u16, ending: bool, payload: &[u8]) -> Result<Vec<u8>, Error> {
    let total = 4 + prefix + payload.len();
    if total > usize::from(u16::MAX) {
        return Err(Error::TooLarge);
    }
    let mut c = chunk_header(CHUNK_DATA, if ending { DATA_FLAG_ENDING } else { 0 }, total);
    c.extend_from_slice(&tsn.to_be_bytes());
    // The channel sits at the same offset in both fragment shapes; only the
    // reserved run after it differs.
    c.extend_from_slice(&channel.to_be_bytes());
    c.resize(4 + prefix, 0);
    c.extend_from_slice(payload);
    Ok(c)
}

/// A first (or only) fragment: payload at value offset 9.
pub fn build_data_first(tsn: u32, channel: u16, ending: bool, payload: &[u8]) -> Result<Vec<u8>, Error> {
    build_data(FIRST_PREFIX, tsn, channel, ending, payload)
}

/// A continuation fragment: payload at value offset 8. `channel` must be the
/// first fragment's.
pub fn build_data_continuation(tsn: u32, channel: u16, ending: bool, payload: &[u8]) -> Result<Vec<u8>, Error> {
    build_data(CONTINUATION_PREFIX, tsn, channel, ending, payload)
}

/// TSN and channel of a DATA chunk, which sit at the same place in both
/// fragment shapes; `None` if the chunk is too short or not DATA.
pub fn peek_data(chunk: &[u8]) -> Option<(u32, u16)> {
    (chunk.len() >= 10 && chunk[0] == CHUNK_DATA).then(|| (be32(&chunk[4..]), be16(&chunk[8..])))
}

fn parse_data(chunk: &[u8], prefix: usize) -> Option<Data<'_>> {
    if chunk.len() < 4 + prefix || chunk[0] != CHUNK_DATA {
        return None;
    }
    let length = usize::from(be16(&chunk[2..]));
    if length < 4 + prefix || length > chunk.len() {
        return None;
    }
    Some(Data {
        tsn: be32(&chunk[4..]),
        channel: be16(&chunk[8..]),
        ending: chunk[1] & DATA_FLAG_ENDING != 0,
        payload: &chunk[4 + prefix..length],
    })
}

/// Parses a first fragment. Which fragment is first is not on the wire: the
/// receiver decides from its reassembly state, hence two parsers.
pub fn parse_data_first(chunk: &[u8]) -> Option<Data<'_>> {
    parse_data(chunk, FIRST_PREFIX)
}

pub fn parse_data_continuation(chunk: &[u8]) -> Option<Data<'_>> {
    parse_data(chunk, CONTINUATION_PREFIX)
}

fn parse_init_params(chunk: &[u8], kind: u8, min_len: usize) -> Option<InitParams> {
    if chunk.len() < min_len || chunk[0] != kind || usize::from(be16(&chunk[2..])) < min_len {
        return None;
    }
    Some(InitParams::read(&chunk[4..]))
}

pub fn parse_init(chunk: &[u8]) -> Option<InitParams> {
    parse_init_params(chunk, CHUNK_INIT, INIT_LEN)
}

pub fn parse_init_ack(chunk: &[u8]) -> Option<(InitParams, [u8; COOKIE_LEN])> {
    let params = parse_init_params(chunk, CHUNK_INIT_ACK, INIT_ACK_LEN)?;
    Some((params, chunk[20..20 + COOKIE_LEN].try_into().expect("length checked")))
}

pub fn parse_cookie_echo(chunk: &[u8]) -> Option<[u8; COOKIE_LEN]> {
    (chunk.len() >= COOKIE_ECHO_LEN && chunk[0] == CHUNK_COOKIE_ECHO)
        .then(|| chunk[4..4 + COOKIE_LEN].try_into().expect("length checked"))
}

pub fn is_cookie_ack(chunk: &[u8]) -> bool {
    chunk.len() >= COOKIE_ACK_LEN && chunk[0] == CHUNK_COOKIE_ACK
}

// ---------------------------------------------------------------------------
// Keystream offsets and sealing
// ---------------------------------------------------------------------------

/// Extends the 32-bit keystream offset on the wire to the 64-bit position the
/// nonce and the GMAC key window are computed from (spec §3: a rollover
/// counter). The offset is a byte count, so a busy stream passes 2³² in well
/// under an hour. The extension picks the 64-bit value nearest the highest
/// one seen; call [`commit`](Self::commit) only for authenticated packets.
#[derive(Clone, Copy, Debug, Default)]
pub struct OffsetTracker {
    high: u64,
}

impl OffsetTracker {
    pub fn extend(&self, wire: u32) -> u64 {
        const WRAP: u64 = 1 << 32;
        let mut value = (self.high & !(WRAP - 1)) | u64::from(wire);
        if value + WRAP / 2 < self.high {
            value += WRAP;
        } else if value >= WRAP && value > self.high + WRAP / 2 {
            value -= WRAP;
        }
        value
    }

    pub fn commit(&mut self, value: u64) {
        self.high = self.high.max(value);
    }
}

/// The send direction's sealer. One keystream-offset counter is shared by
/// every sealed packet class (control DATA and SACK, loss reports, input): a
/// byte count that each packet advances by its length rounded up to 16. A
/// second counter would repeat a position, and a repeated position is a
/// repeated GMAC nonce under one key.
pub struct Sealer {
    crypto: PacketCrypto,
    next_offset: u64,
}

impl Sealer {
    pub fn new(keys: DirectionKeys, encrypt_payload: bool) -> Self {
        Self { crypto: PacketCrypto::new(keys, encrypt_payload), next_offset: 0 }
    }

    /// The offset the next sealed packet will take.
    pub fn next_offset(&self) -> u64 {
        self.next_offset
    }

    /// Reserves a position, writes its low 32 bits where `class` keeps them,
    /// encrypts `packet[payload]` and writes the tag. Control and loss
    /// reports carry no encrypted payload: pass an empty range.
    pub fn seal(&mut self, packet: &mut [u8], class: PacketClass, payload: Range<usize>) -> Result<(), Error> {
        if packet.len() < class.min_len() {
            return Err(Error::Truncated);
        }
        let offset = self.next_offset;
        let at = class.offset_at();
        packet[at..at + 4].copy_from_slice(&(offset as u32).to_be_bytes());
        self.crypto.seal(packet, class, offset, payload)?;
        self.next_offset += packet.len().next_multiple_of(16) as u64;
        Ok(())
    }
}

struct Verifier {
    crypto: PacketCrypto,
    tracker: OffsetTracker,
    enforce: bool,
}

// ---------------------------------------------------------------------------
// The association
// ---------------------------------------------------------------------------

/// Which end of the handshake this association plays. The client is always
/// the [`Initiator`](Role::Initiator); the [`Responder`](Role::Responder)
/// exists to stand in for a console in tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Initiator,
    Responder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// A responder waiting for an INIT.
    Listening,
    InitSent,
    /// A responder that has answered an INIT, waiting for COOKIE_ECHO.
    InitAckSent,
    CookieEchoSent,
    Established,
    Closed,
}

/// A complete reliable message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub channel: u16,
    pub payload: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The handshake finished.
    Established,
    /// A reliable message arrived whole.
    Message(Message),
    /// The association ended; nothing more will be sent or delivered.
    Closed(Error),
}

/// One DATA chunk awaiting acknowledgement.
struct Outbound {
    tsn: u32,
    /// Unsealed until first transmitted, sealed bytes after.
    packet: Vec<u8>,
    /// Chunk size counted against the peer's window.
    size: usize,
    sent: bool,
    first_sent: Instant,
    last_sent: Instant,
    retransmits: u32,
    /// Reported received above a gap by a SACK; not retransmitted.
    gap_acked: bool,
    misses: u32,
}

/// RFC 1982 serial comparison: `a <= b` across a TSN wrap.
fn tsn_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

/// Takion's reliable transport as a sans-IO state machine.
///
/// The host owns the socket and the clock. It feeds every datagram whose
/// [`classify`] is [`PacketKind::Control`] to [`handle_datagram`], calls
/// [`handle_timeout`] at or after [`poll_timeout`], sends whatever
/// [`poll_transmit`] returns and drains [`poll_event`].
///
/// [`handle_datagram`]: Association::handle_datagram
/// [`handle_timeout`]: Association::handle_timeout
/// [`poll_timeout`]: Association::poll_timeout
/// [`poll_transmit`]: Association::poll_transmit
/// [`poll_event`]: Association::poll_event
pub struct Association {
    role: Role,
    state: State,
    local_tag: u32,
    peer_tag: u32,
    cookie: [u8; COOKIE_LEN],
    peer_rwnd: u32,
    handshake_attempts: u32,
    handshake_deadline: Option<Instant>,

    next_send_tsn: u32,
    unacked: VecDeque<Outbound>,
    /// Chunks assigned a TSN but not yet inside the peer's window.
    backlog: VecDeque<(u32, Vec<u8>)>,

    expected_tsn: u32,
    /// DATA chunks received ahead of `expected_tsn`, raw, by TSN.
    out_of_order: HashMap<u32, Vec<u8>>,
    partial: HashMap<u16, Vec<u8>>,
    duplicates: Vec<u32>,
    sack_due: bool,

    outbox: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,

    srtt: Option<Duration>,
    rttvar: Duration,
    rto: Duration,
    rtt_samples: u64,

    sealer: Option<Sealer>,
    verifier: Option<Verifier>,
    verify_failures: u64,
}

impl Association {
    /// Starts an active open: queues the INIT. `local_tag` must come from a
    /// CSPRNG; zero is replaced by one (zero means "no tag yet").
    pub fn connect(local_tag: u32) -> Self {
        let mut a = Self::new(Role::Initiator, local_tag);
        a.state = State::InitSent;
        a.queue_handshake(Instant::now());
        a
    }

    /// Like [`connect`](Self::connect), but the first INIT's retry clock
    /// starts at `now`.
    pub fn connect_at(local_tag: u32, now: Instant) -> Self {
        let mut a = Self::new(Role::Initiator, local_tag);
        a.state = State::InitSent;
        a.queue_handshake(now);
        a
    }

    /// A passive end that answers an INIT with `cookie`, for tests.
    pub fn listen(local_tag: u32, cookie: [u8; COOKIE_LEN]) -> Self {
        let mut a = Self::new(Role::Responder, local_tag);
        a.state = State::Listening;
        a.cookie = cookie;
        a
    }

    fn new(role: Role, local_tag: u32) -> Self {
        let tag = local_tag.max(1);
        Self {
            role,
            state: State::Closed,
            local_tag: tag,
            peer_tag: 0,
            cookie: [0; COOKIE_LEN],
            peer_rwnd: A_RWND,
            handshake_attempts: 0,
            handshake_deadline: None,
            next_send_tsn: tag,
            unacked: VecDeque::new(),
            backlog: VecDeque::new(),
            expected_tsn: 0,
            out_of_order: HashMap::new(),
            partial: HashMap::new(),
            duplicates: Vec::new(),
            sack_due: false,
            outbox: VecDeque::new(),
            events: VecDeque::new(),
            srtt: None,
            rttvar: Duration::ZERO,
            rto: INITIAL_RTO,
            rtt_samples: 0,
            sealer: None,
            verifier: None,
            verify_failures: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn is_established(&self) -> bool {
        self.state == State::Established
    }

    pub fn local_tag(&self) -> u32 {
        self.local_tag
    }

    pub fn peer_tag(&self) -> u32 {
        self.peer_tag
    }

    /// DATA chunks sent and not yet acknowledged (or still waiting for window).
    pub fn unacked_count(&self) -> usize {
        self.unacked.len() + self.backlog.len()
    }

    /// The current retransmission timeout.
    pub fn rto(&self) -> Duration {
        self.rto
    }

    /// The smoothed round trip and the number of samples behind it.
    pub fn round_trip(&self) -> (Option<Duration>, u64) {
        (self.srtt, self.rtt_samples)
    }

    /// Incoming control packets that failed GMAC verification.
    pub fn verify_failures(&self) -> u64 {
        self.verify_failures
    }

    // -- sealing --------------------------------------------------------------

    /// Seals everything sent from now on, SACKs included: forgetting SACKs
    /// makes the console drop the session over an unacknowledged STREAM_INFO.
    /// Call right after key agreement, before the next [`poll_transmit`].
    ///
    /// [`poll_transmit`]: Association::poll_transmit
    pub fn enable_sealing(&mut self, keys: DirectionKeys, encrypt_payload: bool) {
        self.sealer = Some(Sealer::new(keys, encrypt_payload));
    }

    /// Authenticates incoming control packets from now on (spec §5.5b: tag
    /// over the packet with tag and keystream offset zeroed). With `enforce`
    /// false failures are counted and the packet is delivered anyway.
    pub fn enable_verification(&mut self, keys: DirectionKeys, encrypt_payload: bool, enforce: bool) {
        self.verifier = Some(Verifier {
            crypto: PacketCrypto::new(keys, encrypt_payload),
            tracker: OffsetTracker::default(),
            enforce,
        });
        self.verify_failures = 0;
    }

    /// Seals a packet that does not travel in a DATA chunk (a loss report or
    /// input), spending the same keystream-offset counter as control.
    pub fn seal_packet(&mut self, packet: &mut [u8], class: PacketClass, payload: Range<usize>) -> Result<(), Error> {
        self.sealer.as_mut().ok_or(Error::NotEstablished)?.seal(packet, class, payload)
    }

    /// The keystream offset the next sealed packet takes, if sealing is on.
    pub fn sealer_offset(&self) -> Option<u64> {
        self.sealer.as_ref().map(Sealer::next_offset)
    }

    // -- output ----------------------------------------------------------------

    /// The next datagram to send, if any. A SACK owed to the peer is built
    /// here, from the receive state as it is now and sealed with the keys
    /// current now, so one sent right after key agreement is sealed.
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        if self.sack_due && self.state == State::Established {
            self.sack_due = false;
            let sack = self.build_sack();
            let mut packet = Header::control(self.peer_tag).build(&sack.build());
            if let Some(sealer) = self.sealer.as_mut() {
                // A SACK is always long enough for the control fields.
                let len = packet.len();
                let _ = sealer.seal(&mut packet, PacketClass::Control, len..len);
            }
            return Some(packet);
        }
        self.outbox.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// When [`handle_timeout`](Self::handle_timeout) next has work.
    pub fn poll_timeout(&self) -> Option<Instant> {
        match self.state {
            State::InitSent | State::CookieEchoSent => self.handshake_deadline,
            State::Established => self
                .unacked
                .iter()
                .filter(|u| u.sent && !u.gap_acked)
                .map(|u| u.last_sent + self.backed_off_rto(u.retransmits))
                .min(),
            _ => None,
        }
    }

    fn backed_off_rto(&self, retransmits: u32) -> Duration {
        (self.rto * 2u32.saturating_pow(retransmits.min(10))).min(MAX_RTO)
    }

    // -- handshake ---------------------------------------------------------------

    fn queue_handshake(&mut self, now: Instant) {
        let packet = match self.state {
            State::InitSent => Header::control(0).build(&build_init(&InitParams::for_tag(self.local_tag))),
            State::CookieEchoSent => Header::control(self.peer_tag).build(&build_cookie_echo(&self.cookie)),
            _ => return,
        };
        self.handshake_attempts += 1;
        self.handshake_deadline = Some(now + HANDSHAKE_RETRY);
        self.outbox.push_back(packet);
    }

    fn close(&mut self, error: Error) {
        if self.state != State::Closed {
            self.state = State::Closed;
            self.handshake_deadline = None;
            self.events.push_back(Event::Closed(error));
        }
    }

    fn establish(&mut self) {
        self.state = State::Established;
        self.handshake_deadline = None;
        self.events.push_back(Event::Established);
    }

    // -- sending ---------------------------------------------------------------

    /// Sends `payload` reliably on `channel`, fragmenting at
    /// [`MAX_PAYLOAD_PER_CHUNK`]. Every fragment takes its TSN at once, so a
    /// message is never half queued; fragments leave as the peer's window
    /// allows.
    pub fn send(&mut self, now: Instant, channel: u16, payload: &[u8]) -> Result<(), Error> {
        if self.state != State::Established {
            return Err(Error::NotEstablished);
        }
        if payload.len() > MAX_MESSAGE {
            return Err(Error::TooLarge);
        }
        let pieces: Vec<&[u8]> =
            if payload.is_empty() { vec![&[][..]] } else { payload.chunks(MAX_PAYLOAD_PER_CHUNK).collect() };
        let last = pieces.len() - 1;
        for (i, piece) in pieces.into_iter().enumerate() {
            let tsn = self.next_send_tsn;
            let chunk = if i == 0 {
                build_data_first(tsn, channel, i == last, piece)?
            } else {
                build_data_continuation(tsn, channel, i == last, piece)?
            };
            self.backlog.push_back((tsn, Header::control(self.peer_tag).build(&chunk)));
            self.next_send_tsn = tsn.wrapping_add(1);
        }
        self.fill_window(now);
        Ok(())
    }

    fn in_flight(&self) -> usize {
        self.unacked.iter().filter(|u| u.sent && !u.gap_acked).map(|u| u.size).sum()
    }

    /// Moves backlogged chunks onto the wire while the peer's window has room
    /// (one chunk is always allowed, so a tiny window cannot stall us).
    fn fill_window(&mut self, now: Instant) {
        while let Some((_, packet)) = self.backlog.front() {
            let size = packet.len();
            let in_flight = self.in_flight();
            if in_flight != 0 && in_flight + size > self.peer_rwnd as usize {
                break;
            }
            let (tsn, mut packet) = self.backlog.pop_front().expect("front checked");
            if let Some(sealer) = self.sealer.as_mut() {
                let len = packet.len();
                let _ = sealer.seal(&mut packet, PacketClass::Control, len..len);
            }
            self.outbox.push_back(packet.clone());
            self.unacked.push_back(Outbound {
                tsn,
                packet,
                size,
                sent: true,
                first_sent: now,
                last_sent: now,
                retransmits: 0,
                gap_acked: false,
                misses: 0,
            });
        }
    }

    // -- timers ------------------------------------------------------------------

    /// Handshake retries and DATA retransmission, at or after
    /// [`poll_timeout`](Self::poll_timeout). Each chunk waits the current RTO
    /// doubled once per retransmission it has already had.
    pub fn handle_timeout(&mut self, now: Instant) {
        match self.state {
            State::InitSent | State::CookieEchoSent => {
                if self.handshake_deadline.is_some_and(|d| now >= d) {
                    if self.handshake_attempts < HANDSHAKE_ATTEMPTS {
                        self.queue_handshake(now);
                    } else {
                        self.close(Error::Timeout("the console did not answer the Takion handshake"));
                    }
                }
            }
            State::Established => {
                let rto = self.rto;
                let mut resend = Vec::new();
                let mut dead = false;
                for (i, u) in self.unacked.iter().enumerate() {
                    if !u.sent || u.gap_acked {
                        continue;
                    }
                    let due = u.last_sent + (rto * 2u32.saturating_pow(u.retransmits.min(10))).min(MAX_RTO);
                    if now >= due {
                        if u.retransmits >= MAX_RETRANSMITS {
                            dead = true;
                        } else {
                            resend.push(i);
                        }
                    }
                }
                if dead {
                    self.close(Error::Timeout("the console stopped acknowledging"));
                    return;
                }
                for i in resend {
                    self.retransmit(i, now);
                }
            }
            _ => {}
        }
    }

    /// Resends chunk `index` (the stored, already sealed bytes: its keystream
    /// offset stays its own).
    fn retransmit(&mut self, index: usize, now: Instant) {
        let u = &mut self.unacked[index];
        self.outbox.push_back(u.packet.clone());
        u.last_sent = now;
        u.retransmits += 1;
        u.misses = 0;
    }

    // -- receiving ---------------------------------------------------------------

    /// Feeds one datagram. Datagrams that are not Takion control, are
    /// addressed to another association or fail verification are ignored.
    pub fn handle_datagram(&mut self, now: Instant, datagram: &[u8]) {
        if classify(datagram) != Some(PacketKind::Control) || self.state == State::Closed {
            return;
        }
        let Some((header, chunk)) = Header::parse(datagram) else { return };
        let Some(&kind) = chunk.first() else { return };
        match (self.state, kind) {
            (State::Listening, CHUNK_INIT) if header.verification_tag == 0 => self.on_init(chunk),
            (State::InitAckSent, CHUNK_INIT) if header.verification_tag == 0 => self.on_init(chunk),
            (State::InitAckSent, CHUNK_COOKIE_ECHO) if header.verification_tag == self.local_tag => {
                if parse_cookie_echo(chunk) == Some(self.cookie) {
                    self.outbox.push_back(Header::control(self.peer_tag).build(&build_cookie_ack()));
                    self.establish();
                }
            }
            (State::InitSent, CHUNK_INIT_ACK) if header.verification_tag == self.local_tag => {
                if let Some((params, cookie)) = parse_init_ack(chunk) {
                    self.peer_tag = params.tag;
                    self.peer_rwnd = params.a_rwnd;
                    self.expected_tsn = params.initial_tsn;
                    self.cookie = cookie;
                    self.state = State::CookieEchoSent;
                    self.handshake_attempts = 0;
                    self.queue_handshake(now);
                }
            }
            (State::CookieEchoSent, CHUNK_COOKIE_ACK) if header.verification_tag == self.local_tag => {
                if is_cookie_ack(chunk) {
                    self.establish();
                }
            }
            // DATA or a SACK from the peer proves the COOKIE_ACK was lost.
            (State::CookieEchoSent, CHUNK_DATA | CHUNK_SACK) if header.verification_tag == self.local_tag => {
                self.establish();
                self.on_established(now, datagram, chunk);
            }
            // The initiator's COOKIE_ECHO retry after our COOKIE_ACK was lost.
            (State::Established, CHUNK_COOKIE_ECHO)
                if self.role == Role::Responder && header.verification_tag == self.local_tag =>
            {
                if parse_cookie_echo(chunk) == Some(self.cookie) {
                    self.outbox.push_back(Header::control(self.peer_tag).build(&build_cookie_ack()));
                }
            }
            (State::Established, _) if header.verification_tag == self.local_tag => {
                self.on_established(now, datagram, chunk);
            }
            _ => {}
        }
    }

    fn on_init(&mut self, chunk: &[u8]) {
        let Some(params) = parse_init(chunk) else { return };
        if self.state == State::InitAckSent && params.tag != self.peer_tag {
            return; // a different peer: this association is already spoken for
        }
        self.peer_tag = params.tag;
        self.peer_rwnd = params.a_rwnd;
        self.expected_tsn = params.initial_tsn;
        self.state = State::InitAckSent;
        let ack = build_init_ack(&InitParams::for_tag(self.local_tag), &self.cookie);
        self.outbox.push_back(Header::control(self.peer_tag).build(&ack));
    }

    /// Verifies (when armed) and dispatches a packet of an established
    /// association.
    fn on_established(&mut self, now: Instant, datagram: &[u8], chunk: &[u8]) {
        if let Some(v) = self.verifier.as_mut() {
            let mut copy = datagram.to_vec();
            let wire = be32(&copy[9..13]);
            let offset = v.tracker.extend(wire);
            let len = copy.len();
            if v.crypto.open(&mut copy, PacketClass::Control, offset, len..len).is_ok() {
                v.tracker.commit(offset);
            } else {
                self.verify_failures += 1;
                if v.enforce {
                    return;
                }
            }
        }
        match chunk[0] {
            CHUNK_SACK => {
                if let Some(sack) = Sack::parse(chunk) {
                    self.on_sack(now, &sack);
                }
            }
            CHUNK_DATA => self.on_data(chunk),
            _ => {} // an unrecognised chunk: ignored rather than guessed at
        }
    }

    // -- SACK processing (sender side) ----------------------------------------

    fn sample_rtt(&mut self, sample: Duration) {
        // RFC 6298.
        match self.srtt {
            None => {
                self.srtt = Some(sample);
                self.rttvar = sample / 2;
            }
            Some(srtt) => {
                let delta = if srtt > sample { srtt - sample } else { sample - srtt };
                self.rttvar = self.rttvar.mul_f64(0.75) + delta.mul_f64(0.25);
                self.srtt = Some(srtt.mul_f64(0.875) + sample.mul_f64(0.125));
            }
        }
        self.rtt_samples += 1;
        let srtt = self.srtt.expect("just set");
        self.rto = (srtt + (self.rttvar * 4).max(Duration::from_millis(10))).clamp(MIN_RTO, MAX_RTO);
    }

    fn on_sack(&mut self, now: Instant, sack: &Sack) {
        // A cumulative ack beyond anything we sent is bogus.
        let newest_sent = self.next_send_tsn.wrapping_sub(1 + self.backlog.len() as u32);
        if !tsn_le(sack.cumulative_tsn_ack, newest_sent) {
            return;
        }
        self.peer_rwnd = sack.a_rwnd;

        // Cumulative part: everything up to the ack leaves the queue. Karn:
        // a retransmitted chunk gives no round-trip sample.
        let mut samples = Vec::new();
        self.unacked.retain(|u| {
            if tsn_le(u.tsn, sack.cumulative_tsn_ack) {
                if u.retransmits == 0 {
                    samples.push(now.saturating_duration_since(u.first_sent));
                }
                false
            } else {
                true
            }
        });
        for s in samples {
            self.sample_rtt(s);
        }

        // Gap blocks: received above a hole, so not to be retransmitted
        // (RFC 4960 §3.3.4 offsets count from the cumulative ack).
        let mut highest_gap_acked: Option<u32> = None;
        for &(start, end) in &sack.gaps {
            for u in self.unacked.iter_mut() {
                let offset = u.tsn.wrapping_sub(sack.cumulative_tsn_ack);
                if offset >= u32::from(start) && offset <= u32::from(end) {
                    u.gap_acked = true;
                    if highest_gap_acked.is_none_or(|h| h.wrapping_sub(sack.cumulative_tsn_ack) < offset) {
                        highest_gap_acked = Some(u.tsn);
                    }
                }
            }
        }

        // Fast retransmit: a chunk below the highest gap-acked TSN that is
        // still missing has been "missed" by this SACK.
        if let Some(high) = highest_gap_acked {
            let mut fast = Vec::new();
            for (i, u) in self.unacked.iter_mut().enumerate() {
                if !u.gap_acked && tsn_le(u.tsn, high) && u.tsn != high {
                    u.misses += 1;
                    if u.misses >= FAST_RETRANSMIT_MISSES {
                        fast.push(i);
                    }
                }
            }
            for i in fast {
                self.retransmit(i, now);
            }
        }
        self.fill_window(now);
    }

    // -- DATA processing (receiver side) ----------------------------------------

    fn on_data(&mut self, chunk: &[u8]) {
        let Some((tsn, _)) = peek_data(chunk) else { return };
        let offset = tsn.wrapping_sub(self.expected_tsn);
        if offset >= 0x8000_0000 {
            // Already delivered: say so, so the sender stops resending it.
            if self.duplicates.len() < 16 {
                self.duplicates.push(tsn);
            }
            self.sack_due = true;
            return;
        }
        if offset >= RECV_WINDOW {
            return; // too far ahead to buffer: dropped unacknowledged
        }
        self.sack_due = true;
        if offset != 0 {
            if self.out_of_order.insert(tsn, chunk.to_vec()).is_some() && self.duplicates.len() < 16 {
                self.duplicates.push(tsn);
            }
            return;
        }
        self.deliver(chunk);
        self.expected_tsn = self.expected_tsn.wrapping_add(1);
        while let Some(next) = self.out_of_order.remove(&self.expected_tsn) {
            self.deliver(&next);
            self.expected_tsn = self.expected_tsn.wrapping_add(1);
        }
    }

    /// Appends one in-order DATA chunk to its channel's message.
    fn deliver(&mut self, chunk: &[u8]) {
        let Some((_, channel)) = peek_data(chunk) else { return };
        let data = if self.partial.contains_key(&channel) {
            parse_data_continuation(chunk)
        } else {
            parse_data_first(chunk)
        };
        let Some(data) = data else { return };
        let buffer = self.partial.entry(channel).or_default();
        if buffer.len() + data.payload.len() > MAX_MESSAGE {
            self.partial.remove(&channel);
            return;
        }
        buffer.extend_from_slice(data.payload);
        if data.ending {
            let payload = self.partial.remove(&channel).unwrap_or_default();
            self.events.push_back(Event::Message(Message { channel, payload }));
        }
    }

    fn build_sack(&mut self) -> Sack {
        let cumulative = self.expected_tsn.wrapping_sub(1);
        let mut offsets: Vec<u32> = self.out_of_order.keys().map(|t| t.wrapping_sub(cumulative)).collect();
        offsets.sort_unstable();
        let mut gaps: Vec<(u16, u16)> = Vec::new();
        for o in offsets {
            match gaps.last_mut() {
                Some((_, end)) if u32::from(*end) + 1 == o => *end = o as u16,
                _ => gaps.push((o as u16, o as u16)),
            }
        }
        Sack {
            cumulative_tsn_ack: cumulative,
            a_rwnd: A_RWND,
            gaps,
            duplicates: std::mem::take(&mut self.duplicates),
        }
    }
}

// ---------------------------------------------------------------------------
// The blocking UDP driver
// ---------------------------------------------------------------------------

/// A sans-IO endpoint the [`UdpDriver`] can run: the [`Association`], or a
/// whole stream session built on one.
pub trait Endpoint {
    fn handle_datagram(&mut self, now: Instant, datagram: &[u8]);
    fn handle_timeout(&mut self, now: Instant);
    fn poll_timeout(&self) -> Option<Instant>;
    fn poll_transmit(&mut self) -> Option<Vec<u8>>;
}

impl Endpoint for Association {
    fn handle_datagram(&mut self, now: Instant, datagram: &[u8]) {
        Association::handle_datagram(self, now, datagram);
    }
    fn handle_timeout(&mut self, now: Instant) {
        Association::handle_timeout(self, now);
    }
    fn poll_timeout(&self) -> Option<Instant> {
        Association::poll_timeout(self)
    }
    fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        Association::poll_transmit(self)
    }
}

/// The largest datagram read: the Takion MTU is far smaller.
const MAX_DATAGRAM: usize = 2048;

/// A UDP socket bound to one peer that runs an [`Endpoint`]. Blocking, no
/// threads: the caller calls [`pump`](Self::pump) in a loop.
pub struct UdpDriver {
    socket: UdpSocket,
    peer: SocketAddr,
    buf: Vec<u8>,
}

fn io_err(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

impl UdpDriver {
    /// Binds `local` (use port 0 for an ephemeral one) and fixes the peer.
    pub fn bind(local: SocketAddr, peer: SocketAddr) -> Result<Self, Error> {
        let socket = UdpSocket::bind(local).map_err(io_err)?;
        Ok(Self { socket, peer, buf: vec![0; MAX_DATAGRAM] })
    }

    /// Wraps an already bound socket.
    pub fn from_socket(socket: UdpSocket, peer: SocketAddr) -> Self {
        Self { socket, peer, buf: vec![0; MAX_DATAGRAM] }
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Error> {
        self.socket.local_addr().map_err(io_err)
    }

    /// Sends everything the endpoint has queued.
    pub fn flush<E: Endpoint>(&mut self, endpoint: &mut E) -> Result<(), Error> {
        while let Some(datagram) = endpoint.poll_transmit() {
            self.socket.send_to(&datagram, self.peer).map_err(io_err)?;
        }
        Ok(())
    }

    /// One turn of the loop: flush, wait for a datagram until the sooner of
    /// `max_wait` and the endpoint's own timer, handle it, run due timers,
    /// flush again. Datagrams from other addresses are dropped.
    pub fn pump<E: Endpoint>(&mut self, endpoint: &mut E, max_wait: Duration) -> Result<(), Error> {
        self.flush(endpoint)?;
        let now = Instant::now();
        let wait = match endpoint.poll_timeout() {
            Some(t) => t.saturating_duration_since(now).min(max_wait),
            None => max_wait,
        };
        // A zero read timeout means "block forever" to the OS.
        self.socket.set_read_timeout(Some(wait.max(Duration::from_millis(1)))).map_err(io_err)?;
        match self.socket.recv_from(&mut self.buf) {
            Ok((n, from)) if from == self.peer => {
                let now = Instant::now();
                endpoint.handle_datagram(now, &self.buf[..n]);
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset) => {}
            Err(e) => return Err(io_err(e)),
        }
        endpoint.handle_timeout(Instant::now());
        self.flush(endpoint)
    }

    /// Pumps until `done` returns true or `limit` passes; `Ok(false)` on the
    /// latter.
    pub fn run_until<E: Endpoint>(
        &mut self,
        endpoint: &mut E,
        limit: Duration,
        mut done: impl FnMut(&mut E) -> bool,
    ) -> Result<bool, Error> {
        let end = Instant::now() + limit;
        loop {
            if done(endpoint) {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= end {
                return Ok(false);
            }
            self.pump(endpoint, (end - now).min(Duration::from_millis(50)))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{derive_direction, Direction};

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    const CLIENT_TAG: u32 = 0x0000_4823;
    const CONSOLE_TAG: u32 = 0x00b1_8ccf;

    fn t0() -> Instant {
        Instant::now()
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Delivers everything `from` has queued to `to`, returning how many
    /// datagrams moved.
    fn move_all(from: &mut Association, to: &mut Association, now: Instant) -> usize {
        let mut n = 0;
        while let Some(d) = from.poll_transmit() {
            to.handle_datagram(now, &d);
            n += 1;
        }
        n
    }

    /// Runs both sides until neither has anything to send.
    fn settle(a: &mut Association, b: &mut Association, now: Instant) {
        for _ in 0..50 {
            if move_all(a, b, now) + move_all(b, a, now) == 0 {
                return;
            }
        }
        panic!("did not settle");
    }

    fn pair(now: Instant) -> (Association, Association) {
        let mut client = Association::connect_at(CLIENT_TAG, now);
        let mut console = Association::listen(CONSOLE_TAG, [0x5c; COOKIE_LEN]);
        settle(&mut client, &mut console, now);
        assert!(client.is_established() && console.is_established());
        (client, console)
    }

    fn drain_messages(a: &mut Association) -> Vec<Message> {
        let mut out = Vec::new();
        while let Some(e) = a.poll_event() {
            if let Event::Message(m) = e {
                out.push(m);
            }
        }
        out
    }

    // -- framing and captured vectors ----------------------------------------

    #[test]
    fn classify_follows_the_base_type() {
        for (byte, kind) in [
            (0x00, PacketKind::Control),
            (0x08, PacketKind::Control),
            (0x01, PacketKind::Input),
            (0x06, PacketKind::Input),
            (0x02, PacketKind::Av),
            (0x03, PacketKind::Av),
            (0x12, PacketKind::Av),
            (0x04, PacketKind::Handshake),
            (0x05, PacketKind::LossReport),
            (0x07, PacketKind::Other(7)),
        ] {
            assert_eq!(classify(&[byte, 0]), Some(kind), "{byte:#x}");
        }
        assert_eq!(classify(&[]), None);
    }

    #[test]
    fn header_round_trips() {
        let header = Header { base_type: 0, verification_tag: 0x1122_3344, gmac_tag: 0x5566_7788, keystream_offset: 0x99aa_bbcc };
        let bytes = header.build(&[0xde, 0xad]);
        assert_eq!(bytes, h("00112233445566778899aabbccdead"));
        let (back, rest) = Header::parse(&bytes).unwrap();
        assert_eq!((back, rest), (header, &[0xde, 0xad][..]));
        assert!(Header::parse(&bytes[..12]).is_none());
    }

    /// The captured INIT of spec §8 (client tag 0x4823).
    #[test]
    fn init_matches_the_captured_bytes() {
        let packet = Header::control(0).build(&build_init(&InitParams::for_tag(CLIENT_TAG)));
        assert_eq!(packet, h("000000000000000000000000000100001400004823000190000064006400004823"));
        let (_, chunk) = Header::parse(&packet).unwrap();
        assert_eq!(parse_init(chunk), Some(InitParams::for_tag(CLIENT_TAG)));
    }

    #[test]
    fn handshake_chunks_round_trip() {
        let cookie: [u8; COOKIE_LEN] = std::array::from_fn(|i| i as u8);
        let params = InitParams::for_tag(CONSOLE_TAG);
        let ack = build_init_ack(&params, &cookie);
        assert_eq!(ack.len(), 52);
        assert_eq!(parse_init_ack(&ack), Some((params, cookie)));
        assert_eq!(parse_cookie_echo(&build_cookie_echo(&cookie)), Some(cookie));
        assert!(is_cookie_ack(&build_cookie_ack()));
        assert!(!is_cookie_ack(&ack));
        assert_eq!(parse_init_ack(&ack[..51]), None);
        assert_eq!(parse_init(&ack), None, "an INIT_ACK is not an INIT");
    }

    /// The three captured DATA packets of spec §8's trace.
    #[test]
    fn data_matches_the_captured_packets() {
        for (packet, tsn, channel, payload) in [
            ("0000b18ccf000000000000000000010014000048230015000000081ffa01020809", 0x4823, 0x15, "081ffa01020809"),
            ("000000482300000000000000000001001400b18ccf000000000008208202020809", 0x00b1_8ccf, 0, "08208202020809"),
            ("0000b18ccf000000000000000000010017000048250008000000080c7206080012020801", 0x4825, 8, "080c7206080012020801"),
        ] {
            let bytes = h(packet);
            let (header, chunk) = Header::parse(&bytes).unwrap();
            assert_eq!(header.base_type, BASE_TYPE_CONTROL);
            let d = parse_data_first(chunk).unwrap();
            assert_eq!((d.tsn, d.channel, d.ending, d.payload), (tsn, channel, true, &h(payload)[..]));
            assert_eq!(peek_data(chunk), Some((tsn, channel)));
        }
        let rebuilt = Header::control(CONSOLE_TAG)
            .build(&build_data_first(0x4823, CHANNEL_PROTOCOL_VERSION, true, &h("081ffa01020809")).unwrap());
        assert_eq!(rebuilt, h("0000b18ccf000000000000000000010014000048230015000000081ffa01020809"));
    }

    #[test]
    fn a_continuation_keeps_its_channel_and_one_fewer_reserved_byte() {
        let c = build_data_continuation(0x4826, CHANNEL_SESSION, true, &[1, 2, 3, 4, 5]).unwrap();
        assert_eq!(&c[8..10], &[0x00, 0x01]);
        assert_eq!(c.len(), 4 + 8 + 5);
        let d = parse_data_continuation(&c).unwrap();
        assert_eq!((d.tsn, d.channel, d.payload), (0x4826, CHANNEL_SESSION, &[1, 2, 3, 4, 5][..]));
        // The same bytes read as a first fragment lose a payload byte to the reserved run.
        assert_eq!(parse_data_first(&c).unwrap().payload, &[2, 3, 4, 5]);
        assert_eq!(build_data_first(0, 0, true, &vec![0; 70_000]), Err(Error::TooLarge));
    }

    /// The captured SACK build and parse vectors.
    #[test]
    fn sack_matches_the_captured_packets() {
        let sack = Sack { cumulative_tsn_ack: 0x4823, a_rwnd: A_RWND, gaps: vec![], duplicates: vec![] };
        assert_eq!(
            Header::control(CLIENT_TAG).build(&sack.build()),
            h("0000004823000000000000000003000010000048230001900000000000")
        );
        let bytes = h("0000b18ccf00000000000000000300001000b18cd00001900000000000");
        let (_, chunk) = Header::parse(&bytes).unwrap();
        let parsed = Sack::parse(chunk).unwrap();
        assert_eq!(parsed, Sack { cumulative_tsn_ack: 0x00b1_8cd0, a_rwnd: A_RWND, gaps: vec![], duplicates: vec![] });
    }

    #[test]
    fn sack_with_gaps_and_duplicates_round_trips_and_rejects_bad_lengths() {
        let sack = Sack { cumulative_tsn_ack: 7, a_rwnd: 1000, gaps: vec![(2, 3), (5, 5)], duplicates: vec![4, 6] };
        let bytes = sack.build();
        assert_eq!(bytes.len(), 16 + 8 + 8);
        assert_eq!(Sack::parse(&bytes), Some(sack));
        assert_eq!(Sack::parse(&bytes[..bytes.len() - 1]), None);
        let mut wrong = bytes.clone();
        wrong[3] = 20;
        assert_eq!(Sack::parse(&wrong), None, "declared length must match the block counts");
    }

    // -- handshake ----------------------------------------------------------------

    #[test]
    fn the_handshake_establishes_both_sides_and_exchanges_tags() {
        let now = t0();
        let mut client = Association::connect_at(CLIENT_TAG, now);
        let mut console = Association::listen(CONSOLE_TAG, [7; COOKIE_LEN]);
        assert_eq!(client.state(), State::InitSent);

        let init = client.poll_transmit().unwrap();
        assert_eq!(&init[..5], &[0, 0, 0, 0, 0], "an INIT carries no verification tag");
        console.handle_datagram(now, &init);
        assert_eq!(console.state(), State::InitAckSent);
        let ack = console.poll_transmit().unwrap();
        assert_eq!(be32(&ack[1..]), CLIENT_TAG, "the INIT_ACK is addressed to the client's tag");
        client.handle_datagram(now, &ack);
        assert_eq!(client.state(), State::CookieEchoSent);
        assert_eq!(client.peer_tag(), CONSOLE_TAG);
        let echo = client.poll_transmit().unwrap();
        assert_eq!(be32(&echo[1..]), CONSOLE_TAG);
        console.handle_datagram(now, &echo);
        assert!(console.is_established());
        client.handle_datagram(now, &console.poll_transmit().unwrap());
        assert!(client.is_established());
        assert_eq!(client.poll_event(), Some(Event::Established));
        assert_eq!(console.poll_event(), Some(Event::Established));
    }

    #[test]
    fn a_wrong_cookie_or_tag_does_not_establish() {
        let now = t0();
        let mut console = Association::listen(CONSOLE_TAG, [7; COOKIE_LEN]);
        let init = Header::control(0).build(&build_init(&InitParams::for_tag(CLIENT_TAG)));
        console.handle_datagram(now, &init);
        let _ = console.poll_transmit();
        let bad_cookie = Header::control(CONSOLE_TAG).build(&build_cookie_echo(&[8; COOKIE_LEN]));
        console.handle_datagram(now, &bad_cookie);
        assert!(!console.is_established());
        let wrong_tag = Header::control(CONSOLE_TAG + 1).build(&build_cookie_echo(&[7; COOKIE_LEN]));
        console.handle_datagram(now, &wrong_tag);
        assert!(!console.is_established());
        // An INIT_ACK that does not carry our tag is ignored by a client.
        let mut client = Association::connect_at(CLIENT_TAG, now);
        let _ = client.poll_transmit();
        let stray = Header::control(CLIENT_TAG + 1).build(&build_init_ack(&InitParams::for_tag(CONSOLE_TAG), &[1; COOKIE_LEN]));
        client.handle_datagram(now, &stray);
        assert_eq!(client.state(), State::InitSent);
    }

    #[test]
    fn the_init_is_retried_and_the_handshake_gives_up() {
        let start = t0();
        let mut client = Association::connect_at(CLIENT_TAG, start);
        assert!(client.poll_transmit().is_some());
        assert_eq!(client.poll_timeout(), Some(start + HANDSHAKE_RETRY));
        let mut now = start;
        for attempt in 2..=HANDSHAKE_ATTEMPTS {
            now += HANDSHAKE_RETRY;
            client.handle_timeout(now);
            let again = client.poll_transmit().unwrap_or_else(|| panic!("attempt {attempt}"));
            assert_eq!(again[13], CHUNK_INIT);
        }
        now += HANDSHAKE_RETRY;
        client.handle_timeout(now);
        assert_eq!(client.state(), State::Closed);
        assert_eq!(client.poll_event(), Some(Event::Closed(Error::Timeout("the console did not answer the Takion handshake"))));
        assert_eq!(client.poll_timeout(), None);
    }

    #[test]
    fn a_lost_init_ack_is_recovered_by_the_retry() {
        let start = t0();
        let mut client = Association::connect_at(CLIENT_TAG, start);
        let mut console = Association::listen(CONSOLE_TAG, [3; COOKIE_LEN]);
        console.handle_datagram(start, &client.poll_transmit().unwrap());
        let _lost = console.poll_transmit().unwrap();
        client.handle_timeout(start + HANDSHAKE_RETRY);
        console.handle_datagram(start, &client.poll_transmit().unwrap());
        settle(&mut client, &mut console, start);
        assert!(client.is_established() && console.is_established());
    }

    #[test]
    fn data_before_the_cookie_ack_proves_establishment() {
        let now = t0();
        let mut client = Association::connect_at(CLIENT_TAG, now);
        let mut console = Association::listen(CONSOLE_TAG, [3; COOKIE_LEN]);
        move_all(&mut client, &mut console, now);
        move_all(&mut console, &mut client, now);
        move_all(&mut client, &mut console, now);
        let _cookie_ack_lost = console.poll_transmit();
        assert!(console.is_established() && !client.is_established());
        console.send(now, CHANNEL_CONSOLE_REPLY, b"hello").unwrap();
        move_all(&mut console, &mut client, now);
        assert!(client.is_established());
        assert_eq!(drain_messages(&mut client), vec![Message { channel: 0, payload: b"hello".to_vec() }]);
    }

    // -- reliable DATA --------------------------------------------------------------

    #[test]
    fn tsns_start_at_the_tag_and_count_up_per_chunk() {
        let now = t0();
        let (mut client, _console) = pair(now);
        client.send(now, CHANNEL_PROTOCOL_VERSION, &[1]).unwrap();
        client.send(now, CHANNEL_SESSION, &[2]).unwrap();
        let first = client.poll_transmit().unwrap();
        let second = client.poll_transmit().unwrap();
        assert_eq!(peek_data(&first[13..]), Some((CLIENT_TAG, 0x15)));
        assert_eq!(peek_data(&second[13..]), Some((CLIENT_TAG + 1, 1)));
        assert_eq!(be32(&first[1..]), CONSOLE_TAG, "addressed to the peer's tag");
    }

    #[test]
    fn a_message_is_sent_acknowledged_and_delivered() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        client.send(now, CHANNEL_SESSION, b"ping").unwrap();
        assert_eq!(client.unacked_count(), 1);
        settle(&mut client, &mut console, now + ms(5));
        assert_eq!(client.unacked_count(), 0, "the SACK cleared it");
        assert_eq!(drain_messages(&mut console), vec![Message { channel: 1, payload: b"ping".to_vec() }]);
        assert!(client.round_trip().0.is_some());
        assert_eq!(client.round_trip().1, 1);
        console.send(now, CHANNEL_CONSOLE_REPLY, b"pong").unwrap();
        settle(&mut client, &mut console, now + ms(6));
        assert_eq!(drain_messages(&mut client), vec![Message { channel: 0, payload: b"pong".to_vec() }]);
    }

    #[test]
    fn large_messages_fragment_and_reassemble_per_channel() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        let big: Vec<u8> = (0..3500u32).map(|i| (i % 251) as u8).collect();
        client.send(now, CHANNEL_SESSION, &big).unwrap();
        client.send(now, CHANNEL_BANDWIDTH_PROBE, b"small").unwrap();
        assert_eq!(client.unacked_count(), 5, "4 fragments and 1 chunk");
        settle(&mut client, &mut console, now);
        let got = drain_messages(&mut console);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], Message { channel: 1, payload: big });
        assert_eq!(got[1], Message { channel: 8, payload: b"small".to_vec() });
        assert_eq!(client.send(now, 1, &vec![0; MAX_MESSAGE + 1]), Err(Error::TooLarge));
        // An empty message is a message.
        client.send(now, 1, b"").unwrap();
        settle(&mut client, &mut console, now);
        assert_eq!(drain_messages(&mut console), vec![Message { channel: 1, payload: vec![] }]);
    }

    #[test]
    fn sending_before_establishment_is_refused() {
        let mut client = Association::connect_at(CLIENT_TAG, t0());
        assert_eq!(client.send(t0(), 1, b"x"), Err(Error::NotEstablished));
    }

    #[test]
    fn out_of_order_data_is_buffered_and_reported_in_gap_blocks() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        for i in 0..4u8 {
            client.send(now, CHANNEL_SESSION, &[i]).unwrap();
        }
        let packets: Vec<Vec<u8>> = std::iter::from_fn(|| client.poll_transmit()).collect();
        assert_eq!(packets.len(), 4);
        // Deliver 0, then 2 and 3 (1 is "lost").
        console.handle_datagram(now, &packets[0]);
        console.handle_datagram(now, &packets[2]);
        console.handle_datagram(now, &packets[3]);
        assert_eq!(drain_messages(&mut console).len(), 1, "only 0 is in order");
        let sack = console.poll_transmit().unwrap();
        let parsed = Sack::parse(&sack[13..]).unwrap();
        assert_eq!(parsed.cumulative_tsn_ack, CLIENT_TAG);
        assert_eq!(parsed.gaps, vec![(2, 3)], "TSN+2 and TSN+3 beyond the cumulative ack");
        // The late chunk releases everything in order.
        console.handle_datagram(now, &packets[1]);
        let got = drain_messages(&mut console);
        assert_eq!(got.iter().map(|m| m.payload[0]).collect::<Vec<_>>(), vec![1, 2, 3]);
        let sack = console.poll_transmit().unwrap();
        let parsed = Sack::parse(&sack[13..]).unwrap();
        assert_eq!((parsed.cumulative_tsn_ack, parsed.gaps.len()), (CLIENT_TAG + 3, 0));
    }

    #[test]
    fn duplicate_data_is_reported_and_not_redelivered() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        client.send(now, CHANNEL_SESSION, b"once").unwrap();
        let packet = client.poll_transmit().unwrap();
        console.handle_datagram(now, &packet);
        let _ = console.poll_transmit();
        console.handle_datagram(now, &packet);
        assert_eq!(drain_messages(&mut console).len(), 1);
        let sack = Sack::parse(&console.poll_transmit().unwrap()[13..]).unwrap();
        assert_eq!(sack.duplicates, vec![CLIENT_TAG]);
        assert_eq!(sack.cumulative_tsn_ack, CLIENT_TAG);
    }

    #[test]
    fn data_too_far_ahead_is_dropped_unacknowledged() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        let far = build_data_first(CLIENT_TAG + RECV_WINDOW + 5, 1, true, b"x").unwrap();
        console.handle_datagram(now, &Header::control(CONSOLE_TAG).build(&far));
        assert!(console.poll_transmit().is_none());
        assert!(drain_messages(&mut console).is_empty());
        let _ = &mut client;
    }

    // -- retransmission -------------------------------------------------------------------

    #[test]
    fn an_unacknowledged_chunk_is_resent_on_a_backed_off_timer() {
        let start = t0();
        let (mut client, _console) = pair(start);
        client.send(start, CHANNEL_SESSION, b"lost").unwrap();
        let original = client.poll_transmit().unwrap();
        assert_eq!(client.poll_timeout(), Some(start + INITIAL_RTO));
        client.handle_timeout(start + INITIAL_RTO - ms(1));
        assert!(client.poll_transmit().is_none(), "not yet");
        client.handle_timeout(start + INITIAL_RTO);
        assert_eq!(client.poll_transmit().unwrap(), original, "the same bytes, same TSN");
        // The second wait doubles.
        let t1 = start + INITIAL_RTO;
        assert_eq!(client.poll_timeout(), Some(t1 + INITIAL_RTO * 2));
        client.handle_timeout(t1 + INITIAL_RTO * 2);
        assert_eq!(client.poll_transmit().unwrap(), original);
    }

    #[test]
    fn an_acknowledged_retransmission_gives_no_round_trip_sample_and_stops_the_timer() {
        let start = t0();
        let (mut client, mut console) = pair(start);
        client.send(start, CHANNEL_SESSION, b"x").unwrap();
        let _dropped = client.poll_transmit().unwrap();
        client.handle_timeout(start + INITIAL_RTO);
        let resent = client.poll_transmit().unwrap();
        console.handle_datagram(start + INITIAL_RTO, &resent);
        move_all(&mut console, &mut client, start + INITIAL_RTO + ms(1));
        assert_eq!(client.unacked_count(), 0);
        assert_eq!(client.round_trip().1, 0, "Karn: a retransmitted chunk is not a sample");
        assert_eq!(client.poll_timeout(), None);
    }

    #[test]
    fn the_rto_follows_measured_round_trips_within_its_bounds() {
        let start = t0();
        let (mut client, mut console) = pair(start);
        client.send(start, CHANNEL_SESSION, b"x").unwrap();
        move_all(&mut client, &mut console, start);
        move_all(&mut console, &mut client, start + ms(40));
        let (srtt, n) = client.round_trip();
        assert_eq!((srtt, n), (Some(ms(40)), 1));
        // srtt + 4 * rttvar = 40 + 4 * 20 = 120 ms.
        assert_eq!(client.rto(), ms(120));
        // A faster sample pulls the timeout down, never past its bounds.
        client.send(start, CHANNEL_SESSION, b"y").unwrap();
        move_all(&mut client, &mut console, start);
        move_all(&mut console, &mut client, start);
        assert!((MIN_RTO..=MAX_RTO).contains(&client.rto()));
    }

    #[test]
    fn the_association_closes_after_too_many_retransmissions() {
        let start = t0();
        let (mut client, _console) = pair(start);
        let _ = client.poll_event();
        client.send(start, CHANNEL_SESSION, b"x").unwrap();
        for _ in 0..=MAX_RETRANSMITS + 1 {
            let Some(now) = client.poll_timeout() else { break };
            client.handle_timeout(now);
            while client.poll_transmit().is_some() {}
        }
        assert_eq!(client.state(), State::Closed);
        assert!(matches!(client.poll_event(), Some(Event::Closed(Error::Timeout(_)))));
    }

    #[test]
    fn a_sack_with_gap_blocks_spares_the_covered_chunks_and_fast_retransmits_the_hole() {
        let start = t0();
        let (mut client, mut console) = pair(start);
        for i in 0..5u8 {
            client.send(start, CHANNEL_SESSION, &[i]).unwrap();
        }
        let packets: Vec<Vec<u8>> = std::iter::from_fn(|| client.poll_transmit()).collect();
        // The console receives 1..=4 but not 0; each arrival yields a SACK whose gap blocks name the rest.
        for p in &packets[1..] {
            console.handle_datagram(start, p);
            if let Some(sack) = console.poll_transmit() {
                client.handle_datagram(start + ms(2), &sack);
            }
        }
        // Three SACKs reported the hole: the missing chunk went out again without waiting for the timer.
        let fast: Vec<Vec<u8>> = std::iter::from_fn(|| client.poll_transmit()).collect();
        assert_eq!(fast, vec![packets[0].clone()], "fast retransmit of TSN 0, once");
        // Chunks 1..=4 were gap-acked, so the timer ignores them.
        assert_eq!(client.unacked_count(), 5);
        client.handle_timeout(start + ms(2) + INITIAL_RTO * 2);
        let resent: Vec<Vec<u8>> = std::iter::from_fn(|| client.poll_transmit()).collect();
        assert_eq!(resent.len(), 1, "only the hole: {} packets", resent.len());
        console.handle_datagram(start + ms(400), &resent[0]);
        move_all(&mut console, &mut client, start + ms(401));
        assert_eq!(client.unacked_count(), 0);
        assert_eq!(drain_messages(&mut console).len(), 5);
    }

    #[test]
    fn a_sack_for_unsent_data_is_ignored() {
        let start = t0();
        let (mut client, _console) = pair(start);
        client.send(start, CHANNEL_SESSION, b"x").unwrap();
        let bogus = Sack { cumulative_tsn_ack: CLIENT_TAG + 99, a_rwnd: A_RWND, gaps: vec![], duplicates: vec![] };
        client.handle_datagram(start, &Header::control(CLIENT_TAG).build(&bogus.build()));
        assert_eq!(client.unacked_count(), 1);
    }

    #[test]
    fn the_peers_window_holds_back_chunks_until_a_sack_opens_it() {
        let start = t0();
        let (mut client, mut console) = pair(start);
        // Shrink the window the way the peer's SACK would: room for one chunk.
        let narrow = Sack { cumulative_tsn_ack: CLIENT_TAG.wrapping_sub(1), a_rwnd: 40, gaps: vec![], duplicates: vec![] };
        client.handle_datagram(start, &Header::control(CLIENT_TAG).build(&narrow.build()));
        for i in 0..3u8 {
            client.send(start, CHANNEL_SESSION, &[i; 100]).unwrap();
        }
        assert_eq!(std::iter::from_fn(|| client.poll_transmit()).count(), 1, "one chunk may always go");
        assert_eq!(client.unacked_count(), 3);
        // Acknowledging it (with a wider window) lets the rest follow.
        let open = Sack { cumulative_tsn_ack: CLIENT_TAG, a_rwnd: A_RWND, gaps: vec![], duplicates: vec![] };
        client.handle_datagram(start, &Header::control(CLIENT_TAG).build(&open.build()));
        assert_eq!(std::iter::from_fn(|| client.poll_transmit()).count(), 2);
        let _ = &mut console;
    }

    #[test]
    fn tsns_wrap_around_the_32_bit_boundary() {
        let start = t0();
        let mut client = Association::connect_at(0xffff_fffe, start);
        let mut console = Association::listen(CONSOLE_TAG, [1; COOKIE_LEN]);
        settle(&mut client, &mut console, start);
        for i in 0..4u8 {
            client.send(start, CHANNEL_SESSION, &[i]).unwrap();
        }
        settle(&mut client, &mut console, start);
        assert_eq!(client.unacked_count(), 0);
        let got = drain_messages(&mut console);
        assert_eq!(got.iter().map(|m| m.payload[0]).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    }

    // -- sealing and verification ------------------------------------------------------------

    fn keys(seed: u8) -> DirectionKeys {
        derive_direction(&[seed; 66], Direction::ClientToConsole, &[seed ^ 0x55; 16])
    }

    #[test]
    fn offset_tracker_extends_across_the_32_bit_wrap() {
        let mut t = OffsetTracker::default();
        assert_eq!(t.extend(100), 100);
        t.commit(0xffff_fff0);
        assert_eq!(t.extend(0xffff_fff8), 0xffff_fff8);
        assert_eq!(t.extend(0x10), 0x1_0000_0010, "wrapped forward");
        t.commit(0x1_0000_0010);
        assert_eq!(t.extend(0xffff_fff8), 0xffff_fff8, "a straggler from before the wrap");
        assert_eq!(t.extend(0x20), 0x1_0000_0020);
    }

    #[test]
    fn sealed_control_packets_verify_and_share_one_keystream_counter() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        let (up, down) = (keys(1), keys(2));
        client.enable_sealing(up, true);
        console.enable_verification(up, true, true);
        console.enable_sealing(down, true);
        client.enable_verification(down, true, true);

        client.send(now, CHANNEL_SESSION, b"sealed").unwrap();
        let first = client.poll_transmit().unwrap();
        assert_ne!(&first[5..9], &[0; 4], "the GMAC tag is filled in");
        assert_eq!(&first[9..13], &[0; 4], "the first packet seals at offset 0");
        assert_eq!(client.sealer_offset(), Some(first.len().next_multiple_of(16) as u64));
        console.handle_datagram(now, &first);
        assert_eq!(drain_messages(&mut console).len(), 1);
        assert_eq!(console.verify_failures(), 0);

        // The SACK back is sealed too, and the client accepts it.
        let sack = console.poll_transmit().unwrap();
        assert_ne!(&sack[5..9], &[0; 4]);
        client.handle_datagram(now + ms(1), &sack);
        assert_eq!(client.unacked_count(), 0);
        assert_eq!(client.verify_failures(), 0);

        // A loss report spends the same counter.
        let before = client.sealer_offset().unwrap();
        let mut report = [0u8; 15];
        report[0] = 5;
        client.seal_packet(&mut report, PacketClass::LossReport, 15..15).unwrap();
        assert_eq!(&report[11..15], &(before as u32).to_be_bytes());
        assert_eq!(client.sealer_offset(), Some(before + 16));
        let mut verify = PacketCrypto::new(up, true);
        assert!(verify.open(&mut report.clone(), PacketClass::LossReport, before, 15..15).is_ok());
    }

    #[test]
    fn enforced_verification_drops_forged_and_unsealed_packets() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        let up = keys(1);
        client.enable_sealing(up, true);
        console.enable_verification(up, true, true);

        client.send(now, CHANNEL_SESSION, b"genuine").unwrap();
        let packet = client.poll_transmit().unwrap();
        let mut forged = packet.clone();
        let last = forged.len() - 1;
        forged[last] ^= 1;
        console.handle_datagram(now, &forged);
        assert!(drain_messages(&mut console).is_empty());
        assert_eq!(console.verify_failures(), 1);
        let unsealed = Header::control(CONSOLE_TAG).build(&build_data_first(CLIENT_TAG, 1, true, b"x").unwrap());
        console.handle_datagram(now, &unsealed);
        assert_eq!(console.verify_failures(), 2);
        assert!(drain_messages(&mut console).is_empty());
        console.handle_datagram(now, &packet);
        assert_eq!(drain_messages(&mut console).len(), 1);
    }

    #[test]
    fn counting_verification_delivers_anyway() {
        let now = t0();
        let (mut client, mut console) = pair(now);
        console.enable_verification(keys(9), true, false);
        client.send(now, CHANNEL_SESSION, b"x").unwrap();
        move_all(&mut client, &mut console, now);
        assert_eq!(console.verify_failures(), 1);
        assert_eq!(drain_messages(&mut console).len(), 1);
    }

    #[test]
    fn a_sack_owed_when_keys_arrive_is_sealed_with_them() {
        // The reply that completes key agreement is acknowledged by a SACK
        // that must already carry the new keys.
        let now = t0();
        let (mut client, mut console) = pair(now);
        console.send(now, CHANNEL_CONSOLE_REPLY, b"reply").unwrap();
        move_all(&mut console, &mut client, now);
        assert_eq!(drain_messages(&mut client).len(), 1);
        client.enable_sealing(keys(4), true);
        let sack = client.poll_transmit().unwrap();
        assert_ne!(&sack[5..9], &[0; 4], "sealed even though it was owed before the keys existed");
    }

    // -- the UDP driver ------------------------------------------------------------------------

    #[test]
    fn two_associations_talk_over_real_udp_sockets() {
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (addr_a, addr_b) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        let console = std::thread::spawn(move || {
            let mut driver = UdpDriver::from_socket(b, addr_a);
            let mut assoc = Association::listen(CONSOLE_TAG, [9; COOKIE_LEN]);
            let mut got = None;
            let ok = driver
                .run_until(&mut assoc, Duration::from_secs(5), |a| {
                    while let Some(e) = a.poll_event() {
                        if let Event::Message(m) = e {
                            got = Some(m);
                        }
                    }
                    got.is_some()
                })
                .unwrap();
            assert!(ok);
            // Reply, and keep running long enough for the SACK exchange to finish.
            assoc.send(Instant::now(), CHANNEL_CONSOLE_REPLY, b"pong").unwrap();
            driver.run_until(&mut assoc, Duration::from_millis(500), |a| a.unacked_count() == 0).unwrap();
            got.unwrap()
        });
        let mut driver = UdpDriver::from_socket(a, addr_b);
        let mut client = Association::connect(CLIENT_TAG);
        assert!(driver.run_until(&mut client, Duration::from_secs(5), |a| a.is_established()).unwrap());
        client.send(Instant::now(), CHANNEL_SESSION, b"ping").unwrap();
        let mut reply = None;
        assert!(driver
            .run_until(&mut client, Duration::from_secs(5), |a| {
                while let Some(e) = a.poll_event() {
                    if let Event::Message(m) = e {
                        reply = Some(m);
                    }
                }
                reply.is_some()
            })
            .unwrap());
        assert_eq!(reply.unwrap().payload, b"pong");
        assert_eq!(console.join().unwrap().payload, b"ping");
    }
}
