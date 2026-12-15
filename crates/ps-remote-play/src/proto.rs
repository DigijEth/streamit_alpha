//! The Takion control-plane messages (spec §4): the protobuf schema of
//! ripcord's `stream_control.proto` and `bandwidth_probe.proto`, written out
//! by hand as `prost` structs so no `protoc` or build script is needed.
//!
//! Field numbers, wire types and enum values are the console's and must not
//! change; names are ours. The schema is proto2, which matters on the wire:
//!
//! - `required` fields are always written, even when they hold a default
//!   (`encryptedKey` goes out as a present, zero-length field, `22 00`, as the
//!   vendor client sends it, spec §5.2).
//! - `repeated` scalars are **not packed**: `supportedVersions` is one
//!   `08 nn` per version, as the captured PROTOCOL_VERSION_REQUEST shows.
//!
//! Every message travels inside a [`ControlMessage`] whose `type` says which
//! optional payload is present (spec §4).

use prost::Message as _;

use crate::Error;

// ---------------------------------------------------------------------------
// The envelope
// ---------------------------------------------------------------------------

/// `ControlMessage.MessageType`: which payload the envelope carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum MessageType {
    SessionRequest = 0,
    SessionReply = 1,
    BandwidthInfo = 2,
    Heartbeat = 3,
    PacketLoss = 4,
    CorruptFrame = 5,
    Cursor = 6,
    Timer = 7,
    Disconnect = 8,
    Log = 9,
    HeaderRequest = 10,
    Debug = 11,
    BandwidthProbe = 12,
    StreamInfo = 13,
    StreamInfoAck = 14,
    SystemMenuCommand = 15,
    ConnectionQuality = 16,
    ClientMetric = 17,
    PlayTimeLeft = 18,
    ServerMessage = 19,
    FpsChange = 20,
    ControllerConnection = 21,
    ClientInfo = 22,
    VideoCapture = 23,
    AudioCapture = 24,
    IdrRequest = 25,
    Trace = 26,
    PeriodicTimestamp = 27,
    ServerSettings = 28,
    DirectMessage = 29,
    MicConnection = 30,
    ProtocolVersionRequest = 31,
    ProtocolVersionAck = 32,
    AudioState = 33,
}

/// The top-level control-plane message. `type` selects the payload.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ControlMessage {
    #[prost(enumeration = "MessageType", required, tag = "1")]
    pub r#type: i32,
    #[prost(message, optional, tag = "2")]
    pub session_request_payload: Option<SessionRequestPayload>,
    #[prost(message, optional, tag = "3")]
    pub session_reply_payload: Option<SessionReplyPayload>,
    #[prost(message, optional, tag = "4")]
    pub bandwidth_info_payload: Option<BandwidthInfoPayload>,
    #[prost(message, optional, tag = "5")]
    pub loss_payload: Option<PacketLossPayload>,
    #[prost(message, optional, tag = "6")]
    pub corrupt_payload: Option<CorruptFramePayload>,
    #[prost(message, optional, tag = "8")]
    pub cursor_payload: Option<CursorPayload>,
    #[prost(message, optional, tag = "9")]
    pub timer_payload: Option<TimerPayload>,
    #[prost(message, optional, tag = "10")]
    pub disconnect_payload: Option<DisconnectPayload>,
    #[prost(message, optional, tag = "11")]
    pub log_payload: Option<LogPayload>,
    #[prost(message, optional, tag = "12")]
    pub header_payload: Option<HeaderRequestPayload>,
    #[prost(message, optional, tag = "13")]
    pub debug_payload: Option<DebugOption>,
    #[prost(message, optional, tag = "14")]
    pub bandwidth_probe_payload: Option<BandwidthProbePayload>,
    #[prost(message, optional, tag = "15")]
    pub stream_info_payload: Option<StreamInfoPayload>,
    #[prost(message, optional, tag = "16")]
    pub system_menu_command_payload: Option<SystemMenuCommandPayload>,
    #[prost(message, optional, tag = "17")]
    pub connection_quality_payload: Option<ConnectionQualityPayload>,
    #[prost(message, optional, tag = "18")]
    pub client_metric_payload: Option<ClientMetricPayload>,
    #[prost(message, optional, tag = "19")]
    pub play_time_left_payload: Option<PlayTimeLeftPayload>,
    #[prost(message, optional, tag = "20")]
    pub server_message_payload: Option<ServerMessagePayload>,
    #[prost(message, optional, tag = "21")]
    pub fps_change_payload: Option<FpsChangePayload>,
    #[prost(message, optional, tag = "22")]
    pub controller_connection_payload: Option<ControllerConnectionPayload>,
    #[prost(message, optional, tag = "23")]
    pub client_info_payload: Option<ClientInfoPayload>,
    #[prost(message, optional, tag = "24")]
    pub video_capture_payload: Option<VideoCapturePayload>,
    #[prost(message, optional, tag = "25")]
    pub audio_capture_payload: Option<AudioCapturePayload>,
    #[prost(message, optional, tag = "26")]
    pub trace_payload: Option<TracePayload>,
    #[prost(message, optional, tag = "27")]
    pub periodic_timestamp_payload: Option<PeriodicTimestampPayload>,
    #[prost(message, optional, tag = "28")]
    pub server_settings_payload: Option<ServerSettingsPayload>,
    #[prost(message, optional, tag = "29")]
    pub direct_message_payload: Option<DirectMessagePayload>,
    #[prost(message, optional, tag = "30")]
    pub mic_connection_payload: Option<MicConnectionPayload>,
    #[prost(message, optional, tag = "31")]
    pub protocol_version_request: Option<ProtocolVersionRequestPayload>,
    #[prost(message, optional, tag = "32")]
    pub protocol_version_ack: Option<ProtocolVersionAckPayload>,
    #[prost(message, optional, tag = "33")]
    pub audio_state: Option<AudioStatePayload>,
}

impl ControlMessage {
    /// A message carrying only its type: HEARTBEAT, STREAM_INFO_ACK,
    /// IDR_REQUEST and the like.
    pub fn bare(kind: MessageType) -> Self {
        Self { r#type: kind as i32, ..Default::default() }
    }

    /// The message type, or `None` for a value this schema does not know.
    pub fn kind(&self) -> Option<MessageType> {
        MessageType::try_from(self.r#type).ok()
    }

    pub fn session_request(payload: SessionRequestPayload) -> Self {
        Self { session_request_payload: Some(payload), ..Self::bare(MessageType::SessionRequest) }
    }

    pub fn session_reply(payload: SessionReplyPayload) -> Self {
        Self { session_reply_payload: Some(payload), ..Self::bare(MessageType::SessionReply) }
    }

    /// PROTOCOL_VERSION_REQUEST offering `versions` (spec §8).
    pub fn protocol_version_request(versions: &[u32]) -> Self {
        Self {
            protocol_version_request: Some(ProtocolVersionRequestPayload { supported_versions: versions.to_vec() }),
            ..Self::bare(MessageType::ProtocolVersionRequest)
        }
    }

    /// PROTOCOL_VERSION_ACK choosing `version`: the console's side.
    pub fn protocol_version_ack(version: u32) -> Self {
        Self {
            protocol_version_ack: Some(ProtocolVersionAckPayload { protocol_version: Some(version) }),
            ..Self::bare(MessageType::ProtocolVersionAck)
        }
    }

    pub fn stream_info(payload: StreamInfoPayload) -> Self {
        Self { stream_info_payload: Some(payload), ..Self::bare(MessageType::StreamInfo) }
    }

    /// The goodbye. `reason` is a required string, so empty is still sent.
    pub fn disconnect(reason: &str) -> Self {
        Self {
            disconnect_payload: Some(DisconnectPayload { reason: reason.to_owned(), extended_info: None }),
            ..Self::bare(MessageType::Disconnect)
        }
    }

    /// CORRUPT_FRAME: an inclusive range of video frame indices that did not
    /// arrive whole.
    pub fn corrupt_frame(start: u32, end: u32) -> Self {
        Self { corrupt_payload: Some(CorruptFramePayload { start, end }), ..Self::bare(MessageType::CorruptFrame) }
    }

    pub fn encode(&self) -> Vec<u8> {
        self.encode_to_vec()
    }

    /// Decodes one message. Fails on malformed protobuf and on an envelope
    /// without its `type`. `prost` writes proto2 `required` fields but does
    /// not check them on decode, so payload-level required fields that
    /// matter are checked where they are used (see
    /// [`SessionReplyPayload::has_required_fields`]).
    pub fn decode_bytes(data: &[u8]) -> Result<Self, Error> {
        if !top_level_fields(data)?.contains(&1) {
            return Err(Error::BadMessage);
        }
        Self::decode(data).map_err(|_| Error::BadMessage)
    }
}

/// The field numbers present at the top level of a protobuf message.
fn top_level_fields(data: &[u8]) -> Result<Vec<u32>, Error> {
    Ok(walk_fields(data)?.into_iter().map(|(n, _)| n).collect())
}

/// Each top-level field's number and the byte range of its value.
fn walk_fields(data: &[u8]) -> Result<Vec<(u32, std::ops::Range<usize>)>, Error> {
    fn varint(data: &[u8], pos: &mut usize) -> Result<u64, Error> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *data.get(*pos).ok_or(Error::BadMessage)?;
            *pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Error::BadMessage)
    }
    let mut fields = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let key = varint(data, &mut pos)?;
        let number = (key >> 3) as u32;
        let (start, len) = match key & 7 {
            0 => {
                let start = pos;
                varint(data, &mut pos)?;
                fields.push((number, start..pos));
                continue;
            }
            1 => (pos, 8),
            2 => {
                let len = usize::try_from(varint(data, &mut pos)?).map_err(|_| Error::BadMessage)?;
                (pos, len)
            }
            5 => (pos, 4),
            _ => return Err(Error::BadMessage),
        };
        let end = start.checked_add(len).filter(|&p| p <= data.len()).ok_or(Error::BadMessage)?;
        fields.push((number, start..end));
        pos = end;
    }
    Ok(fields)
}

/// The raw bytes of a length-delimited top-level field, if present (the last
/// occurrence wins, as protobuf says). Used to inspect a nested payload as it
/// was on the wire, e.g. to check a SESSION_REPLY's required fields.
pub fn length_delimited_field(data: &[u8], number: u32) -> Result<Option<&[u8]>, Error> {
    Ok(walk_fields(data)?.into_iter().rev().find(|(n, _)| *n == number).map(|(_, r)| &data[r]))
}

impl SessionReplyPayload {
    /// Whether the five `required` fields were on the wire. `prost` fills
    /// absent ones with defaults, so this re-reads the encoded payload.
    pub fn has_required_fields(encoded_payload: &[u8]) -> bool {
        top_level_fields(encoded_payload).is_ok_and(|f| (1..=5).all(|n| f.contains(&n)))
    }
}

// ---------------------------------------------------------------------------
// The session key exchange (spec §4.1, §4.2)
// ---------------------------------------------------------------------------

/// SESSION_REQUEST (client → console): the launch spec and our ECDH key.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SessionRequestPayload {
    #[prost(uint32, required, tag = "1")]
    pub client_version: u32,
    /// The literal `"InvalidSessionId"` on a LAN session (spec §4.3).
    #[prost(string, required, tag = "2")]
    pub session_key: String,
    /// The launch spec JSON, AES-128-OFB encrypted and base64-encoded
    /// (spec §4.3), despite the name.
    #[prost(string, required, tag = "3")]
    pub launch_spec_json: String,
    /// Unused; sent present and empty.
    #[prost(bytes = "vec", required, tag = "4")]
    pub encrypted_key: Vec<u8>,
    /// Our uncompressed ECDH public key, `04 ‖ X ‖ Y`.
    #[prost(bytes = "vec", optional, tag = "5")]
    pub ecdh_public_key: Option<Vec<u8>>,
    /// `HMAC-SHA256(handshakeKey, ecdhPublicKey)`.
    #[prost(bytes = "vec", optional, tag = "6")]
    pub ecdh_signature: Option<Vec<u8>>,
    /// Sent only by the newer control plane; not by v1.
    #[prost(string, optional, tag = "7")]
    pub session_id: Option<String>,
}

/// SESSION_REPLY (console → client): acceptance and the console's ECDH key.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SessionReplyPayload {
    #[prost(uint32, required, tag = "1")]
    pub server_version: u32,
    #[prost(uint32, required, tag = "2")]
    pub token: u32,
    #[prost(bool, required, tag = "3")]
    pub encrypted_key_accepted: bool,
    #[prost(bool, required, tag = "4")]
    pub version_accepted: bool,
    #[prost(string, required, tag = "5")]
    pub session_key: String,
    #[prost(message, optional, tag = "6")]
    pub extended_info: Option<EventCode>,
    #[prost(string, optional, tag = "7")]
    pub server_version_string: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub ecdh_public_key: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "9")]
    pub ecdh_signature: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct EventCode {
    #[prost(string, required, tag = "1")]
    pub event_code: String,
    #[prost(string, optional, tag = "2")]
    pub name: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub description: Option<String>,
}

/// PROTOCOL_VERSION_REQUEST: the versions the client will speak (spec §8).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProtocolVersionRequestPayload {
    #[prost(uint32, repeated, packed = "false", tag = "1")]
    pub supported_versions: Vec<u32>,
}

/// PROTOCOL_VERSION_ACK: the version the console chose.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProtocolVersionAckPayload {
    #[prost(uint32, optional, tag = "1")]
    pub protocol_version: Option<u32>,
}

// ---------------------------------------------------------------------------
// Stream description and session upkeep
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, prost::Message)]
pub struct ResolutionPayload {
    #[prost(uint32, required, tag = "1")]
    pub width: u32,
    #[prost(uint32, required, tag = "2")]
    pub height: u32,
    /// The video parameter sets (SPS/PPS) for this resolution.
    #[prost(bytes = "vec", required, tag = "3")]
    pub video_header: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioChannelPayload {
    #[prost(uint32, required, tag = "1")]
    pub audio_channel_type: u32,
    #[prost(bytes = "vec", required, tag = "2")]
    pub audio_header: Vec<u8>,
    #[prost(bool, optional, tag = "3")]
    pub is_raw_pcm: Option<bool>,
}

/// STREAM_INFO (console → client): the stream the console will send. The
/// client must answer STREAM_INFO_ACK before A/V starts.
#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamInfoPayload {
    #[prost(message, repeated, tag = "1")]
    pub resolution: Vec<ResolutionPayload>,
    #[prost(bytes = "vec", required, tag = "2")]
    pub audio_header: Vec<u8>,
    #[prost(uint32, optional, tag = "3")]
    pub start_timeout: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub afk_timeout: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub afk_timeout_disconnect: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub loss_report_interval: Option<u32>,
    #[prost(message, repeated, tag = "7")]
    pub audio_channel: Vec<AudioChannelPayload>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DisconnectPayload {
    #[prost(string, required, tag = "1")]
    pub reason: String,
    #[prost(message, optional, tag = "2")]
    pub extended_info: Option<EventCode>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BandwidthInfoPayload {
    #[prost(uint32, required, tag = "1")]
    pub effective_bw: u32,
    #[prost(uint32, required, tag = "2")]
    pub bitrate: u32,
    #[prost(uint32, required, tag = "3")]
    pub min_bitrate: u32,
    #[prost(uint32, required, tag = "4")]
    pub target_bitrate: u32,
    #[prost(uint32, required, tag = "5")]
    pub corrupt_frame_freq: u32,
    #[prost(uint32, required, tag = "6")]
    pub mtu: u32,
    #[prost(uint32, required, tag = "7")]
    pub fps: u32,
    #[prost(uint32, required, tag = "8")]
    pub monitor_interval: u32,
    #[prost(uint32, required, tag = "9")]
    pub ext_overhead: u32,
    #[prost(uint32, required, tag = "10")]
    pub int_overhead: u32,
    #[prost(uint32, required, tag = "11")]
    pub timeout_interval: u32,
    #[prost(uint32, required, tag = "12")]
    pub min_resume_quality: u32,
    #[prost(uint32, required, tag = "13")]
    pub min_fps: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct CursorPayload {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub width: u32,
    #[prost(uint32, required, tag = "3")]
    pub height: u32,
    #[prost(uint32, required, tag = "4")]
    pub hotspot_x: u32,
    #[prost(uint32, required, tag = "5")]
    pub hotspot_y: u32,
    #[prost(bytes = "vec", optional, tag = "6")]
    pub pixels: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerPayload {
    #[prost(uint32, required, tag = "1")]
    pub seconds_left: u32,
    #[prost(uint32, required, tag = "2")]
    pub total_seconds: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct CorruptFramePayload {
    #[prost(uint32, required, tag = "1")]
    pub start: u32,
    #[prost(uint32, required, tag = "2")]
    pub end: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PacketLossPayload {
    #[prost(uint32, required, tag = "1")]
    pub start: u32,
    #[prost(uint32, required, tag = "2")]
    pub end: u32,
    #[prost(uint32, required, tag = "3")]
    pub packets_received: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct FpsChangePayload {
    #[prost(uint32, required, tag = "1")]
    pub fps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum LogLevel {
    Critical = 0,
    Error = 1,
    Warning = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct LogMessage {
    #[prost(int64, required, tag = "1")]
    pub timestamp: i64,
    #[prost(enumeration = "LogLevel", required, tag = "2")]
    pub level: i32,
    #[prost(string, required, tag = "3")]
    pub component: String,
    #[prost(string, required, tag = "4")]
    pub message: String,
    #[prost(double, optional, tag = "5")]
    pub timestampdouble: Option<f64>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct LogPayload {
    #[prost(message, repeated, tag = "1")]
    pub messages: Vec<LogMessage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum ClientMetricCategory {
    VideoFrameLifetime = 0,
    VideoFrameNalusComplete = 1,
    VideoFecCorrection = 2,
    VideoFrameQueue = 3,
    VideoDecoderFrameQueue = 4,
    VideoSubmitToDecoder = 5,
    VideoDecode = 6,
    VideoDecodedPictureDrop = 7,
    VideoYuvCopy = 8,
    VideoTextureCopy = 9,
    VideoRender = 10,
    GraphicsPrerender = 11,
    GraphicsPresent = 12,
    AudioFrameLifetime = 13,
    AudioFrameNalusComplete = 14,
    AudioFecCorrection = 15,
    AudioFrameQueue = 16,
    AudioSubmitToDecoder = 17,
    AudioDecode = 18,
    AudioBufferCopy = 19,
    AudioRender = 20,
    PingTime = 21,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientMetric {
    #[prost(enumeration = "ClientMetricCategory", required, tag = "1")]
    pub category: i32,
    #[prost(int32, required, tag = "2")]
    pub start_frame: i32,
    #[prost(int32, required, tag = "3")]
    pub end_frame: i32,
    #[prost(int32, required, tag = "5")]
    pub count: i32,
    #[prost(float, required, tag = "6")]
    pub average: f32,
    #[prost(float, required, tag = "7")]
    pub std_dev: f32,
    #[prost(float, required, tag = "8")]
    pub min_val: f32,
    #[prost(float, required, tag = "9")]
    pub max_val: f32,
    #[prost(float, optional, tag = "10")]
    pub single_val: Option<f32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientMetricPayload {
    #[prost(message, repeated, tag = "1")]
    pub messages: Vec<ClientMetric>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum HeaderType {
    Audio = 0,
    Video = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct HeaderRequestPayload {
    #[prost(enumeration = "HeaderType", required, tag = "1")]
    pub r#type: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum DebugOptionType {
    Overlay = 0,
    Bitrate = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DebugOption {
    #[prost(enumeration = "DebugOptionType", required, tag = "1")]
    pub r#type: i32,
    #[prost(message, optional, tag = "2")]
    pub overlay: Option<OverlayPayload>,
    #[prost(message, optional, tag = "3")]
    pub bitrate: Option<BitratePayload>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum LogLocation {
    TopLeft = 0,
    TopRight = 1,
    BottomLeft = 2,
    BottomRight = 3,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct OverlayPayload {
    #[prost(bool, optional, tag = "1")]
    pub enable: Option<bool>,
    #[prost(bool, optional, tag = "2")]
    pub toggle: Option<bool>,
    #[prost(enumeration = "LogLocation", optional, tag = "3")]
    pub location: Option<i32>,
    #[prost(uint32, optional, tag = "4")]
    pub level: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BitratePayload {
    #[prost(bool, optional, tag = "1")]
    pub toggle: Option<bool>,
    #[prost(float, optional, tag = "2")]
    pub bitrate_change: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum SystemMenuCommand {
    Off = 0,
    On = 1,
    Toggle = 2,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SystemMenuCommandPayload {
    #[prost(enumeration = "SystemMenuCommand", required, tag = "1")]
    pub command: i32,
    #[prost(uint32, optional, tag = "2")]
    pub player_id: Option<u32>,
}

/// CONNECTION_QUALITY (console → client, about once a second). The unit of
/// `target_bitrate` is unconfirmed (spec's schema notes).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ConnectionQualityPayload {
    #[prost(uint32, optional, tag = "1")]
    pub target_bitrate: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub upstream_bitrate: Option<u32>,
    #[prost(float, optional, tag = "3")]
    pub upstream_loss: Option<f32>,
    #[prost(bool, optional, tag = "4")]
    pub disable_upstream_audio: Option<bool>,
    #[prost(double, optional, tag = "5")]
    pub rtt: Option<f64>,
    #[prost(uint64, optional, tag = "6")]
    pub loss: Option<u64>,
    #[prost(double, optional, tag = "7")]
    pub loss_percent: Option<f64>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PlayTimeLeftPayload {
    #[prost(uint32, optional, tag = "1")]
    pub timeleft: Option<u32>,
    #[prost(string, optional, tag = "2")]
    pub reason: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerMessagePayload {
    #[prost(string, optional, tag = "1")]
    pub payload: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum ControllerType {
    NotSet = 0,
    DualShock3 = 1,
    DualShock4 = 2,
    Vita = 3,
    XInput = 4,
    Mobile = 5,
    DualSense = 6,
    Vr2Sense = 7,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ControllerConnectionPayload {
    #[prost(int32, optional, tag = "1")]
    pub controller_id: Option<i32>,
    #[prost(bool, optional, tag = "2")]
    pub connected: Option<bool>,
    #[prost(enumeration = "ControllerType", optional, tag = "3")]
    pub controller_type: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientInfoPayload {
    #[prost(string, required, tag = "1")]
    pub session_key: String,
    #[prost(uint32, optional, tag = "2")]
    pub gcm_tag: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub keystream_offset: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct VideoCapturePayload {
    #[prost(bool, optional, tag = "1")]
    pub server_side: Option<bool>,
    #[prost(uint32, optional, tag = "2")]
    pub idrperiod: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioCapturePayload {
    #[prost(bool, optional, tag = "1")]
    pub server_side: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerSettingsPayload {
    #[prost(uint32, optional, tag = "1")]
    pub idrperiod: Option<u32>,
    #[prost(bool, optional, tag = "2")]
    pub send_periodic_timestamp: Option<bool>,
    #[prost(bool, optional, tag = "3")]
    pub enable_smooth_playback: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct TracePayload {
    #[prost(uint32, required, tag = "1")]
    pub seq_no: u32,
    #[prost(uint32, required, tag = "2")]
    pub gcm_tag: u32,
    #[prost(uint32, required, tag = "3")]
    pub keystream_offset: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PeriodicTimestampPayload {
    #[prost(bytes = "vec", required, tag = "1")]
    pub periodic_ts_info: Vec<u8>,
    #[prost(uint32, required, tag = "2")]
    pub version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum DeepLinkType {
    SaveData = 0,
    Invite = 1,
    GameAlert = 2,
    SystemServiceStatus = 3,
    DebugSystemMenu = 4,
    Raw = 5,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DeepLinkPayload {
    #[prost(enumeration = "DeepLinkType", required, tag = "1")]
    pub deep_link_type: i32,
    #[prost(uint32, optional, tag = "2")]
    pub request_id: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub pad_unique_id: Option<u32>,
    #[prost(string, optional, tag = "4")]
    pub invitation_id: Option<String>,
    #[prost(string, optional, tag = "5")]
    pub session_id: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub item_id: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub is_system_ui_overlaid: Option<String>,
    #[prost(uint32, optional, tag = "8")]
    pub result: Option<u32>,
    #[prost(bool, optional, tag = "9")]
    pub should_show: Option<bool>,
    #[prost(string, optional, tag = "10")]
    pub raw_data: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum MicInfoType {
    MicConnect = 0,
    MicMute = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MicInfoPayload {
    #[prost(enumeration = "MicInfoType", required, tag = "1")]
    pub mic_info_type: i32,
    #[prost(uint32, optional, tag = "2")]
    pub controller_id: Option<u32>,
    #[prost(bool, optional, tag = "3")]
    pub connected: Option<bool>,
    #[prost(bool, optional, tag = "4")]
    pub muted: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    pub result: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum DirectMessageType {
    DeepLink = 0,
    MicInfo = 1,
    GenericData = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum Destination {
    RemoteController = 1000,
    Client = 1001,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DirectMessagePayload {
    #[prost(enumeration = "DirectMessageType", required, tag = "1")]
    pub direct_message_type: i32,
    #[prost(enumeration = "Destination", required, tag = "2")]
    pub destination: i32,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub data: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MicConnectionPayload {
    #[prost(int32, required, tag = "1")]
    pub controller_id: i32,
    #[prost(bool, required, tag = "2")]
    pub connected: bool,
    #[prost(bool, optional, tag = "3")]
    pub result: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct GenericDataPayload {
    #[prost(uint32, required, tag = "1")]
    pub transfer_id: u32,
    #[prost(uint32, required, tag = "2")]
    pub r#type: u32,
    #[prost(uint32, optional, tag = "3")]
    pub data_size: Option<u32>,
    #[prost(string, optional, tag = "4")]
    pub metadata: Option<String>,
    #[prost(uint32, optional, tag = "5")]
    pub num_packets: Option<u32>,
    #[prost(string, optional, tag = "6")]
    pub error: Option<String>,
    #[prost(uint32, repeated, packed = "false", tag = "7")]
    pub missing_packets: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum AudioStateType {
    Full = 0,
    Flags = 1,
    Angle = 2,
    Hrtf = 3,
    TvConfig = 4,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioStatePayload {
    #[prost(enumeration = "AudioStateType", required, tag = "1")]
    pub audio_state_type: i32,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub audio_state_data: Option<Vec<u8>>,
}

// ---------------------------------------------------------------------------
// The pre-stream bandwidth probe (bandwidth_probe.proto)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum BandwidthProbeCommand {
    EchoCommand = 0,
    MtuCommand = 1,
    BandwidthCommand = 3,
    ClientMtuCommand = 4,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BandwidthProbePayload {
    #[prost(enumeration = "BandwidthProbeCommand", required, tag = "1")]
    pub command: i32,
    #[prost(message, optional, tag = "2")]
    pub echo_command: Option<EchoCommand>,
    #[prost(message, optional, tag = "3")]
    pub mtu_command: Option<MtuCommand>,
    #[prost(message, optional, tag = "4")]
    pub bandwidth_command: Option<BandwidthCommand>,
    #[prost(message, optional, tag = "5")]
    pub client_mtu_command: Option<ClientMtuCommand>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct EchoCommand {
    #[prost(bool, required, tag = "1")]
    pub state: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MtuCommand {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub mtu_req: u32,
    #[prost(uint32, optional, tag = "3")]
    pub mtu_sent: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub num: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub send_delay: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub delta: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BandwidthCommand {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub time: u32,
    #[prost(uint32, optional, tag = "3")]
    pub bandwidth: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub fps: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub mtu: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub nalu_count: Option<u32>,
    #[prost(uint32, optional, tag = "7")]
    pub total_sent: Option<u32>,
    #[prost(bool, optional, tag = "8")]
    pub upstream: Option<bool>,
    #[prost(double, optional, tag = "9")]
    pub loss: Option<f64>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientMtuCommand {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub mtu_req: u32,
    #[prost(bool, required, tag = "3")]
    pub state: bool,
    #[prost(uint32, optional, tag = "4")]
    pub mtu_down: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// The payloads of the captured DATA chunks quoted in spec §8's wire
    /// trace: the client's PROTOCOL_VERSION_REQUEST and the console's ack.
    #[test]
    fn protocol_version_exchange_matches_the_captured_bytes() {
        assert_eq!(ControlMessage::protocol_version_request(&[9]).encode(), h("081ffa01020809"));
        let ack = ControlMessage::decode_bytes(&h("08208202020809")).unwrap();
        assert_eq!(ack.kind(), Some(MessageType::ProtocolVersionAck));
        assert_eq!(ack.protocol_version_ack.unwrap().protocol_version, Some(9));
        assert_eq!(ControlMessage::protocol_version_ack(9).encode(), h("08208202020809"));
    }

    #[test]
    fn repeated_versions_are_not_packed() {
        let wire = ControlMessage::protocol_version_request(&[9, 17]).encode();
        // field 31, length 4: 08 09 08 11 (proto2 unpacked), not 0a 02 09 11.
        assert_eq!(wire, h("081ffa010408090811"));
    }

    #[test]
    fn bare_messages_are_just_the_type() {
        assert_eq!(ControlMessage::bare(MessageType::Heartbeat).encode(), [0x08, 0x03]);
        assert_eq!(ControlMessage::bare(MessageType::StreamInfoAck).encode(), [0x08, 0x0e]);
        // Type 0 is required, so it is written even though it is the default.
        assert_eq!(ControlMessage::bare(MessageType::SessionRequest).encode(), [0x08, 0x00]);
    }

    #[test]
    fn session_request_round_trips_with_an_empty_but_present_encrypted_key() {
        let msg = ControlMessage::session_request(SessionRequestPayload {
            client_version: 17,
            session_key: "InvalidSessionId".into(),
            launch_spec_json: "c3BlYw==".into(),
            encrypted_key: Vec::new(),
            ecdh_public_key: Some(vec![4; 133]),
            ecdh_signature: Some(vec![9; 32]),
            session_id: None,
        });
        let wire = msg.encode();
        assert!(wire.starts_with(&[0x08, 0x00, 0x12]), "type 0 then field 2");
        let inner_start = 4 + usize::from(wire[3] >= 0x80);
        let inner = &wire[inner_start..];
        assert!(inner.windows(2).any(|w| w == [0x22, 0x00]), "encryptedKey present, empty: 22 00");
        assert_eq!(ControlMessage::decode_bytes(&wire).unwrap(), msg);
    }

    #[test]
    fn session_reply_requires_its_required_fields() {
        let reply = SessionReplyPayload {
            server_version: 17,
            token: 42,
            encrypted_key_accepted: true,
            version_accepted: true,
            session_key: String::new(),
            extended_info: Some(EventCode { event_code: "0".into(), name: Some("ok".into()), description: None }),
            server_version_string: Some("v".into()),
            ecdh_public_key: Some(vec![4; 65]),
            ecdh_signature: Some(vec![1; 32]),
        };
        let wire = ControlMessage::session_reply(reply.clone()).encode();
        let back = ControlMessage::decode_bytes(&wire).unwrap();
        assert_eq!(back.session_reply_payload, Some(reply.clone()));
        assert!(SessionReplyPayload::has_required_fields(&reply.encode_to_vec()));
        // The payload as it was on the wire is reachable for the same check.
        let inner = length_delimited_field(&wire, 3).unwrap().unwrap();
        assert!(SessionReplyPayload::has_required_fields(inner));
        assert_eq!(length_delimited_field(&wire, 2).unwrap(), None);
        // A reply carrying only its server version lacks four required fields.
        assert!(!SessionReplyPayload::has_required_fields(&[0x08, 0x11]));
        // Malformed or untyped envelopes are refused.
        assert_eq!(ControlMessage::decode_bytes(&[0x08]), Err(Error::BadMessage));
        assert_eq!(ControlMessage::decode_bytes(&[0x1a, 0x02, 0x08, 0x11]), Err(Error::BadMessage), "no type");
        assert_eq!(ControlMessage::decode_bytes(&[0x12, 0x05, 0x01]), Err(Error::BadMessage), "length past the end");
    }

    #[test]
    fn stream_info_disconnect_and_corrupt_frame() {
        let info = StreamInfoPayload {
            resolution: vec![ResolutionPayload { width: 1280, height: 720, video_header: vec![0, 0, 0, 1, 0x67] }],
            audio_header: vec![1, 2],
            loss_report_interval: Some(200),
            ..Default::default()
        };
        let wire = ControlMessage::stream_info(info.clone()).encode();
        assert_eq!(ControlMessage::decode_bytes(&wire).unwrap().stream_info_payload, Some(info));

        let bye = ControlMessage::decode_bytes(&ControlMessage::disconnect("").encode()).unwrap();
        assert_eq!(bye.kind(), Some(MessageType::Disconnect));
        assert_eq!(bye.disconnect_payload.unwrap().reason, "");

        assert_eq!(ControlMessage::corrupt_frame(10, 12).encode(), [0x08, 0x05, 0x32, 0x04, 0x08, 0x0a, 0x10, 0x0c]);
    }

    #[test]
    fn bandwidth_probe_messages_encode_their_command() {
        let echo = ControlMessage {
            bandwidth_probe_payload: Some(BandwidthProbePayload {
                command: BandwidthProbeCommand::EchoCommand as i32,
                echo_command: Some(EchoCommand { state: true }),
                ..Default::default()
            }),
            ..ControlMessage::bare(MessageType::BandwidthProbe)
        };
        // The captured third DATA payload of spec §8's trace.
        assert_eq!(echo.encode(), h("080c7206080012020801"));
    }

    #[test]
    fn unknown_types_decode_but_have_no_kind() {
        let msg = ControlMessage::decode_bytes(&[0x08, 0x63]).unwrap();
        assert_eq!(msg.kind(), None);
    }
}
