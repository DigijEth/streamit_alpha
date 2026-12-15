//! The A/V packet header (spec §6.1) and per-frame reassembly of video and
//! audio, with FEC recovery (spec §6.2).
//!
//! # Header (spec §6.1, big-endian, `[C]` code-exact, names `[X]`)
//!
//! ```text
//! off 0      u8   type in the low nibble (2 video, 3 audio); bit 4 = extended header
//! off 1..2   u16  packet_index   (+1 per packet)
//! off 3..4   u16  frame_index
//! off 5..8   u32  video: unit_index[31:21] | total_units-1 [20:10] | parity_units [9:0]
//!                 audio: unit_index[31:24] | total_units-1 [23:16] | low 16 bits [X]
//! off 9      u8   codec
//! off 10..13 u32  GMAC tag (zeroed for the MAC)
//! off 14..17 u32  keystream offset
//! off 18..        a type-specific prefix, then the AES-CTR-encrypted unit
//!                 payload: 3 bytes for video, 2 for audio, +3 more with the
//!                 extended header
//! ```
//!
//! # Where the spec and the wire need reconciling
//!
//! * The spec's table calls the 3 video prefix bytes `{size_extension u16,
//!   stream_variant}`, yet §6.2 says the size extension prefixes the *unit*
//!   and is what FEC codes over (a recovered unit must be able to say how long
//!   it is). Both hold if the three bytes are plaintext header fields we only
//!   keep, and the **2-byte big-endian size extension is the first two bytes
//!   of the decrypted unit payload**. That is how this module reads it. A
//!   source unit's coded length is its payload length plus its size
//!   extension (the zero padding that rounds the unit up to the frame's
//!   coded length, spec §6.2).
//! * There is no separate FEC packet type. Byte 0 of `0x12` is type 2 with
//!   the extended-header bit set (spec §3's table lists it as "FEC"); a
//!   parity unit is any unit whose `unit_index` is at or above the source
//!   unit count `k = total_units - parity_units`.
//! * The audio prefix is 2 bytes; the spec does not state it.
//!   **Unconfirmed in the spec.**
//! * Which of the video `codec` values means H.264 and which HEVC is `[X]`
//!   (spec §6.1 saw 6 and 3). The codec is therefore judged from the
//!   parameter sets in STREAM_INFO, and exposed raw.
//!
//! # Reassembly
//!
//! A video frame is `k` source units and `m` parity units of one coded
//! length. [`VideoAssembler`] collects them by `frame_index` and emits the
//! frame **as soon as it can**: when all `k` source units are present, or
//! when `k` units of any kind are and FEC can rebuild the rest. A newer frame
//! index abandons an unfinished one, reported as a loss. A frame that cannot
//! be completed is never emitted half-built. Audio is one packet per frame:
//! the first of `total_units` equal units is the source Opus frame, the rest
//! are redundant copies (spec §6).

use crate::fec;
use crate::stream::{DirectionKeys, PacketClass, PacketCrypto};
use crate::takion::OffsetTracker;
use crate::Error;

/// The fixed part of the header.
pub const HEADER_LEN: usize = 18;
pub const TYPE_VIDEO: u8 = 0x02;
pub const TYPE_AUDIO: u8 = 0x03;
const EXTENDED_FLAG: u8 = 0x10;
/// Bytes between the header and the encrypted unit payload.
pub const VIDEO_PREFIX_LEN: usize = 3;
pub const AUDIO_PREFIX_LEN: usize = 2;
pub const EXTENDED_HEADER_LEN: usize = 3;
/// The size extension at the front of each video unit's payload.
pub const SIZE_EXTENSION_LEN: usize = 2;
/// The audio `codec` value of the Opus stream (spec §6.1 `[W]`).
pub const CODEC_OPUS: u8 = 5;

/// Units (source plus parity) in one frame: the field's bound (spec §6.2).
pub const MAX_UNITS_PER_FRAME: usize = fec::MAX_UNITS;
/// The longest coded unit accepted. **Unconfirmed**: the largest seen on the
/// wire is a path-MTU-sized unit, far below this.
pub const MAX_CODED_LEN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Video,
    Audio,
}

/// The parsed A/V header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvHeader {
    pub media: Media,
    pub extended: bool,
    pub packet_index: u16,
    pub frame_index: u16,
    pub unit_index: u16,
    /// 1..=2048 for video, 1..=256 for audio.
    pub total_units: u16,
    /// Video: the frame's parity unit count. Audio: the packed word's low 16
    /// bits, whose meaning is `[X]` and unused.
    pub parity_units: u16,
    pub codec: u8,
    pub gmac_tag: u32,
    pub keystream_offset: u32,
}

impl AvHeader {
    /// Source units in the frame (`total_units - parity_units`); zero when
    /// the geometry is impossible.
    pub fn source_units(&self) -> usize {
        usize::from(self.total_units).saturating_sub(usize::from(self.parity_units))
    }

    /// Whether this unit is one of the frame's parity units.
    pub fn is_parity(&self) -> bool {
        self.media == Media::Video && usize::from(self.unit_index) >= self.source_units()
    }

    /// Where the encrypted unit payload begins in the packet.
    pub fn payload_offset(&self) -> usize {
        HEADER_LEN
            + match self.media {
                Media::Video => VIDEO_PREFIX_LEN,
                Media::Audio => AUDIO_PREFIX_LEN,
            }
            + if self.extended { EXTENDED_HEADER_LEN } else { 0 }
    }

    /// Parses the fixed header. `Truncated` below 18 bytes; `BadStream` for a
    /// type that is neither video nor audio (route those elsewhere first).
    pub fn parse(packet: &[u8]) -> Result<Self, Error> {
        let h = packet.get(..HEADER_LEN).ok_or(Error::Truncated)?;
        let media = match h[0] & 0x0f {
            TYPE_VIDEO => Media::Video,
            TYPE_AUDIO => Media::Audio,
            _ => return Err(Error::BadStream),
        };
        let packed = u32::from_be_bytes([h[5], h[6], h[7], h[8]]);
        let (unit_index, total_units, parity_units) = match media {
            Media::Video => (packed >> 21, ((packed >> 10) & 0x7ff) + 1, packed & 0x3ff),
            Media::Audio => ((packed >> 24) & 0xff, ((packed >> 16) & 0xff) + 1, packed & 0xffff),
        };
        Ok(Self {
            media,
            extended: h[0] & EXTENDED_FLAG != 0,
            packet_index: u16::from_be_bytes([h[1], h[2]]),
            frame_index: u16::from_be_bytes([h[3], h[4]]),
            unit_index: unit_index as u16,
            total_units: total_units as u16,
            parity_units: parity_units as u16,
            codec: h[9],
            gmac_tag: u32::from_be_bytes([h[10], h[11], h[12], h[13]]),
            keystream_offset: u32::from_be_bytes([h[14], h[15], h[16], h[17]]),
        })
    }

    /// The inverse of [`parse`](Self::parse). `BadStream` when a field does
    /// not fit its wire width.
    pub fn build(&self) -> Result<[u8; HEADER_LEN], Error> {
        let (unit, total, low) = (u32::from(self.unit_index), u32::from(self.total_units), u32::from(self.parity_units));
        let (type_nibble, packed) = match self.media {
            Media::Video => {
                if unit > 0x7ff || !(1..=0x800).contains(&total) || low > 0x3ff {
                    return Err(Error::BadStream);
                }
                (TYPE_VIDEO, (unit << 21) | ((total - 1) << 10) | low)
            }
            Media::Audio => {
                if unit > 0xff || !(1..=0x100).contains(&total) {
                    return Err(Error::BadStream);
                }
                (TYPE_AUDIO, (unit << 24) | ((total - 1) << 16) | low)
            }
        };
        let mut out = [0u8; HEADER_LEN];
        out[0] = type_nibble | if self.extended { EXTENDED_FLAG } else { 0 };
        out[1..3].copy_from_slice(&self.packet_index.to_be_bytes());
        out[3..5].copy_from_slice(&self.frame_index.to_be_bytes());
        out[5..9].copy_from_slice(&packed.to_be_bytes());
        out[9] = self.codec;
        out[10..14].copy_from_slice(&self.gmac_tag.to_be_bytes());
        out[14..18].copy_from_slice(&self.keystream_offset.to_be_bytes());
        Ok(out)
    }
}

/// Opens one A/V datagram: authenticates it (the tag alone zeroed, spec
/// §5.5b), then decrypts the unit payload (spec §5.5a). Returns the header
/// and the decrypted unit payload. `offsets` extends the 32-bit wire
/// keystream offset to 64 bits; it advances only for authentic packets.
pub fn open_packet(
    crypto: &mut PacketCrypto,
    offsets: &mut OffsetTracker,
    datagram: &[u8],
) -> Result<(AvHeader, Vec<u8>), Error> {
    let header = AvHeader::parse(datagram)?;
    let payload_at = header.payload_offset();
    if datagram.len() <= payload_at {
        return Err(Error::Truncated);
    }
    let offset = offsets.extend(header.keystream_offset);
    let mut packet = datagram.to_vec();
    crypto.open(&mut packet, PacketClass::Av, offset, payload_at..datagram.len())?;
    offsets.commit(offset);
    Ok((header, packet.split_off(payload_at)))
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// What the receiver produces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvEvent {
    /// One whole video frame as Annex-B; keyframes lead with the stream's
    /// parameter sets.
    Video { frame_index: u16, keyframe: bool, data: Vec<u8> },
    /// One source audio frame (the first unit of its packet).
    Audio { frame_index: u16, codec: u8, data: Vec<u8> },
    /// An inclusive range of video frame indices that did not arrive whole.
    VideoLoss { first: u16, last: u16 },
}

/// `a` is later than `b` in 16-bit serial order.
fn newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

fn be16(b: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([b[0], b[1]]))
}

// ---------------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------------

struct Frame {
    index: u16,
    k: usize,
    m: usize,
    coded_len: usize,
    units: Vec<Option<Vec<u8>>>,
    arrived: usize,
    source_arrived: usize,
    /// FEC was tried and cannot work on this geometry; do not retry.
    fec_failed: bool,
}

/// Collects the units of video frames and emits them whole.
#[derive(Default)]
pub struct VideoAssembler {
    parameter_sets: Vec<u8>,
    hevc: bool,
    current: Option<Frame>,
    /// The newest frame index emitted, abandoned or refused: units of it or
    /// of anything older are stale.
    settled: Option<u16>,
    /// The newest frame index started, for spotting skipped frames.
    highest: Option<u16>,
    pub frames_refused: u64,
    pub frames_recovered: u64,
}

/// Whether Annex-B parameter sets are HEVC (VPS/SPS/PPS, NAL types 32..=34)
/// rather than H.264 (7, 8). Only parameter sets can decide this.
pub fn parameter_sets_are_hevc(data: &[u8]) -> bool {
    for nal in annex_b_nals(data) {
        let (b0, b1) = (nal.first().copied().unwrap_or(0), nal.get(1).copied().unwrap_or(0));
        let hevc_type = (b0 >> 1) & 0x3f;
        if b0 & 0x81 == 0 && b1 == 0x01 && (32..=34).contains(&hevc_type) {
            return true;
        }
        if b0 & 0x80 == 0 && matches!(b0 & 0x1f, 7 | 8) {
            return false;
        }
    }
    false
}

/// The NAL units of an Annex-B stream: each yielded slice starts at the NAL
/// header byte and runs to the next start code.
fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|&s| {
            // Back over the start code (and a leading zero of a 4-byte one).
            let mut e = s - 3;
            while e > 0 && data[e - 1] == 0 {
                e -= 1;
            }
            e
        })
        .chain(std::iter::once(data.len()))
        .collect();
    starts.into_iter().zip(ends).map(|(s, e)| &data[s..e.max(s)]).collect()
}

/// Whether an Annex-B frame carries an IDR slice (H.264 NAL type 5, or an
/// HEVC IRAP picture, types 16..=21).
pub fn is_keyframe(annex_b: &[u8], hevc: bool) -> bool {
    annex_b_nals(annex_b).iter().any(|nal| match nal.first() {
        Some(&b0) if hevc => (16..=21).contains(&((b0 >> 1) & 0x3f)),
        Some(&b0) => b0 & 0x1f == 5,
        None => false,
    })
}

impl VideoAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// The SPS/PPS (or VPS/SPS/PPS) from STREAM_INFO, prepended to keyframes.
    pub fn set_parameter_sets(&mut self, data: &[u8]) {
        self.parameter_sets = data.to_vec();
        self.hevc = parameter_sets_are_hevc(data);
    }

    pub fn is_hevc(&self) -> bool {
        self.hevc
    }

    /// Feeds one decrypted unit: `payload` is the decrypted packet payload.
    pub fn ingest(&mut self, header: &AvHeader, payload: &[u8], out: &mut Vec<AvEvent>) {
        let index = header.frame_index;
        match self.current.as_ref().map(|c| c.index) {
            Some(cur) if cur == index => {}
            Some(cur) if newer(index, cur) => {
                self.abandon_current(out);
                self.start(header, payload, out);
            }
            Some(_) => return, // a straggler from an older frame
            None => {
                if self.settled.is_some_and(|s| !newer(index, s)) {
                    return; // its frame is already out, or past recovering
                }
                self.start(header, payload, out);
            }
        }
        self.store(header, payload, out);
    }

    /// Starts frame `header.frame_index`, fixing its geometry from the first
    /// unit seen.
    fn start(&mut self, header: &AvHeader, payload: &[u8], out: &mut Vec<AvEvent>) {
        let index = header.frame_index;
        if let Some(high) = self.highest {
            let expected = high.wrapping_add(1);
            if newer(index, high) && index != expected {
                out.push(AvEvent::VideoLoss { first: expected, last: index.wrapping_sub(1) });
            }
        }
        if self.highest.is_none_or(|h| newer(index, h)) {
            self.highest = Some(index);
        }
        let k = header.source_units();
        let m = usize::from(header.parity_units);
        // A source unit's coded length is its payload plus its size
        // extension; a parity unit's payload is the coded length already.
        let coded_len = if header.is_parity() {
            Some(payload.len())
        } else {
            payload.get(..SIZE_EXTENSION_LEN).map(|e| payload.len() + be16(e))
        };
        match coded_len {
            Some(len) if k > 0 && k + m <= MAX_UNITS_PER_FRAME && len > 0 && len <= MAX_CODED_LEN => {
                self.current = Some(Frame {
                    index,
                    k,
                    m,
                    coded_len: len,
                    units: vec![None; k + m],
                    arrived: 0,
                    source_arrived: 0,
                    fec_failed: false,
                });
            }
            _ => {
                self.frames_refused += 1;
                self.settled = Some(index);
                self.current = None;
            }
        }
    }

    fn store(&mut self, header: &AvHeader, payload: &[u8], out: &mut Vec<AvEvent>) {
        let Some(frame) = self.current.as_mut() else { return };
        let slot = usize::from(header.unit_index);
        if slot >= frame.k + frame.m || frame.units[slot].is_some() || payload.len() > frame.coded_len {
            return;
        }
        // A parity unit is the coded length exactly.
        if slot >= frame.k && payload.len() != frame.coded_len {
            return;
        }
        let mut unit = payload.to_vec();
        unit.resize(frame.coded_len, 0);
        frame.units[slot] = Some(unit);
        frame.arrived += 1;
        if slot < frame.k {
            frame.source_arrived += 1;
        }
        let complete = frame.source_arrived == frame.k;
        let recoverable = !complete && !frame.fec_failed && frame.arrived >= frame.k;
        if complete || recoverable {
            self.try_finish(out);
        }
    }

    /// Emits the current frame if its source units are all present or can be
    /// rebuilt.
    fn try_finish(&mut self, out: &mut Vec<AvEvent>) {
        let Some(frame) = self.current.as_mut() else { return };
        let mut recovered = false;
        if frame.source_arrived < frame.k {
            match fec::recover(&mut frame.units, frame.k) {
                Ok(rebuilt) => recovered = !rebuilt.is_empty(),
                Err(_) => {
                    frame.fec_failed = true;
                    return;
                }
            }
        }
        let frame = self.current.take().expect("checked above");
        let mut data = Vec::new();
        for unit in frame.units.iter().take(frame.k).flatten() {
            // The unit's own size extension says how much of it is padding.
            let pad = be16(unit);
            if pad + SIZE_EXTENSION_LEN > unit.len() {
                // A corrupt extension: the frame cannot be trusted.
                self.settled = Some(frame.index);
                out.push(AvEvent::VideoLoss { first: frame.index, last: frame.index });
                return;
            }
            data.extend_from_slice(&unit[SIZE_EXTENSION_LEN..unit.len() - pad]);
        }
        self.settled = Some(frame.index);
        if recovered {
            self.frames_recovered += 1;
        }
        let keyframe = is_keyframe(&data, self.hevc);
        if keyframe && !self.parameter_sets.is_empty() {
            let mut with_sets = self.parameter_sets.clone();
            with_sets.extend_from_slice(&data);
            data = with_sets;
        }
        out.push(AvEvent::Video { frame_index: frame.index, keyframe, data });
    }

    /// Gives up on the unfinished frame, reporting it lost.
    fn abandon_current(&mut self, out: &mut Vec<AvEvent>) {
        if let Some(frame) = self.current.take() {
            self.settled = Some(frame.index);
            out.push(AvEvent::VideoLoss { first: frame.index, last: frame.index });
        }
    }

    /// Abandons whatever frame is open, for a caller that knows no more units
    /// of it are coming (a timeout, or the end of the stream).
    pub fn flush(&mut self, out: &mut Vec<AvEvent>) {
        self.abandon_current(out);
    }
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

/// Extracts source audio frames. One packet is one frame: `total_units`
/// equal units back to back, the first the source frame and the rest
/// redundant copies. Decoding only the first matters: handing the decoder the
/// whole payload corrupts every band above about 5 kHz (spec §6).
#[derive(Default)]
pub struct AudioAssembler {
    last: Option<u16>,
}

impl AudioAssembler {
    pub fn ingest(&mut self, header: &AvHeader, payload: &[u8], out: &mut Vec<AvEvent>) {
        if self.last.is_some_and(|l| !newer(header.frame_index, l)) {
            return; // a duplicate or a late packet
        }
        let unit = payload.len() / usize::from(header.total_units).max(1);
        if unit == 0 {
            return;
        }
        self.last = Some(header.frame_index);
        out.push(AvEvent::Audio { frame_index: header.frame_index, codec: header.codec, data: payload[..unit].to_vec() });
    }
}

// ---------------------------------------------------------------------------
// The receiver
// ---------------------------------------------------------------------------

/// Tracks one packet-index sequence: how many packets arrived and how many
/// the indices say went missing.
#[derive(Default)]
struct PacketCounter {
    last: Option<u16>,
    received: u64,
    lost: u64,
}

impl PacketCounter {
    fn see(&mut self, index: u16) {
        self.received += 1;
        match self.last {
            None => self.last = Some(index),
            Some(last) => {
                let gap = index.wrapping_sub(last.wrapping_add(1));
                if gap < 0x8000 {
                    // Forward: everything skipped over is missing so far.
                    self.lost += u64::from(gap);
                    self.last = Some(index);
                } else if index != last {
                    // Late, reordered: it was counted missing, and is not.
                    self.lost = self.lost.saturating_sub(1);
                }
            }
        }
    }
}

/// Everything the client does with received A/V datagrams: authenticate,
/// decrypt, reassemble, recover, and keep the counts the loss report needs.
pub struct AvReceiver {
    crypto: PacketCrypto,
    offsets: OffsetTracker,
    video: VideoAssembler,
    audio: AudioAssembler,
    video_packets: PacketCounter,
    audio_packets: PacketCounter,
    reported: (u64, u64),
    /// Packets dropped for a bad GMAC tag.
    pub auth_failures: u64,
    /// Packets too short or of an unknown shape.
    pub malformed: u64,
}

impl AvReceiver {
    /// `keys` are the console-to-client direction's. `encrypt_payload` is
    /// false only when the streaminfo disabled payload encryption.
    pub fn new(keys: DirectionKeys, encrypt_payload: bool) -> Self {
        Self {
            crypto: PacketCrypto::new(keys, encrypt_payload),
            offsets: OffsetTracker::default(),
            video: VideoAssembler::new(),
            audio: AudioAssembler::default(),
            video_packets: PacketCounter::default(),
            audio_packets: PacketCounter::default(),
            reported: (0, 0),
            auth_failures: 0,
            malformed: 0,
        }
    }

    pub fn set_parameter_sets(&mut self, data: &[u8]) {
        self.video.set_parameter_sets(data);
    }

    pub fn video(&self) -> &VideoAssembler {
        &self.video
    }

    /// Feeds one A/V datagram. Packets that fail authentication or are
    /// malformed are counted and dropped.
    pub fn ingest(&mut self, datagram: &[u8], out: &mut Vec<AvEvent>) {
        let (header, payload) = match open_packet(&mut self.crypto, &mut self.offsets, datagram) {
            Ok(opened) => opened,
            Err(Error::BadTag) => {
                self.auth_failures += 1;
                return;
            }
            Err(_) => {
                self.malformed += 1;
                return;
            }
        };
        match header.media {
            Media::Video => {
                self.video_packets.see(header.packet_index);
                self.video.ingest(&header, &payload, out);
            }
            Media::Audio => {
                self.audio_packets.see(header.packet_index);
                self.audio.ingest(&header, &payload, out);
            }
        }
    }

    /// Packets received and presumed lost (from gaps in the packet indices)
    /// since the last call, for the loss report (spec §8.2). What the
    /// console counts exactly is `[X]`.
    pub fn take_loss_counts(&mut self) -> (u64, u64) {
        let received = self.video_packets.received + self.audio_packets.received;
        let lost = self.video_packets.lost + self.audio_packets.lost;
        let delta = (received.saturating_sub(self.reported.0), lost.saturating_sub(self.reported.1));
        self.reported = (received, lost);
        delta
    }
}

/// Builds a sealed A/V datagram as a console would: `header` (its tag field is
/// overwritten), the type-specific `prefix`, then `payload` encrypted at
/// `keystream_offset`, whose low 32 bits are written into the header. The
/// inverse of [`open_packet`]; used by simulated consoles and tests.
pub fn seal_packet(
    crypto: &mut PacketCrypto,
    header: &AvHeader,
    prefix: &[u8],
    payload: &[u8],
    keystream_offset: u64,
) -> Result<Vec<u8>, Error> {
    let header = AvHeader { keystream_offset: keystream_offset as u32, gmac_tag: 0, ..*header };
    let mut packet = header.build()?.to_vec();
    packet.extend_from_slice(prefix);
    let start = packet.len();
    packet.extend_from_slice(payload);
    let end = packet.len();
    crypto.seal(&mut packet, PacketClass::Av, keystream_offset, start..end)?;
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{derive_direction, Direction};

    // -- header ---------------------------------------------------------------

    #[test]
    fn video_header_fields_land_on_the_documented_bits() {
        let h = AvHeader {
            media: Media::Video,
            extended: false,
            packet_index: 0x004b,
            frame_index: 0x1234,
            unit_index: 5,
            total_units: 12,
            parity_units: 3,
            codec: 6,
            gmac_tag: 0xaabb_ccdd,
            keystream_offset: 0x0001_3060,
        };
        let bytes = h.build().unwrap();
        assert_eq!(bytes[0], 0x02);
        assert_eq!(&bytes[1..3], &[0x00, 0x4b]);
        assert_eq!(&bytes[3..5], &[0x12, 0x34]);
        // unit 5 << 21 | (12-1) << 10 | 3
        assert_eq!(u32::from_be_bytes(bytes[5..9].try_into().unwrap()), (5 << 21) | (11 << 10) | 3);
        assert_eq!(bytes[9], 6);
        assert_eq!(&bytes[10..14], &[0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(&bytes[14..18], &[0x00, 0x01, 0x30, 0x60]);
        assert_eq!(AvHeader::parse(&bytes), Ok(h));
        assert_eq!(h.source_units(), 9);
        assert!(!h.is_parity());
        assert!(AvHeader { unit_index: 9, ..h }.is_parity());
        assert_eq!(h.payload_offset(), 21);
    }

    #[test]
    fn the_extended_bit_and_extremes_round_trip() {
        let h = AvHeader {
            media: Media::Video,
            extended: true,
            packet_index: 0xffff,
            frame_index: 0xffff,
            unit_index: 0x7ff,
            total_units: 0x800,
            parity_units: 0x3ff,
            codec: 0xff,
            gmac_tag: u32::MAX,
            keystream_offset: u32::MAX,
        };
        let bytes = h.build().unwrap();
        assert_eq!(bytes[0], 0x12, "type 2 plus the extended-header bit is the spec's 0x12");
        assert_eq!(AvHeader::parse(&bytes), Ok(h));
        assert_eq!(h.payload_offset(), 18 + 3 + 3);
        assert_eq!(AvHeader { unit_index: 0x800, ..h }.build(), Err(Error::BadStream));
        assert_eq!(AvHeader { total_units: 0x801, ..h }.build(), Err(Error::BadStream));
        assert_eq!(AvHeader { total_units: 0, ..h }.build(), Err(Error::BadStream));
        assert_eq!(AvHeader { parity_units: 0x400, ..h }.build(), Err(Error::BadStream));
    }

    #[test]
    fn audio_packs_byte_wide_fields() {
        let h = AvHeader {
            media: Media::Audio,
            extended: false,
            packet_index: 42,
            frame_index: 99,
            unit_index: 0,
            total_units: 3,
            parity_units: 0x1234,
            codec: CODEC_OPUS,
            gmac_tag: 0,
            keystream_offset: 0x50,
        };
        let bytes = h.build().unwrap();
        assert_eq!(bytes[0], 0x03);
        assert_eq!(&bytes[5..9], &[0x00, 0x02, 0x12, 0x34], "unit 0 | total-1 = 2 | low 16 bits");
        assert_eq!(AvHeader::parse(&bytes), Ok(h));
        assert_eq!(h.payload_offset(), 20);
        assert!(!h.is_parity());
        assert_eq!(AvHeader { unit_index: 0x100, ..h }.build(), Err(Error::BadStream));
    }

    #[test]
    fn short_or_foreign_packets_are_refused() {
        assert_eq!(AvHeader::parse(&[0x02; 17]), Err(Error::Truncated));
        assert_eq!(AvHeader::parse(&[0x05; 18]), Err(Error::BadStream));
        assert_eq!(AvHeader::parse(&[0x00; 18]), Err(Error::BadStream));
    }

    // -- annex b ----------------------------------------------------------------

    #[test]
    fn nal_scanning_and_keyframe_detection() {
        let idr = [0, 0, 0, 1, 0x65, 9, 9, 0, 0, 1, 0x41, 1];
        assert!(is_keyframe(&idr, false));
        assert!(!is_keyframe(&[0, 0, 1, 0x41, 5, 5], false));
        assert!(!is_keyframe(&[], false));
        // HEVC IDR_W_RADL is type 19: header byte 19 << 1.
        assert!(is_keyframe(&[0, 0, 0, 1, 19 << 1, 1, 0xaa], true));
        assert!(!is_keyframe(&[0, 0, 0, 1, 1 << 1, 1, 0xaa], true));
        let nals = annex_b_nals(&idr);
        assert_eq!(nals, vec![&[0x65, 9, 9][..], &[0x41, 1][..]]);
    }

    #[test]
    fn codec_is_judged_from_the_parameter_sets() {
        assert!(!parameter_sets_are_hevc(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]));
        assert!(parameter_sets_are_hevc(&[0, 0, 0, 1, 32 << 1, 1, 7, 0, 0, 0, 1, 33 << 1, 1, 8]));
        assert!(!parameter_sets_are_hevc(&[]));
    }

    // -- video reassembly -----------------------------------------------------------

    /// A video unit as it looks after decryption: size extension, then slice
    /// bytes, with `pad` the zero padding the console would round the unit
    /// up by.
    fn unit_payload(slice: &[u8], pad: usize) -> Vec<u8> {
        let mut p = (pad as u16).to_be_bytes().to_vec();
        p.extend_from_slice(slice);
        p
    }

    fn vheader(frame: u16, unit: u16, k: u16, m: u16) -> AvHeader {
        AvHeader {
            media: Media::Video,
            extended: false,
            packet_index: 0,
            frame_index: frame,
            unit_index: unit,
            total_units: k + m,
            parity_units: m,
            codec: 6,
            gmac_tag: 0,
            keystream_offset: 0,
        }
    }

    /// Builds a coded frame: `k` source units over `slices` (each shorter
    /// than `coded_len - 2`), plus `m` parity units.
    fn coded_frame(slices: &[Vec<u8>], m: usize, coded_len: usize) -> Vec<Vec<u8>> {
        let mut sources: Vec<Vec<u8>> = slices
            .iter()
            .map(|s| {
                let pad = coded_len - SIZE_EXTENSION_LEN - s.len();
                let mut u = unit_payload(s, pad);
                u.resize(coded_len, 0);
                u
            })
            .collect();
        let refs: Vec<&[u8]> = sources.iter().map(Vec::as_slice).collect();
        let parity = fec::encode(&refs, m).unwrap();
        // On the wire a source unit is sent without its padding.
        for (u, s) in sources.iter_mut().zip(slices) {
            u.truncate(SIZE_EXTENSION_LEN + s.len());
        }
        sources.into_iter().chain(parity).collect()
    }

    fn slices() -> Vec<Vec<u8>> {
        vec![
            vec![0, 0, 0, 1, 0x65, 1, 2, 3, 4, 5, 6],
            vec![7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19],
            vec![20, 21, 22, 23, 24, 25],
        ]
    }

    #[test]
    fn a_frame_is_emitted_the_moment_its_last_source_unit_arrives() {
        let mut v = VideoAssembler::new();
        v.set_parameter_sets(&[0, 0, 0, 1, 0x67, 0xaa]);
        let units = coded_frame(&slices(), 2, 16);
        let mut out = Vec::new();
        for (i, u) in units.iter().take(3).enumerate() {
            assert!(out.is_empty(), "nothing before the last source unit");
            v.ingest(&vheader(7, i as u16, 3, 2), u, &mut out);
        }
        let expected: Vec<u8> = [&[0, 0, 0, 1, 0x67, 0xaa][..], &slices().concat()].concat();
        assert_eq!(out, vec![AvEvent::Video { frame_index: 7, keyframe: true, data: expected }]);
        // Parity units arriving afterwards are stale and change nothing.
        for (i, u) in units.iter().enumerate().skip(3) {
            v.ingest(&vheader(7, i as u16, 3, 2), u, &mut out);
        }
        assert_eq!(out.len(), 1);
        assert_eq!(v.frames_recovered, 0);
    }

    #[test]
    fn missing_source_units_are_rebuilt_from_parity() {
        for lost in [vec![0], vec![1], vec![2], vec![0, 2], vec![1, 2]] {
            let mut v = VideoAssembler::new();
            let units = coded_frame(&slices(), 2, 16);
            let mut out = Vec::new();
            for (i, u) in units.iter().enumerate() {
                if !lost.contains(&i) {
                    v.ingest(&vheader(3, i as u16, 3, 2), u, &mut out);
                }
            }
            assert_eq!(
                out,
                vec![AvEvent::Video { frame_index: 3, keyframe: true, data: slices().concat() }],
                "lost {lost:?}"
            );
            assert_eq!(v.frames_recovered, 1);
        }
    }

    #[test]
    fn a_recovered_unit_regains_its_exact_length_from_its_size_extension() {
        let mut v = VideoAssembler::new();
        let units = coded_frame(&slices(), 1, 16);
        let mut out = Vec::new();
        // Unit 1 (13 bytes of slice, 1 byte of padding) is the lost one.
        v.ingest(&vheader(0, 0, 3, 1), &units[0], &mut out);
        v.ingest(&vheader(0, 2, 3, 1), &units[2], &mut out);
        v.ingest(&vheader(0, 3, 3, 1), &units[3], &mut out);
        let AvEvent::Video { data, .. } = &out[0] else { panic!("{out:?}") };
        assert_eq!(data, &slices().concat());
        assert_eq!(data.len(), 11 + 13 + 6, "no padding bytes leaked into the frame");
    }

    #[test]
    fn too_few_units_loses_the_frame_when_the_next_one_starts() {
        let mut v = VideoAssembler::new();
        let units = coded_frame(&slices(), 1, 16);
        let mut out = Vec::new();
        v.ingest(&vheader(10, 0, 3, 1), &units[0], &mut out);
        v.ingest(&vheader(10, 3, 3, 1), &units[3], &mut out);
        assert!(out.is_empty(), "2 of the 3 needed");
        let next = coded_frame(&slices(), 1, 16);
        v.ingest(&vheader(11, 0, 3, 1), &next[0], &mut out);
        assert_eq!(out, vec![AvEvent::VideoLoss { first: 10, last: 10 }]);
        // The late unit of the abandoned frame is ignored.
        v.ingest(&vheader(10, 1, 3, 1), &units[1], &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn skipped_frame_indices_are_reported_as_a_range() {
        let mut v = VideoAssembler::new();
        let mut out = Vec::new();
        let one = coded_frame(&[vec![1, 2, 3, 4]], 1, 8);
        v.ingest(&vheader(5, 0, 1, 1), &one[0], &mut out);
        assert_eq!(out.len(), 1);
        v.ingest(&vheader(9, 0, 1, 1), &one[0], &mut out);
        assert_eq!(out[1], AvEvent::VideoLoss { first: 6, last: 8 });
        assert!(matches!(out[2], AvEvent::Video { frame_index: 9, .. }));
        // Wrap-around: 0xffff then 1 skips frame 0.
        let mut v = VideoAssembler::new();
        let mut out = Vec::new();
        v.ingest(&vheader(0xffff, 0, 1, 1), &one[0], &mut out);
        v.ingest(&vheader(1, 0, 1, 1), &one[0], &mut out);
        assert_eq!(out[1], AvEvent::VideoLoss { first: 0, last: 0 });
    }

    #[test]
    fn duplicates_stragglers_and_bad_geometry_are_dropped() {
        let mut v = VideoAssembler::new();
        let units = coded_frame(&slices(), 1, 16);
        let mut out = Vec::new();
        v.ingest(&vheader(1, 0, 3, 1), &units[0], &mut out);
        v.ingest(&vheader(1, 0, 3, 1), &units[0], &mut out);
        v.ingest(&vheader(1, 9, 3, 1), &units[0], &mut out);
        assert!(out.is_empty());
        v.ingest(&vheader(1, 1, 3, 1), &units[1], &mut out);
        v.ingest(&vheader(1, 2, 3, 1), &units[2], &mut out);
        assert_eq!(out.len(), 1);
        v.ingest(&vheader(0, 0, 3, 1), &units[0], &mut out);
        assert_eq!(out.len(), 1, "an older frame is stale");
        // A frame claiming more units than GF(256) can code is refused.
        let huge = AvHeader { total_units: 300, parity_units: 40, ..vheader(2, 0, 1, 1) };
        v.ingest(&huge, &units[0], &mut out);
        assert_eq!(v.frames_refused, 1);
        // A parity unit of the wrong length is dropped.
        let mut v = VideoAssembler::new();
        v.ingest(&vheader(4, 0, 3, 1), &units[0], &mut out);
        v.ingest(&vheader(4, 3, 3, 1), &units[3][..8], &mut out);
        assert_eq!(v.current.as_ref().unwrap().arrived, 1);
    }

    #[test]
    fn a_frame_that_starts_with_a_parity_unit_still_gets_the_right_geometry() {
        let mut v = VideoAssembler::new();
        let units = coded_frame(&slices(), 2, 16);
        let mut out = Vec::new();
        for &i in &[3usize, 4, 0] {
            v.ingest(&vheader(2, i as u16, 3, 2), &units[i], &mut out);
        }
        // 3 units of any kind are enough: unit 0 plus both parity rebuilds 1 and 2.
        assert_eq!(out, vec![AvEvent::Video { frame_index: 2, keyframe: true, data: slices().concat() }]);
    }

    #[test]
    fn a_non_keyframe_is_not_given_parameter_sets() {
        let mut v = VideoAssembler::new();
        v.set_parameter_sets(&[0, 0, 0, 1, 0x67, 1]);
        let mut out = Vec::new();
        let p = coded_frame(&[vec![0, 0, 0, 1, 0x41, 9, 9, 9]], 1, 12);
        v.ingest(&vheader(1, 0, 1, 1), &p[0], &mut out);
        assert_eq!(out, vec![AvEvent::Video { frame_index: 1, keyframe: false, data: vec![0, 0, 0, 1, 0x41, 9, 9, 9] }]);
    }

    #[test]
    fn flush_abandons_the_open_frame() {
        let mut v = VideoAssembler::new();
        let units = coded_frame(&slices(), 1, 16);
        let mut out = Vec::new();
        v.ingest(&vheader(6, 0, 3, 1), &units[0], &mut out);
        v.flush(&mut out);
        assert_eq!(out, vec![AvEvent::VideoLoss { first: 6, last: 6 }]);
    }

    // -- audio ------------------------------------------------------------------------

    #[test]
    fn audio_emits_only_the_first_of_its_equal_units() {
        let mut a = AudioAssembler::default();
        let mut out = Vec::new();
        let h = AvHeader {
            media: Media::Audio,
            extended: false,
            packet_index: 1,
            frame_index: 10,
            unit_index: 0,
            total_units: 3,
            parity_units: 0,
            codec: CODEC_OPUS,
            gmac_tag: 0,
            keystream_offset: 0,
        };
        let payload: Vec<u8> = (0..240u32).map(|i| (i / 80) as u8).collect(); // three 80-byte units
        a.ingest(&h, &payload, &mut out);
        assert_eq!(out, vec![AvEvent::Audio { frame_index: 10, codec: 5, data: vec![0; 80] }]);
        a.ingest(&h, &payload, &mut out);
        assert_eq!(out.len(), 1, "the same frame again is a duplicate");
        a.ingest(&AvHeader { frame_index: 11, ..h }, &payload, &mut out);
        assert_eq!(out.len(), 2);
        a.ingest(&AvHeader { frame_index: 12, ..h }, &[], &mut out);
        assert_eq!(out.len(), 2, "an empty payload yields nothing");
    }

    // -- the receiver, with crypto -------------------------------------------------------

    fn keys() -> DirectionKeys {
        derive_direction(&[0x42; 66], Direction::ConsoleToClient, &[0x17; 16])
    }

    #[test]
    fn a_sealed_packet_opens_and_a_tampered_one_does_not() {
        let mut sender = PacketCrypto::new(keys(), true);
        let h = vheader(1, 0, 1, 1);
        let wire = seal_packet(&mut sender, &h, &[0, 0, 0], b"unit payload bytes", 0x1000).unwrap();
        assert_ne!(&wire[21..], b"unit payload bytes", "the payload is encrypted");
        let mut receiver = PacketCrypto::new(keys(), true);
        let mut offsets = OffsetTracker::default();
        let (header, payload) = open_packet(&mut receiver, &mut offsets, &wire).unwrap();
        assert_eq!(payload, b"unit payload bytes");
        assert_eq!((header.frame_index, header.keystream_offset), (1, 0x1000));
        let mut bad = wire.clone();
        bad[30] ^= 1;
        assert_eq!(open_packet(&mut receiver, &mut offsets, &bad), Err(Error::BadTag));
        assert_eq!(open_packet(&mut receiver, &mut offsets, &wire[..21]), Err(Error::Truncated));
        // A different key fails the tag.
        let mut other = PacketCrypto::new(derive_direction(&[1; 66], Direction::ConsoleToClient, &[2; 16]), true);
        assert_eq!(open_packet(&mut other, &mut OffsetTracker::default(), &wire), Err(Error::BadTag));
    }

    #[test]
    fn keystream_offsets_past_the_32_bit_wrap_still_authenticate() {
        let mut sender = PacketCrypto::new(keys(), true);
        let mut rx = AvReceiver::new(keys(), true);
        let h = vheader(1, 0, 1, 1);
        let before = seal_packet(&mut sender, &h, &[0; 3], b"aaaa", 0xffff_fff0).unwrap();
        let after = seal_packet(&mut sender, &AvHeader { frame_index: 2, ..h }, &[0; 3], b"bbbb", 0x1_0000_0020).unwrap();
        let mut out = Vec::new();
        rx.ingest(&before, &mut out);
        rx.ingest(&after, &mut out);
        assert_eq!(rx.auth_failures, 0, "the 64-bit position, not the wrapped 32-bit one, keys the MAC");
        assert_eq!(rx.malformed, 0);
    }

    #[test]
    fn the_receiver_reassembles_a_lossy_sealed_frame_and_counts_packet_loss() {
        let mut console = PacketCrypto::new(keys(), true);
        let mut rx = AvReceiver::new(keys(), true);
        rx.set_parameter_sets(&[0, 0, 0, 1, 0x67, 0x42]);
        let units = coded_frame(&slices(), 2, 16);
        let mut offset = 0u64;
        let mut out = Vec::new();
        for (i, u) in units.iter().enumerate() {
            let h = AvHeader { packet_index: 100 + i as u16, ..vheader(50, i as u16, 3, 2) };
            let wire = seal_packet(&mut console, &h, &[0, 0, 0], u, offset).unwrap();
            offset += (wire.len() - 21).next_multiple_of(16) as u64;
            if i == 1 {
                continue; // lost on the wire
            }
            rx.ingest(&wire, &mut out);
        }
        // Audio shares nothing with video's sequence.
        let audio = AvHeader {
            media: Media::Audio,
            extended: false,
            packet_index: 7,
            frame_index: 1,
            unit_index: 0,
            total_units: 2,
            parity_units: 0,
            codec: CODEC_OPUS,
            gmac_tag: 0,
            keystream_offset: 0,
        };
        let wire = seal_packet(&mut console, &audio, &[0, 0], &[9; 20], offset).unwrap();
        rx.ingest(&wire, &mut out);
        let videos: Vec<_> = out.iter().filter(|e| matches!(e, AvEvent::Video { .. })).collect();
        assert_eq!(videos.len(), 1);
        match videos[0] {
            AvEvent::Video { data, keyframe, .. } => {
                assert!(keyframe);
                assert_eq!(data, &[&[0, 0, 0, 1, 0x67, 0x42][..], &slices().concat()].concat());
            }
            _ => unreachable!(),
        }
        assert!(out.contains(&AvEvent::Audio { frame_index: 1, codec: 5, data: vec![9; 10] }));
        // 4 video packets arrived of 5 (one index skipped), plus 1 audio.
        assert_eq!(rx.take_loss_counts(), (5, 1));
        assert_eq!(rx.take_loss_counts(), (0, 0), "counts are per interval");
        assert_eq!(rx.video().frames_recovered, 1);
    }

    #[test]
    fn garbage_is_counted_and_dropped() {
        let mut rx = AvReceiver::new(keys(), true);
        let mut out = Vec::new();
        rx.ingest(&[0x02; 10], &mut out);
        rx.ingest(&[0x02; 40], &mut out);
        assert!(out.is_empty());
        assert_eq!((rx.malformed, rx.auth_failures), (1, 1));
    }

    #[test]
    fn packet_counter_handles_reorder_and_wrap() {
        let mut c = PacketCounter::default();
        for i in [0xfffe, 0xffff, 0, 3, 2, 4] {
            c.see(i);
        }
        // 0xfffe, 0xffff, 0 fine; 3 skips 1 and 2 (lost 2); 2 arrives late (lost 1); 4 fine.
        assert_eq!((c.received, c.lost), (6, 1));
    }
}
