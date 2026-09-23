#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use terminal_core::{
    ClientHello, DaemonHello, ErrorCode, ErrorResponse, GridSize, ListSessionsResponse, SessionId,
    SessionLifecycle, SessionSummary,
};
use thiserror::Error;

pub mod transport;

pub use transport::{
    InboundEvent, MultiplexedClient, RequestId, TransportBatch, TransportError, TransportWake,
    TransportWakeError, TransportWakeSink,
};

pub const FRAME_MAGIC: u32 = 0x5445_524d;
pub const PROTOCOL_MAJOR: u16 = 1;
pub const PREVIOUS_PROTOCOL_MINOR: u16 = 2;
pub const PROTOCOL_MINOR: u16 = PREVIOUS_PROTOCOL_MINOR + 1;
pub const MIN_PROTOCOL_MINOR: u16 = 0;
pub const MAX_FRAME_BODY: usize = 16 * 1024 * 1024;
pub const FRAME_HEADER_LEN: usize = 20;

/// The client and daemon both support the Phase 1A request/recovery delta path.
pub const CAP_RENDER_DELTA_V1: u64 = 1 << 0;
pub const CAP_SEMANTIC_KEY_INPUT_V1: u64 = 1 << 1;
pub const CAP_PASTE_V1: u64 = 1 << 2;
pub const CAP_FOCUS_INPUT_V1: u64 = 1 << 3;
pub const CAP_MOUSE_INPUT_V1: u64 = 1 << 4;
pub const CAP_RENDER_READY_EVENTS_V1: u64 = 1 << 5;
pub const CAP_SESSION_LIFECYCLE_V1: u64 = 1 << 6;

pub const CAPABILITIES_V1: u64 = CAP_RENDER_DELTA_V1
    | CAP_SEMANTIC_KEY_INPUT_V1
    | CAP_PASTE_V1
    | CAP_FOCUS_INPUT_V1
    | CAP_MOUSE_INPUT_V1;

pub const CAPABILITIES_V2: u64 = CAPABILITIES_V1 | CAP_RENDER_READY_EVENTS_V1;
pub const CAPABILITIES_V3: u64 = CAPABILITIES_V2 | CAP_SESSION_LIFECYCLE_V1;

#[must_use]
pub const fn capabilities_for_minor(minor: u16) -> u64 {
    if minor >= PROTOCOL_MINOR {
        CAPABILITIES_V3
    } else if minor >= PREVIOUS_PROTOCOL_MINOR {
        CAPABILITIES_V2
    } else {
        CAPABILITIES_V1
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub magic: u32,
    pub body_len: u32,
    pub protocol_major: u16,
    pub message_kind: u16,
    pub request_id: u64,
}

impl FrameHeader {
    #[must_use]
    pub const fn new(message_kind: MessageKind, request_id: u64, body_len: usize) -> Self {
        Self {
            magic: FRAME_MAGIC,
            body_len: body_len as u32,
            protocol_major: PROTOCOL_MAJOR,
            message_kind: message_kind as u16,
            request_id,
        }
    }

    pub fn encode(self) -> Result<[u8; FRAME_HEADER_LEN], FrameError> {
        if self.body_len as usize > MAX_FRAME_BODY {
            return Err(FrameError::OversizedBody {
                body_len: self.body_len as usize,
            });
        }

        let mut bytes = [0_u8; FRAME_HEADER_LEN];
        bytes[0..4].copy_from_slice(&self.magic.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.body_len.to_be_bytes());
        bytes[8..10].copy_from_slice(&self.protocol_major.to_be_bytes());
        bytes[10..12].copy_from_slice(&self.message_kind.to_be_bytes());
        bytes[12..20].copy_from_slice(&self.request_id.to_be_bytes());
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8; FRAME_HEADER_LEN]) -> Result<Self, FrameError> {
        let header = Self {
            magic: u32::from_be_bytes(bytes[0..4].try_into().expect("fixed header slice")),
            body_len: u32::from_be_bytes(bytes[4..8].try_into().expect("fixed header slice")),
            protocol_major: u16::from_be_bytes(
                bytes[8..10].try_into().expect("fixed header slice"),
            ),
            message_kind: u16::from_be_bytes(bytes[10..12].try_into().expect("fixed header slice")),
            request_id: u64::from_be_bytes(bytes[12..20].try_into().expect("fixed header slice")),
        };

        if header.magic != FRAME_MAGIC {
            return Err(FrameError::BadMagic {
                actual: header.magic,
            });
        }
        if header.protocol_major != PROTOCOL_MAJOR {
            return Err(FrameError::ProtocolMajorMismatch {
                actual: header.protocol_major,
            });
        }
        if header.body_len as usize > MAX_FRAME_BODY {
            return Err(FrameError::OversizedBody {
                body_len: header.body_len as usize,
            });
        }
        Ok(header)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub header: FrameHeader,
    pub body: Vec<u8>,
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<Frame, FrameError> {
    let mut header_bytes = [0_u8; FRAME_HEADER_LEN];
    read_exact_or_truncated(reader, &mut header_bytes)?;
    let header = FrameHeader::decode(&header_bytes)?;

    let body_len = header.body_len as usize;
    let mut body = vec![0_u8; body_len];
    read_exact_or_truncated(reader, &mut body)?;
    Ok(Frame { header, body })
}

pub fn write_frame<W: Write>(writer: &mut W, frame: &Frame) -> Result<(), FrameError> {
    if frame.body.len() > MAX_FRAME_BODY {
        return Err(FrameError::OversizedBody {
            body_len: frame.body.len(),
        });
    }
    if frame.body.len() != frame.header.body_len as usize {
        return Err(FrameError::BodyLengthMismatch {
            header_len: frame.header.body_len as usize,
            actual_len: frame.body.len(),
        });
    }

    writer.write_all(&frame.header.encode()?)?;
    writer.write_all(&frame.body)?;
    writer.flush()?;
    Ok(())
}

pub fn encode_body<T: Serialize>(body: &T) -> Result<Vec<u8>, FrameError> {
    let encoded =
        postcard::to_allocvec(body).map_err(|error| FrameError::Serialize(error.to_string()))?;
    if encoded.len() > MAX_FRAME_BODY {
        return Err(FrameError::OversizedBody {
            body_len: encoded.len(),
        });
    }
    Ok(encoded)
}

pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    postcard::from_bytes(body).map_err(|error| FrameError::Deserialize(error.to_string()))
}

#[derive(Deserialize, Serialize)]
struct LegacySessionSummary {
    session_id: SessionId,
    lifecycle: SessionLifecycle,
    revision: terminal_core::Revision,
    size: GridSize,
    title: String,
}

#[derive(Deserialize, Serialize)]
struct LegacyListSessionsResponse {
    sessions: Vec<LegacySessionSummary>,
}

pub fn decode_list_sessions_response(
    body: &[u8],
    extended_metadata: bool,
) -> Result<ListSessionsResponse, FrameError> {
    if extended_metadata {
        return decode_body(body);
    }
    let legacy: LegacyListSessionsResponse = decode_body(body)?;
    Ok(ListSessionsResponse {
        sessions: legacy
            .sessions
            .into_iter()
            .map(|summary| SessionSummary {
                session_id: summary.session_id,
                lifecycle: summary.lifecycle,
                revision: summary.revision,
                size: summary.size,
                title: summary.title,
                control_state: Default::default(),
            })
            .collect(),
    })
}

pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    kind: MessageKind,
    request_id: u64,
    body: &T,
) -> Result<(), FrameError> {
    let body = encode_body(body)?;
    let frame = Frame {
        header: FrameHeader::new(kind, request_id, body.len()),
        body,
    };
    write_frame(writer, &frame)
}

fn read_exact_or_truncated<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<(), FrameError> {
    reader.read_exact(buffer).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(error)
        }
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum MessageKind {
    ClientHello = 1,
    DaemonHello = 2,
    Error = 3,
    CreateSessionRequest = 10,
    CreateSessionResponse = 11,
    ListSessionsRequest = 12,
    ListSessionsResponse = 13,
    AttachSessionRequest = 20,
    AttachSessionResponse = 21,
    DetachSessionRequest = 22,
    DetachSessionResponse = 23,
    AcquireControlRequest = 24,
    AcquireControlResponse = 25,
    ReleaseControlRequest = 26,
    ReleaseControlResponse = 27,
    TextInputRequest = 30,
    TextInputResponse = 31,
    ResizeRequest = 32,
    ResizeResponse = 33,
    KeyInputRequest = 34,
    KeyInputResponse = 35,
    PasteRequest = 36,
    PasteResponse = 37,
    FocusChangedRequest = 38,
    FocusChangedResponse = 39,
    SnapshotRequest = 40,
    SnapshotResponse = 41,
    RequestDeltasRequest = 42,
    RequestDeltasResponse = 43,
    MouseInputRequest = 44,
    MouseInputResponse = 45,
    ChildExitedEvent = 50,
    TitleChangedEvent = 51,
    BellEvent = 52,
    RenderDeltaEvent = 53,
    RenderReadyEvent = 54,
    TerminateSessionRequest = 55,
    TerminateSessionResponse = 56,
}

impl TryFrom<u16> for MessageKind {
    type Error = UnknownMessageKind;

    fn try_from(value: u16) -> Result<Self, UnknownMessageKind> {
        let kind = match value {
            1 => Self::ClientHello,
            2 => Self::DaemonHello,
            3 => Self::Error,
            10 => Self::CreateSessionRequest,
            11 => Self::CreateSessionResponse,
            12 => Self::ListSessionsRequest,
            13 => Self::ListSessionsResponse,
            20 => Self::AttachSessionRequest,
            21 => Self::AttachSessionResponse,
            22 => Self::DetachSessionRequest,
            23 => Self::DetachSessionResponse,
            24 => Self::AcquireControlRequest,
            25 => Self::AcquireControlResponse,
            26 => Self::ReleaseControlRequest,
            27 => Self::ReleaseControlResponse,
            30 => Self::TextInputRequest,
            31 => Self::TextInputResponse,
            32 => Self::ResizeRequest,
            33 => Self::ResizeResponse,
            34 => Self::KeyInputRequest,
            35 => Self::KeyInputResponse,
            36 => Self::PasteRequest,
            37 => Self::PasteResponse,
            38 => Self::FocusChangedRequest,
            39 => Self::FocusChangedResponse,
            40 => Self::SnapshotRequest,
            41 => Self::SnapshotResponse,
            42 => Self::RequestDeltasRequest,
            43 => Self::RequestDeltasResponse,
            44 => Self::MouseInputRequest,
            45 => Self::MouseInputResponse,
            50 => Self::ChildExitedEvent,
            51 => Self::TitleChangedEvent,
            52 => Self::BellEvent,
            53 => Self::RenderDeltaEvent,
            54 => Self::RenderReadyEvent,
            55 => Self::TerminateSessionRequest,
            56 => Self::TerminateSessionResponse,
            _ => return Err(UnknownMessageKind(value)),
        };
        Ok(kind)
    }
}

impl From<MessageKind> for u16 {
    fn from(value: MessageKind) -> Self {
        value as u16
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownMessageKind(pub u16);

impl std::fmt::Display for UnknownMessageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown message kind {}", self.0)
    }
}

impl std::error::Error for UnknownMessageKind {}

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("bad frame magic: got 0x{actual:08x}")]
    BadMagic { actual: u32 },
    #[error("unsupported protocol major {actual}; expected {PROTOCOL_MAJOR}")]
    ProtocolMajorMismatch { actual: u16 },
    #[error("frame body is too large: {body_len} bytes; maximum is {MAX_FRAME_BODY}")]
    OversizedBody { body_len: usize },
    #[error("truncated frame")]
    Truncated,
    #[error("frame body length mismatch: header says {header_len}, body has {actual_len}")]
    BodyLengthMismatch {
        header_len: usize,
        actual_len: usize,
    },
    #[error("failed to serialize frame body: {0}")]
    Serialize(String),
    #[error("failed to deserialize frame body: {0}")]
    Deserialize(String),
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),
    #[error("unknown message kind from daemon: {0}")]
    UnknownMessageKind(#[from] UnknownMessageKind),
    #[error("daemon error {code}: {message}")]
    Remote { code: ErrorCode, message: String },
    #[error("daemon returned {actual:?}; expected {expected:?}")]
    UnexpectedResponse {
        expected: MessageKind,
        actual: MessageKind,
    },
    #[error("response request id {actual} does not match {expected}")]
    RequestIdMismatch { expected: u64, actual: u64 },
    #[error(
        "protocol minor negotiation failed: daemon minor {daemon_minor}, minimum client minor {minimum_client_minor}"
    )]
    ProtocolMinorMismatch {
        daemon_minor: u16,
        minimum_client_minor: u16,
    },
    #[error("request id space exhausted for this connection")]
    RequestIdExhausted,
}

pub struct Client {
    reader: UnixStream,
    writer: UnixStream,
    next_request_id: u64,
    daemon_capabilities: u64,
}

impl Client {
    pub fn connect(path: &Path) -> Result<Self, ClientError> {
        Self::connect_inner(path, None)
    }

    pub fn connect_with_timeout(path: &Path, timeout: Duration) -> Result<Self, ClientError> {
        Self::connect_inner(path, Some(timeout))
    }

    fn connect_inner(path: &Path, timeout: Option<Duration>) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path)?;
        let writer = stream.try_clone()?;
        let mut client = Self {
            reader: stream,
            writer,
            next_request_id: 1,
            daemon_capabilities: 0,
        };
        if let Some(timeout) = timeout {
            client.set_io_timeout(timeout)?;
        }
        client.handshake()?;
        Ok(client)
    }

    fn set_io_timeout(&self, timeout: Duration) -> Result<(), ClientError> {
        self.reader.set_read_timeout(Some(timeout))?;
        self.reader.set_write_timeout(Some(timeout))?;
        self.writer.set_read_timeout(Some(timeout))?;
        self.writer.set_write_timeout(Some(timeout))?;
        Ok(())
    }

    pub fn handshake(&mut self) -> Result<(), ClientError> {
        let request_id = self.next_id()?;
        let hello = ClientHello {
            protocol_minor: PROTOCOL_MINOR,
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            minimum_daemon_minor: MIN_PROTOCOL_MINOR,
            capabilities: CAPABILITIES_V1,
        };
        write_message(
            &mut self.writer,
            MessageKind::ClientHello,
            request_id,
            &hello,
        )?;

        loop {
            let frame = read_frame(&mut self.reader)?;
            let kind = MessageKind::try_from(frame.header.message_kind)?;
            if frame.header.request_id == 0 {
                continue;
            }
            if frame.header.request_id != request_id {
                return Err(ClientError::RequestIdMismatch {
                    expected: request_id,
                    actual: frame.header.request_id,
                });
            }
            if kind == MessageKind::Error {
                return Err(remote_error(&frame.body)?);
            }
            if kind != MessageKind::DaemonHello {
                return Err(ClientError::UnexpectedResponse {
                    expected: MessageKind::DaemonHello,
                    actual: kind,
                });
            }
            let daemon_hello: DaemonHello = decode_body(&frame.body)?;
            if daemon_hello.protocol_minor < hello.minimum_daemon_minor
                || daemon_hello.protocol_minor > PROTOCOL_MINOR
                || daemon_hello.minimum_client_minor > hello.protocol_minor
            {
                return Err(ClientError::ProtocolMinorMismatch {
                    daemon_minor: daemon_hello.protocol_minor,
                    minimum_client_minor: daemon_hello.minimum_client_minor,
                });
            }
            self.daemon_capabilities = daemon_hello.capabilities;
            return Ok(());
        }
    }

    #[must_use]
    pub fn daemon_capabilities(&self) -> u64 {
        self.daemon_capabilities
    }

    pub fn request<Req: Serialize, Resp: DeserializeOwned>(
        &mut self,
        request_kind: MessageKind,
        response_kind: MessageKind,
        request: &Req,
    ) -> Result<Resp, ClientError> {
        let request_id = self.next_id()?;
        write_message(&mut self.writer, request_kind, request_id, request)?;

        loop {
            let frame = read_frame(&mut self.reader)?;
            let kind = MessageKind::try_from(frame.header.message_kind)?;
            if frame.header.request_id == 0 {
                continue;
            }
            if frame.header.request_id != request_id {
                return Err(ClientError::RequestIdMismatch {
                    expected: request_id,
                    actual: frame.header.request_id,
                });
            }
            if kind == MessageKind::Error {
                return Err(remote_error(&frame.body)?);
            }
            if kind != response_kind {
                return Err(ClientError::UnexpectedResponse {
                    expected: response_kind,
                    actual: kind,
                });
            }
            if response_kind == MessageKind::ListSessionsResponse
                && self.daemon_capabilities & CAP_SESSION_LIFECYCLE_V1 == 0
            {
                return Ok(decode_body(&encode_body(&decode_list_sessions_response(
                    &frame.body,
                    false,
                )?)?)?);
            }
            return Ok(decode_body(&frame.body)?);
        }
    }

    fn next_id(&mut self) -> Result<u64, ClientError> {
        let id = self.next_request_id;
        if id == 0 || id == u64::MAX {
            return Err(ClientError::RequestIdExhausted);
        }
        self.next_request_id = id + 1;
        Ok(id)
    }
}

fn remote_error(body: &[u8]) -> Result<ClientError, ClientError> {
    let error: ErrorResponse = decode_body(body)?;
    Ok(ClientError::Remote {
        code: error.code,
        message: error.message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use terminal_core::{
        ClientHello, GridSize, RenderReadyEvent, Revision, SessionId, SessionLifecycle,
    };

    #[test]
    fn frame_header_encoding_and_decoding() {
        let header = FrameHeader::new(MessageKind::SnapshotRequest, 42, 7);
        let bytes = header.encode().expect("header encodes");
        assert_eq!(FrameHeader::decode(&bytes).expect("header decodes"), header);
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut bytes = FrameHeader::new(MessageKind::Error, 1, 0).encode().unwrap();
        bytes[0] = b'X';
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(FrameError::BadMagic { .. })
        ));
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let bytes = [0_u8; FRAME_HEADER_LEN - 1];
        assert!(matches!(
            read_frame(&mut Cursor::new(bytes),),
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn oversized_body_is_rejected_before_allocation() {
        let mut bytes = FrameHeader::new(MessageKind::Error, 1, 0).encode().unwrap();
        bytes[4..8].copy_from_slice(&((MAX_FRAME_BODY as u32) + 1).to_be_bytes());
        assert!(matches!(
            read_frame(&mut Cursor::new(bytes),),
            Err(FrameError::OversizedBody { .. })
        ));
    }

    #[test]
    fn invalid_postcard_body_is_rejected() {
        let result = decode_body::<ClientHello>(&[0xff, 0xff]);
        assert!(matches!(result, Err(FrameError::Deserialize(_))));
    }

    #[test]
    fn unknown_message_kind_is_rejected() {
        assert!(matches!(
            MessageKind::try_from(999),
            Err(UnknownMessageKind(999))
        ));
    }

    #[test]
    fn protocol_major_mismatch_is_rejected() {
        let mut bytes = FrameHeader::new(MessageKind::Error, 1, 0).encode().unwrap();
        bytes[8..10].copy_from_slice(&2_u16.to_be_bytes());
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(FrameError::ProtocolMajorMismatch { actual: 2 })
        ));
    }

    #[test]
    fn request_id_is_preserved() {
        let mut bytes = Vec::new();
        write_message(
            &mut bytes,
            MessageKind::ClientHello,
            123,
            &ClientHello {
                protocol_minor: 0,
                client_version: "test".to_owned(),
                minimum_daemon_minor: 0,
                capabilities: 0,
            },
        )
        .unwrap();
        let frame = read_frame(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(frame.header.request_id, 123);
    }

    #[test]
    fn render_delta_message_ids_are_stable() {
        assert_eq!(MessageKind::RequestDeltasRequest as u16, 42);
        assert_eq!(MessageKind::RequestDeltasResponse as u16, 43);
        assert_eq!(MessageKind::RenderDeltaEvent as u16, 53);
        assert_eq!(
            MessageKind::try_from(42).unwrap(),
            MessageKind::RequestDeltasRequest
        );
        assert_eq!(
            MessageKind::try_from(43).unwrap(),
            MessageKind::RequestDeltasResponse
        );
        assert_eq!(
            MessageKind::try_from(53).unwrap(),
            MessageKind::RenderDeltaEvent
        );
        assert_eq!(MessageKind::TerminateSessionRequest as u16, 55);
        assert_eq!(MessageKind::TerminateSessionResponse as u16, 56);
    }

    #[test]
    fn render_delta_capability_is_a_single_stable_bit() {
        assert_eq!(CAP_RENDER_DELTA_V1, 1);
    }

    #[test]
    fn semantic_input_message_ids_are_stable_and_do_not_shift_existing_ids() {
        assert_eq!(MessageKind::KeyInputRequest as u16, 34);
        assert_eq!(MessageKind::KeyInputResponse as u16, 35);
        assert_eq!(MessageKind::PasteRequest as u16, 36);
        assert_eq!(MessageKind::PasteResponse as u16, 37);
        assert_eq!(MessageKind::FocusChangedRequest as u16, 38);
        assert_eq!(MessageKind::FocusChangedResponse as u16, 39);
        assert_eq!(MessageKind::MouseInputRequest as u16, 44);
        assert_eq!(MessageKind::MouseInputResponse as u16, 45);
        assert_eq!(MessageKind::SnapshotRequest as u16, 40);
        assert_eq!(MessageKind::RequestDeltasRequest as u16, 42);
        assert_eq!(MessageKind::RenderDeltaEvent as u16, 53);
        for value in [34, 35, 36, 37, 38, 39, 44, 45] {
            assert_eq!(MessageKind::try_from(value).unwrap() as u16, value);
        }
    }

    #[test]
    fn semantic_input_capabilities_are_independent_bits() {
        assert_eq!(CAP_SEMANTIC_KEY_INPUT_V1, 1 << 1);
        assert_eq!(CAP_PASTE_V1, 1 << 2);
        assert_eq!(CAP_FOCUS_INPUT_V1, 1 << 3);
        assert_eq!(CAP_MOUSE_INPUT_V1, 1 << 4);
        assert_eq!(CAPABILITIES_V1 & CAP_RENDER_DELTA_V1, CAP_RENDER_DELTA_V1);
        assert_eq!(CAPABILITIES_V1.count_ones(), 5);
    }

    #[test]
    fn protocol_minor_increments_without_changing_major() {
        assert_eq!(PROTOCOL_MAJOR, 1);
        assert_eq!(PROTOCOL_MINOR, PREVIOUS_PROTOCOL_MINOR + 1);
        assert_eq!(PREVIOUS_PROTOCOL_MINOR, 2);
    }

    #[test]
    fn render_ready_payload_round_trips_and_uses_new_capability_bit() {
        let event = RenderReadyEvent {
            session_id: SessionId([9; 16]),
            revision: Revision(123),
        };
        let encoded = encode_body(&event).unwrap();
        assert_eq!(decode_body::<RenderReadyEvent>(&encoded).unwrap(), event);
        assert_eq!(CAP_RENDER_READY_EVENTS_V1, 1 << 5);
        assert_eq!(
            CAPABILITIES_V2,
            CAPABILITIES_V1 | CAP_RENDER_READY_EVENTS_V1
        );
        assert_eq!(CAPABILITIES_V1 & CAP_RENDER_READY_EVENTS_V1, 0);
        assert_eq!(MessageKind::RenderDeltaEvent as u16, 53);
        assert_eq!(MessageKind::RenderReadyEvent as u16, 54);
    }

    #[test]
    fn current_summary_decoder_accepts_legacy_list_payloads() {
        let session_id = SessionId([7; 16]);
        let encoded = encode_body(&LegacyListSessionsResponse {
            sessions: (0..25_u8)
                .map(|index| LegacySessionSummary {
                    session_id: if index == 7 {
                        session_id
                    } else {
                        SessionId([index; 16])
                    },
                    lifecycle: SessionLifecycle::Running,
                    revision: Revision(u64::from(index)),
                    size: GridSize::default(),
                    title: format!("legacy-{index}"),
                })
                .collect(),
        })
        .unwrap();
        let response = decode_list_sessions_response(&encoded, false).unwrap();
        assert_eq!(response.sessions.len(), 25);
        assert_eq!(response.sessions[7].session_id, session_id);
        assert_eq!(
            response.sessions[0].control_state,
            terminal_core::SessionControlState::Detached
        );
    }
}
