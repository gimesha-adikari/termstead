#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::ops::{BitOr, BitOrAssign};
use std::str::FromStr;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// The stable identity of a daemon-owned terminal session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct SessionId(pub [u8; 16]);

impl SessionId {
    #[must_use]
    pub fn new() -> Self {
        Self(*Uuid::new_v4().as_bytes())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl Display for SessionId {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionIdParseError;

impl Display for SessionIdParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("session id must contain exactly 32 hexadecimal characters")
    }
}

impl std::error::Error for SessionIdParseError {}

impl FromStr for SessionId {
    type Err = SessionIdParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() != 32 {
            return Err(SessionIdParseError);
        }

        let mut bytes = [0_u8; 16];
        for (index, chunk) in value.as_bytes().chunks_exact(2).enumerate() {
            let high = hex_digit(chunk[0]).ok_or(SessionIdParseError)?;
            let low = hex_digit(chunk[1]).ok_or(SessionIdParseError)?;
            bytes[index] = (high << 4) | low;
        }
        Ok(Self(bytes))
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct AttachmentId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Revision(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width_px: u16,
    pub cell_height_px: u16,
}

impl GridSize {
    pub const DEFAULT_COLUMNS: u16 = 80;
    pub const DEFAULT_ROWS: u16 = 24;

    #[must_use]
    pub const fn new(columns: u16, rows: u16) -> Self {
        Self {
            columns,
            rows,
            cell_width_px: 0,
            cell_height_px: 0,
        }
    }

    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.columns >= 2 && self.rows >= 1
    }
}

impl Default for GridSize {
    fn default() -> Self {
        Self::new(Self::DEFAULT_COLUMNS, Self::DEFAULT_ROWS)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SessionLifecycle {
    Starting,
    Running,
    Exited,
}

/// Daemon-authoritative attachment/control availability for discovery clients.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SessionControlState {
    #[default]
    Detached,
    Observed,
    Controlled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol_minor: u16,
    pub client_version: String,
    pub minimum_daemon_minor: u16,
    pub capabilities: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DaemonHello {
    pub protocol_minor: u16,
    pub daemon_version: String,
    pub minimum_client_minor: u16,
    pub capabilities: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: ErrorCode,
    pub message: String,
}

/// Stable numeric protocol error codes.
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    BadRequest = 1,
    ProtocolMismatch = 2,
    NotFound = 3,
    ControlRequired = 4,
    ControlBusy = 5,
    InvalidSize = 6,
    SessionExited = 7,
    Internal = 8,
}

impl ErrorCode {
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

impl TryFrom<u16> for ErrorCode {
    type Error = UnknownErrorCode;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::BadRequest),
            2 => Ok(Self::ProtocolMismatch),
            3 => Ok(Self::NotFound),
            4 => Ok(Self::ControlRequired),
            5 => Ok(Self::ControlBusy),
            6 => Ok(Self::InvalidSize),
            7 => Ok(Self::SessionExited),
            8 => Ok(Self::Internal),
            _ => Err(UnknownErrorCode(value)),
        }
    }
}

impl Display for ErrorCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::BadRequest => "BAD_REQUEST",
            Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
            Self::NotFound => "NOT_FOUND",
            Self::ControlRequired => "CONTROL_REQUIRED",
            Self::ControlBusy => "CONTROL_BUSY",
            Self::InvalidSize => "INVALID_SIZE",
            Self::SessionExited => "SESSION_EXITED",
            Self::Internal => "INTERNAL",
        };
        f.write_str(name)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownErrorCode(pub u16);

impl Display for UnknownErrorCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "unknown error code {}", self.0)
    }
}

impl std::error::Error for UnknownErrorCode {}

impl Serialize for ErrorCode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u16(self.as_u16())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = u16::deserialize(deserializer)?;
        Self::try_from(value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub cwd: Option<Vec<u8>>,
    pub shell: Option<Vec<u8>>,
    pub argv: Vec<Vec<u8>>,
    pub size: GridSize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateSessionResponse {
    pub session_id: SessionId,
    pub lifecycle: SessionLifecycle,
    pub revision: Revision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ListSessionsRequest;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub lifecycle: SessionLifecycle,
    pub revision: Revision,
    pub size: GridSize,
    pub title: String,
    /// Legacy IPC list responses are normalized to Detached by terminal-ipc.
    #[serde(default)]
    pub control_state: SessionControlState,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<SessionSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TerminateSessionRequest {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TerminateSessionResponse {
    pub session_id: SessionId,
    pub lifecycle: SessionLifecycle,
    pub revision: Revision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttachSessionRequest {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttachSessionResponse {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub lifecycle: SessionLifecycle,
    pub revision: Revision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DetachSessionRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DetachSessionResponse;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AcquireControlRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AcquireControlResponse {
    pub attachment_id: AttachmentId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReleaseControlRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReleaseControlResponse;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TextInputRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TextInputResponse;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyIdentity {
    Unicode(u32),
    Named(NamedKey),
    Unidentified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum NamedKey {
    Escape,
    Enter,
    Tab,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadDecimal,
    NumpadDivide,
    NumpadMultiply,
    NumpadSubtract,
    NumpadAdd,
    NumpadEnter,
    NumpadEqual,
    LeftShift,
    RightShift,
    LeftControl,
    RightControl,
    LeftAlt,
    RightAlt,
    LeftSuper,
    RightSuper,
    LeftHyper,
    RightHyper,
    LeftMeta,
    RightMeta,
    CapsLock,
    NumLock,
    ScrollLock,
    PrintScreen,
    Pause,
    ContextMenu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub bits: u16,
}

impl KeyModifiers {
    pub const SHIFT: Self = Self { bits: 1 << 0 };
    pub const ALT: Self = Self { bits: 1 << 1 };
    pub const CONTROL: Self = Self { bits: 1 << 2 };
    pub const SUPER: Self = Self { bits: 1 << 3 };
    pub const HYPER: Self = Self { bits: 1 << 4 };
    pub const META: Self = Self { bits: 1 << 5 };
    pub const CAPS_LOCK: Self = Self { bits: 1 << 6 };
    pub const NUM_LOCK: Self = Self { bits: 1 << 7 };

    #[must_use]
    pub const fn empty() -> Self {
        Self { bits: 0 }
    }

    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self { bits }
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.bits & other.bits == other.bits
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            bits: self.bits | other.bits,
        }
    }
}

impl Default for KeyModifiers {
    fn default() -> Self {
        Self::empty()
    }
}

impl BitOr for KeyModifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for KeyModifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.bits |= rhs.bits;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyEventType {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyLocation {
    Standard,
    Left,
    Right,
    Numpad,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeyInput {
    pub key: KeyIdentity,
    pub modifiers: KeyModifiers,
    pub event_type: KeyEventType,
    pub location: KeyLocation,
    pub associated_text: Option<String>,
    pub shifted_key: Option<u32>,
    pub base_layout_key: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeyInputRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub input: KeyInput,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PasteRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FocusChangedRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub focused: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InputDispatchResponse {
    pub forwarded: bool,
}

pub type KeyInputResponse = InputDispatchResponse;
pub type PasteResponse = InputDispatchResponse;
pub type FocusChangedResponse = InputDispatchResponse;
pub type MouseInputResponse = InputDispatchResponse;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum MouseEventKind {
    Press,
    Release,
    Move,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Other(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MouseButtons {
    pub bits: u16,
}

impl MouseButtons {
    pub const LEFT: Self = Self { bits: 1 << 0 };
    pub const MIDDLE: Self = Self { bits: 1 << 1 };
    pub const RIGHT: Self = Self { bits: 1 << 2 };

    #[must_use]
    pub const fn empty() -> Self {
        Self { bits: 0 }
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.bits & other.bits == other.bits
    }
}

impl Default for MouseButtons {
    fn default() -> Self {
        Self::empty()
    }
}

impl BitOr for MouseButtons {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self {
            bits: self.bits | rhs.bits,
        }
    }
}

impl BitOrAssign for MouseButtons {
    fn bitor_assign(&mut self, rhs: Self) {
        self.bits |= rhs.bits;
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MouseInput {
    pub kind: MouseEventKind,
    pub button: Option<MouseButton>,
    pub buttons_down: MouseButtons,
    pub column: u16,
    pub row: u16,
    pub modifiers: KeyModifiers,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MouseInputRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub input: MouseInput,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResizeRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    pub size: GridSize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResizeResponse;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotResponse {
    pub snapshot: FullSnapshot,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ColorWire {
    Default,
    Indexed(u8),
    Rgb { r: u8, g: u8, b: u8 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CellWire {
    pub base: char,
    pub zero_width: Vec<char>,
    pub fg: ColorWire,
    pub bg: ColorWire,
    pub underline_color: Option<ColorWire>,
    pub attrs: u16,
    pub width: u8,
    pub hyperlink: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CursorWire {
    pub row: u16,
    pub column: u16,
    pub shape: u8,
    pub visible: bool,
    pub blinking: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FullSnapshot {
    pub session_id: SessionId,
    pub revision: Revision,
    pub size: GridSize,
    pub title: String,
    pub display_offset: u32,
    pub cursor: CursorWire,
    pub rows: Vec<Vec<CellWire>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RenderDelta {
    pub session_id: SessionId,
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub size: Option<GridSize>,
    pub title: Option<String>,
    pub display_offset: Option<u32>,
    pub cursor: Option<CursorWire>,
    pub rows: Vec<RowDelta>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RowDelta {
    pub row: u16,
    pub start_column: u16,
    pub cells: Vec<CellWire>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RequestDeltasRequest {
    pub session_id: SessionId,
    pub attachment_id: AttachmentId,
    /// The revision the client has actually applied; the daemon never infers this from delivery.
    pub from_revision: Revision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DeltaSyncResponse {
    Deltas {
        deltas: Vec<RenderDelta>,
        current_revision: Revision,
    },
    SnapshotRequired {
        current_revision: Revision,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChildExitedEvent {
    pub session_id: SessionId,
    pub revision: Revision,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TitleChangedEvent {
    pub session_id: SessionId,
    pub revision: Revision,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BellEvent {
    pub session_id: SessionId,
    pub revision: Revision,
}

/// A bounded, coalescible wake hint for clients that can request authoritative
/// snapshot or delta state after observing a committed revision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RenderReadyEvent {
    pub session_id: SessionId,
    pub revision: Revision,
}
