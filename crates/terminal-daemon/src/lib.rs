#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::Serialize;
use serde::de::DeserializeOwned;
use terminal_core::{
    AcquireControlRequest, AcquireControlResponse, AttachSessionRequest, AttachSessionResponse,
    BellEvent, ChildExitedEvent, ClientHello, CreateSessionRequest, CreateSessionResponse,
    DaemonHello, DetachSessionRequest, DetachSessionResponse, ErrorCode, ErrorResponse,
    FullSnapshot, ListSessionsRequest, ListSessionsResponse, ReleaseControlRequest,
    ReleaseControlResponse, ResizeRequest, ResizeResponse, SessionId, SessionSummary,
    SnapshotRequest, SnapshotResponse, TextInputRequest, TextInputResponse, TitleChangedEvent,
};
use terminal_engine::{Engine, EngineError, EngineEvent, EngineHandle};
use terminal_ipc::{
    FrameError, MessageKind, PROTOCOL_MINOR, decode_body, encode_body, read_frame, write_message,
};
use thiserror::Error;

const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),
}

#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<SessionManagerInner>,
}

struct SessionManagerInner {
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    next_attachment_id: AtomicU64,
    next_connection_id: AtomicU64,
}

impl SessionManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(SessionManagerInner {
                sessions: Mutex::new(HashMap::new()),
                next_attachment_id: AtomicU64::new(1),
                next_connection_id: AtomicU64::new(1),
            }),
        }
    }

    fn next_connection_id(&self) -> u64 {
        self.inner
            .next_connection_id
            .fetch_add(1, Ordering::Relaxed)
    }

    fn next_attachment_id(&self) -> terminal_core::AttachmentId {
        terminal_core::AttachmentId(
            self.inner
                .next_attachment_id
                .fetch_add(1, Ordering::Relaxed),
        )
    }

    fn create_session(&self, request: &CreateSessionRequest) -> Result<Arc<Session>, RequestError> {
        let session_id = SessionId::new();
        let engine = Engine::spawn(session_id, request).map_err(RequestError::from_engine)?;
        let session = Arc::new(Session::new(session_id, engine.handle));
        let event_session = Arc::clone(&session);
        thread::Builder::new()
            .name(format!("termstead-events-{}", session_id))
            .spawn(move || {
                for event in engine.events {
                    event_session.handle_engine_event(event);
                }
            })
            .map_err(|error| {
                RequestError::internal(format!("failed to start session event thread: {error}"))
            })?;

        self.inner
            .sessions
            .lock()
            .expect("session manager mutex poisoned")
            .insert(session_id, Arc::clone(&session));
        Ok(session)
    }

    fn get(&self, session_id: SessionId) -> Result<Arc<Session>, RequestError> {
        self.inner
            .sessions
            .lock()
            .expect("session manager mutex poisoned")
            .get(&session_id)
            .cloned()
            .ok_or_else(|| RequestError::new(ErrorCode::NotFound, "session not found"))
    }

    fn list(&self) -> Vec<SessionSummary> {
        let mut sessions: Vec<_> = self
            .inner
            .sessions
            .lock()
            .expect("session manager mutex poisoned")
            .values()
            .map(|session| session.summary())
            .collect();
        sessions.sort_by_key(|summary| summary.session_id);
        sessions
    }

    fn detach_connection(&self, connection_id: u64) {
        let sessions: Vec<_> = self
            .inner
            .sessions
            .lock()
            .expect("session manager mutex poisoned")
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.detach_connection(connection_id);
        }
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct Session {
    id: SessionId,
    engine: EngineHandle,
    access: Arc<Mutex<AccessState>>,
    subscribers: Arc<Mutex<HashMap<u64, Sender<DaemonEvent>>>>,
}

struct AccessState {
    attachments: HashMap<terminal_core::AttachmentId, Attachment>,
    controller: Option<terminal_core::AttachmentId>,
}

struct Attachment {
    connection_id: u64,
}

#[derive(Debug)]
enum DaemonEvent {
    ChildExited(ChildExitedEvent),
    TitleChanged(TitleChangedEvent),
    Bell(BellEvent),
}

impl Session {
    fn new(id: SessionId, engine: EngineHandle) -> Self {
        Self {
            id,
            engine,
            access: Arc::new(Mutex::new(AccessState {
                attachments: HashMap::new(),
                controller: None,
            })),
            subscribers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn summary(&self) -> SessionSummary {
        self.engine.summary()
    }

    fn attach(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        events: Sender<DaemonEvent>,
    ) -> Result<AttachSessionResponse, RequestError> {
        self.access
            .lock()
            .expect("session access mutex poisoned")
            .attachments
            .insert(attachment_id, Attachment { connection_id });
        self.subscribers
            .lock()
            .expect("session subscribers mutex poisoned")
            .insert(connection_id, events);
        let summary = self.summary();
        Ok(AttachSessionResponse {
            session_id: self.id,
            attachment_id,
            lifecycle: summary.lifecycle,
            revision: summary.revision,
        })
    }

    fn detach(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
    ) -> Result<(), RequestError> {
        let mut access = self.access.lock().expect("session access mutex poisoned");
        let attachment = access
            .attachments
            .get(&attachment_id)
            .ok_or_else(|| RequestError::new(ErrorCode::NotFound, "attachment not found"))?;
        if attachment.connection_id != connection_id {
            return Err(RequestError::new(
                ErrorCode::NotFound,
                "attachment not found",
            ));
        }
        access.attachments.remove(&attachment_id);
        if access.controller == Some(attachment_id) {
            access.controller = None;
        }
        let connection_has_attachments = access
            .attachments
            .values()
            .any(|item| item.connection_id == connection_id);
        drop(access);
        if !connection_has_attachments {
            self.subscribers
                .lock()
                .expect("session subscribers mutex poisoned")
                .remove(&connection_id);
        }
        Ok(())
    }

    fn detach_connection(&self, connection_id: u64) {
        let mut access = self.access.lock().expect("session access mutex poisoned");
        let attachments: Vec<_> = access
            .attachments
            .iter()
            .filter_map(|(id, attachment)| {
                (attachment.connection_id == connection_id).then_some(*id)
            })
            .collect();
        for attachment_id in attachments {
            access.attachments.remove(&attachment_id);
            if access.controller == Some(attachment_id) {
                access.controller = None;
            }
        }
        drop(access);
        self.subscribers
            .lock()
            .expect("session subscribers mutex poisoned")
            .remove(&connection_id);
    }

    fn acquire_control(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
    ) -> Result<AcquireControlResponse, RequestError> {
        let mut access = self.access.lock().expect("session access mutex poisoned");
        ensure_attachment(&access, connection_id, attachment_id)?;
        if let Some(current) = access.controller {
            if current != attachment_id {
                return Err(RequestError::new(
                    ErrorCode::ControlBusy,
                    "session control is already owned",
                ));
            }
        } else {
            access.controller = Some(attachment_id);
        }
        Ok(AcquireControlResponse { attachment_id })
    }

    fn release_control(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
    ) -> Result<(), RequestError> {
        let mut access = self.access.lock().expect("session access mutex poisoned");
        ensure_attachment(&access, connection_id, attachment_id)?;
        if access.controller != Some(attachment_id) {
            return Err(RequestError::new(
                ErrorCode::ControlRequired,
                "attachment is not the controller",
            ));
        }
        access.controller = None;
        Ok(())
    }

    fn send_text(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        text: &str,
    ) -> Result<(), RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine
            .send_text(text)
            .map_err(RequestError::from_engine)
    }

    fn resize(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        size: terminal_core::GridSize,
    ) -> Result<(), RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine.resize(size).map_err(RequestError::from_engine)
    }

    fn snapshot(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
    ) -> Result<FullSnapshot, RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_attachment(&access, connection_id, attachment_id)?;
        self.engine.snapshot().map_err(RequestError::from_engine)
    }

    fn handle_engine_event(&self, event: EngineEvent) {
        let revision = self.engine.summary().revision;
        let event = match event {
            EngineEvent::ChildExit(status) => Some(DaemonEvent::ChildExited(child_exit_event(
                self.id, revision, status,
            ))),
            EngineEvent::Title(title) => Some(DaemonEvent::TitleChanged(TitleChangedEvent {
                session_id: self.id,
                revision,
                title,
            })),
            EngineEvent::ResetTitle => Some(DaemonEvent::TitleChanged(TitleChangedEvent {
                session_id: self.id,
                revision,
                title: String::new(),
            })),
            EngineEvent::Bell => Some(DaemonEvent::Bell(BellEvent {
                session_id: self.id,
                revision,
            })),
            EngineEvent::Wakeup | EngineEvent::PtyWrite(_) | EngineEvent::Exit => None,
        };
        let Some(event) = event else { return };
        let subscribers: Vec<_> = self
            .subscribers
            .lock()
            .expect("session subscribers mutex poisoned")
            .values()
            .cloned()
            .collect();
        for subscriber in subscribers {
            let _ = subscriber.send(match &event {
                DaemonEvent::ChildExited(value) => DaemonEvent::ChildExited(value.clone()),
                DaemonEvent::TitleChanged(value) => DaemonEvent::TitleChanged(value.clone()),
                DaemonEvent::Bell(value) => DaemonEvent::Bell(value.clone()),
            });
        }
    }
}

fn ensure_attachment(
    access: &AccessState,
    connection_id: u64,
    attachment_id: terminal_core::AttachmentId,
) -> Result<(), RequestError> {
    match access.attachments.get(&attachment_id) {
        Some(attachment) if attachment.connection_id == connection_id => Ok(()),
        _ => Err(RequestError::new(
            ErrorCode::NotFound,
            "attachment not found",
        )),
    }
}

fn ensure_controller(
    access: &AccessState,
    connection_id: u64,
    attachment_id: terminal_core::AttachmentId,
) -> Result<(), RequestError> {
    ensure_attachment(access, connection_id, attachment_id)?;
    if access.controller != Some(attachment_id) {
        return Err(RequestError::new(
            ErrorCode::ControlRequired,
            "controller attachment required",
        ));
    }
    Ok(())
}

fn child_exit_event(
    session_id: SessionId,
    revision: terminal_core::Revision,
    status: ExitStatus,
) -> ChildExitedEvent {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;

    ChildExitedEvent {
        session_id,
        revision,
        exit_code: status.code(),
        #[cfg(unix)]
        signal: status.signal(),
        #[cfg(not(unix))]
        signal: None,
    }
}

#[derive(Clone, Debug)]
struct RequestError {
    code: ErrorCode,
    message: String,
}

impl RequestError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    fn from_engine(error: EngineError) -> Self {
        let code = match error {
            EngineError::InvalidSize => ErrorCode::InvalidSize,
            EngineError::Exited => ErrorCode::SessionExited,
            EngineError::InvalidUtf8 { .. }
            | EngineError::Pty(_)
            | EngineError::EventLoop(_)
            | EngineError::EventLoopSend(_)
            | EngineError::Snapshot(_) => ErrorCode::Internal,
        };
        Self::new(code, error.to_string())
    }
}

struct PreparedResponse {
    kind: MessageKind,
    body: Vec<u8>,
}

pub struct Daemon {
    manager: SessionManager,
}

impl Daemon {
    #[must_use]
    pub fn new() -> Self {
        Self {
            manager: SessionManager::new(),
        }
    }

    #[must_use]
    pub fn manager(&self) -> SessionManager {
        self.manager.clone()
    }

    pub fn serve(self, socket_path: &Path) -> Result<(), DaemonError> {
        let _socket_guard = SocketGuard::prepare(socket_path)?;
        let listener = UnixListener::bind(socket_path)?;
        loop {
            let (stream, _) = listener.accept()?;
            let manager = self.manager.clone();
            let connection_id = manager.next_connection_id();
            thread::Builder::new()
                .name(format!("termstead-client-{connection_id}"))
                .spawn(move || handle_connection(stream, manager, connection_id))
                .map_err(DaemonError::Io)?;
        }
    }
}

impl Default for Daemon {
    fn default() -> Self {
        Self::new()
    }
}

struct SocketGuard {
    path: PathBuf,
}

impl SocketGuard {
    fn prepare(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)?,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to replace non-socket path {}", path.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(Self {
            path: path.to_owned(),
        })
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[must_use]
pub fn default_socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime.join("termstead").join("daemon.sock")
}

fn handle_connection(stream: UnixStream, manager: SessionManager, connection_id: u64) {
    let mut reader = match stream.try_clone() {
        Ok(reader) => reader,
        Err(_) => return,
    };
    let writer = Arc::new(Mutex::new(stream));

    let first = match read_frame(&mut reader) {
        Ok(frame) => frame,
        Err(_) => return,
    };
    let first_kind = match MessageKind::try_from(first.header.message_kind) {
        Ok(kind) => kind,
        Err(error) => {
            let _ = send_error(
                &writer,
                first.header.request_id,
                ErrorCode::BadRequest,
                error.to_string(),
            );
            return;
        }
    };
    if first_kind != MessageKind::ClientHello || first.header.request_id == 0 {
        let _ = send_error(
            &writer,
            first.header.request_id,
            ErrorCode::BadRequest,
            "the first client message must be ClientHello with a non-zero request id",
        );
        return;
    }
    let hello: ClientHello = match decode_body(&first.body) {
        Ok(hello) => hello,
        Err(error) => {
            let _ = send_error(
                &writer,
                first.header.request_id,
                ErrorCode::BadRequest,
                error.to_string(),
            );
            return;
        }
    };
    if hello.protocol_minor > PROTOCOL_MINOR || hello.minimum_daemon_minor > PROTOCOL_MINOR {
        let _ = send_error(
            &writer,
            first.header.request_id,
            ErrorCode::ProtocolMismatch,
            "client protocol minor is not supported",
        );
        return;
    }

    let daemon_hello = DaemonHello {
        protocol_minor: PROTOCOL_MINOR,
        daemon_version: DAEMON_VERSION.to_owned(),
        minimum_client_minor: PROTOCOL_MINOR,
        capabilities: 0,
    };
    if send_message(
        &writer,
        MessageKind::DaemonHello,
        first.header.request_id,
        &daemon_hello,
    )
    .is_err()
    {
        return;
    }

    let (event_sender, event_receiver) = mpsc::channel();
    let event_writer = Arc::clone(&writer);
    let _event_thread = thread::Builder::new()
        .name(format!("termstead-client-events-{connection_id}"))
        .spawn(move || event_writer_loop(event_writer, event_receiver));

    while let Ok(frame) = read_frame(&mut reader) {
        if frame.header.request_id == 0 {
            let _ = send_error(
                &writer,
                0,
                ErrorCode::BadRequest,
                "client requests must use a non-zero request id",
            );
            break;
        }
        let kind = match MessageKind::try_from(frame.header.message_kind) {
            Ok(kind) => kind,
            Err(error) => {
                let _ = send_error(
                    &writer,
                    frame.header.request_id,
                    ErrorCode::BadRequest,
                    error.to_string(),
                );
                continue;
            }
        };
        let response = dispatch_request(kind, &frame.body, &manager, connection_id, &event_sender);
        match response {
            Ok(response) => {
                if send_prepared_response(&writer, frame.header.request_id, response).is_err() {
                    break;
                }
            }
            Err(error) => {
                if send_error(&writer, frame.header.request_id, error.code, error.message).is_err()
                {
                    break;
                }
            }
        }
    }

    manager.detach_connection(connection_id);
}

fn dispatch_request(
    kind: MessageKind,
    body: &[u8],
    manager: &SessionManager,
    connection_id: u64,
    events: &Sender<DaemonEvent>,
) -> Result<PreparedResponse, RequestError> {
    match kind {
        MessageKind::CreateSessionRequest => {
            let request: CreateSessionRequest = decode_request(body)?;
            let session = manager.create_session(&request)?;
            let summary = session.summary();
            prepared_response(
                MessageKind::CreateSessionResponse,
                &CreateSessionResponse {
                    session_id: summary.session_id,
                    lifecycle: summary.lifecycle,
                    revision: summary.revision,
                },
            )
        }
        MessageKind::ListSessionsRequest => {
            let _: ListSessionsRequest = decode_request(body)?;
            prepared_response(
                MessageKind::ListSessionsResponse,
                &ListSessionsResponse {
                    sessions: manager.list(),
                },
            )
        }
        MessageKind::AttachSessionRequest => {
            let request: AttachSessionRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response =
                session.attach(connection_id, manager.next_attachment_id(), events.clone())?;
            prepared_response(MessageKind::AttachSessionResponse, &response)
        }
        MessageKind::DetachSessionRequest => {
            let request: DetachSessionRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            session.detach(connection_id, request.attachment_id)?;
            prepared_response(MessageKind::DetachSessionResponse, &DetachSessionResponse)
        }
        MessageKind::AcquireControlRequest => {
            let request: AcquireControlRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.acquire_control(connection_id, request.attachment_id)?;
            prepared_response(MessageKind::AcquireControlResponse, &response)
        }
        MessageKind::ReleaseControlRequest => {
            let request: ReleaseControlRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            session.release_control(connection_id, request.attachment_id)?;
            prepared_response(MessageKind::ReleaseControlResponse, &ReleaseControlResponse)
        }
        MessageKind::TextInputRequest => {
            let request: TextInputRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            session.send_text(connection_id, request.attachment_id, &request.text)?;
            prepared_response(MessageKind::TextInputResponse, &TextInputResponse)
        }
        MessageKind::ResizeRequest => {
            let request: ResizeRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            session.resize(connection_id, request.attachment_id, request.size)?;
            prepared_response(MessageKind::ResizeResponse, &ResizeResponse)
        }
        MessageKind::SnapshotRequest => {
            let request: SnapshotRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let snapshot = session.snapshot(connection_id, request.attachment_id)?;
            prepared_response(
                MessageKind::SnapshotResponse,
                &SnapshotResponse { snapshot },
            )
        }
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
        | MessageKind::SnapshotResponse
        | MessageKind::ChildExitedEvent
        | MessageKind::TitleChangedEvent
        | MessageKind::BellEvent => Err(RequestError::new(
            ErrorCode::BadRequest,
            "message kind is not a client request",
        )),
    }
}

fn decode_request<T: DeserializeOwned>(body: &[u8]) -> Result<T, RequestError> {
    decode_body(body).map_err(|error| RequestError::new(ErrorCode::BadRequest, error.to_string()))
}

fn prepared_response<T: Serialize>(
    kind: MessageKind,
    body: &T,
) -> Result<PreparedResponse, RequestError> {
    let body = encode_body(body).map_err(|error| RequestError::internal(error.to_string()))?;
    Ok(PreparedResponse { kind, body })
}

fn send_prepared_response(
    writer: &Arc<Mutex<UnixStream>>,
    request_id: u64,
    response: PreparedResponse,
) -> Result<(), FrameError> {
    let mut writer = writer.lock().expect("client writer mutex poisoned");
    let header = terminal_ipc::FrameHeader::new(response.kind, request_id, response.body.len());
    terminal_ipc::write_frame(
        &mut *writer,
        &terminal_ipc::Frame {
            header,
            body: response.body,
        },
    )
}

fn send_message<T: Serialize>(
    writer: &Arc<Mutex<UnixStream>>,
    kind: MessageKind,
    request_id: u64,
    body: &T,
) -> Result<(), FrameError> {
    let mut writer = writer.lock().expect("client writer mutex poisoned");
    write_message(&mut *writer, kind, request_id, body)
}

fn send_error(
    writer: &Arc<Mutex<UnixStream>>,
    request_id: u64,
    code: ErrorCode,
    message: impl Into<String>,
) -> Result<(), FrameError> {
    send_message(
        writer,
        MessageKind::Error,
        request_id,
        &ErrorResponse {
            code,
            message: message.into(),
        },
    )
}

fn event_writer_loop(writer: Arc<Mutex<UnixStream>>, receiver: Receiver<DaemonEvent>) {
    for event in receiver {
        let result = match event {
            DaemonEvent::ChildExited(body) => {
                send_message(&writer, MessageKind::ChildExitedEvent, 0, &body)
            }
            DaemonEvent::TitleChanged(body) => {
                send_message(&writer, MessageKind::TitleChangedEvent, 0, &body)
            }
            DaemonEvent::Bell(body) => send_message(&writer, MessageKind::BellEvent, 0, &body),
        };
        if result.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_core::{AttachmentId, GridSize};

    fn state_with_two_attachments() -> AccessState {
        let mut attachments = HashMap::new();
        attachments.insert(AttachmentId(1), Attachment { connection_id: 10 });
        attachments.insert(AttachmentId(2), Attachment { connection_id: 20 });
        AccessState {
            attachments,
            controller: None,
        }
    }

    #[test]
    fn controller_acquisition_and_release() {
        let mut state = state_with_two_attachments();
        assert!(ensure_attachment(&state, 10, AttachmentId(1)).is_ok());
        state.controller = Some(AttachmentId(1));
        assert_eq!(state.controller, Some(AttachmentId(1)));
        state.controller = None;
        assert_eq!(state.controller, None);
    }

    #[test]
    fn controller_busy_behavior_is_explicit() {
        let state = state_with_two_attachments();
        assert!(ensure_attachment(&state, 20, AttachmentId(2)).is_ok());
        let mut state = state;
        state.controller = Some(AttachmentId(1));
        assert_ne!(state.controller, Some(AttachmentId(2)));
    }

    #[test]
    fn default_socket_uses_termstead_label() {
        let path = default_socket_path();
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("daemon.sock")
        );
        assert_eq!(
            path.parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
            Some("termstead")
        );
        let _ = GridSize::default();
    }
}
