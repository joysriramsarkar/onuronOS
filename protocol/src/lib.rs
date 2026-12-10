// protocol/src/lib.rs — OnuronOS Canonical Versioned Framed IPC Protocol
//
// Every Onuron system service communicates over Unix domain sockets using this
// length-prefixed, versioned, framed binary protocol.
//
// Frame Layout (Wire Format):
// ┌────────────────┬───────────────────┬────────────────┬─────────────────┬───────────┬───────────────┐
// │ Magic (4B)     │ Payload Len (4B)  │ Version (2B)   │ Msg Type (2B)   │ Req ID (8B)│ Flags (4B)    │
// ├────────────────┼───────────────────┼────────────────┼─────────────────┼───────────┼───────────────┤
// │ "ONUR" [ASCII] │ Big-Endian u32    │ Big-Endian u16 │ Big-Endian u16  │ Big-End u64│ Big-End u32   │
// └────────────────┴───────────────────┴────────────────┴─────────────────┴───────────┴───────────────┘
// Followed by `payload_len` bytes of serialized payload (JSON / Bincode / Protobuf).

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// 4-byte protocol magic preamble: "ONUR"
pub const PROTOCOL_MAGIC: [u8; 4] = *b"ONUR";

/// Current protocol wire version
pub const PROTOCOL_VERSION_1: u16 = 1;

/// Maximum payload size allowed per frame (1 MiB). Unbounded frames are rejected.
pub const MAX_PAYLOAD_SIZE: u32 = 1024 * 1024;

/// Standard frame header size in bytes: 4 (magic) + 4 (len) + 2 (ver) + 2 (type) + 8 (req) + 4 (flags) = 24 bytes
pub const HEADER_SIZE: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub version: u16,
    pub message_type: u16,
    pub request_id: u64,
    pub flags: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug)]
pub enum IpcError {
    InvalidMagic([u8; 4]),
    UnsupportedVersion(u16),
    PayloadTooLarge { length: u32, max: u32 },
    Io(io::Error),
    Serialization(String),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IpcError::InvalidMagic(m) => write!(f, "Invalid protocol magic: {:?}", m),
            IpcError::UnsupportedVersion(v) => write!(f, "Unsupported protocol version: {}", v),
            IpcError::PayloadTooLarge { length, max } => {
                write!(
                    f,
                    "Frame payload too large ({} bytes > max {})",
                    length, max
                )
            }
            IpcError::Io(e) => write!(f, "IPC I/O error: {}", e),
            IpcError::Serialization(s) => write!(f, "Serialization error: {}", s),
        }
    }
}

impl std::error::Error for IpcError {}

impl From<io::Error> for IpcError {
    fn from(err: io::Error) -> Self {
        IpcError::Io(err)
    }
}

// ─── Standard Message Types Catalog ──────────────────────────────────────────

#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    // System Core (0x0001 - 0x00FF)
    Ping = 0x0001,
    Pong = 0x0002,
    ErrorResponse = 0x0003,
    ServiceReady = 0x0004,
    ServiceStatusRequest = 0x0005,
    ServiceStatusResponse = 0x0006,

    // Power Service (0x0100 - 0x01FF)
    PowerGetBattery = 0x0101,
    PowerBatteryInfo = 0x0102,
    PowerAcquireWakelock = 0x0103,
    PowerReleaseWakelock = 0x0104,

    // Input Service (0x0200 - 0x02FF)
    InputPollEvents = 0x0201,
    InputEventsBatch = 0x0202,
    InputInjectEvent = 0x0203,
    InputGeometryRequest = 0x0204,
    InputGeometryResponse = 0x0205,

    // Network Service (0x0300 - 0x03FF)
    NetGetState = 0x0301,
    NetStateInfo = 0x0302,
    NetScanWifi = 0x0303,

    // Telephony Service (0x0400 - 0x04FF)
    TelephonyDial = 0x0401,
    TelephonyHangup = 0x0402,
    TelephonySendSms = 0x0403,
    TelephonyGetState = 0x0404,
    TelephonyStateInfo = 0x0405,
    TelephonyCallEvent = 0x0406,
    TelephonySmsReceived = 0x0407,

    // Update Service (0x0500 - 0x05FF)
    UpdateGetStatus = 0x0501,
    UpdateStatusInfo = 0x0502,
    UpdateApplyPayload = 0x0503,
    UpdateRollback = 0x0504,

    // Security / Keystore Service (0x0600 - 0x06FF)
    KeyGetStatus = 0x0601,
    KeyStatusInfo = 0x0602,
    KeyUnlock = 0x0603,

    // Biometric & Passkey Authentication Service (0x0610 - 0x061F)
    AuthGetStatus = 0x0610,
    AuthStatusInfo = 0x0611,
    AuthPasskeyRegister = 0x0612,
    AuthPasskeyList = 0x0613,
    AuthPasskeySign = 0x0614,
    AuthPasskeyVerify = 0x0615,
    AuthPasskeyResult = 0x0616,

    // Audio Service (0x0700 - 0x07FF)
    AudioGetStatus = 0x0701,
    AudioStatusInfo = 0x0702,
    AudioSetVolume = 0x0703,
    AudioSetMute = 0x0704,
    AudioSetRoute = 0x0705,

    // IME Service (0x0800 - 0x08FF)
    ImeTransliterate = 0x0801,
    ImeTransliterateResult = 0x0802,
    ImeTransliterateLang = 0x0803,

    // Bluetooth Service (0x0900 - 0x09FF)
    BtGetState = 0x0901,
    BtStateInfo = 0x0902,
    BtScan = 0x0903,
    BtScanResult = 0x0904,
    BtSetPower = 0x0905,
    BtConnect = 0x0906,

    // Camera Service (0x0A00 - 0x0AFF)
    CameraGetInfo = 0x0A01,
    CameraInfo = 0x0A02,
    CameraCaptureFrame = 0x0A03,
    CameraFrameData = 0x0A04,
    CameraSetTorch = 0x0A05,
    CameraStartPreview = 0x0A06,
    CameraStopPreview = 0x0A07,

    // SoftBus Distributed Super Device & Continuity (0x0C00 - 0x0CFF)
    SoftBusListPeers = 0x0C01,
    SoftBusPeersInfo = 0x0C02,
    SoftBusHandoffTask = 0x0C03,
    SoftBusHandoffResult = 0x0C04,
    SoftBusClipboardSync = 0x0C05,

    // Backup (backupd, 0x0D00 range — formerly daemon-local raw codes)
    BackupCreate = 0x0D01,
    BackupStatus = 0x0D02,
    BackupCreateResult = 0x0D03,
    BackupStatusResult = 0x0D04,

    // DNS (dnsd, 0x0E00 range — formerly daemon-local raw codes)
    DnsResolve = 0x0E01,
    DnsInsertCache = 0x0E02,
    DnsStats = 0x0E03,
    DnsResolveResult = 0x0E04,
    DnsInsertResult = 0x0E05,
    DnsStatsResult = 0x0E06,

    // Media (mediad, 0x0F00 range — formerly daemon-local raw codes)
    MediaQuery = 0x0F01,
    MediaStats = 0x0F02,
    MediaRescan = 0x0F03,
    MediaQueryResult = 0x0F04,
    MediaStatsResult = 0x0F05,
    MediaRescanResult = 0x0F06,

    // Perf (nilperf, 0x1300 range — formerly daemon-local raw codes)
    PerfStatus = 0x1301,
    PerfSnapshot = 0x1302,
    PerfRecordLaunch = 0x1303,
    PerfLaunchResult = 0x1304,
    PerfRecordFrame = 0x1305,
    PerfFrameResult = 0x1306,

    // Screen reader (nilsr, 0x1000 range — formerly daemon-local raw codes)
    SrAnnounce = 0x1001,
    SrNext = 0x1002,
    SrFocus = 0x1003,
    SrExpandIcons = 0x1004,
    SrStatus = 0x1005,
    SrAnnouncement = 0x1006,
    SrStatusInfo = 0x1007,
    SrExpandedText = 0x1008,

    // Chunk store (nilstore, 0x1100 range — formerly daemon-local raw codes)
    StorePut = 0x1101,
    StoreGet = 0x1102,
    StoreHas = 0x1103,
    StoreStats = 0x1104,
    StorePutResult = 0x1105,
    StoreChunk = 0x1106,
    StoreHasResult = 0x1107,
    StoreStatsResult = 0x1108,

    // Trace (niltrace, 0x1200 range — formerly daemon-local raw codes)
    TraceStart = 0x1201,
    TraceStop = 0x1202,
    TraceStatus = 0x1203,
    TraceMark = 0x1204,
    TraceStopResult = 0x1205,
    TraceMarkResult = 0x1206,

    // TTS (nilttsd, 0x1400 range). nilttsd originally squatted on
    // mediad's 0x0F01/0x0F02 as Custom codes; when MediaQuery/MediaStats
    // took those values in this enum, `From<u16>` shadowed them and
    // broke nilttsd's handler. TTS now owns 0x1400.
    TtsSpeak = 0x1401,
    TtsSpeakResult = 0x1402,

    // Unknown/Custom
    Custom(u16),
}

impl From<u16> for MessageType {
    fn from(code: u16) -> Self {
        match code {
            0x0001 => MessageType::Ping,
            0x0002 => MessageType::Pong,
            0x0003 => MessageType::ErrorResponse,
            0x0004 => MessageType::ServiceReady,
            0x0005 => MessageType::ServiceStatusRequest,
            0x0006 => MessageType::ServiceStatusResponse,
            0x0101 => MessageType::PowerGetBattery,
            0x0102 => MessageType::PowerBatteryInfo,
            0x0103 => MessageType::PowerAcquireWakelock,
            0x0104 => MessageType::PowerReleaseWakelock,
            0x0201 => MessageType::InputPollEvents,
            0x0202 => MessageType::InputEventsBatch,
            0x0203 => MessageType::InputInjectEvent,
            0x0204 => MessageType::InputGeometryRequest,
            0x0205 => MessageType::InputGeometryResponse,
            0x0301 => MessageType::NetGetState,
            0x0302 => MessageType::NetStateInfo,
            0x0303 => MessageType::NetScanWifi,
            0x0401 => MessageType::TelephonyDial,
            0x0402 => MessageType::TelephonyHangup,
            0x0403 => MessageType::TelephonySendSms,
            0x0404 => MessageType::TelephonyGetState,
            0x0405 => MessageType::TelephonyStateInfo,
            0x0406 => MessageType::TelephonyCallEvent,
            0x0407 => MessageType::TelephonySmsReceived,
            0x0501 => MessageType::UpdateGetStatus,
            0x0502 => MessageType::UpdateStatusInfo,
            0x0503 => MessageType::UpdateApplyPayload,
            0x0504 => MessageType::UpdateRollback,
            0x0601 => MessageType::KeyGetStatus,
            0x0602 => MessageType::KeyStatusInfo,
            0x0603 => MessageType::KeyUnlock,
            0x0610 => MessageType::AuthGetStatus,
            0x0611 => MessageType::AuthStatusInfo,
            0x0612 => MessageType::AuthPasskeyRegister,
            0x0613 => MessageType::AuthPasskeyList,
            0x0614 => MessageType::AuthPasskeySign,
            0x0615 => MessageType::AuthPasskeyVerify,
            0x0616 => MessageType::AuthPasskeyResult,
            0x0701 => MessageType::AudioGetStatus,
            0x0702 => MessageType::AudioStatusInfo,
            0x0703 => MessageType::AudioSetVolume,
            0x0704 => MessageType::AudioSetMute,
            0x0705 => MessageType::AudioSetRoute,
            0x0801 => MessageType::ImeTransliterate,
            0x0802 => MessageType::ImeTransliterateResult,
            0x0803 => MessageType::ImeTransliterateLang,
            0x0901 => MessageType::BtGetState,
            0x0902 => MessageType::BtStateInfo,
            0x0903 => MessageType::BtScan,
            0x0904 => MessageType::BtScanResult,
            0x0905 => MessageType::BtSetPower,
            0x0906 => MessageType::BtConnect,
            0x0A01 => MessageType::CameraGetInfo,
            0x0A02 => MessageType::CameraInfo,
            0x0A03 => MessageType::CameraCaptureFrame,
            0x0A04 => MessageType::CameraFrameData,
            0x0A05 => MessageType::CameraSetTorch,
            0x0A06 => MessageType::CameraStartPreview,
            0x0A07 => MessageType::CameraStopPreview,
            0x0C01 => MessageType::SoftBusListPeers,
            0x0C02 => MessageType::SoftBusPeersInfo,
            0x0C03 => MessageType::SoftBusHandoffTask,
            0x0C04 => MessageType::SoftBusHandoffResult,
            0x0C05 => MessageType::SoftBusClipboardSync,
            0x0D01 => MessageType::BackupCreate,
            0x0D02 => MessageType::BackupStatus,
            0x0D03 => MessageType::BackupCreateResult,
            0x0D04 => MessageType::BackupStatusResult,
            0x0E01 => MessageType::DnsResolve,
            0x0E02 => MessageType::DnsInsertCache,
            0x0E03 => MessageType::DnsStats,
            0x0E04 => MessageType::DnsResolveResult,
            0x0E05 => MessageType::DnsInsertResult,
            0x0E06 => MessageType::DnsStatsResult,
            0x0F01 => MessageType::MediaQuery,
            0x0F02 => MessageType::MediaStats,
            0x0F03 => MessageType::MediaRescan,
            0x0F04 => MessageType::MediaQueryResult,
            0x0F05 => MessageType::MediaStatsResult,
            0x0F06 => MessageType::MediaRescanResult,
            0x1301 => MessageType::PerfStatus,
            0x1302 => MessageType::PerfSnapshot,
            0x1303 => MessageType::PerfRecordLaunch,
            0x1304 => MessageType::PerfLaunchResult,
            0x1305 => MessageType::PerfRecordFrame,
            0x1306 => MessageType::PerfFrameResult,
            0x1401 => MessageType::TtsSpeak,
            0x1402 => MessageType::TtsSpeakResult,
            0x1001 => MessageType::SrAnnounce,
            0x1002 => MessageType::SrNext,
            0x1003 => MessageType::SrFocus,
            0x1004 => MessageType::SrExpandIcons,
            0x1005 => MessageType::SrStatus,
            0x1006 => MessageType::SrAnnouncement,
            0x1007 => MessageType::SrStatusInfo,
            0x1008 => MessageType::SrExpandedText,
            0x1101 => MessageType::StorePut,
            0x1102 => MessageType::StoreGet,
            0x1103 => MessageType::StoreHas,
            0x1104 => MessageType::StoreStats,
            0x1105 => MessageType::StorePutResult,
            0x1106 => MessageType::StoreChunk,
            0x1107 => MessageType::StoreHasResult,
            0x1108 => MessageType::StoreStatsResult,
            0x1201 => MessageType::TraceStart,
            0x1202 => MessageType::TraceStop,
            0x1203 => MessageType::TraceStatus,
            0x1204 => MessageType::TraceMark,
            0x1205 => MessageType::TraceStopResult,
            0x1206 => MessageType::TraceMarkResult,
            other => MessageType::Custom(other),
        }
    }
}

impl From<MessageType> for u16 {
    fn from(msg: MessageType) -> Self {
        match msg {
            MessageType::Ping => 0x0001,
            MessageType::Pong => 0x0002,
            MessageType::ErrorResponse => 0x0003,
            MessageType::ServiceReady => 0x0004,
            MessageType::ServiceStatusRequest => 0x0005,
            MessageType::ServiceStatusResponse => 0x0006,
            MessageType::PowerGetBattery => 0x0101,
            MessageType::PowerBatteryInfo => 0x0102,
            MessageType::PowerAcquireWakelock => 0x0103,
            MessageType::PowerReleaseWakelock => 0x0104,
            MessageType::InputPollEvents => 0x0201,
            MessageType::InputEventsBatch => 0x0202,
            MessageType::InputInjectEvent => 0x0203,
            MessageType::InputGeometryRequest => 0x0204,
            MessageType::InputGeometryResponse => 0x0205,
            MessageType::NetGetState => 0x0301,
            MessageType::NetStateInfo => 0x0302,
            MessageType::NetScanWifi => 0x0303,
            MessageType::TelephonyDial => 0x0401,
            MessageType::TelephonyHangup => 0x0402,
            MessageType::TelephonySendSms => 0x0403,
            MessageType::TelephonyGetState => 0x0404,
            MessageType::TelephonyStateInfo => 0x0405,
            MessageType::TelephonyCallEvent => 0x0406,
            MessageType::TelephonySmsReceived => 0x0407,
            MessageType::UpdateGetStatus => 0x0501,
            MessageType::UpdateStatusInfo => 0x0502,
            MessageType::UpdateApplyPayload => 0x0503,
            MessageType::UpdateRollback => 0x0504,
            MessageType::KeyGetStatus => 0x0601,
            MessageType::KeyStatusInfo => 0x0602,
            MessageType::KeyUnlock => 0x0603,
            MessageType::AuthGetStatus => 0x0610,
            MessageType::AuthStatusInfo => 0x0611,
            MessageType::AuthPasskeyRegister => 0x0612,
            MessageType::AuthPasskeyList => 0x0613,
            MessageType::AuthPasskeySign => 0x0614,
            MessageType::AuthPasskeyVerify => 0x0615,
            MessageType::AuthPasskeyResult => 0x0616,
            MessageType::AudioGetStatus => 0x0701,
            MessageType::AudioStatusInfo => 0x0702,
            MessageType::AudioSetVolume => 0x0703,
            MessageType::AudioSetMute => 0x0704,
            MessageType::AudioSetRoute => 0x0705,
            MessageType::ImeTransliterate => 0x0801,
            MessageType::ImeTransliterateResult => 0x0802,
            MessageType::ImeTransliterateLang => 0x0803,
            MessageType::BtGetState => 0x0901,
            MessageType::BtStateInfo => 0x0902,
            MessageType::BtScan => 0x0903,
            MessageType::BtScanResult => 0x0904,
            MessageType::BtSetPower => 0x0905,
            MessageType::BtConnect => 0x0906,
            MessageType::CameraGetInfo => 0x0A01,
            MessageType::CameraInfo => 0x0A02,
            MessageType::CameraCaptureFrame => 0x0A03,
            MessageType::CameraFrameData => 0x0A04,
            MessageType::CameraSetTorch => 0x0A05,
            MessageType::CameraStartPreview => 0x0A06,
            MessageType::CameraStopPreview => 0x0A07,
            MessageType::SoftBusListPeers => 0x0C01,
            MessageType::SoftBusPeersInfo => 0x0C02,
            MessageType::SoftBusHandoffTask => 0x0C03,
            MessageType::SoftBusHandoffResult => 0x0C04,
            MessageType::SoftBusClipboardSync => 0x0C05,
            MessageType::BackupCreate => 0x0D01,
            MessageType::BackupStatus => 0x0D02,
            MessageType::BackupCreateResult => 0x0D03,
            MessageType::BackupStatusResult => 0x0D04,
            MessageType::DnsResolve => 0x0E01,
            MessageType::DnsInsertCache => 0x0E02,
            MessageType::DnsStats => 0x0E03,
            MessageType::DnsResolveResult => 0x0E04,
            MessageType::DnsInsertResult => 0x0E05,
            MessageType::DnsStatsResult => 0x0E06,
            MessageType::MediaQuery => 0x0F01,
            MessageType::MediaStats => 0x0F02,
            MessageType::MediaRescan => 0x0F03,
            MessageType::MediaQueryResult => 0x0F04,
            MessageType::MediaStatsResult => 0x0F05,
            MessageType::MediaRescanResult => 0x0F06,
            MessageType::PerfStatus => 0x1301,
            MessageType::PerfSnapshot => 0x1302,
            MessageType::PerfRecordLaunch => 0x1303,
            MessageType::PerfLaunchResult => 0x1304,
            MessageType::PerfRecordFrame => 0x1305,
            MessageType::PerfFrameResult => 0x1306,
            MessageType::TtsSpeak => 0x1401,
            MessageType::TtsSpeakResult => 0x1402,
            MessageType::SrAnnounce => 0x1001,
            MessageType::SrNext => 0x1002,
            MessageType::SrFocus => 0x1003,
            MessageType::SrExpandIcons => 0x1004,
            MessageType::SrStatus => 0x1005,
            MessageType::SrAnnouncement => 0x1006,
            MessageType::SrStatusInfo => 0x1007,
            MessageType::SrExpandedText => 0x1008,
            MessageType::StorePut => 0x1101,
            MessageType::StoreGet => 0x1102,
            MessageType::StoreHas => 0x1103,
            MessageType::StoreStats => 0x1104,
            MessageType::StorePutResult => 0x1105,
            MessageType::StoreChunk => 0x1106,
            MessageType::StoreHasResult => 0x1107,
            MessageType::StoreStatsResult => 0x1108,
            MessageType::TraceStart => 0x1201,
            MessageType::TraceStop => 0x1202,
            MessageType::TraceStatus => 0x1203,
            MessageType::TraceMark => 0x1204,
            MessageType::TraceStopResult => 0x1205,
            MessageType::TraceMarkResult => 0x1206,
            MessageType::Custom(c) => c,
        }
    }
}

// ─── Frame Reader & Writer ───────────────────────────────────────────────────

impl Frame {
    pub fn new(message_type: impl Into<u16>, request_id: u64, payload: Vec<u8>) -> Self {
        Self {
            version: PROTOCOL_VERSION_1,
            message_type: message_type.into(),
            request_id,
            flags: 0,
            payload,
        }
    }

    pub fn with_json<T: Serialize>(
        message_type: impl Into<u16>,
        request_id: u64,
        value: &T,
    ) -> Result<Self, IpcError> {
        let payload =
            serde_json::to_vec(value).map_err(|e| IpcError::Serialization(e.to_string()))?;
        Ok(Self::new(message_type, request_id, payload))
    }

    pub fn parse_json<T: for<'a> Deserialize<'a>>(&self) -> Result<T, IpcError> {
        serde_json::from_slice(&self.payload).map_err(|e| IpcError::Serialization(e.to_string()))
    }

    /// Read a single framed message from a synchronous reader.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, IpcError> {
        read_frame(reader)
    }

    /// Write this framed message to a synchronous writer.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<(), IpcError> {
        write_frame(writer, self)
    }
}

/// Read a single framed message from a synchronous reader.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Frame, IpcError> {
    let mut header = [0u8; HEADER_SIZE];
    reader.read_exact(&mut header)?;

    // 1. Verify Magic
    let magic: [u8; 4] = header[0..4].try_into().unwrap();
    if magic != PROTOCOL_MAGIC {
        return Err(IpcError::InvalidMagic(magic));
    }

    // 2. Read Payload Length
    let payload_len = u32::from_be_bytes(header[4..8].try_into().unwrap());
    if payload_len > MAX_PAYLOAD_SIZE {
        return Err(IpcError::PayloadTooLarge {
            length: payload_len,
            max: MAX_PAYLOAD_SIZE,
        });
    }

    // 3. Read Header Fields
    let version = u16::from_be_bytes(header[8..10].try_into().unwrap());
    if version != PROTOCOL_VERSION_1 {
        return Err(IpcError::UnsupportedVersion(version));
    }

    let message_type = u16::from_be_bytes(header[10..12].try_into().unwrap());
    let request_id = u64::from_be_bytes(header[12..20].try_into().unwrap());
    let flags = u32::from_be_bytes(header[20..24].try_into().unwrap());

    // 4. Read Payload Bytes
    let mut payload = vec![0u8; payload_len as usize];
    reader.read_exact(&mut payload)?;

    Ok(Frame {
        version,
        message_type,
        request_id,
        flags,
        payload,
    })
}

/// Write a single framed message to a synchronous writer.
pub fn write_frame<W: Write>(writer: &mut W, frame: &Frame) -> Result<(), IpcError> {
    let payload_len = frame.payload.len() as u32;
    if payload_len > MAX_PAYLOAD_SIZE {
        return Err(IpcError::PayloadTooLarge {
            length: payload_len,
            max: MAX_PAYLOAD_SIZE,
        });
    }

    let mut header = [0u8; HEADER_SIZE];
    header[0..4].copy_from_slice(&PROTOCOL_MAGIC);
    header[4..8].copy_from_slice(&payload_len.to_be_bytes());
    header[8..10].copy_from_slice(&frame.version.to_be_bytes());
    header[10..12].copy_from_slice(&frame.message_type.to_be_bytes());
    header[12..20].copy_from_slice(&frame.request_id.to_be_bytes());
    header[20..24].copy_from_slice(&frame.flags.to_be_bytes());

    writer.write_all(&header)?;
    writer.write_all(&frame.payload)?;
    writer.flush()?;

    Ok(())
}

// ─── Standard Payloads ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStatusPayload {
    pub volume: u8,
    pub is_muted: bool,
    pub sink_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSetVolumePayload {
    pub volume: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSetMutePayload {
    pub is_muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSetRoutePayload {
    pub route: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraInfoPayload {
    pub camera_id: u32,
    pub facing: String,
    pub resolution: String,
    pub torch_active: bool,
    pub preview_active: bool,
    pub supported_formats: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraFramePayload {
    pub camera_id: u32,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSetTorchPayload {
    pub camera_id: u32,
    pub enable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeTransliteratePayload {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeTransliterateLangPayload {
    pub text: String,
    pub lang: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeTransliterateResultPayload {
    pub transliterated: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoftBusDeviceKind {
    Phone,
    Tablet,
    Laptop,
    SmartDisplay,
    AudioWearable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoftBusCapability {
    ClipboardSync,
    TaskHandoff,
    AudioSink,
    DisplayMirror,
    FileDrop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftBusPeerProfile {
    pub device_id: String,
    pub display_name: String,
    pub kind: SoftBusDeviceKind,
    pub addr: String,
    pub quic_port: u16,
    pub trusted: bool,
    pub capabilities: Vec<SoftBusCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftBusPeersPayload {
    pub local_device_id: String,
    pub peers: Vec<SoftBusPeerProfile>,
    pub is_simulated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftBusHandoffEnvelope {
    pub target_device_id: String,
    pub app_id: String,
    pub capability: SoftBusCapability,
    pub state_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftBusHandoffAck {
    pub accepted: bool,
    pub target_device_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtDevicePayload {
    pub address: String,
    pub name: String,
    pub rssi: i16,
    pub connected: bool,
    pub paired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtStatePayload {
    pub enabled: bool,
    pub adapter_name: String,
    pub address: String,
    pub discovering: bool,
    pub connected_devices: Vec<BtDevicePayload>,
    /// True when no real Bluetooth adapter backs this state (the daemon's
    /// software fallback). `#[serde(default)]` keeps payloads written
    /// before this field existed parseable.
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for BtStatePayload {
    /// Pessimistic placeholder for "adapter state unknown": disabled, no
    /// devices. Typed clients return this (flagged simulated) when btd is
    /// unreachable, so a UI never mistakes "no daemon" for a real adapter.
    fn default() -> Self {
        Self {
            enabled: false,
            adapter_name: String::new(),
            address: String::new(),
            discovering: false,
            connected_devices: Vec::new(),
            is_simulated: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtSetPowerPayload {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtConnectPayload {
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtScanResultPayload {
    pub devices: Vec<BtDevicePayload>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonyDialPayload {
    pub number: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonyHangupPayload {
    pub call_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonySendSmsPayload {
    pub recipient: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonyCallPayload {
    pub call_id: String,
    pub remote_number: String,
    pub state: String,
    pub duration_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonySmsPayload {
    pub id: u64,
    pub sender: String,
    pub message: String,
    pub timestamp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelephonyStatePayload {
    pub sim_ready: bool,
    pub carrier: String,
    pub phone_number: Option<String>,
    pub signal_bars: u8,
    pub radio_state: String,
    pub network_type: String,
    pub active_calls: Vec<TelephonyCallPayload>,
    pub unread_sms_count: usize,
    /// True when no real modem/SIM backs this state (the daemon's
    /// software fallback). `#[serde(default)]` keeps payloads written
    /// before this field existed parseable.
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for TelephonyStatePayload {
    /// Pessimistic placeholder for "telephony state unknown": no SIM, no
    /// signal, no calls. Typed clients return this (flagged simulated)
    /// when telephonyd is unreachable.
    fn default() -> Self {
        Self {
            sim_ready: false,
            carrier: String::new(),
            phone_number: None,
            signal_bars: 0,
            radio_state: "unknown".to_string(),
            network_type: String::new(),
            active_calls: Vec::new(),
            unread_sms_count: 0,
            is_simulated: true,
        }
    }
}

// ─── Media payloads (mediad, 0x0F00) ────────────────────────────────────────
// Moved from services/mediad so typed clients (runtime/nilmedia) and
// the daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Audio,
    Video,
    Image,
    Other,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaItem {
    pub id: u64,
    pub path: String,
    pub file_name: String,
    pub media_type: MediaType,
    pub size_bytes: u64,
    pub mime_type: String,
    pub modified_ts: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaQueryRequest {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub media_type: Option<MediaType>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaQueryResult {
    pub items: Vec<MediaItem>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaRescanRequest {
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaRescanResult {
    pub indexed: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaCatalogStats {
    pub total_items: usize,
    pub total_audio: usize,
    pub total_video: usize,
    pub total_image: usize,
    pub total_bytes: u64,
    /// True only for a client-side fallback (mediad unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for MediaCatalogStats {
    /// Zeroed placeholder, flagged simulated.
    fn default() -> Self {
        Self {
            total_items: 0,
            total_audio: 0,
            total_video: 0,
            total_image: 0,
            total_bytes: 0,
            is_simulated: true,
        }
    }
}

// ─── Perf payloads (nilperf, 0x1300) ────────────────────────────────────────
// These lived in the nilperf binary crate; they moved here so typed
// clients (runtime/nilperf-client) and the daemon share one definition
// instead of duplicating wire shapes.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PerfLaunchRequest {
    pub app_id: String,
    #[serde(default = "default_launch_type")]
    pub launch_type: String,
    pub latency_ms: u64,
}

fn default_launch_type() -> String {
    "cold".to_string()
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PerfFrameRequest {
    pub frame_time_ms: f64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CpuLoad {
    pub load_1m: f32,
    pub load_5m: f32,
    pub load_15m: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AppLaunchMetric {
    pub app_id: String,
    pub launch_type: String,
    pub latency_ms: u64,
    pub timestamp_secs: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FramePacingMetric {
    pub target_fps: u32,
    pub total_frames: u64,
    pub jank_frames: u64,
    pub avg_frame_time_ms: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SystemPerfSnapshot {
    pub cpu_load: CpuLoad,
    pub frame_pacing: FramePacingMetric,
    pub recent_launches: Vec<AppLaunchMetric>,
    pub timestamp_secs: u64,
    /// True only for a client-side fallback payload (nilperf unreachable);
    /// a daemon-produced snapshot is real measurements, flagged false.
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for SystemPerfSnapshot {
    /// Zeroed placeholder for "perf snapshot unknown".
    fn default() -> Self {
        Self {
            cpu_load: CpuLoad {
                load_1m: 0.0,
                load_5m: 0.0,
                load_15m: 0.0,
            },
            frame_pacing: FramePacingMetric {
                target_fps: 0,
                total_frames: 0,
                jank_frames: 0,
                avg_frame_time_ms: 0.0,
            },
            recent_launches: Vec::new(),
            timestamp_secs: 0,
            is_simulated: true,
        }
    }
}

// ─── Backup payloads (backupd, 0x0D00) ──────────────────────────────────────
// Moved from services/backupd so typed clients (runtime/nilbackup) and
// the daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BackupCreateRequest {
    #[serde(default)]
    pub app_ids: Vec<String>,
    pub data_hex: String,
    pub key_hex: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BackupCreateResult {
    pub path: String,
    pub manifest: BackupManifest,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BackupManifest {
    pub backup_id: String,
    pub timestamp: u64,
    pub os_version: String,
    pub app_ids: Vec<String>,
    pub payload_size_bytes: u64,
    pub checksum_sha256: String,
    pub encrypted: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BackupStatus {
    pub last_backup_id: Option<String>,
    pub last_backup_timestamp: Option<u64>,
    pub total_backups_count: usize,
    pub backup_storage_used_bytes: u64,
    /// True only for a client-side fallback (backupd unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for BackupStatus {
    /// "No backups known" placeholder, flagged simulated.
    fn default() -> Self {
        Self {
            last_backup_id: None,
            last_backup_timestamp: None,
            total_backups_count: 0,
            backup_storage_used_bytes: 0,
            is_simulated: true,
        }
    }
}

// ─── Screen-reader payloads (nilsr, 0x1000) ─────────────────────────────────
// Moved from services/nilsr so typed clients (runtime/nilsr) and the
// daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SrAnnounceRequest {
    pub text: String,
    #[serde(default)]
    pub priority: Option<AnnouncementPriority>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SrFocusRequest {
    pub node: AccessibilityNode,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SrExpandRequest {
    pub text: String,
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SrExpandedText {
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SrStatusInfo {
    pub enabled: bool,
    pub queued: usize,
    pub history_len: usize,
    pub lang: String,
    /// True only for a client-side fallback (nilsr unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for SrStatusInfo {
    /// "Screen reader state unknown" placeholder, flagged simulated.
    fn default() -> Self {
        Self {
            enabled: false,
            queued: 0,
            history_len: 0,
            lang: String::new(),
            is_simulated: true,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AccessibilityNode {
    pub id: u64,
    pub role: String, // "button", "checkbox", "slider", "heading", "text", "icon", "input"
    pub label: String,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub checked: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnnouncementPriority {
    Polite = 1,
    Assertive = 2,
    Interrupt = 3,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AnnouncementItem {
    pub priority: AnnouncementPriority,
    pub order: u64,
    pub text: String,
    pub lang: String,
}

impl Eq for AnnouncementItem {}

impl PartialOrd for AnnouncementItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AnnouncementItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // High priority first, then earlier order first
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.order.cmp(&self.order))
    }
}

// ─── Chunk-store payloads (nilstore, 0x1100) ────────────────────────────────
// Moved from services/nilstore so typed clients (runtime/nilstore) and
// the daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StorePutRequest {
    pub data_hex: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StorePutResult {
    pub hash: String,
    pub size: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreGetRequest {
    pub hash: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreChunk {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_hex: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreHasResult {
    pub present: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreStats {
    pub cached_chunks: usize,
    /// True only for a client-side fallback (nilstore unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for StoreStats {
    /// "Unknown chunk count" placeholder, flagged simulated.
    fn default() -> Self {
        Self {
            cached_chunks: 0,
            is_simulated: true,
        }
    }
}

// ─── Trace payloads (niltrace, 0x1200) ──────────────────────────────────────
// Moved from services/niltrace so typed clients (runtime/niltrace) and
// the daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceStartRequest {
    #[serde(default)]
    pub categories: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceStopRequest {
    #[serde(default)]
    pub out_dir: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceStopResult {
    pub path: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceMarkRequest {
    pub tag: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceMarkResult {
    pub written: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TraceStatusResponse {
    pub active: bool,
    pub buffer_size_kb: u64,
    pub recorded_events: usize,
    pub tracing_path: String,
    pub last_trace_file: Option<String>,
    /// True only for a client-side fallback (niltrace unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for TraceStatusResponse {
    /// "Trace state unknown" placeholder, flagged simulated.
    fn default() -> Self {
        Self {
            active: false,
            buffer_size_kb: 0,
            recorded_events: 0,
            tracing_path: "none".to_string(),
            last_trace_file: None,
            is_simulated: true,
        }
    }
}

// ─── DNS payloads (dnsd, 0x0E00) ────────────────────────────────────────────
// Moved from services/dnsd so typed clients (runtime/nildns) and the
// daemon share one definition.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DnsResolveRequest {
    pub domain: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DnsResolveResult {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
}

impl Default for DnsResolveResult {
    /// "Not found" — the honest fallback when dnsd is unreachable (the
    /// strict client accessor still errors, so callers that must know
    /// the difference use `try_resolve`).
    fn default() -> Self {
        Self {
            found: false,
            ip: None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DnsInsertRequest {
    pub domain: String,
    pub ip: String,
    #[serde(default = "default_ttl")]
    pub ttl_secs: u32,
}

fn default_ttl() -> u32 {
    300
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DnsResolverStats {
    pub cached_entries: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub hosts_overrides_count: usize,
    /// True only for a client-side fallback (dnsd unreachable).
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for DnsResolverStats {
    fn default() -> Self {
        Self {
            cached_entries: 0,
            cache_hits: 0,
            cache_misses: 0,
            hosts_overrides_count: 0,
            is_simulated: true,
        }
    }
}

// ─── Update payloads (nilupd, 0x0500) ───────────────────────────────────────
// Moved from services/nilupd's lib so typed clients
// (runtime/nilupdate) and the daemon share one definition. nilupd
// re-exports these as `Status`/`SlotStatus` aliases.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BootSlotInfo {
    pub slot: String,
    pub is_active: bool,
    pub is_successful: bool,
    pub tries_remaining: u8,
    pub is_bootable: bool,
}

/// Boot control status view.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BootControlStatus {
    pub current_slot: String,
    pub fallback_slot: String,
    pub is_simulated: bool,
    pub backend_name: String,
    pub slots: Vec<BootSlotInfo>,
}

/// Per-slot view for `nilupd status`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct UpdateSlotStatus {
    pub slot: String,
    pub active: bool,
    pub version: Option<String>,
    /// Image digest for an image slot; file-list digest for a payload slot.
    pub image_sha256: Option<String>,
    /// `"image"` or `"payload"`.
    #[serde(default)]
    pub format: String,
}

/// Whole-install view for `nilupd status`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct UpdateStatusPayload {
    pub active_slot: String,
    /// Image digest for an image slot; file-list digest for a payload slot.
    pub running_image_sha256: String,
    #[serde(default)]
    pub running_format: String,
    pub pending: bool,
    pub slots: Vec<UpdateSlotStatus>,
    #[serde(default)]
    pub boot_control: Option<BootControlStatus>,
    /// True only for a client-side fallback payload (nilupd unreachable);
    /// a daemon-produced status is real install state, flagged false.
    #[serde(default)]
    pub is_simulated: bool,
}

impl Default for UpdateStatusPayload {
    /// Empty placeholder for "update status unknown": no active slot
    /// claimed, nothing pending. Typed clients return this (flagged
    /// simulated) when nilupd is unreachable — never a fabricated slot.
    fn default() -> Self {
        Self {
            active_slot: String::new(),
            running_image_sha256: String::new(),
            running_format: String::new(),
            pending: false,
            slots: Vec::new(),
            boot_control: None,
            is_simulated: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReadyPayload {
    pub service_name: String,
    pub pid: u32,
    pub version: String,
    pub socket_path: Option<String>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStatusPayload {
    pub service_name: String,
    pub is_ready: bool,
    pub is_simulated: bool,
    pub backend_name: String,
    pub uptime_secs: u64,
    pub request_count: u64,
    pub last_error: Option<String>,
}

// ─── Input Service payloads (0x0200) ──────────────────────────────────────────
//
// `services/inputd` owns `/dev/input` and publishes recognised events over
// framed IPC on `/run/onuron/input.sock`. The event enum used to live inside the
// daemon's binary crate, so every consumer had to duplicate it to decode an
// `InputEventsBatch`. It lives here instead: one shape, one (de)serializer, and
// an old producer and a new consumer still interoperate because the JSON shape
// (`tag = "type"`, same variant names and fields) did not change.

/// Direction of a recognised swipe gesture.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum SwipeDirection {
    Left,
    Right,
    Up,
    Down,
}

/// High-level unified input event for OnuronOS.
///
/// Raw touch (`TouchDown`/`TouchMove`/`TouchUp`) and hardware keys are what a
/// display server consumes. The gesture variants are a shell-level summary of a
/// touch sequence: a consumer that already receives the raw contacts must
/// **not** turn a gesture back into a contact, or the same finger is reported
/// twice. `nilui-gpu`'s `inputd` bridge ignores the gesture variants for exactly
/// that reason (ADR-0040).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type")]
pub enum InputEvent {
    // Raw Touch
    TouchDown {
        id: u32,
        x: f32,
        y: f32,
    },
    TouchMove {
        id: u32,
        x: f32,
        y: f32,
    },
    TouchUp {
        id: u32,
    },

    // High-Level Gestures
    Tap {
        x: f32,
        y: f32,
    },
    DoubleTap {
        x: f32,
        y: f32,
    },
    LongPress {
        x: f32,
        y: f32,
    },
    Swipe {
        direction: SwipeDirection,
        velocity: f32,
    },
    Drag {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    MultiTouchPinch {
        center_x: f32,
        center_y: f32,
        scale: f32,
    },

    // Hardware Keys
    KeyDown {
        code: u32,
        name: String,
    },
    KeyUp {
        code: u32,
        name: String,
    },
}

/// The pixel geometry touch coordinates are expressed in.
///
/// `inputd` answers `InputGeometryRequest` with the size its tracker was
/// configured for, so a consumer never has to assume the daemon and the display
/// agree (ADR-0040).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InputGeometryPayload {
    pub width: f32,
    pub height: f32,
}

// ─── Power Service payloads (0x0100) ────────────────────────────────────────
//
// These live in the shared contract crate so that powerd and its clients agree
// on one definition. Before this existed, `BatteryInfo` was declared inside
// `powerd/src/main.rs`, which is a binary crate, so no client could name the
// type and the shell read `/sys/class/power_supply` directly instead.

/// Battery telemetry as reported by `powerd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryInfoPayload {
    pub capacity: u8,   // 0 - 100%
    pub status: String, // "Charging", "Discharging", "Full", "Not charging"
    pub is_charging: bool,
    pub voltage_mv: u32, // Millivolts
    pub temp_c: f32,     // Celsius
    pub health: String,  // "Good", "Overheat", "Dead"
    /// True when the values above are placeholders because no battery hardware
    /// is present. Consumers must surface this rather than showing them as live.
    pub is_simulated: bool,
}

impl Default for BatteryInfoPayload {
    fn default() -> Self {
        // The placeholder battery. `is_simulated` is true so a consumer that
        // renders this without checking will still be labelled as simulated.
        Self {
            capacity: 85,
            status: "Discharging".into(),
            is_charging: false,
            voltage_mv: 3820,
            temp_c: 29.5,
            health: "Good".into(),
            is_simulated: true,
        }
    }
}

impl BatteryInfoPayload {
    /// A reading with no hardware behind it, explicitly marked as such.
    pub fn simulated() -> Self {
        Self::default()
    }
}

// ─── Network Service payloads (0x0300) ──────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionType {
    None,
    Ethernet,
    Wifi,
    Cellular,
    Loopback,
}

impl ConnectionType {
    /// Short label for a status bar.
    pub fn label(&self) -> &'static str {
        match self {
            ConnectionType::None => "Offline",
            ConnectionType::Ethernet => "Eth",
            ConnectionType::Wifi => "Wi-Fi",
            ConnectionType::Cellular => "5G",
            ConnectionType::Loopback => "Loopback",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInterfacePayload {
    pub name: String,
    pub conn_type: ConnectionType,
    pub operstate: String,       // "up", "down", "unknown"
    pub carrier_connected: bool, // true if the physical link carrier is detected
    pub mac_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatePayload {
    pub is_connected: bool,
    pub active_interface: Option<String>,
    pub connection_type: ConnectionType,
    pub interfaces: Vec<NetworkInterfacePayload>,
    pub dns_servers: Vec<String>,
    /// True when this is a placeholder because no network sysfs was readable.
    pub is_simulated: bool,
}

impl Default for NetworkStatePayload {
    fn default() -> Self {
        // Never report a fabricated link or DNS configuration as live.
        Self {
            is_connected: false,
            active_interface: None,
            connection_type: ConnectionType::None,
            interfaces: Vec::new(),
            dns_servers: Vec::new(),
            is_simulated: true,
        }
    }
}

impl NetworkStatePayload {
    /// The interface the kernel reports as carrying traffic, if any.
    pub fn active(&self) -> Option<&NetworkInterfacePayload> {
        let name = self.active_interface.as_deref()?;
        self.interfaces.iter().find(|i| i.name == name)
    }
}

// ─── Biometric & Passkey Authentication payloads (0x0610) ──────────────────

/// Authentication daemon status as reported by `authd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatusPayload {
    pub hardware_detected: bool,
    pub enrolled_fingerprints: u32,
    pub enrolled_passkeys: u32,
    pub locked_out: bool,
    /// True when no hardware biometric sensor is attached or authd is unreachable.
    pub is_simulated: bool,
}

impl Default for AuthStatusPayload {
    fn default() -> Self {
        Self {
            hardware_detected: false,
            enrolled_fingerprints: 0,
            enrolled_passkeys: 0,
            locked_out: false,
            is_simulated: true,
        }
    }
}

impl AuthStatusPayload {
    /// A placeholder auth status with no live daemon/hardware behind it.
    pub fn simulated() -> Self {
        Self::default()
    }
}

/// Request payload for `AuthPasskeyRegister` (`0x0612`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPasskeyRegisterPayload {
    pub rp_id: String,
    pub user_handle: String,
}

/// Request payload for `AuthPasskeySign` (`0x0614`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPasskeySignPayload {
    pub rp_id: String,
    pub challenge: Vec<u8>,
}

/// Passkey credential summary shared between `authd` and `nilauth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPasskeySummaryPayload {
    pub credential_id: String,
    pub rp_id: String,
    pub user_handle: String,
    pub public_key_hex: String,
    pub sign_count: u32,
}

/// Passkey assertion payload for `AuthPasskeyVerify` (`0x0615`) and `AuthPasskeyResult` (`0x0616`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPasskeyAssertionPayload {
    pub credential_id: String,
    pub rp_id: String,
    pub authenticator_data: Vec<u8>,
    pub client_data_hash: [u8; 32],
    pub signature_hex: String,
    pub sign_count: u32,
}

/// Unified response payload for passkey operations (`AuthPasskeyResult`, `0x0616`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPasskeyResultPayload {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<AuthPasskeySummaryPayload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summaries: Vec<AuthPasskeySummaryPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertion: Option<AuthPasskeyAssertionPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Query service status over a connected synchronous stream using canonical framed IPC.
pub fn query_service_status<S: Read + Write>(
    stream: &mut S,
    request_id: u64,
) -> Result<ServiceStatusPayload, IpcError> {
    let req = Frame::new(MessageType::ServiceStatusRequest, request_id, Vec::new());
    req.write_to(stream)?;
    let resp = Frame::read_from(stream)?;
    if resp.message_type == u16::from(MessageType::ServiceStatusResponse) {
        resp.parse_json::<ServiceStatusPayload>()
            .map_err(|e| IpcError::Serialization(e.to_string()))
    } else {
        Err(IpcError::Serialization(format!(
            "Expected ServiceStatusResponse (0x0006), got 0x{:04x}",
            resp.message_type
        )))
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct MockPayload {
        user: String,
        count: u32,
    }

    #[test]
    fn test_frame_roundtrip() {
        let original = Frame::new(MessageType::PowerGetBattery, 42, b"hello payload".to_vec());
        let mut buffer = Vec::new();

        write_frame(&mut buffer, &original).expect("write frame");
        assert_eq!(buffer.len(), HEADER_SIZE + b"hello payload".len());

        let mut cursor = Cursor::new(buffer);
        let decoded = read_frame(&mut cursor).expect("read frame");

        assert_eq!(decoded.version, PROTOCOL_VERSION_1);
        assert_eq!(
            decoded.message_type,
            u16::from(MessageType::PowerGetBattery)
        );
        assert_eq!(decoded.request_id, 42);
        assert_eq!(decoded.payload, b"hello payload".to_vec());
    }

    #[test]
    fn test_frame_with_json_payload() {
        let data = MockPayload {
            user: "onuron".to_string(),
            count: 7,
        };

        let frame = Frame::with_json(MessageType::Ping, 101, &data).expect("frame with json");
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &frame).expect("write");

        let mut cursor = Cursor::new(buffer);
        let read = read_frame(&mut cursor).expect("read");
        let parsed: MockPayload = read.parse_json().expect("parse json");

        assert_eq!(parsed, data);
    }

    #[test]
    fn test_invalid_magic_rejected() {
        let mut bad_header = [0u8; HEADER_SIZE];
        bad_header[0..4].copy_from_slice(b"BAD!");
        let mut cursor = Cursor::new(bad_header);

        match read_frame(&mut cursor) {
            Err(IpcError::InvalidMagic(m)) => assert_eq!(&m, b"BAD!"),
            other => panic!("Expected InvalidMagic, got {:?}", other),
        }
    }

    #[test]
    fn test_oversized_payload_rejected() {
        // artificially set huge size in header
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&PROTOCOL_MAGIC);
        buffer.extend_from_slice(&(MAX_PAYLOAD_SIZE + 100).to_be_bytes());
        buffer.extend_from_slice(&1u16.to_be_bytes()); // version
        buffer.extend_from_slice(&1u16.to_be_bytes()); // type
        buffer.extend_from_slice(&1u64.to_be_bytes()); // req_id
        buffer.extend_from_slice(&0u32.to_be_bytes()); // flags

        let mut cursor = Cursor::new(buffer);
        match read_frame(&mut cursor) {
            Err(IpcError::PayloadTooLarge { length, .. }) => {
                assert_eq!(length, MAX_PAYLOAD_SIZE + 100);
            }
            other => panic!("Expected PayloadTooLarge, got {:?}", other),
        }
    }

    #[test]
    fn test_bluetooth_message_roundtrip() {
        let payload = BtStatePayload {
            enabled: true,
            adapter_name: "hci0".to_string(),
            address: "00:11:22:33:44:55".to_string(),
            discovering: false,
            connected_devices: vec![BtDevicePayload {
                address: "AA:BB:CC:DD:EE:FF".to_string(),
                name: "NilBuds Pro".to_string(),
                rssi: -55,
                connected: true,
                paired: true,
            }],
            is_simulated: false,
        };
        let frame =
            Frame::with_json(MessageType::BtStateInfo, 999, &payload).expect("frame with json");
        let parsed: BtStatePayload = frame.parse_json().expect("parse json");
        assert_eq!(parsed, payload);
    }

    #[test]
    fn test_telephony_message_roundtrip() {
        let payload = TelephonyStatePayload {
            sim_ready: true,
            carrier: "Onuron Telecom".to_string(),
            phone_number: Some("+8801700000000".to_string()),
            signal_bars: 4,
            radio_state: "ready".to_string(),
            network_type: "5G-NR".to_string(),
            active_calls: vec![TelephonyCallPayload {
                call_id: "call-1".to_string(),
                remote_number: "+18005550199".to_string(),
                state: "active".to_string(),
                duration_secs: 42,
            }],
            unread_sms_count: 2,
            is_simulated: false,
        };
        let frame = Frame::with_json(MessageType::TelephonyStateInfo, 1001, &payload)
            .expect("frame with json");
        let parsed: TelephonyStatePayload = frame.parse_json().expect("parse json");
        assert_eq!(parsed, payload);
    }

    #[test]
    fn test_camera_message_roundtrip() {
        let payload = CameraInfoPayload {
            camera_id: 0,
            facing: "back".to_string(),
            resolution: "1920x1080".to_string(),
            torch_active: false,
            preview_active: true,
            supported_formats: vec!["JPEG".to_string(), "RGBA8888".to_string()],
        };
        let frame =
            Frame::with_json(MessageType::CameraInfo, 2001, &payload).expect("frame with json");
        let parsed: CameraInfoPayload = frame.parse_json().expect("parse json");
        assert_eq!(parsed, payload);
    }

    #[test]
    fn test_service_ready_and_status_roundtrip() {
        let ready = ServiceReadyPayload {
            service_name: "netd".to_string(),
            pid: 1234,
            version: "0.2.0".to_string(),
            socket_path: Some("/run/onuron/net.sock".to_string()),
            timestamp_ms: 1700000000,
        };
        let frame =
            Frame::with_json(MessageType::ServiceReady, 3001, &ready).expect("frame with json");
        let decoded: ServiceReadyPayload = frame.parse_json().expect("parse json");
        assert_eq!(decoded, ready);

        let status = ServiceStatusPayload {
            service_name: "audiod".to_string(),
            is_ready: true,
            is_simulated: false,
            backend_name: "ALSA-hw".to_string(),
            uptime_secs: 3600,
            request_count: 512,
            last_error: None,
        };
        let frame2 = Frame::with_json(MessageType::ServiceStatusResponse, 3002, &status)
            .expect("frame with json");
        let decoded2: ServiceStatusPayload = frame2.parse_json().expect("parse json");
        assert_eq!(decoded2, status);
    }

    #[test]
    fn test_query_service_status_roundtrip() {
        struct MockStream {
            rx: Cursor<Vec<u8>>,
            tx: Vec<u8>,
        }
        impl Read for MockStream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.rx.read(buf)
            }
        }
        impl Write for MockStream {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.tx.write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.tx.flush()
            }
        }

        let expected_status = ServiceStatusPayload {
            service_name: "powerd".to_string(),
            is_ready: true,
            is_simulated: false,
            backend_name: "linux-power_supply".to_string(),
            uptime_secs: 120,
            request_count: 42,
            last_error: None,
        };

        // Prepare server response frame in rx buffer
        let resp_frame = Frame::with_json(MessageType::ServiceStatusResponse, 77, &expected_status)
            .expect("resp frame");
        let mut rx_bytes = Vec::new();
        resp_frame.write_to(&mut rx_bytes).expect("write frame");

        let mut stream = MockStream {
            rx: Cursor::new(rx_bytes),
            tx: Vec::new(),
        };

        let result = query_service_status(&mut stream, 77).expect("query status");
        assert_eq!(result, expected_status);

        // Verify that the request frame was written to tx
        let mut tx_cursor = Cursor::new(stream.tx);
        let req_frame = Frame::read_from(&mut tx_cursor).expect("read req");
        assert_eq!(
            req_frame.message_type,
            u16::from(MessageType::ServiceStatusRequest)
        );
        assert_eq!(req_frame.request_id, 77);
    }

    #[test]
    fn battery_payload_round_trips_over_a_frame() {
        let info = BatteryInfoPayload {
            capacity: 42,
            status: "Discharging".into(),
            is_charging: false,
            voltage_mv: 3712,
            temp_c: 31.5,
            health: "Good".into(),
            is_simulated: false,
        };
        let frame = Frame::with_json(MessageType::PowerBatteryInfo, 7, &info).unwrap();
        assert_eq!(frame.message_type, u16::from(MessageType::PowerBatteryInfo));

        let mut bytes = Vec::new();
        frame.write_to(&mut bytes).unwrap();
        let mut cursor = Cursor::new(bytes);
        let decoded = Frame::read_from(&mut cursor).unwrap();
        let back: BatteryInfoPayload = decoded.parse_json().unwrap();
        assert_eq!(back, info);
    }

    #[test]
    fn simulated_battery_is_flagged_on_the_wire() {
        // The flag must survive serialization; otherwise a client would render a
        // placeholder as a live reading.
        let frame = Frame::with_json(
            MessageType::PowerBatteryInfo,
            1,
            &BatteryInfoPayload::simulated(),
        )
        .unwrap();
        let decoded: BatteryInfoPayload = frame.parse_json().unwrap();
        assert!(decoded.is_simulated);
    }

    #[test]
    fn network_state_round_trips_over_a_frame() {
        let state = NetworkStatePayload {
            is_connected: true,
            active_interface: Some("wlan0".into()),
            connection_type: ConnectionType::Wifi,
            interfaces: vec![NetworkInterfacePayload {
                name: "wlan0".into(),
                conn_type: ConnectionType::Wifi,
                operstate: "up".into(),
                carrier_connected: true,
                mac_address: "aa:bb:cc:dd:ee:ff".into(),
            }],
            dns_servers: vec!["1.1.1.1".into(), "8.8.8.8".into()],
            is_simulated: false,
        };
        let frame = Frame::with_json(MessageType::NetStateInfo, 9, &state).unwrap();
        assert_eq!(frame.message_type, u16::from(MessageType::NetStateInfo));

        let mut bytes = Vec::new();
        frame.write_to(&mut bytes).unwrap();
        let mut cursor = Cursor::new(bytes);
        let decoded = Frame::read_from(&mut cursor).unwrap();
        let back: NetworkStatePayload = decoded.parse_json().unwrap();
        assert_eq!(back, state);
        assert_eq!(back.active().unwrap().name, "wlan0");
    }

    #[test]
    fn connection_type_labels_are_stable() {
        // The status bar shows these, so they are part of the UI contract.
        assert_eq!(ConnectionType::Wifi.label(), "Wi-Fi");
        assert_eq!(ConnectionType::Cellular.label(), "5G");
        assert_eq!(ConnectionType::Ethernet.label(), "Eth");
        assert_eq!(ConnectionType::None.label(), "Offline");
        assert_eq!(ConnectionType::Loopback.label(), "Loopback");
    }

    #[test]
    fn auth_message_types_round_trip() {
        let cases = [
            (0x0610u16, MessageType::AuthGetStatus),
            (0x0611u16, MessageType::AuthStatusInfo),
            (0x0612u16, MessageType::AuthPasskeyRegister),
            (0x0613u16, MessageType::AuthPasskeyList),
            (0x0614u16, MessageType::AuthPasskeySign),
            (0x0615u16, MessageType::AuthPasskeyVerify),
            (0x0616u16, MessageType::AuthPasskeyResult),
        ];
        for (code, variant) in cases {
            assert_eq!(MessageType::from(code), variant);
            assert_eq!(u16::from(variant), code);
        }
        assert_eq!(MessageType::from(0x0617), MessageType::Custom(0x0617));
    }

    #[test]
    fn auth_status_and_passkey_payloads_round_trip_over_frame() {
        let sim = AuthStatusPayload::simulated();
        assert!(sim.is_simulated);
        assert!(!sim.hardware_detected);

        let status = AuthStatusPayload {
            hardware_detected: false,
            enrolled_fingerprints: 2,
            enrolled_passkeys: 1,
            locked_out: false,
            is_simulated: true,
        };
        let frame = Frame::with_json(MessageType::AuthStatusInfo, 11, &status).unwrap();
        let mut bytes = Vec::new();
        frame.write_to(&mut bytes).unwrap();
        let decoded = Frame::read_from(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded.parse_json::<AuthStatusPayload>().unwrap(), status);

        let summary = AuthPasskeySummaryPayload {
            credential_id: "abcd".into(),
            rp_id: "upi.npci.org.in".into(),
            user_handle: "joy@onuron".into(),
            public_key_hex: "0011".into(),
            sign_count: 1,
        };
        let result = AuthPasskeyResultPayload {
            ok: true,
            summary: Some(summary.clone()),
            summaries: vec![summary],
            assertion: Some(AuthPasskeyAssertionPayload {
                credential_id: "abcd".into(),
                rp_id: "upi.npci.org.in".into(),
                authenticator_data: vec![1, 2, 3],
                client_data_hash: [7u8; 32],
                signature_hex: "deadbeef".into(),
                sign_count: 1,
            }),
            verified: Some(true),
            error: None,
        };
        let res_frame = Frame::with_json(MessageType::AuthPasskeyResult, 12, &result).unwrap();
        let mut res_bytes = Vec::new();
        res_frame.write_to(&mut res_bytes).unwrap();
        let res_decoded = Frame::read_from(&mut Cursor::new(res_bytes)).unwrap();
        assert_eq!(
            res_decoded
                .parse_json::<AuthPasskeyResultPayload>()
                .unwrap(),
            result
        );
    }

    // ── input service (0x0200) ──────────────────────────────────────────────

    #[test]
    fn input_message_type_numbers_are_pinned() {
        // These are on the wire. Renumbering one breaks every existing client,
        // including an inputd built before the geometry request existed.
        for (code, variant) in [
            (0x0201u16, MessageType::InputPollEvents),
            (0x0202, MessageType::InputEventsBatch),
            (0x0203, MessageType::InputInjectEvent),
            (0x0204, MessageType::InputGeometryRequest),
            (0x0205, MessageType::InputGeometryResponse),
        ] {
            assert_eq!(u16::from(variant), code);
            assert_eq!(MessageType::from(code), variant);
        }
    }

    #[test]
    fn input_event_json_shape_is_unchanged() {
        // The old daemon declared this enum locally and serialized it with
        // `serde(tag = "type")`. Moving it here must not change one byte of the
        // payload an old producer emits and a new consumer reads.
        let down = InputEvent::TouchDown {
            id: 3,
            x: 120.5,
            y: 540.25,
        };
        assert_eq!(
            serde_json::to_string(&down).unwrap(),
            r#"{"type":"TouchDown","id":3,"x":120.5,"y":540.25}"#
        );

        let swipe = InputEvent::Swipe {
            direction: SwipeDirection::Left,
            velocity: 800.0,
        };
        assert_eq!(
            serde_json::to_string(&swipe).unwrap(),
            r#"{"type":"Swipe","direction":"Left","velocity":800.0}"#
        );
    }

    #[test]
    fn touch_down_batch_round_trips_through_a_frame() {
        let batch = vec![
            InputEvent::TouchDown {
                id: 0,
                x: 10.0,
                y: 20.0,
            },
            InputEvent::TouchMove {
                id: 0,
                x: 11.5,
                y: 21.5,
            },
            InputEvent::TouchUp { id: 0 },
        ];
        let frame = Frame::with_json(MessageType::InputEventsBatch, 4, &batch).unwrap();
        assert_eq!(frame.message_type, u16::from(MessageType::InputEventsBatch));

        let mut bytes = Vec::new();
        frame.write_to(&mut bytes).unwrap();
        let decoded = Frame::read_from(&mut Cursor::new(bytes)).unwrap();
        let back: Vec<InputEvent> = decoded.parse_json().unwrap();
        assert_eq!(back, batch);
        assert_eq!(
            back[0],
            InputEvent::TouchDown {
                id: 0,
                x: 10.0,
                y: 20.0
            },
            "the decoded variant must be the same one that was sent"
        );
    }

    #[test]
    fn input_geometry_payload_round_trips_over_a_frame() {
        let geometry = InputGeometryPayload {
            width: 1080.0,
            height: 2340.0,
        };
        let frame = Frame::with_json(MessageType::InputGeometryResponse, 9, &geometry).unwrap();
        assert_eq!(
            frame.message_type,
            u16::from(MessageType::InputGeometryResponse)
        );
        assert_eq!(
            String::from_utf8(frame.payload.clone()).unwrap(),
            r#"{"width":1080.0,"height":2340.0}"#
        );

        let back: InputGeometryPayload = frame.parse_json().unwrap();
        assert_eq!(back, geometry);
    }
}
