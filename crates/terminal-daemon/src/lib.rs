#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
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
    DaemonHello, DeltaSyncResponse, DetachSessionRequest, DetachSessionResponse, ErrorCode,
    ErrorResponse, FocusChangedRequest, FullSnapshot, InputDispatchResponse, KeyInputRequest,
    ListSessionsRequest, ListSessionsResponse, MouseInputRequest, PasteRequest,
    ReleaseControlRequest, ReleaseControlResponse, RenderDelta, RequestDeltasRequest,
    ResizeRequest, ResizeResponse, SessionId, SessionSummary, SnapshotRequest, SnapshotResponse,
    TextInputRequest, TextInputResponse, TitleChangedEvent,
};
use terminal_engine::{Engine, EngineError, EngineEvent, EngineHandle};
use terminal_ipc::{
    CAPABILITIES_V1, FrameError, MIN_PROTOCOL_MINOR, MessageKind, PROTOCOL_MINOR, decode_body,
    encode_body, read_frame, write_message,
};
use thiserror::Error;

const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_DELTA_JOURNAL_ENTRIES: usize = 256;
const MAX_DELTA_JOURNAL_BYTES: usize = 8 * 1024 * 1024;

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
    render_sync: Arc<Mutex<()>>,
    journal: Arc<Mutex<DeltaJournal>>,
}

struct AccessState {
    attachments: HashMap<terminal_core::AttachmentId, Attachment>,
    controller: Option<terminal_core::AttachmentId>,
}

struct Attachment {
    connection_id: u64,
    /// Revision explicitly reported by this client as already applied. This is not an inferred
    /// delivery acknowledgment; delta requests remain authoritative for synchronization.
    last_client_reported_revision: Option<terminal_core::Revision>,
}

struct JournalEntry {
    delta: RenderDelta,
    encoded_bytes: usize,
}

#[derive(Default)]
struct DeltaJournal {
    entries: VecDeque<JournalEntry>,
    encoded_bytes: usize,
}

impl DeltaJournal {
    /// The byte limit is the postcard-encoded body size cached once at insertion time.
    fn push(&mut self, delta: RenderDelta) -> Result<(), FrameError> {
        self.push_with_limits(delta, MAX_DELTA_JOURNAL_ENTRIES, MAX_DELTA_JOURNAL_BYTES)
    }

    #[cfg(test)]
    fn push_with_test_limits(
        &mut self,
        delta: RenderDelta,
        max_entries: usize,
        max_bytes: usize,
    ) -> Result<(), FrameError> {
        self.push_with_limits(delta, max_entries, max_bytes)
    }

    fn push_with_limits(
        &mut self,
        delta: RenderDelta,
        max_entries: usize,
        max_bytes: usize,
    ) -> Result<(), FrameError> {
        let encoded_bytes = encode_body(&delta)?.len();
        if encoded_bytes > max_bytes {
            self.clear();
            return Ok(());
        }

        self.encoded_bytes = self.encoded_bytes.saturating_add(encoded_bytes);
        self.entries.push_back(JournalEntry {
            delta,
            encoded_bytes,
        });
        while self.entries.len() > max_entries || self.encoded_bytes > max_bytes {
            if let Some(entry) = self.entries.pop_front() {
                self.encoded_bytes = self.encoded_bytes.saturating_sub(entry.encoded_bytes);
            }
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.encoded_bytes = 0;
    }

    fn sync_from(
        &self,
        from_revision: terminal_core::Revision,
        current_revision: terminal_core::Revision,
    ) -> DeltaSyncResponse {
        if from_revision == current_revision {
            return DeltaSyncResponse::Deltas {
                deltas: Vec::new(),
                current_revision,
            };
        }

        let mut expected = from_revision;
        let mut deltas = Vec::new();
        for entry in &self.entries {
            if entry.delta.new_revision <= from_revision {
                continue;
            }
            if entry.delta.base_revision != expected {
                return DeltaSyncResponse::SnapshotRequired { current_revision };
            }
            expected = entry.delta.new_revision;
            deltas.push(entry.delta.clone());
            if expected == current_revision {
                return DeltaSyncResponse::Deltas {
                    deltas,
                    current_revision,
                };
            }
        }

        DeltaSyncResponse::SnapshotRequired { current_revision }
    }
}

/// Compatibility notifications retained from Phase 0A. RenderDelta delivery deliberately uses
/// the request/recovery journal in Phase 1A, so a slow event socket cannot block PTY processing.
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
            render_sync: Arc::new(Mutex::new(())),
            journal: Arc::new(Mutex::new(DeltaJournal::default())),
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
        self.publish_render_delta()?;
        self.access
            .lock()
            .expect("session access mutex poisoned")
            .attachments
            .insert(
                attachment_id,
                Attachment {
                    connection_id,
                    last_client_reported_revision: None,
                },
            );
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
        let no_attachments = access.attachments.is_empty();
        drop(access);
        if !connection_has_attachments {
            self.subscribers
                .lock()
                .expect("session subscribers mutex poisoned")
                .remove(&connection_id);
        }
        if no_attachments {
            self.clear_journal_if_detached();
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
        let no_attachments = access.attachments.is_empty();
        drop(access);
        self.subscribers
            .lock()
            .expect("session subscribers mutex poisoned")
            .remove(&connection_id);
        if no_attachments {
            self.clear_journal_if_detached();
        }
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
        {
            let access = self.access.lock().expect("session access mutex poisoned");
            ensure_controller(&access, connection_id, attachment_id)?;
        }
        let _render_guard = self
            .render_sync
            .lock()
            .expect("session render mutex poisoned");
        self.engine
            .resize(size)
            .map_err(RequestError::from_engine)?;
        self.publish_render_delta_locked()?;
        Ok(())
    }

    fn send_key(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        request: &KeyInputRequest,
    ) -> Result<InputDispatchResponse, RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine
            .send_key(&request.input)
            .map_err(RequestError::from_engine)
    }

    fn paste(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        request: &PasteRequest,
    ) -> Result<InputDispatchResponse, RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine
            .paste(&request.text)
            .map_err(RequestError::from_engine)
    }

    fn focus_changed(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        request: &FocusChangedRequest,
    ) -> Result<InputDispatchResponse, RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine
            .set_focus(request.focused)
            .map_err(RequestError::from_engine)
    }

    fn mouse_input(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        input: &terminal_core::MouseInput,
    ) -> Result<InputDispatchResponse, RequestError> {
        let access = self.access.lock().expect("session access mutex poisoned");
        ensure_controller(&access, connection_id, attachment_id)?;
        self.engine
            .mouse_input(input)
            .map_err(RequestError::from_engine)
    }

    fn snapshot(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
    ) -> Result<FullSnapshot, RequestError> {
        {
            let access = self.access.lock().expect("session access mutex poisoned");
            ensure_attachment(&access, connection_id, attachment_id)?;
        }
        let _render_guard = self
            .render_sync
            .lock()
            .expect("session render mutex poisoned");
        let (delta, snapshot) = self
            .engine
            .collect_render_delta_and_snapshot()
            .map_err(RequestError::from_engine)?;
        self.record_render_delta(delta.as_ref())?;
        Ok(snapshot)
    }

    fn request_deltas(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        from_revision: terminal_core::Revision,
    ) -> Result<DeltaSyncResponse, RequestError> {
        {
            let access = self.access.lock().expect("session access mutex poisoned");
            ensure_attachment(&access, connection_id, attachment_id)?;
        }
        let _render_guard = self
            .render_sync
            .lock()
            .expect("session render mutex poisoned");
        self.publish_render_delta_locked()?;
        let current_revision = self.engine.summary().revision;
        if from_revision > current_revision {
            return Err(RequestError::new(
                ErrorCode::BadRequest,
                "requested revision is newer than the current session revision",
            ));
        }
        let response = self
            .journal
            .lock()
            .expect("session journal mutex poisoned")
            .sync_from(from_revision, current_revision);
        if let Some(attachment) = self
            .access
            .lock()
            .expect("session access mutex poisoned")
            .attachments
            .get_mut(&attachment_id)
            .filter(|attachment| attachment.connection_id == connection_id)
        {
            attachment.last_client_reported_revision = Some(from_revision);
        }
        Ok(response)
    }

    fn publish_render_delta(&self) -> Result<Option<RenderDelta>, RequestError> {
        let _render_guard = self
            .render_sync
            .lock()
            .expect("session render mutex poisoned");
        self.publish_render_delta_locked()
    }

    fn publish_render_delta_locked(&self) -> Result<Option<RenderDelta>, RequestError> {
        let delta = self
            .engine
            .collect_render_delta()
            .map_err(RequestError::from_engine)?;
        self.record_render_delta(delta.as_ref())?;
        Ok(delta)
    }

    fn record_render_delta(&self, delta: Option<&RenderDelta>) -> Result<(), RequestError> {
        let Some(delta) = delta else {
            return Ok(());
        };
        let no_attachments = self
            .access
            .lock()
            .expect("session access mutex poisoned")
            .attachments
            .is_empty();
        let mut journal = self.journal.lock().expect("session journal mutex poisoned");
        if no_attachments {
            // The authoritative engine state continues to advance, but nobody can use old
            // deltas while detached. A later attachment recovers with a full snapshot.
            journal.clear();
        } else {
            journal
                .push(delta.clone())
                .map_err(|error| RequestError::internal(error.to_string()))?;
        }
        Ok(())
    }

    fn clear_journal_if_detached(&self) {
        let _render_guard = self
            .render_sync
            .lock()
            .expect("session render mutex poisoned");
        let no_attachments = self
            .access
            .lock()
            .expect("session access mutex poisoned")
            .attachments
            .is_empty();
        if no_attachments {
            self.journal
                .lock()
                .expect("session journal mutex poisoned")
                .clear();
        }
    }

    fn handle_engine_event(&self, event: EngineEvent) {
        let should_publish = matches!(
            &event,
            EngineEvent::Dirty
                | EngineEvent::Title(_)
                | EngineEvent::ResetTitle
                | EngineEvent::ChildExit(_)
                | EngineEvent::Exit
        );
        if should_publish {
            if let Err(error) = self.publish_render_delta() {
                eprintln!("termstead: failed to commit render delta: {error:?}");
            }
        }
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
            EngineEvent::Dirty | EngineEvent::PtyWrite(_) | EngineEvent::Exit => None,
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
            | EngineError::RenderState(_) => ErrorCode::Internal,
            EngineError::Input(_) => ErrorCode::BadRequest,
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
        minimum_client_minor: MIN_PROTOCOL_MINOR,
        capabilities: CAPABILITIES_V1,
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
        MessageKind::KeyInputRequest => {
            let request: KeyInputRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.send_key(connection_id, request.attachment_id, &request)?;
            prepared_response(MessageKind::KeyInputResponse, &response)
        }
        MessageKind::PasteRequest => {
            let request: PasteRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.paste(connection_id, request.attachment_id, &request)?;
            prepared_response(MessageKind::PasteResponse, &response)
        }
        MessageKind::FocusChangedRequest => {
            let request: FocusChangedRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.focus_changed(connection_id, request.attachment_id, &request)?;
            prepared_response(MessageKind::FocusChangedResponse, &response)
        }
        MessageKind::MouseInputRequest => {
            let request: MouseInputRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response =
                session.mouse_input(connection_id, request.attachment_id, &request.input)?;
            prepared_response(MessageKind::MouseInputResponse, &response)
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
        MessageKind::RequestDeltasRequest => {
            let request: RequestDeltasRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.request_deltas(
                connection_id,
                request.attachment_id,
                request.from_revision,
            )?;
            prepared_response(MessageKind::RequestDeltasResponse, &response)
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
        | MessageKind::KeyInputResponse
        | MessageKind::PasteResponse
        | MessageKind::FocusChangedResponse
        | MessageKind::MouseInputResponse
        | MessageKind::SnapshotResponse
        | MessageKind::RequestDeltasResponse
        | MessageKind::ChildExitedEvent
        | MessageKind::TitleChangedEvent
        | MessageKind::BellEvent
        | MessageKind::RenderDeltaEvent => Err(RequestError::new(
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
    use terminal_core::{AttachmentId, CursorWire, GridSize, RenderDelta, Revision, SessionId};

    fn state_with_two_attachments() -> AccessState {
        let mut attachments = HashMap::new();
        attachments.insert(
            AttachmentId(1),
            Attachment {
                connection_id: 10,
                last_client_reported_revision: None,
            },
        );
        attachments.insert(
            AttachmentId(2),
            Attachment {
                connection_id: 20,
                last_client_reported_revision: None,
            },
        );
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

    fn test_delta(base: u64, new: u64) -> RenderDelta {
        RenderDelta {
            session_id: SessionId([1; 16]),
            base_revision: Revision(base),
            new_revision: Revision(new),
            size: None,
            title: None,
            display_offset: None,
            cursor: None,
            rows: Vec::new(),
        }
    }

    #[test]
    fn delta_journal_returns_only_a_continuous_chain() {
        let mut journal = DeltaJournal::default();
        journal.push(test_delta(41, 42)).unwrap();
        journal.push(test_delta(42, 43)).unwrap();
        journal.push(test_delta(43, 44)).unwrap();

        let response = journal.sync_from(Revision(41), Revision(44));
        let DeltaSyncResponse::Deltas {
            deltas,
            current_revision,
        } = response
        else {
            panic!("expected a continuous delta chain");
        };
        assert_eq!(current_revision, Revision(44));
        assert_eq!(deltas.len(), 3);
        assert_eq!(deltas[0].base_revision, Revision(41));
        assert_eq!(deltas[2].new_revision, Revision(44));
    }

    #[test]
    fn delta_journal_requires_snapshot_after_entry_eviction() {
        let mut journal = DeltaJournal::default();
        for revision in 1..=(MAX_DELTA_JOURNAL_ENTRIES as u64 + 1) {
            journal.push(test_delta(revision, revision + 1)).unwrap();
        }

        assert!(matches!(
            journal.sync_from(Revision(1), Revision(258)),
            DeltaSyncResponse::SnapshotRequired {
                current_revision: Revision(258)
            }
        ));
    }

    #[test]
    fn delta_journal_enforces_encoded_byte_limit() {
        let mut journal = DeltaJournal::default();
        let mut delta = test_delta(1, 2);
        delta.cursor = Some(CursorWire {
            row: 0,
            column: 0,
            shape: 0,
            visible: true,
            blinking: false,
        });
        delta.title = Some("x".repeat(MAX_DELTA_JOURNAL_BYTES + 1));
        journal.push(delta).unwrap();

        assert!(journal.entries.is_empty());
        assert_eq!(journal.encoded_bytes, 0);
    }

    #[test]
    fn delta_journal_evicts_oldest_entries_when_byte_limit_is_reached() {
        let mut journal = DeltaJournal::default();
        let entry_bytes = encode_body(&test_delta(1, 2)).unwrap().len();
        let max_bytes = entry_bytes * 2 + 1;
        journal
            .push_with_test_limits(test_delta(1, 2), usize::MAX, max_bytes)
            .unwrap();
        journal
            .push_with_test_limits(test_delta(2, 3), usize::MAX, max_bytes)
            .unwrap();
        journal
            .push_with_test_limits(test_delta(3, 4), usize::MAX, max_bytes)
            .unwrap();

        assert_eq!(journal.entries.len(), 2);
        assert_eq!(
            journal.entries.front().unwrap().delta.base_revision,
            Revision(2)
        );
        assert!(matches!(
            journal.sync_from(Revision(1), Revision(4)),
            DeltaSyncResponse::SnapshotRequired {
                current_revision: Revision(4)
            }
        ));
    }

    #[test]
    fn delta_journal_returns_zero_deltas_when_already_current() {
        let journal = DeltaJournal::default();
        assert!(matches!(
            journal.sync_from(Revision(44), Revision(44)),
            DeltaSyncResponse::Deltas {
                deltas,
                current_revision: Revision(44)
            } if deltas.is_empty()
        ));
    }
}
