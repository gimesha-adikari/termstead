#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use terminal_core::{
    ClientHello, DaemonHello, ErrorCode, ErrorResponse, RenderReadyEvent, Revision, SessionId,
};
use thiserror::Error;

use crate::{
    CAPABILITIES_V2, CAPABILITIES_V3, Frame, FrameError, FrameHeader, MIN_PROTOCOL_MINOR,
    MessageKind, PREVIOUS_PROTOCOL_MINOR, PROTOCOL_MINOR, capabilities_for_minor, decode_body,
    encode_body, read_frame, write_frame,
};

pub const MAX_PENDING_REQUESTS: usize = 64;
pub const MAX_RENDER_READY_SESSIONS: usize = 64;
pub const MAX_ORDERED_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RequestId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportWake {
    InboundReady,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportWakeError {
    Full,
    Closed,
}

pub trait TransportWakeSink: Send + Sync {
    fn try_wake(&self) -> Result<(), TransportWakeError>;
}

impl TransportWakeSink for SyncSender<TransportWake> {
    fn try_wake(&self) -> Result<(), TransportWakeError> {
        match self.try_send(TransportWake::InboundReady) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(TransportWakeError::Full),
            Err(TrySendError::Disconnected(_)) => Err(TransportWakeError::Closed),
        }
    }
}

#[derive(Debug)]
pub struct TransportResponse {
    pub request_id: RequestId,
    pub kind: MessageKind,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum InboundEvent {
    RenderReady(RenderReadyEvent),
    Ordered { kind: MessageKind, body: Vec<u8> },
}

#[derive(Debug, Default)]
pub struct TransportBatch {
    pub responses: Vec<TransportResponse>,
    pub events: Vec<InboundEvent>,
    pub disconnected: Option<TransportError>,
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum TransportError {
    #[error("transport I/O error: {0}")]
    Io(String),
    #[error("transport frame error: {0}")]
    Frame(String),
    #[error("daemon error {code}: {message}")]
    Remote { code: ErrorCode, message: String },
    #[error("transport disconnected")]
    Disconnected,
    #[error("transport is already closed")]
    Closed,
    #[error("pending request limit ({MAX_PENDING_REQUESTS}) reached")]
    PendingLimit,
    #[error("request id space exhausted for this connection")]
    RequestIdExhausted,
    #[error("bounded transport inbox overflowed; connection must recover by snapshot")]
    InboxOverflow,
    #[error("transport wake channel closed")]
    WakeChannelClosed,
    #[error("transport wake channel is full while no wake was pending")]
    WakeChannelFull,
    #[error("daemon rejected handshake ({code}): {message}")]
    HandshakeRejected { code: ErrorCode, message: String },
    #[error("handshake failed: {0}")]
    Handshake(String),
}

impl From<io::Error> for TransportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<FrameError> for TransportError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error.to_string())
    }
}

struct InboundState {
    next_request_id: u64,
    pending: HashSet<RequestId>,
    responses: VecDeque<TransportResponse>,
    render_ready_by_session: HashMap<SessionId, Revision>,
    ordered_events: VecDeque<InboundEvent>,
    wake_queued: bool,
    closed: Option<TransportError>,
}

impl InboundState {
    fn new() -> Self {
        Self {
            // Request ID 1 is consumed by the synchronous handshake before
            // this state is created. Keep it reserved for the lifetime of the
            // connection so an operational response can never alias it.
            next_request_id: 2,
            pending: HashSet::new(),
            responses: VecDeque::new(),
            render_ready_by_session: HashMap::new(),
            ordered_events: VecDeque::new(),
            wake_queued: false,
            closed: None,
        }
    }

    fn allocate_request_id(&mut self) -> Result<RequestId, TransportError> {
        if self.next_request_id == 0 || self.next_request_id == u64::MAX {
            return Err(TransportError::RequestIdExhausted);
        }
        if self.pending.len() >= MAX_PENDING_REQUESTS {
            return Err(TransportError::PendingLimit);
        }
        let request_id = RequestId(self.next_request_id);
        self.next_request_id += 1;
        self.pending.insert(request_id);
        Ok(request_id)
    }

    fn has_pending_inbound(&self) -> bool {
        !self.responses.is_empty()
            || !self.render_ready_by_session.is_empty()
            || !self.ordered_events.is_empty()
    }
}

struct SharedTransport {
    writer: Mutex<UnixStream>,
    inbound: Mutex<InboundState>,
    wake_sender: Arc<dyn TransportWakeSink>,
}

impl SharedTransport {
    fn close(&self, error: TransportError) {
        let should_wake = {
            let mut inbound = self
                .inbound
                .lock()
                .expect("transport inbound mutex poisoned");
            if inbound.closed.is_some() {
                false
            } else {
                inbound.closed = Some(error);
                inbound.pending.clear();
                inbound.wake_queued = false;
                true
            }
        };

        if should_wake {
            let _ = self.wake_sender.try_wake();
            let _ = self
                .writer
                .lock()
                .expect("transport writer mutex poisoned")
                .shutdown(Shutdown::Both);
        }
    }

    fn queue_wake_locked(&self, inbound: &mut InboundState) -> Result<(), TransportError> {
        if inbound.wake_queued {
            return Ok(());
        }
        inbound.wake_queued = true;
        match self.wake_sender.try_wake() {
            Ok(()) => Ok(()),
            Err(TransportWakeError::Closed) => {
                inbound.wake_queued = false;
                Err(TransportError::WakeChannelClosed)
            }
            Err(TransportWakeError::Full) => {
                inbound.wake_queued = false;
                Err(TransportError::WakeChannelFull)
            }
        }
    }

    fn queue_response(&self, frame: Frame) -> Result<(), TransportError> {
        let request_id = RequestId(frame.header.request_id);
        let kind = MessageKind::try_from(frame.header.message_kind)
            .map_err(|error| TransportError::Frame(error.to_string()))?;
        if request_id.0 == 0
            || matches!(
                kind,
                MessageKind::RenderReadyEvent
                    | MessageKind::ChildExitedEvent
                    | MessageKind::TitleChangedEvent
                    | MessageKind::BellEvent
                    | MessageKind::RenderDeltaEvent
            )
        {
            return Err(TransportError::Frame("invalid response frame".to_owned()));
        }

        let mut inbound = self
            .inbound
            .lock()
            .expect("transport inbound mutex poisoned");
        if !inbound.pending.remove(&request_id) {
            // A request may have been cancelled locally. Its late response is
            // deliberately ignored and can never satisfy a later request ID.
            return Ok(());
        }
        if inbound.responses.len() >= MAX_PENDING_REQUESTS {
            return Err(TransportError::InboxOverflow);
        }
        inbound.responses.push_back(TransportResponse {
            request_id,
            kind,
            body: frame.body,
        });
        self.queue_wake_locked(&mut inbound)
    }

    fn queue_event(&self, frame: Frame) -> Result<(), TransportError> {
        if frame.header.request_id != 0 {
            return Err(TransportError::Frame(
                "event frame must use request id zero".to_owned(),
            ));
        }
        let kind = MessageKind::try_from(frame.header.message_kind)
            .map_err(|error| TransportError::Frame(error.to_string()))?;
        let mut inbound = self
            .inbound
            .lock()
            .expect("transport inbound mutex poisoned");
        match kind {
            MessageKind::RenderReadyEvent => {
                let event: RenderReadyEvent = decode_body(&frame.body)?;
                if let Some(existing) = inbound.render_ready_by_session.get_mut(&event.session_id) {
                    if event.revision > *existing {
                        *existing = event.revision;
                    }
                } else {
                    if inbound.render_ready_by_session.len() >= MAX_RENDER_READY_SESSIONS {
                        return Err(TransportError::InboxOverflow);
                    }
                    inbound
                        .render_ready_by_session
                        .insert(event.session_id, event.revision);
                }
            }
            MessageKind::ChildExitedEvent
            | MessageKind::TitleChangedEvent
            | MessageKind::BellEvent
            | MessageKind::RenderDeltaEvent => {
                if inbound.ordered_events.len() >= MAX_ORDERED_EVENTS {
                    return Err(TransportError::InboxOverflow);
                }
                inbound.ordered_events.push_back(InboundEvent::Ordered {
                    kind,
                    body: frame.body,
                });
            }
            _ => {
                return Err(TransportError::Frame(
                    "invalid unsolicited event frame".to_owned(),
                ));
            }
        }
        self.queue_wake_locked(&mut inbound)
    }
}

pub struct MultiplexedClient {
    shared: Arc<SharedTransport>,
    negotiated_protocol_minor: u16,
    daemon_capabilities: u64,
    reader_join: Option<JoinHandle<()>>,
}

impl MultiplexedClient {
    pub fn connect<W: TransportWakeSink + 'static>(
        path: &Path,
        timeout: Duration,
        wake_sender: W,
    ) -> Result<Self, TransportError> {
        let (stream, negotiated_protocol_minor, daemon_capabilities) =
            connect_handshake(path, timeout)?;
        let writer = stream.try_clone()?;
        writer.set_write_timeout(Some(timeout))?;
        stream.set_read_timeout(None)?;
        let shared = Arc::new(SharedTransport {
            writer: Mutex::new(writer),
            inbound: Mutex::new(InboundState::new()),
            wake_sender: Arc::new(wake_sender),
        });
        let reader_shared = Arc::clone(&shared);
        let reader_join = thread::Builder::new()
            .name("termstead-ipc-reader".to_owned())
            .spawn(move || reader_loop(stream, reader_shared))
            .map_err(TransportError::from)?;
        Ok(Self {
            shared,
            negotiated_protocol_minor,
            daemon_capabilities,
            reader_join: Some(reader_join),
        })
    }

    #[must_use]
    pub fn negotiated_protocol_minor(&self) -> u16 {
        self.negotiated_protocol_minor
    }

    #[must_use]
    pub fn daemon_capabilities(&self) -> u64 {
        self.daemon_capabilities
    }

    #[must_use]
    pub fn render_ready_supported(&self) -> bool {
        self.negotiated_protocol_minor >= PREVIOUS_PROTOCOL_MINOR
            && self.daemon_capabilities & crate::CAP_RENDER_READY_EVENTS_V1 != 0
    }

    #[must_use]
    pub fn session_lifecycle_supported(&self) -> bool {
        self.negotiated_protocol_minor >= PROTOCOL_MINOR
            && self.daemon_capabilities & crate::CAP_SESSION_LIFECYCLE_V1 != 0
    }

    pub fn submit<T: serde::Serialize>(
        &self,
        kind: MessageKind,
        body: &T,
    ) -> Result<RequestId, TransportError> {
        if matches!(
            kind,
            MessageKind::ClientHello
                | MessageKind::DaemonHello
                | MessageKind::Error
                | MessageKind::CreateSessionResponse
                | MessageKind::ListSessionsResponse
                | MessageKind::AttachSessionResponse
                | MessageKind::DetachSessionResponse
                | MessageKind::AcquireControlResponse
                | MessageKind::ReleaseControlResponse
                | MessageKind::TextInputResponse
                | MessageKind::ResizeResponse
                | MessageKind::KeyInputResponse
                | MessageKind::PasteResponse
                | MessageKind::FocusChangedResponse
                | MessageKind::SnapshotResponse
                | MessageKind::RequestDeltasResponse
                | MessageKind::MouseInputResponse
                | MessageKind::ChildExitedEvent
                | MessageKind::TitleChangedEvent
                | MessageKind::BellEvent
                | MessageKind::RenderDeltaEvent
                | MessageKind::RenderReadyEvent
                | MessageKind::TerminateSessionResponse
        ) {
            return Err(TransportError::Frame(
                "message kind is not a request".to_owned(),
            ));
        }

        let body = encode_body(body)?;
        let request_id = {
            let mut inbound = self
                .shared
                .inbound
                .lock()
                .expect("transport inbound mutex poisoned");
            if inbound.closed.is_some() {
                return Err(TransportError::Closed);
            }
            match inbound.allocate_request_id() {
                Ok(request_id) => request_id,
                Err(error @ TransportError::RequestIdExhausted) => {
                    drop(inbound);
                    self.shared.close(error.clone());
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        };
        let frame = Frame {
            header: FrameHeader::new(kind, request_id.0, body.len()),
            body,
        };
        let write_result = {
            let mut writer = self
                .shared
                .writer
                .lock()
                .expect("transport writer mutex poisoned");
            write_frame(&mut *writer, &frame)
        };
        if let Err(error) = write_result {
            let error = TransportError::from(error);
            self.shared.close(error.clone());
            return Err(error);
        }
        Ok(request_id)
    }

    pub fn cancel(&self, request_id: RequestId) {
        let mut inbound = self
            .shared
            .inbound
            .lock()
            .expect("transport inbound mutex poisoned");
        inbound.pending.remove(&request_id);
    }

    pub fn drain(&self) -> TransportBatch {
        let mut inbound = self
            .shared
            .inbound
            .lock()
            .expect("transport inbound mutex poisoned");
        let responses = inbound.responses.drain(..).collect();
        let mut events = inbound.ordered_events.drain(..).collect::<Vec<_>>();
        events.extend(
            inbound
                .render_ready_by_session
                .drain()
                .map(|(session_id, revision)| {
                    InboundEvent::RenderReady(RenderReadyEvent {
                        session_id,
                        revision,
                    })
                }),
        );
        inbound.wake_queued = false;
        if inbound.has_pending_inbound() {
            let _ = self.shared.queue_wake_locked(&mut inbound);
        }
        TransportBatch {
            responses,
            events,
            disconnected: inbound.closed.clone(),
        }
    }

    pub fn shutdown(&mut self) {
        self.shared.close(TransportError::Disconnected);
        if let Some(join) = self.reader_join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for MultiplexedClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reader_loop(mut reader: UnixStream, shared: Arc<SharedTransport>) {
    loop {
        match read_frame(&mut reader) {
            Ok(frame) => {
                let result = if frame.header.request_id == 0 {
                    shared.queue_event(frame)
                } else {
                    shared.queue_response(frame)
                };
                if let Err(error) = result {
                    shared.close(error);
                    break;
                }
            }
            Err(FrameError::Io(error)) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                shared.close(match error {
                    FrameError::Io(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        TransportError::Disconnected
                    }
                    FrameError::Truncated => TransportError::Disconnected,
                    other => TransportError::from(other),
                });
                break;
            }
        }
    }
}

fn connect_handshake(
    path: &Path,
    timeout: Duration,
) -> Result<(UnixStream, u16, u64), TransportError> {
    match connect_handshake_attempt(path, timeout, PROTOCOL_MINOR, CAPABILITIES_V3) {
        Ok(value) => Ok(value),
        Err(TransportError::HandshakeRejected {
            code: ErrorCode::ProtocolMismatch,
            ..
        }) if PREVIOUS_PROTOCOL_MINOR < PROTOCOL_MINOR => {
            connect_handshake_attempt(path, timeout, PREVIOUS_PROTOCOL_MINOR, CAPABILITIES_V2)
        }
        Err(error) => Err(error),
    }
}

fn connect_handshake_attempt(
    path: &Path,
    timeout: Duration,
    protocol_minor: u16,
    capabilities: u64,
) -> Result<(UnixStream, u16, u64), TransportError> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut writer = stream.try_clone()?;
    let hello = ClientHello {
        protocol_minor,
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
        minimum_daemon_minor: MIN_PROTOCOL_MINOR,
        capabilities,
    };
    let body = encode_body(&hello)?;
    let frame = Frame {
        header: FrameHeader::new(MessageKind::ClientHello, 1, body.len()),
        body,
    };
    write_frame(&mut writer, &frame)?;

    let mut reader = stream.try_clone()?;
    let frame = read_frame(&mut reader)?;
    let kind = MessageKind::try_from(frame.header.message_kind)
        .map_err(|error| TransportError::Frame(error.to_string()))?;
    if frame.header.request_id != 1 {
        return Err(TransportError::Handshake(
            "handshake response ID mismatch".to_owned(),
        ));
    }
    if kind == MessageKind::Error {
        let error: ErrorResponse = decode_body(&frame.body)?;
        return Err(TransportError::HandshakeRejected {
            code: error.code,
            message: error.message,
        });
    }
    if kind != MessageKind::DaemonHello {
        return Err(TransportError::Handshake(
            "expected daemon hello".to_owned(),
        ));
    }
    let daemon_hello: DaemonHello = decode_body(&frame.body)?;
    if daemon_hello.protocol_minor > protocol_minor
        || daemon_hello.minimum_client_minor > protocol_minor
    {
        return Err(TransportError::Handshake(format!(
            "protocol minor {} is incompatible with client {}",
            daemon_hello.protocol_minor, protocol_minor
        )));
    }
    let negotiated_capabilities = daemon_hello.capabilities
        & capabilities
        & capabilities_for_minor(daemon_hello.protocol_minor);
    Ok((stream, daemon_hello.protocol_minor, negotiated_capabilities))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_message;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};
    use terminal_core::{
        AttachmentId, ClientHello, DaemonHello, ErrorCode, ErrorResponse, SessionId,
        SnapshotRequest, TextInputRequest,
    };

    #[test]
    fn request_ids_never_reuse_or_allocate_zero() {
        let mut state = InboundState::new();
        assert_eq!(state.allocate_request_id().unwrap(), RequestId(2));
        assert_eq!(state.allocate_request_id().unwrap(), RequestId(3));
        state.next_request_id = u64::MAX - 1;
        assert_eq!(
            state.allocate_request_id().unwrap(),
            RequestId(u64::MAX - 1)
        );
        assert_eq!(
            state.allocate_request_id(),
            Err(TransportError::RequestIdExhausted)
        );
    }

    #[test]
    fn pending_request_capacity_is_bounded() {
        let mut state = InboundState::new();
        for _ in 0..MAX_PENDING_REQUESTS {
            state.allocate_request_id().unwrap();
        }
        assert_eq!(
            state.allocate_request_id(),
            Err(TransportError::PendingLimit)
        );
    }

    #[test]
    fn render_ready_bursts_coalesce_only_within_one_session() {
        let (wake_sender, _wake_receiver) = mpsc::sync_channel(8);
        let shared = SharedTransport {
            writer: Mutex::new(UnixStream::pair().unwrap().0),
            inbound: Mutex::new(InboundState::new()),
            wake_sender: Arc::new(wake_sender),
        };
        let session = SessionId::new();
        let other = SessionId::new();
        let make = |session_id, revision| Frame {
            header: FrameHeader::new(MessageKind::RenderReadyEvent, 0, 0),
            body: encode_body(&RenderReadyEvent {
                session_id,
                revision,
            })
            .unwrap(),
        };
        let first = make(session, Revision(2));
        shared.inbound.lock().unwrap().wake_queued = true;
        shared.queue_event(first).unwrap();
        shared.queue_event(make(session, Revision(4))).unwrap();
        shared.queue_event(make(other, Revision(3))).unwrap();
        let inbound = shared.inbound.lock().unwrap();
        assert_eq!(inbound.render_ready_by_session.len(), 2);
        assert_eq!(inbound.render_ready_by_session[&session], Revision(4));
    }

    #[test]
    fn distinct_session_overflow_fails_closed_instead_of_evicting() {
        let (wake_sender, _wake_receiver) = mpsc::sync_channel(1);
        let shared = SharedTransport {
            writer: Mutex::new(UnixStream::pair().unwrap().0),
            inbound: Mutex::new(InboundState::new()),
            wake_sender: Arc::new(wake_sender),
        };
        let mut state = shared.inbound.lock().unwrap();
        for index in 0..MAX_RENDER_READY_SESSIONS {
            state
                .render_ready_by_session
                .insert(SessionId([index as u8; 16]), Revision(index as u64));
        }
        drop(state);
        let frame = Frame {
            header: FrameHeader::new(MessageKind::RenderReadyEvent, 0, 0),
            body: encode_body(&RenderReadyEvent {
                session_id: SessionId([0xff; 16]),
                revision: Revision(1),
            })
            .unwrap(),
        };
        assert_eq!(
            shared.queue_event(frame),
            Err(TransportError::InboxOverflow)
        );
        assert!(
            shared
                .inbound
                .lock()
                .unwrap()
                .render_ready_by_session
                .contains_key(&SessionId([0; 16]))
        );
    }

    #[test]
    fn submissions_do_not_wait_for_slow_responses_and_correlate_out_of_order() {
        static NEXT_SOCKET: AtomicU64 = AtomicU64::new(0);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "termstead-transport-{}-{}.sock",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = read_frame(&mut stream).unwrap();
            assert_eq!(hello.header.message_kind, MessageKind::ClientHello as u16);
            let _: ClientHello = decode_body(&hello.body).unwrap();
            write_message(
                &mut stream,
                MessageKind::DaemonHello,
                hello.header.request_id,
                &DaemonHello {
                    protocol_minor: PROTOCOL_MINOR,
                    daemon_version: "test-daemon".to_owned(),
                    minimum_client_minor: MIN_PROTOCOL_MINOR,
                    capabilities: CAPABILITIES_V2,
                },
            )
            .unwrap();

            let first = read_frame(&mut stream).unwrap();
            let second = read_frame(&mut stream).unwrap();
            assert_eq!(
                first.header.message_kind,
                MessageKind::SnapshotRequest as u16
            );
            assert_eq!(
                second.header.message_kind,
                MessageKind::TextInputRequest as u16
            );
            assert!(first.header.request_id >= 2);
            assert!(second.header.request_id >= 2);
            assert_ne!(first.header.request_id, second.header.request_id);
            let first_request: SnapshotRequest = decode_body(&first.body).unwrap();
            let second_request: TextInputRequest = decode_body(&second.body).unwrap();
            assert_ne!(first_request.session_id, second_request.session_id);

            let error = ErrorResponse {
                code: ErrorCode::Internal,
                message: "delayed test response".to_owned(),
            };
            write_message(
                &mut stream,
                MessageKind::Error,
                second.header.request_id,
                &error,
            )
            .unwrap();
            write_message(
                &mut stream,
                MessageKind::Error,
                first.header.request_id,
                &error,
            )
            .unwrap();
        });

        let (wake_sender, wake_receiver) = mpsc::sync_channel(8);
        let mut client =
            MultiplexedClient::connect(&path, Duration::from_secs(1), wake_sender).unwrap();
        let first_session_id = SessionId([7; 16]);
        let second_session_id = SessionId([8; 16]);
        let started = Instant::now();
        let first = client
            .submit(
                MessageKind::SnapshotRequest,
                &SnapshotRequest {
                    session_id: first_session_id,
                    attachment_id: AttachmentId(1),
                },
            )
            .unwrap();
        let second = client
            .submit(
                MessageKind::TextInputRequest,
                &TextInputRequest {
                    session_id: second_session_id,
                    attachment_id: AttachmentId(1),
                    text: "input while snapshot is outstanding".to_owned(),
                },
            )
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "submissions waited for a response: {:?}",
            started.elapsed()
        );

        let mut responses = Vec::new();
        while responses.len() < 2 {
            wake_receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("reader signalled delayed responses");
            responses.extend(client.drain().responses);
        }
        assert_eq!(
            responses
                .iter()
                .map(|response| response.request_id)
                .collect::<Vec<_>>(),
            vec![second, first]
        );

        client.shutdown();
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn handshake_retries_once_only_after_protocol_mismatch() {
        static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1500);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "termstead-transport-{}-{}.sock",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let first_hello = read_frame(&mut first).unwrap();
            let first_body: ClientHello = decode_body(&first_hello.body).unwrap();
            assert_eq!(first_body.protocol_minor, PROTOCOL_MINOR);
            assert_eq!(first_body.capabilities, CAPABILITIES_V3);
            write_message(
                &mut first,
                MessageKind::Error,
                first_hello.header.request_id,
                &ErrorResponse {
                    code: ErrorCode::ProtocolMismatch,
                    message: "newer minor rejected".to_owned(),
                },
            )
            .unwrap();
            drop(first);

            let (mut second, _) = listener.accept().unwrap();
            let second_hello = read_frame(&mut second).unwrap();
            let second_body: ClientHello = decode_body(&second_hello.body).unwrap();
            assert_eq!(second_body.protocol_minor, PREVIOUS_PROTOCOL_MINOR);
            assert_eq!(second_body.capabilities, CAPABILITIES_V2);
            write_message(
                &mut second,
                MessageKind::DaemonHello,
                second_hello.header.request_id,
                &DaemonHello {
                    protocol_minor: PREVIOUS_PROTOCOL_MINOR,
                    daemon_version: "old-daemon".to_owned(),
                    minimum_client_minor: MIN_PROTOCOL_MINOR,
                    capabilities: CAPABILITIES_V2,
                },
            )
            .unwrap();
        });

        let (wake_sender, _wake_receiver) = mpsc::sync_channel(8);
        let mut client = MultiplexedClient::connect(&path, Duration::from_secs(1), wake_sender)
            .expect("protocol-mismatch retry should connect at the previous minor");
        assert_eq!(client.negotiated_protocol_minor(), PREVIOUS_PROTOCOL_MINOR);
        assert!(client.render_ready_supported());
        client.shutdown();
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn shutdown_wakes_blocked_reader_and_fails_pending_requests() {
        static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1000);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "termstead-transport-{}-{}.sock",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = read_frame(&mut stream).unwrap();
            write_message(
                &mut stream,
                MessageKind::DaemonHello,
                hello.header.request_id,
                &DaemonHello {
                    protocol_minor: PROTOCOL_MINOR,
                    daemon_version: "test-daemon".to_owned(),
                    minimum_client_minor: MIN_PROTOCOL_MINOR,
                    capabilities: CAPABILITIES_V2,
                },
            )
            .unwrap();
            let _ = read_frame(&mut stream);
        });

        let (wake_sender, _wake_receiver) = mpsc::sync_channel(8);
        let mut client =
            MultiplexedClient::connect(&path, Duration::from_secs(1), wake_sender).unwrap();
        let _pending = client
            .submit(
                MessageKind::SnapshotRequest,
                &SnapshotRequest {
                    session_id: SessionId([8; 16]),
                    attachment_id: AttachmentId(2),
                },
            )
            .unwrap();
        let started = Instant::now();
        client.shutdown();
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "blocked reader did not stop promptly: {:?}",
            started.elapsed()
        );
        assert!(matches!(
            client.drain().disconnected,
            Some(TransportError::Disconnected)
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}
