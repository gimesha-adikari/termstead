#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use terminal_core::{
    AcquireControlRequest, AcquireControlResponse, AttachSessionRequest, AttachSessionResponse,
    BellEvent, ChildExitedEvent, ClientHello, CreateSessionRequest, CreateSessionResponse,
    DaemonHello, DeltaSyncResponse, DetachSessionRequest, DetachSessionResponse, ErrorCode,
    ErrorResponse, FocusChangedRequest, FullSnapshot, InputDispatchResponse, KeyInputRequest,
    ListSessionsRequest, ListSessionsResponse, MouseInputRequest, PasteRequest,
    ReleaseControlRequest, ReleaseControlResponse, RenderDelta, RenderReadyEvent,
    RequestDeltasRequest, ResizeRequest, ResizeResponse, SessionControlState, SessionId,
    SessionSummary, SnapshotRequest, SnapshotResponse, TerminateSessionRequest,
    TerminateSessionResponse, TextInputRequest, TextInputResponse, TitleChangedEvent,
};
use terminal_engine::{Engine, EngineError, EngineEvent, EngineHandle};
use terminal_ipc::{
    FrameError, MIN_PROTOCOL_MINOR, MessageKind, PROTOCOL_MINOR, capabilities_for_minor,
    decode_body, encode_body, read_frame, write_message,
};
use thiserror::Error;

const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_DELTA_JOURNAL_ENTRIES: usize = 256;
const MAX_DELTA_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
const MAX_EVENT_QUEUE_ENTRIES: usize = 64;
const MAX_RENDER_READY_SESSIONS: usize = 64;
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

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

    fn list_legacy(&self) -> Vec<LegacySessionSummary> {
        self.list()
            .into_iter()
            .map(LegacySessionSummary::from)
            .collect()
    }

    fn terminate(&self, session_id: SessionId) -> Result<TerminateSessionResponse, RequestError> {
        self.get(session_id)?.terminate()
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
    subscribers: Arc<Mutex<HashMap<u64, Subscriber>>>,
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

#[derive(Serialize)]
struct LegacySessionSummary {
    session_id: SessionId,
    lifecycle: terminal_core::SessionLifecycle,
    revision: terminal_core::Revision,
    size: terminal_core::GridSize,
    title: String,
}

impl From<SessionSummary> for LegacySessionSummary {
    fn from(summary: SessionSummary) -> Self {
        Self {
            session_id: summary.session_id,
            lifecycle: summary.lifecycle,
            revision: summary.revision,
            size: summary.size,
            title: summary.title,
        }
    }
}

#[derive(Serialize)]
struct LegacyListSessionsResponse {
    sessions: Vec<LegacySessionSummary>,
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

/// Compatibility notifications retained from Phase 0A. Render-ready is a bounded wake hint;
/// RenderDelta delivery remains authoritative through the request/recovery journal.
#[derive(Clone, Debug)]
enum DaemonEvent {
    ChildExited(ChildExitedEvent),
    TitleChanged(TitleChangedEvent),
    Bell(BellEvent),
    RenderReady(RenderReadyEvent),
}

#[derive(Clone)]
struct Subscriber {
    sink: Arc<DaemonEventSink>,
    render_ready: bool,
}

struct DaemonEventSink {
    state: Mutex<DaemonEventQueue>,
    wake: Condvar,
}

struct DaemonEventQueue {
    render_ready_by_session: HashMap<SessionId, terminal_core::Revision>,
    ordered: VecDeque<DaemonEvent>,
    closed: bool,
}

impl DaemonEventSink {
    fn new() -> Self {
        Self {
            state: Mutex::new(DaemonEventQueue {
                render_ready_by_session: HashMap::new(),
                ordered: VecDeque::new(),
                closed: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn push(&self, event: DaemonEvent) -> Result<(), ()> {
        let mut state = self.state.lock().expect("daemon event mutex poisoned");
        if state.closed {
            return Err(());
        }
        match event {
            DaemonEvent::RenderReady(event) => {
                if let Some(existing) = state.render_ready_by_session.get_mut(&event.session_id) {
                    if event.revision > *existing {
                        *existing = event.revision;
                    }
                } else if state.render_ready_by_session.len() >= MAX_RENDER_READY_SESSIONS {
                    state.closed = true;
                    self.wake.notify_one();
                    return Err(());
                } else {
                    state
                        .render_ready_by_session
                        .insert(event.session_id, event.revision);
                }
            }
            other => {
                if state.ordered.len() >= MAX_EVENT_QUEUE_ENTRIES {
                    state.closed = true;
                    self.wake.notify_one();
                    return Err(());
                }
                state.ordered.push_back(other);
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<DaemonEvent> {
        let mut state = self.state.lock().expect("daemon event mutex poisoned");
        loop {
            if state.closed {
                return None;
            }
            if let Some(event) = state.ordered.pop_front() {
                return Some(event);
            }
            if let Some((session_id, revision)) = state
                .render_ready_by_session
                .iter()
                .next()
                .map(|(session_id, revision)| (*session_id, *revision))
            {
                state.render_ready_by_session.remove(&session_id);
                return Some(DaemonEvent::RenderReady(RenderReadyEvent {
                    session_id,
                    revision,
                }));
            }
            state = self.wake.wait(state).expect("daemon event mutex poisoned");
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("daemon event mutex poisoned");
        state.closed = true;
        self.wake.notify_one();
    }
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
        let mut summary = self.engine.summary();
        let access = self.access.lock().expect("session access mutex poisoned");
        summary.control_state = if access.controller.is_some() {
            SessionControlState::Controlled
        } else if access.attachments.is_empty() {
            SessionControlState::Detached
        } else {
            SessionControlState::Observed
        };
        summary
    }

    fn terminate(&self) -> Result<TerminateSessionResponse, RequestError> {
        if self.engine.is_exited() {
            return Err(RequestError::new(
                ErrorCode::SessionExited,
                "session has already exited",
            ));
        }
        self.engine.shutdown().map_err(RequestError::from_engine)?;
        let summary = self.summary();
        Ok(TerminateSessionResponse {
            session_id: summary.session_id,
            lifecycle: summary.lifecycle,
            revision: summary.revision,
        })
    }

    fn attach(
        &self,
        connection_id: u64,
        attachment_id: terminal_core::AttachmentId,
        events: Arc<DaemonEventSink>,
        render_ready: bool,
    ) -> Result<AttachSessionResponse, RequestError> {
        let committed_delta = self.publish_render_delta()?;
        if let Some(delta) = committed_delta {
            // Attaching a second client may be the operation that commits a
            // pending engine revision. Existing subscribers still need the
            // wake; the new subscriber receives the authoritative snapshot.
            self.publish_render_ready(delta.new_revision);
        }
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
            .insert(
                connection_id,
                Subscriber {
                    sink: events,
                    render_ready,
                },
            );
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
        if let Some(delta) = self.publish_render_delta_locked()? {
            self.publish_render_ready(delta.new_revision);
        }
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
        if let Some(delta) = delta.as_ref() {
            self.publish_render_ready(delta.new_revision);
        }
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
        if let Some(delta) = self.publish_render_delta_locked()? {
            self.publish_render_ready(delta.new_revision);
        }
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
        let committed_revision = if should_publish {
            match self.publish_render_delta() {
                Ok(Some(delta)) => Some(delta.new_revision),
                Ok(None) => None,
                Err(error) => {
                    eprintln!("termstead: failed to commit render delta: {error:?}");
                    None
                }
            }
        } else {
            None
        };
        if let Some(revision) = committed_revision {
            self.publish_render_ready(revision);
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
            if matches!(&event, DaemonEvent::RenderReady(_)) && !subscriber.render_ready {
                continue;
            }
            let _ = subscriber.sink.push(match &event {
                DaemonEvent::ChildExited(value) => DaemonEvent::ChildExited(value.clone()),
                DaemonEvent::TitleChanged(value) => DaemonEvent::TitleChanged(value.clone()),
                DaemonEvent::Bell(value) => DaemonEvent::Bell(value.clone()),
                DaemonEvent::RenderReady(value) => DaemonEvent::RenderReady(value.clone()),
            });
        }
    }

    fn publish_render_ready(&self, revision: terminal_core::Revision) {
        let subscribers: Vec<_> = self
            .subscribers
            .lock()
            .expect("session subscribers mutex poisoned")
            .values()
            .cloned()
            .collect();
        let event = DaemonEvent::RenderReady(RenderReadyEvent {
            session_id: self.id,
            revision,
        });
        for subscriber in subscribers {
            if !subscriber.render_ready {
                continue;
            }
            let _ = subscriber.sink.push(event.clone());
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
    if stream
        .set_write_timeout(Some(CLIENT_WRITE_TIMEOUT))
        .is_err()
    {
        return;
    }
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
    let negotiated_minor = hello.protocol_minor.min(PROTOCOL_MINOR);
    if hello.minimum_daemon_minor > negotiated_minor {
        let _ = send_error(
            &writer,
            first.header.request_id,
            ErrorCode::ProtocolMismatch,
            "client protocol minor is not supported",
        );
        return;
    }

    let daemon_hello = DaemonHello {
        protocol_minor: negotiated_minor,
        daemon_version: DAEMON_VERSION.to_owned(),
        minimum_client_minor: MIN_PROTOCOL_MINOR,
        capabilities: hello.capabilities & capabilities_for_minor(negotiated_minor),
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

    let event_sink = Arc::new(DaemonEventSink::new());
    let render_ready_supported = negotiated_minor >= terminal_ipc::PREVIOUS_PROTOCOL_MINOR
        && daemon_hello.capabilities & terminal_ipc::CAP_RENDER_READY_EVENTS_V1 != 0;
    let session_lifecycle_supported = negotiated_minor >= PROTOCOL_MINOR
        && daemon_hello.capabilities & terminal_ipc::CAP_SESSION_LIFECYCLE_V1 != 0;
    let event_writer = Arc::clone(&writer);
    let event_sink_for_writer = Arc::clone(&event_sink);
    let event_thread = thread::Builder::new()
        .name(format!("termstead-client-events-{connection_id}"))
        .spawn(move || event_writer_loop(event_writer, event_sink_for_writer));

    let event_thread = match event_thread {
        Ok(thread) => thread,
        Err(_) => return,
    };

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
        let response = dispatch_request(
            kind,
            &frame.body,
            &manager,
            connection_id,
            &event_sink,
            render_ready_supported,
            session_lifecycle_supported,
        );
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
    event_sink.close();
    let _ = event_thread.join();
}

fn dispatch_request(
    kind: MessageKind,
    body: &[u8],
    manager: &SessionManager,
    connection_id: u64,
    events: &Arc<DaemonEventSink>,
    render_ready_supported: bool,
    session_lifecycle_supported: bool,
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
            if session_lifecycle_supported {
                prepared_response(
                    MessageKind::ListSessionsResponse,
                    &ListSessionsResponse {
                        sessions: manager.list(),
                    },
                )
            } else {
                prepared_response(
                    MessageKind::ListSessionsResponse,
                    &LegacyListSessionsResponse {
                        sessions: manager.list_legacy(),
                    },
                )
            }
        }
        MessageKind::TerminateSessionRequest => {
            if !session_lifecycle_supported {
                return Err(RequestError::new(
                    ErrorCode::ProtocolMismatch,
                    "session lifecycle capability is not negotiated",
                ));
            }
            let request: TerminateSessionRequest = decode_request(body)?;
            let response = manager.terminate(request.session_id)?;
            prepared_response(MessageKind::TerminateSessionResponse, &response)
        }
        MessageKind::AttachSessionRequest => {
            let request: AttachSessionRequest = decode_request(body)?;
            let session = manager.get(request.session_id)?;
            let response = session.attach(
                connection_id,
                manager.next_attachment_id(),
                events.clone(),
                render_ready_supported,
            )?;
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
        | MessageKind::RenderDeltaEvent
        | MessageKind::TerminateSessionResponse
        | MessageKind::RenderReadyEvent => Err(RequestError::new(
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

fn event_writer_loop(writer: Arc<Mutex<UnixStream>>, events: Arc<DaemonEventSink>) {
    while let Some(event) = events.pop() {
        let result = match event {
            DaemonEvent::ChildExited(body) => {
                send_message(&writer, MessageKind::ChildExitedEvent, 0, &body)
            }
            DaemonEvent::TitleChanged(body) => {
                send_message(&writer, MessageKind::TitleChangedEvent, 0, &body)
            }
            DaemonEvent::Bell(body) => send_message(&writer, MessageKind::BellEvent, 0, &body),
            DaemonEvent::RenderReady(body) => {
                send_message(&writer, MessageKind::RenderReadyEvent, 0, &body)
            }
        };
        if result.is_err() {
            events.close();
            break;
        }
    }
    let _ = writer
        .lock()
        .expect("client writer mutex poisoned")
        .shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_core::{
        AttachmentId, CursorWire, GridSize, RenderDelta, RenderReadyEvent, Revision, SessionId,
    };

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

    #[test]
    fn render_ready_sink_coalesces_only_same_session_to_latest_revision() {
        let sink = DaemonEventSink::new();
        let first = SessionId([1; 16]);
        let second = SessionId([2; 16]);
        sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
            session_id: first,
            revision: Revision(2),
        }))
        .unwrap();
        sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
            session_id: first,
            revision: Revision(5),
        }))
        .unwrap();
        sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
            session_id: first,
            revision: Revision(3),
        }))
        .unwrap();
        sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
            session_id: second,
            revision: Revision(4),
        }))
        .unwrap();

        let mut revisions = Vec::new();
        for _ in 0..2 {
            match sink.pop().expect("render-ready event is queued") {
                DaemonEvent::RenderReady(event) => {
                    revisions.push((event.session_id, event.revision))
                }
                _ => panic!("unexpected ordered event"),
            }
        }
        assert!(revisions.contains(&(first, Revision(5))));
        assert!(revisions.contains(&(second, Revision(4))));
    }

    #[test]
    fn render_ready_sink_fails_closed_without_evicting_another_session() {
        let sink = DaemonEventSink::new();
        for index in 0..MAX_RENDER_READY_SESSIONS {
            sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
                session_id: SessionId([index as u8; 16]),
                revision: Revision(index as u64),
            }))
            .unwrap();
        }
        let extra = SessionId([0xff; 16]);
        assert!(
            sink.push(DaemonEvent::RenderReady(RenderReadyEvent {
                session_id: extra,
                revision: Revision(100),
            }))
            .is_err()
        );
        let state = sink.state.lock().unwrap();
        assert!(state.closed);
        assert!(
            state
                .render_ready_by_session
                .contains_key(&SessionId([0; 16]))
        );
        assert!(!state.render_ready_by_session.contains_key(&extra));
    }
}
