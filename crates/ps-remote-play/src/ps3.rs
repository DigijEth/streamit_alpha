//! PS3 Remote Play: the older protocol the PS3 spoke to the PSP and Vita.
//!
//! Nothing like the PS4/PS5 protocol: HTTP on TCP 9293 with `PREMO-*`
//! headers, a chunked audio/video stream, and AES-128-CBC.
//!
//! 1. **Find / wake**: a 4-byte UDP `SRCH` to port 9293, answered by a
//!    156-byte `RESP` (MAC, nickname); Wake-on-LAN for a sleeping console.
//! 2. **Session**: `GET /sce/premo/session` with the pairing's PSP id and
//!    owner name. The reply carries `SessionID` and `PREMO-Nonce`.
//! 3. **Keys**: `xor_pkey = pkey ^ skey0`, `xor_nonce = nonce ^ skey2`.
//!    `skey0..2` are Sony's ([`crate::constants`]); `pkey`, the PSP id
//!    and MAC come from pairing (a PSP export, or a jailbroken PS3's own
//!    registry).
//! 4. **Stream**: `GET /sce/premo/session/video` and `/audio`, each a
//!    stream of `XXXXXX\r\n`-length chunks holding a 32-byte header and a
//!    payload. Key frames and audio are AES-CBC encrypted with
//!    `xor_pkey`, IV `xor_nonce`, restarted per packet, whole blocks only.
//!
//! The protocol was learned from Open Remote Play's source (2009); this is
//! StreamIt's own implementation.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use aes::Aes128;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;

use crate::Error;

/// TCP (session, streams) and UDP (search) port.
pub const PORT: u16 = 9293;
/// `PREMO-Version` the client declares.
pub const PREMO_VERSION: &str = "0.3";
/// The `User-Agent` the PS3 expects.
pub const USER_AGENT: &str = "premo/1.0.0 libhttp/1.0.0";
pub const PATH_SESSION: &str = "/sce/premo/session";
pub const PATH_CTRL: &str = "/sce/premo/session/ctrl";
pub const PATH_VIDEO: &str = "/sce/premo/session/video";
pub const PATH_AUDIO: &str = "/sce/premo/session/audio";
pub const PATH_PAD: &str = "/sce/premo/session/pad";
/// Size of one controller state record.
pub const PAD_STATE_LEN: usize = 128;

// ---------------------------------------------------------------------------
// Discovery and wake
// ---------------------------------------------------------------------------

/// The search datagram.
pub const SRCH: [u8; 4] = *b"SRCH";
/// Length of the console's `RESP` reply.
pub const RESP_LEN: usize = 156;

/// A PS3's reply to `SRCH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps3Announce {
    pub mac: [u8; 6],
    pub nickname: String,
    /// 12 bytes of console data after the name (meaning not established).
    pub npx: [u8; 12],
}

/// Parses `RESP`: `"RESP"`, 6 unknown bytes, MAC at 10, a NUL-padded
/// 128-byte nickname at 16, then 12 bytes at 144.
pub fn parse_announce(datagram: &[u8]) -> Option<Ps3Announce> {
    if datagram.len() < RESP_LEN || &datagram[..4] != b"RESP" {
        return None;
    }
    let name = &datagram[16..144];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    Some(Ps3Announce {
        mac: datagram[10..16].try_into().ok()?,
        nickname: String::from_utf8_lossy(&name[..end]).into_owned(),
        npx: datagram[144..156].try_into().ok()?,
    })
}

/// A Wake-on-LAN magic packet for the console's MAC: six `0xff` then the
/// MAC sixteen times.
pub fn wake_on_lan_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut packet = [0xffu8; 102];
    for i in 0..16 {
        packet[6 + i * 6..12 + i * 6].copy_from_slice(mac);
    }
    packet
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// Sony's three PS3 session keys; see [`crate::constants`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ps3SessionKeys {
    pub skey0: [u8; 16],
    pub skey1: [u8; 16],
    pub skey2: [u8; 16],
}

/// What pairing gave the client: the registered PSP's id, key, MAC and
/// owner name. From a PSP export, or read off a jailbroken PS3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps3Pairing {
    pub psp_id: [u8; 16],
    pub pkey: [u8; 16],
    pub psp_mac: [u8; 6],
    pub psp_owner: String,
}

/// Which request an auth value is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// Opening the streams.
    Normal,
    /// `/ctrl` bitrate change (internet sessions).
    ChangeBitrate,
    /// Ending the session (internet sessions).
    SessionTerm,
}

/// One session's keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ps3Crypto {
    pub xor_pkey: [u8; 16],
    pub xor_nonce: [u8; 16],
}

type CbcEnc = cbc::Encryptor<Aes128>;
type CbcDec = cbc::Decryptor<Aes128>;

impl Ps3Crypto {
    /// From the pairing key and the session's `PREMO-Nonce` (base64).
    pub fn new(pairing: &Ps3Pairing, nonce_b64: &str, keys: &Ps3SessionKeys) -> Result<Self, Error> {
        let nonce = B64.decode(nonce_b64.trim()).map_err(|_| Error::BadBase64)?;
        let nonce: [u8; 16] = nonce.get(..16).and_then(|n| n.try_into().ok()).ok_or(Error::BadBase64)?;
        Ok(Self {
            xor_pkey: std::array::from_fn(|i| pairing.pkey[i] ^ keys.skey0[i]),
            xor_nonce: std::array::from_fn(|i| nonce[i] ^ keys.skey2[i]),
        })
    }

    /// `PREMO-Auth`: the PSP's MAC, zero-padded to one block, AES-CBC
    /// encrypted under `xor_pkey` (IV `xor_nonce`), base64. For a bitrate
    /// change or session end, the key's first four bytes are first XORed
    /// with `"cha"`+(`'n'`+17) or `"ses"`+(`'s'`+17).
    pub fn auth(&self, kind: AuthKind, psp_mac: &[u8; 6]) -> String {
        let mut key = self.xor_pkey;
        let tag: Option<[u8; 4]> = match kind {
            AuthKind::Normal => None,
            AuthKind::ChangeBitrate => Some([b'c', b'h', b'a', b'n' + 17]),
            AuthKind::SessionTerm => Some([b's', b'e', b's', b's' + 17]),
        };
        if let Some(tag) = tag {
            for (k, t) in key[..4].iter_mut().zip(tag) {
                *k ^= t;
            }
        }
        let mut block = [0u8; 16];
        block[..6].copy_from_slice(psp_mac);
        let mut enc = CbcEnc::new((&key).into(), (&self.xor_nonce).into());
        enc.encrypt_block_mut((&mut block).into());
        B64.encode(block)
    }

    /// Decrypts a stream payload in place: whole 16-byte blocks only (a
    /// tail shorter than a block is sent in the clear), IV restarted per
    /// packet.
    pub fn decrypt_payload(&self, data: &mut [u8]) {
        let whole = data.len() - data.len() % 16;
        let mut dec = CbcDec::new((&self.xor_pkey).into(), (&self.xor_nonce).into());
        for block in data[..whole].chunks_exact_mut(16) {
            dec.decrypt_block_mut(block.into());
        }
    }

    /// The controller-state cipher for internet sessions. Unlike stream
    /// payloads, its CBC chain runs on across every state sent.
    pub fn pad_cipher(&self) -> PadCipher {
        PadCipher { enc: CbcEnc::new((&self.xor_pkey).into(), (&self.xor_nonce).into()) }
    }
}

/// Encrypts controller states, chaining across calls.
pub struct PadCipher {
    enc: CbcEnc,
}

impl PadCipher {
    pub fn encrypt(&mut self, state: &mut [u8; PAD_STATE_LEN]) {
        for block in state.chunks_exact_mut(16) {
            self.enc.encrypt_block_mut(block.into());
        }
    }
}

/// The headers for `GET /sce/premo/session`. `psn_login` is set only for a
/// session over the internet.
pub fn session_request_headers(pairing: &Ps3Pairing, host: &str, psn_login: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Host", format!("{host}:{PORT}")),
        ("User-Agent", USER_AGENT.to_string()),
        ("Accept", "*/*;q=0.01".to_string()),
        ("Accept-Charset", "iso-8859-1;q=0.01".to_string()),
        ("PREMO-PSPID", B64.encode(pairing.psp_id)),
        ("PREMO-Version", PREMO_VERSION.to_string()),
        ("PREMO-Mode", "PREMO".to_string()),
        ("PREMO-Platform-Info", "PSP".to_string()),
        ("PREMO-Pad-Info", "PSP-Pad".to_string()),
        ("PREMO-UserName", B64.encode(pairing.psp_owner.as_bytes())),
        ("PREMO-Trans", "capable".to_string()),
    ];
    if let Some(login) = psn_login {
        headers.push(("PREMO-SIGNIN-ID", B64.encode(login.as_bytes())));
    }
    headers.push(("Connection", "Keep-Alive".to_string()));
    headers
}

// ---------------------------------------------------------------------------
// The audio/video stream
// ---------------------------------------------------------------------------

/// Size of a stream packet's header.
pub const PACKET_HEADER_LEN: usize = 32;

/// What a stream packet is, from its two magic bytes (`0x80`, kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    /// `0xff` / `0xfe`: H.264 video.
    H264,
    /// `0xfb`: MPEG-4 part 2 video.
    Mpeg4,
    /// `0x80`: AAC audio.
    Aac,
    /// `0xfc`: ATRAC3 audio.
    Atrac3,
    /// `0xfd`: the console asks the client to restart the stream.
    Restore,
    /// `0x81`: the console is powering off.
    Shutdown,
}

/// One stream packet, header parsed, payload decrypted if it was encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPacket {
    pub kind: PacketKind,
    pub frame: u16,
    pub clock: u32,
    pub payload: Vec<u8>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// Parses one chunk body (header + payload) and decrypts it where the
/// protocol encrypts: H.264 key frames (`unk6 == 0x0401`), MPEG-4 key
/// frames (`unk6` 0x0001 or 0x0401), and audio whose `unk8` is non-zero.
pub fn parse_packet(chunk: &[u8], crypto: &Ps3Crypto) -> Result<StreamPacket, Error> {
    if chunk.len() < 2 || chunk[0] != 0x80 {
        return Err(Error::BadStream);
    }
    let kind = match chunk[1] {
        0xff | 0xfe => PacketKind::H264,
        0xfb => PacketKind::Mpeg4,
        0x80 => PacketKind::Aac,
        0xfc => PacketKind::Atrac3,
        0xfd => PacketKind::Restore,
        0x81 => PacketKind::Shutdown,
        _ => return Err(Error::BadStream),
    };
    if matches!(kind, PacketKind::Restore | PacketKind::Shutdown) {
        return Ok(StreamPacket { kind, frame: 0, clock: 0, payload: Vec::new() });
    }
    if chunk.len() < PACKET_HEADER_LEN {
        return Err(Error::Truncated);
    }
    let declared = usize::from(u16::from_be_bytes([chunk[16], chunk[17]]));
    // The header's length wins over the chunk's (MPEG-4 streams disagree).
    let available = chunk.len() - PACKET_HEADER_LEN;
    let mut payload = chunk[PACKET_HEADER_LEN..PACKET_HEADER_LEN + declared.min(available)].to_vec();
    let (unk6, unk8) = (le16(chunk, 22), le16(chunk, 26));
    let encrypted = match kind {
        PacketKind::H264 => unk6 == 0x0401,
        PacketKind::Mpeg4 => unk6 == 0x0001 || unk6 == 0x0401,
        PacketKind::Aac | PacketKind::Atrac3 => unk8 != 0,
        _ => false,
    };
    if encrypted {
        crypto.decrypt_payload(&mut payload);
        // A decrypted H.264 key frame starts with a 00 start-code byte; a
        // wrong key shows up here first.
        if kind == PacketKind::H264 && payload.first() != Some(&0x00) {
            return Err(Error::BadKey);
        }
    }
    Ok(StreamPacket {
        kind,
        frame: u16::from_be_bytes([chunk[2], chunk[3]]),
        clock: u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
        payload,
    })
}

/// Splits the stream body into chunks: an optional CRLF, a 6-hex-digit
/// length and CRLF, then that many bytes. Feed bytes as they arrive.
#[derive(Default)]
pub struct ChunkReader {
    buffer: Vec<u8>,
}

impl ChunkReader {
    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// The next whole chunk, or `None` until more data arrives.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        let mut start = 0;
        if self.buffer.first() == Some(&b'\r') {
            start += 1;
        }
        if self.buffer.get(start) == Some(&b'\n') {
            start += 1;
        }
        if self.buffer.len() < start + 8 {
            return Ok(None);
        }
        let head = &self.buffer[start..start + 8];
        if &head[6..8] != b"\r\n" {
            return Err(Error::BadStream);
        }
        let len_text = std::str::from_utf8(&head[..6]).map_err(|_| Error::BadStream)?;
        let len = usize::from_str_radix(len_text, 16).map_err(|_| Error::BadStream)?;
        let body = start + 8;
        if self.buffer.len() < body + len {
            return Ok(None);
        }
        let chunk = self.buffer[body..body + len].to_vec();
        self.buffer.drain(..body + len);
        Ok(Some(chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Ps3SessionKeys {
        Ps3SessionKeys { skey0: [0x10; 16], skey1: [0x20; 16], skey2: [0x30; 16] }
    }
    fn pairing() -> Ps3Pairing {
        Ps3Pairing { psp_id: [7; 16], pkey: [0x55; 16], psp_mac: [1, 2, 3, 4, 5, 6], psp_owner: "player".into() }
    }
    fn crypto() -> Ps3Crypto {
        Ps3Crypto::new(&pairing(), &B64.encode([0x66u8; 16]), &keys()).unwrap()
    }

    #[test]
    fn keys_are_the_pairing_key_and_nonce_xored_with_sonys_keys() {
        let c = crypto();
        assert_eq!(c.xor_pkey, [0x55 ^ 0x10; 16]);
        assert_eq!(c.xor_nonce, [0x66 ^ 0x30; 16]);
        assert_eq!(Ps3Crypto::new(&pairing(), "!!", &keys()), Err(Error::BadBase64));
    }

    #[test]
    fn auth_encrypts_the_mac_and_tags_the_key_per_request() {
        let c = crypto();
        let normal = B64.decode(c.auth(AuthKind::Normal, &[1, 2, 3, 4, 5, 6])).unwrap();
        let mut back: [u8; 16] = normal.clone().try_into().unwrap();
        CbcDec::new((&c.xor_pkey).into(), (&c.xor_nonce).into()).decrypt_block_mut((&mut back).into());
        assert_eq!(back, [1, 2, 3, 4, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

        let bitrate = c.auth(AuthKind::ChangeBitrate, &[1, 2, 3, 4, 5, 6]);
        let term = c.auth(AuthKind::SessionTerm, &[1, 2, 3, 4, 5, 6]);
        assert_ne!(bitrate, B64.encode(&normal));
        assert_ne!(bitrate, term);
        let mut key = c.xor_pkey;
        for (k, t) in key[..4].iter_mut().zip([b'c', b'h', b'a', b'n' + 17]) {
            *k ^= t;
        }
        let mut block = [0u8; 16];
        block[..6].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        CbcEnc::new((&key).into(), (&c.xor_nonce).into()).encrypt_block_mut((&mut block).into());
        assert_eq!(bitrate, B64.encode(block));
    }

    fn packet(kind_byte: u8, unk6: u16, unk8: u16, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; PACKET_HEADER_LEN];
        p[0] = 0x80;
        p[1] = kind_byte;
        p[2..4].copy_from_slice(&7u16.to_be_bytes());
        p[4..8].copy_from_slice(&90_000u32.to_be_bytes());
        p[16..18].copy_from_slice(&(payload.len() as u16).to_be_bytes());
        p[22..24].copy_from_slice(&unk6.to_le_bytes());
        p[26..28].copy_from_slice(&unk8.to_le_bytes());
        p.extend_from_slice(payload);
        p
    }

    fn encrypt_like_the_console(c: &Ps3Crypto, data: &mut [u8]) {
        let whole = data.len() - data.len() % 16;
        let mut enc = CbcEnc::new((&c.xor_pkey).into(), (&c.xor_nonce).into());
        for block in data[..whole].chunks_exact_mut(16) {
            enc.encrypt_block_mut(block.into());
        }
    }

    #[test]
    fn h264_key_frames_are_decrypted_and_others_pass_through() {
        let c = crypto();
        let frame: Vec<u8> = [0u8, 0, 0, 1, 0x65].iter().copied().chain((0..40).map(|i| i as u8)).collect();
        let mut wire = frame.clone();
        encrypt_like_the_console(&c, &mut wire);
        assert_ne!(wire, frame);

        let key_frame = parse_packet(&packet(0xff, 0x0401, 0, &wire), &c).unwrap();
        assert_eq!(key_frame.kind, PacketKind::H264);
        assert_eq!(key_frame.payload, frame, "whole blocks decrypted, 13-byte tail untouched");
        assert_eq!((key_frame.frame, key_frame.clock), (7, 90_000));

        let delta = parse_packet(&packet(0xfe, 0x0000, 0, &frame), &c).unwrap();
        assert_eq!(delta.payload, frame, "a non-key frame is not encrypted");

        let mut wrong = frame.clone();
        encrypt_like_the_console(&Ps3Crypto { xor_pkey: [9; 16], xor_nonce: [9; 16] }, &mut wrong);
        assert_eq!(parse_packet(&packet(0xff, 0x0401, 0, &wrong), &c), Err(Error::BadKey));
    }

    #[test]
    fn audio_is_decrypted_when_flagged_and_control_packets_are_recognised() {
        let c = crypto();
        let audio: Vec<u8> = (0..64).collect();
        let mut wire = audio.clone();
        encrypt_like_the_console(&c, &mut wire);
        assert_eq!(parse_packet(&packet(0xfc, 0, 1, &wire), &c).unwrap().payload, audio);
        assert_eq!(parse_packet(&packet(0x80, 0, 0, &audio), &c).unwrap().payload, audio);
        assert_eq!(parse_packet(&[0x80, 0xfd], &c).unwrap().kind, PacketKind::Restore);
        assert_eq!(parse_packet(&[0x80, 0x81], &c).unwrap().kind, PacketKind::Shutdown);
        assert_eq!(parse_packet(&[0x81, 0xff], &c), Err(Error::BadStream));
    }

    #[test]
    fn chunks_are_split_across_arbitrary_reads() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"000003\r\nabc\r\n00000a\r\n0123456789");
        let mut reader = ChunkReader::default();
        let mut got = Vec::new();
        for byte in stream {
            reader.push(&[byte]);
            while let Some(chunk) = reader.next_chunk().unwrap() {
                got.push(chunk);
            }
        }
        assert_eq!(got, vec![b"abc".to_vec(), b"0123456789".to_vec()]);

        let mut bad = ChunkReader::default();
        bad.push(b"zzzzzz\r\nxx");
        assert_eq!(bad.next_chunk(), Err(Error::BadStream));
    }

    #[test]
    fn the_pad_cipher_chains_across_states() {
        let c = crypto();
        let mut pad = c.pad_cipher();
        let (mut first, mut second) = ([0u8; PAD_STATE_LEN], [0u8; PAD_STATE_LEN]);
        pad.encrypt(&mut first);
        pad.encrypt(&mut second);
        assert_ne!(first, second, "the same state encrypts differently the second time");
    }

    #[test]
    fn announce_and_wake_packets() {
        let mut resp = vec![0u8; RESP_LEN];
        resp[..4].copy_from_slice(b"RESP");
        resp[10..16].copy_from_slice(&[0xaa, 0xbb, 0xcc, 1, 2, 3]);
        resp[16..21].copy_from_slice(b"MyPS3");
        let a = parse_announce(&resp).unwrap();
        assert_eq!(a.mac, [0xaa, 0xbb, 0xcc, 1, 2, 3]);
        assert_eq!(a.nickname, "MyPS3");
        assert_eq!(parse_announce(&resp[..100]), None);

        let wol = wake_on_lan_packet(&a.mac);
        assert_eq!(&wol[..6], &[0xff; 6]);
        assert_eq!(&wol[96..102], &a.mac);
    }

    #[test]
    fn session_headers_carry_the_pairing() {
        let h = session_request_headers(&pairing(), "192.0.2.10", None);
        let get = |name: &str| h.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone());
        assert_eq!(get("PREMO-PSPID"), Some(B64.encode([7u8; 16])));
        assert_eq!(get("PREMO-UserName"), Some(B64.encode("player")));
        assert_eq!(get("PREMO-Version"), Some("0.3".into()));
        assert_eq!(get("Host"), Some("192.0.2.10:9293".into()));
        assert_eq!(get("PREMO-SIGNIN-ID"), None);
        let remote = session_request_headers(&pairing(), "192.0.2.10", Some("me@example.com"));
        assert!(remote.iter().any(|(n, _)| *n == "PREMO-SIGNIN-ID"));
    }
}
