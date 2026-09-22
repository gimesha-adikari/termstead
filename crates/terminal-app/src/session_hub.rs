use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures::channel::mpsc as futures_mpsc;
use terminal_core::{
    AcquireControlRequest, AcquireControlResponse, AttachSessionRequest, AttachSessionResponse,
    CreateSessionRequest, CreateSessionResponse, DeltaSyncResponse, FocusChangedRequest,
    FullSnapshot, GridSize, KeyInputRequest, ListSessionsRequest, ListSessionsResponse,
    MouseInputRequest, PasteRequest, RenderReadyEvent, RequestDeltasRequest, Revision, SessionId,
    SessionLifecycle, SnapshotRequest, SnapshotResponse, TextInputRequest,
};
use terminal_ipc::{
    CAP_FOCUS_INPUT_V1, CAP_MOUSE_INPUT_V1, CAP_PASTE_V1, CAP_RENDER_DELTA_V1,
    CAP_SEMANTIC_KEY_INPUT_V1, InboundEvent, MessageKind, MultiplexedClient, RequestId,
    TransportBatch, TransportError, TransportWakeError, TransportWakeSink,
};

use super::{
    AppArgs, BenchmarkCounters, IPC_IO_TIMEOUT, WorkerCommand, WorkerUpdate, default_socket_path,
};
use crate::shell::model::PaneId;

const IPC_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SETUP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
enum HubMessage {
    Command(WorkerCommand),
    TransportReady,
    Shutdown,
    UiUpdateDrained,
}

const HUB_COMMAND_CAPACITY: usize = 256;

struct HubInbox {
    state: Mutex<HubInboxState>,
    wake: Condvar,
    not_full: Condvar,
}

struct HubInboxState {
    commands: VecDeque<WorkerCommand>,
    capacity: usize,
    transport_ready: bool,
    ui_update_drained: bool,
    shutdown: bool,
}

#[derive(Debug)]
enum HubSendError {
    Full(WorkerCommand),
    Closed(WorkerCommand),
}

impl HubInbox {
    fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "hub inbox capacity must be nonzero");
        Self {
            state: Mutex::new(HubInboxState {
                commands: VecDeque::with_capacity(capacity),
                capacity,
                transport_ready: false,
                ui_update_drained: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
            not_full: Condvar::new(),
        }
    }

    fn send_command(&self, command: WorkerCommand) -> Result<(), HubSendError> {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        while state.commands.len() >= state.capacity && !state.shutdown {
            state = self.not_full.wait(state).expect("hub inbox mutex poisoned");
        }
        if state.shutdown {
            return Err(HubSendError::Closed(command));
        }
        state.commands.push_back(command);
        self.wake.notify_one();
        Ok(())
    }

    fn try_send_command(&self, command: WorkerCommand) -> Result<(), HubSendError> {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        if state.shutdown {
            return Err(HubSendError::Closed(command));
        }
        if state.commands.len() >= state.capacity {
            return Err(HubSendError::Full(command));
        }
        state.commands.push_back(command);
        self.wake.notify_one();
        Ok(())
    }

    fn transport_ready(&self) -> Result<(), TransportWakeError> {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        if state.shutdown {
            return Err(TransportWakeError::Closed);
        }
        state.transport_ready = true;
        self.wake.notify_one();
        Ok(())
    }

    fn ui_update_drained(&self) -> Result<(), ()> {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        if state.shutdown {
            return Err(());
        }
        state.ui_update_drained = true;
        self.wake.notify_one();
        Ok(())
    }

    fn shutdown(&self) {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        state.shutdown = true;
        self.wake.notify_one();
        self.not_full.notify_all();
    }

    fn recv(&self) -> HubMessage {
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        loop {
            if state.shutdown {
                return HubMessage::Shutdown;
            }
            if state.transport_ready {
                state.transport_ready = false;
                return HubMessage::TransportReady;
            }
            if state.ui_update_drained {
                state.ui_update_drained = false;
                return HubMessage::UiUpdateDrained;
            }
            if let Some(command) = state.commands.pop_front() {
                self.not_full.notify_one();
                return HubMessage::Command(command);
            }
            state = self.wake.wait(state).expect("hub inbox mutex poisoned");
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<HubMessage> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().expect("hub inbox mutex poisoned");
        loop {
            if state.shutdown {
                return Some(HubMessage::Shutdown);
            }
            if state.transport_ready {
                state.transport_ready = false;
                return Some(HubMessage::TransportReady);
            }
            if state.ui_update_drained {
                state.ui_update_drained = false;
                return Some(HubMessage::UiUpdateDrained);
            }
            if let Some(command) = state.commands.pop_front() {
                self.not_full.notify_one();
                return Some(HubMessage::Command(command));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (next_state, result) = self
                .wake
                .wait_timeout(state, remaining)
                .expect("hub inbox mutex poisoned");
            state = next_state;
            if result.timed_out() {
                return None;
            }
        }
    }
}

struct HubWake(Arc<HubInbox>);

impl TransportWakeSink for HubWake {
    fn try_wake(&self) -> Result<(), TransportWakeError> {
        self.0.transport_ready()
    }
}

struct HubChannels {
    commands: Arc<HubInbox>,
    command_sender: Arc<HubInbox>,
    updates: SyncSender<WorkerUpdate>,
    ui_wake_sender: futures_mpsc::Sender<()>,
    ready_sender: SyncSender<Result<FullSnapshot, String>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BindingIdentity {
    pane_id: PaneId,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    generation: u64,
}

impl BindingIdentity {
    fn matches(self, other: Self) -> bool {
        self.pane_id == other.pane_id
            && self.session_id == other.session_id
            && self.attachment_id == other.attachment_id
            && self.generation == other.generation
    }
}

#[derive(Debug, Eq, PartialEq)]
enum BindingRegistrationError {
    SessionAlreadyBound(SessionId),
    PaneAlreadyBound(PaneId),
}

#[derive(Default)]
struct BindingRegistry {
    by_session: HashMap<SessionId, BindingIdentity>,
    by_pane: HashMap<PaneId, SessionId>,
}

impl BindingRegistry {
    fn register_editable(
        &mut self,
        identity: BindingIdentity,
    ) -> Result<(), BindingRegistrationError> {
        if self.by_session.contains_key(&identity.session_id) {
            return Err(BindingRegistrationError::SessionAlreadyBound(
                identity.session_id,
            ));
        }
        if self.by_pane.contains_key(&identity.pane_id) {
            return Err(BindingRegistrationError::PaneAlreadyBound(identity.pane_id));
        }
        self.by_pane.insert(identity.pane_id, identity.session_id);
        self.by_session.insert(identity.session_id, identity);
        Ok(())
    }

    fn matches(&self, identity: BindingIdentity) -> bool {
        self.by_session
            .get(&identity.session_id)
            .is_some_and(|current| *current == identity)
    }
}

struct BindingState {
    identity: BindingIdentity,
    applied_revision: Revision,
    newest_desired_revision: Revision,
    sync_in_flight: Option<RequestId>,
    awaiting_ui_ack: Option<Revision>,
    pending_update: Option<WorkerUpdate>,
    force_snapshot: bool,
    next_legacy_poll: Option<Instant>,
}

impl BindingState {
    fn new(identity: BindingIdentity, revision: Revision, legacy_mode: bool) -> Self {
        Self {
            identity,
            applied_revision: revision,
            newest_desired_revision: revision,
            sync_in_flight: None,
            awaiting_ui_ack: None,
            pending_update: None,
            force_snapshot: false,
            next_legacy_poll: legacy_mode.then_some(Instant::now() + IPC_IDLE_POLL_INTERVAL),
        }
    }

    fn can_start_sync(&self) -> bool {
        self.sync_in_flight.is_none()
            && self.awaiting_ui_ack.is_none()
            && self.pending_update.is_none()
    }

    fn observe_revision(&mut self, revision: Revision) {
        if revision > self.applied_revision {
            self.newest_desired_revision = self.newest_desired_revision.max(revision);
        }
    }

    fn acknowledge_ui(&mut self, revision: Revision) -> bool {
        let Some(expected) = self.awaiting_ui_ack else {
            return false;
        };
        if revision < expected {
            return false;
        }
        self.applied_revision = revision;
        self.newest_desired_revision = self.newest_desired_revision.max(revision);
        self.awaiting_ui_ack = None;
        true
    }
}

#[derive(Clone, Copy, Debug)]
enum RequestOperation {
    Snapshot,
    Deltas,
    Input,
}

#[derive(Clone, Copy, Debug)]
struct RequestContext {
    identity: BindingIdentity,
    operation: RequestOperation,
    expected_response: MessageKind,
}

#[derive(Clone)]
pub(super) struct SessionHubHandle {
    commands: Arc<HubInbox>,
    updates: Arc<Mutex<Option<Receiver<WorkerUpdate>>>>,
    ui_wakes: Arc<Mutex<Option<futures_mpsc::Receiver<()>>>>,
    join_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    disabled: bool,
}

impl SessionHubHandle {
    pub(super) fn disabled() -> Self {
        let commands = Arc::new(HubInbox::new(1));
        let (_updates, update_receiver) = mpsc::sync_channel(1);
        Self {
            commands,
            updates: Arc::new(Mutex::new(Some(update_receiver))),
            ui_wakes: Arc::new(Mutex::new(None)),
            join_handle: Arc::new(Mutex::new(None)),
            disabled: true,
        }
    }

    pub(super) fn start(
        args: &AppArgs,
        sync_enabled: bool,
        counters: BenchmarkCounters,
        pane_id: PaneId,
    ) -> Result<(Self, FullSnapshot), String> {
        let command_inbox = Arc::new(HubInbox::new(HUB_COMMAND_CAPACITY));
        let command_sender = Arc::clone(&command_inbox);
        let command_receiver = Arc::clone(&command_inbox);
        let (update_sender, update_receiver) = mpsc::sync_channel(1);
        let (ui_wake_sender, ui_wake_receiver) = futures_mpsc::channel(1);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let worker_args = args.clone();
        let command_sender_for_thread = Arc::clone(&command_sender);
        let ready_sender_for_init = ready_sender.clone();
        let join_handle = thread::Builder::new()
            .name("termstead-session-hub".to_owned())
            .spawn(move || {
                match initialize_session(
                    &worker_args,
                    pane_id,
                    HubChannels {
                        commands: command_receiver,
                        command_sender: command_sender_for_thread,
                        updates: update_sender,
                        ui_wake_sender,
                        ready_sender: ready_sender_for_init,
                    },
                    sync_enabled,
                    counters,
                ) {
                    Ok(()) => {}
                    Err(error) => {
                        let _ = ready_sender.send(Err(error));
                    }
                }
            })
            .map_err(|error| format!("failed to start SessionHub: {error}"))?;

        let snapshot = match ready_receiver.recv() {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) => {
                let _ = join_handle.join();
                return Err(error);
            }
            Err(_) => {
                let _ = join_handle.join();
                return Err("SessionHub exited before connecting".to_owned());
            }
        };
        Ok((
            Self {
                commands: command_sender,
                updates: Arc::new(Mutex::new(Some(update_receiver))),
                ui_wakes: Arc::new(Mutex::new(Some(ui_wake_receiver))),
                join_handle: Arc::new(Mutex::new(Some(join_handle))),
                disabled: false,
            },
            snapshot,
        ))
    }

    pub(super) fn send(&self, command: WorkerCommand) -> bool {
        if self.disabled {
            return true;
        }
        let is_mouse_move = matches!(
            &command,
            WorkerCommand::Mouse(input) if input.kind == terminal_core::MouseEventKind::Move
        );
        if is_mouse_move {
            return match self.commands.try_send_command(command) {
                Ok(()) => true,
                Err(HubSendError::Full(_)) => {
                    eprintln!(
                        "TERMSTEAD_IPC_COMMAND_DROPPED kind=mouse_move reason=command_queue_full"
                    );
                    false
                }
                Err(HubSendError::Closed(_)) => {
                    eprintln!(
                        "TERMSTEAD_IPC_COMMAND_DROPPED kind=mouse_move reason=hub_disconnected"
                    );
                    false
                }
            };
        }
        match self.commands.send_command(command) {
            Ok(()) => true,
            Err(HubSendError::Closed(command)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=hub_disconnected",
                    command_name(&command)
                );
                false
            }
            Err(HubSendError::Full(command)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=command_queue_full",
                    command_name(&command)
                );
                false
            }
        }
    }

    pub(super) fn drain(&self) -> Vec<WorkerUpdate> {
        let Ok(receiver) = self.updates.lock() else {
            return Vec::new();
        };
        let Some(receiver) = receiver.as_ref() else {
            return Vec::new();
        };
        let mut updates = Vec::new();
        while let Ok(update) = receiver.try_recv() {
            updates.push(update);
        }
        if !updates.is_empty() {
            let _ = self.commands.ui_update_drained();
        }
        updates
    }

    pub(super) fn take_ui_wake_receiver(&self) -> Option<futures_mpsc::Receiver<()>> {
        self.ui_wakes.lock().ok()?.take()
    }

    pub(super) fn shutdown(&self) {
        if let Ok(mut receiver) = self.updates.lock() {
            receiver.take();
        }
        self.commands.shutdown();
        if let Ok(mut join_handle) = self.join_handle.lock()
            && let Some(join_handle) = join_handle.take()
        {
            let _ = join_handle.join();
        }
    }
}

fn initialize_session(
    args: &AppArgs,
    pane_id: PaneId,
    channels: HubChannels,
    sync_enabled: bool,
    counters: BenchmarkCounters,
) -> Result<(), String> {
    let HubChannels {
        commands,
        command_sender,
        updates,
        ui_wake_sender,
        ready_sender,
    } = channels;
    let socket = args.socket.clone().unwrap_or_else(default_socket_path);
    let wake = HubWake(Arc::clone(&command_sender));
    let mut client =
        MultiplexedClient::connect(&socket, IPC_IO_TIMEOUT, wake).map_err(|error| {
            format!(
                "cannot connect to terminald at {}: {error}",
                socket.display()
            )
        })?;
    let required = CAP_RENDER_DELTA_V1
        | CAP_SEMANTIC_KEY_INPUT_V1
        | CAP_PASTE_V1
        | CAP_FOCUS_INPUT_V1
        | CAP_MOUSE_INPUT_V1;
    if client.daemon_capabilities() & required != required {
        client.shutdown();
        return Err(format!(
            "terminald at {} lacks required Phase 1 client capabilities (got 0x{:x}, need 0x{required:x})",
            socket.display(),
            client.daemon_capabilities()
        ));
    }

    let session_id = if args.new {
        let mut initial_events = Vec::new();
        wait_request::<CreateSessionRequest, CreateSessionResponse>(
            &mut client,
            &commands,
            &mut initial_events,
            MessageKind::CreateSessionRequest,
            MessageKind::CreateSessionResponse,
            &CreateSessionRequest {
                cwd: None,
                shell: None,
                argv: Vec::new(),
                size: GridSize::default(),
            },
        )
        .map_err(|error| format!("failed to create a terminal session: {error}"))?
        .session_id
    } else if let Some(session) = &args.session {
        session
            .parse::<SessionId>()
            .map_err(|error| format!("invalid --session value {session:?}: {error}"))?
    } else {
        let mut initial_events = Vec::new();
        let response: ListSessionsResponse = wait_request(
            &mut client,
            &commands,
            &mut initial_events,
            MessageKind::ListSessionsRequest,
            MessageKind::ListSessionsResponse,
            &ListSessionsRequest,
        )
        .map_err(|error| format!("failed to list terminal sessions: {error}"))?;
        response
            .sessions
            .into_iter()
            .find(|session| session.lifecycle != SessionLifecycle::Exited)
            .map(|session| session.session_id)
            .ok_or_else(|| "terminald has no running sessions; retry with --new".to_owned())?
    };

    let mut initial_events = Vec::new();
    let attached: AttachSessionResponse = wait_request(
        &mut client,
        &commands,
        &mut initial_events,
        MessageKind::AttachSessionRequest,
        MessageKind::AttachSessionResponse,
        &AttachSessionRequest { session_id },
    )
    .map_err(|error| format!("failed to attach session {session_id}: {error}"))?;
    let identity = BindingIdentity {
        pane_id,
        session_id,
        attachment_id: attached.attachment_id,
        generation: 1,
    };
    let mut bindings = BindingRegistry::default();
    bindings
        .register_editable(identity)
        .map_err(|error| format!("failed to register terminal binding: {error:?}"))?;
    let _: AcquireControlResponse = wait_request(
        &mut client,
        &commands,
        &mut initial_events,
        MessageKind::AcquireControlRequest,
        MessageKind::AcquireControlResponse,
        &AcquireControlRequest {
            session_id,
            attachment_id: attached.attachment_id,
        },
    )
    .map_err(|error| format!("failed to acquire terminal control: {error}"))?;
    let snapshot: SnapshotResponse = wait_request(
        &mut client,
        &commands,
        &mut initial_events,
        MessageKind::SnapshotRequest,
        MessageKind::SnapshotResponse,
        &SnapshotRequest {
            session_id,
            attachment_id: attached.attachment_id,
        },
    )
    .map_err(|error| format!("failed to obtain the initial terminal snapshot: {error}"))?;

    let render_ready_supported = client.render_ready_supported();
    let legacy_mode = sync_enabled && !render_ready_supported;
    eprintln!(
        "TERMSTEAD_SESSION_HUB mode={} protocol_minor={} render_ready_supported={} sync_enabled={}",
        if legacy_mode { "legacy" } else { "event" },
        client.negotiated_protocol_minor(),
        render_ready_supported,
        sync_enabled,
    );
    let mut hub = HubState {
        client,
        bindings,
        binding: BindingState::new(identity, snapshot.snapshot.revision, legacy_mode),
        requests: HashMap::new(),
        updates,
        ui_wake_sender,
        sync_enabled,
        legacy_mode,
        counters,
        pending_disconnect: false,
    };
    for event in initial_events {
        if let InboundEvent::RenderReady(event) = event
            && event.session_id == hub.binding.identity.session_id
        {
            hub.binding.observe_revision(event.revision);
        }
    }
    hub.start_sync_if_possible();
    let result = snapshot.snapshot.clone();
    let _ = ready_sender.send(Ok(result));
    hub.run(commands);
    Ok(())
}

fn wait_request<Req, Resp>(
    client: &mut MultiplexedClient,
    commands: &Arc<HubInbox>,
    initial_events: &mut Vec<InboundEvent>,
    request_kind: MessageKind,
    response_kind: MessageKind,
    request: &Req,
) -> Result<Resp, String>
where
    Req: serde::Serialize,
    Resp: serde::de::DeserializeOwned,
{
    let request_id = client
        .submit(request_kind, request)
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + SETUP_RESPONSE_TIMEOUT;
    loop {
        let batch = client.drain();
        if let Some(error) = batch.disconnected {
            return Err(error.to_string());
        }
        initial_events.extend(batch.events);
        for response in batch.responses {
            if response.request_id != request_id {
                continue;
            }
            if response.kind == MessageKind::Error {
                let error: terminal_core::ErrorResponse =
                    terminal_ipc::decode_body(&response.body).map_err(|error| error.to_string())?;
                return Err(format!("{}: {}", error.code, error.message));
            }
            if response.kind != response_kind {
                return Err(format!(
                    "daemon returned {:?}; expected {:?}",
                    response.kind, response_kind
                ));
            }
            return terminal_ipc::decode_body(&response.body).map_err(|error| error.to_string());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            client.cancel(request_id);
            return Err(format!(
                "timed out waiting for {:?} during SessionHub setup",
                response_kind
            ));
        }
        match commands.recv_timeout(remaining) {
            None => {
                client.cancel(request_id);
                return Err(format!(
                    "timed out waiting for {:?} during SessionHub setup",
                    response_kind
                ));
            }
            Some(HubMessage::TransportReady) => {}
            Some(HubMessage::Shutdown) => {
                client.cancel(request_id);
                return Err("SessionHub stopped during setup".to_owned());
            }
            Some(HubMessage::Command(_) | HubMessage::UiUpdateDrained) => {}
        }
    }
}

struct HubState {
    client: MultiplexedClient,
    bindings: BindingRegistry,
    binding: BindingState,
    requests: HashMap<RequestId, RequestContext>,
    updates: SyncSender<WorkerUpdate>,
    ui_wake_sender: futures_mpsc::Sender<()>,
    sync_enabled: bool,
    legacy_mode: bool,
    counters: BenchmarkCounters,
    pending_disconnect: bool,
}

impl HubState {
    fn run(&mut self, commands: Arc<HubInbox>) {
        let mut quit = false;
        while !quit {
            let message = if self.legacy_mode {
                let timeout = self
                    .binding
                    .next_legacy_poll
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(IPC_IDLE_POLL_INTERVAL);
                match commands.recv_timeout(timeout) {
                    Some(message) => Some(message),
                    None => {
                        self.legacy_tick();
                        None
                    }
                }
            } else {
                Some(commands.recv())
            };

            if let Some(message) = message {
                quit = self.handle_message(message);
            }
            if self.pending_disconnect {
                quit = true;
            }
        }
        self.shutdown_transport();
    }

    fn handle_message(&mut self, message: HubMessage) -> bool {
        match message {
            HubMessage::Command(command) => self.handle_command(command),
            HubMessage::TransportReady => self.process_transport(),
            HubMessage::UiUpdateDrained => {
                self.try_publish_pending_update();
                false
            }
            HubMessage::Shutdown => true,
        }
    }

    fn handle_command(&mut self, command: WorkerCommand) -> bool {
        match command {
            WorkerCommand::Acknowledge(revision) => self.acknowledge(revision),
            WorkerCommand::RequestSnapshot => {
                self.binding.force_snapshot = true;
                self.start_sync_if_possible();
            }
            WorkerCommand::Text(text) => self.submit_input(
                MessageKind::TextInputRequest,
                MessageKind::TextInputResponse,
                &TextInputRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    text,
                },
            ),
            WorkerCommand::Key(input) => self.submit_input(
                MessageKind::KeyInputRequest,
                MessageKind::KeyInputResponse,
                &KeyInputRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    input,
                },
            ),
            WorkerCommand::Paste(text) => self.submit_input(
                MessageKind::PasteRequest,
                MessageKind::PasteResponse,
                &PasteRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    text,
                },
            ),
            WorkerCommand::Focus(focused) => self.submit_input(
                MessageKind::FocusChangedRequest,
                MessageKind::FocusChangedResponse,
                &FocusChangedRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    focused,
                },
            ),
            WorkerCommand::Mouse(input) => self.submit_input(
                MessageKind::MouseInputRequest,
                MessageKind::MouseInputResponse,
                &MouseInputRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    input,
                },
            ),
            WorkerCommand::Resize(size) => self.submit_input(
                MessageKind::ResizeRequest,
                MessageKind::ResizeResponse,
                &terminal_core::ResizeRequest {
                    session_id: self.binding.identity.session_id,
                    attachment_id: self.binding.identity.attachment_id,
                    size,
                },
            ),
        }
        false
    }

    fn submit_input<T: serde::Serialize>(
        &mut self,
        request_kind: MessageKind,
        expected_response: MessageKind,
        request: &T,
    ) {
        let context = RequestContext {
            identity: self.binding.identity,
            operation: RequestOperation::Input,
            expected_response,
        };
        if self.submit(request_kind, request, context).is_err() {
            self.publish_error("daemon input request could not be submitted".to_owned());
        }
    }

    fn submit<T: serde::Serialize>(
        &mut self,
        kind: MessageKind,
        body: &T,
        context: RequestContext,
    ) -> Result<RequestId, TransportError> {
        let request_id = self.client.submit(kind, body)?;
        self.requests.insert(request_id, context);
        Ok(request_id)
    }

    fn start_sync_if_possible(&mut self) {
        if !self.sync_enabled || !self.binding.can_start_sync() {
            return;
        }
        if self
            .binding
            .next_legacy_poll
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        if !self.binding.force_snapshot
            && self.binding.newest_desired_revision <= self.binding.applied_revision
            && !self.legacy_mode
        {
            return;
        }
        if self.binding.force_snapshot {
            let request = SnapshotRequest {
                session_id: self.binding.identity.session_id,
                attachment_id: self.binding.identity.attachment_id,
            };
            let context = RequestContext {
                identity: self.binding.identity,
                operation: RequestOperation::Snapshot,
                expected_response: MessageKind::SnapshotResponse,
            };
            match self.submit(MessageKind::SnapshotRequest, &request, context) {
                Ok(request_id) => self.binding.sync_in_flight = Some(request_id),
                Err(error) => self.publish_error(format!("snapshot request failed: {error}")),
            }
            self.binding.force_snapshot = false;
        } else {
            let request = RequestDeltasRequest {
                session_id: self.binding.identity.session_id,
                attachment_id: self.binding.identity.attachment_id,
                from_revision: self.binding.applied_revision,
            };
            let context = RequestContext {
                identity: self.binding.identity,
                operation: RequestOperation::Deltas,
                expected_response: MessageKind::RequestDeltasResponse,
            };
            match self.submit(MessageKind::RequestDeltasRequest, &request, context) {
                Ok(request_id) => {
                    self.binding.sync_in_flight = Some(request_id);
                    self.counters.ipc_delta_request();
                }
                Err(error) => self.publish_error(format!("delta request failed: {error}")),
            }
        }
    }

    fn legacy_tick(&mut self) {
        self.counters.legacy_polling_tick();
        self.binding.next_legacy_poll = Some(Instant::now());
        self.start_sync_if_possible();
        self.binding.next_legacy_poll = Some(Instant::now() + IPC_IDLE_POLL_INTERVAL);
    }

    fn process_transport(&mut self) -> bool {
        let TransportBatch {
            responses,
            events,
            disconnected,
        } = self.client.drain();
        for event in events {
            match event {
                InboundEvent::RenderReady(RenderReadyEvent {
                    session_id,
                    revision,
                }) if session_id == self.binding.identity.session_id => {
                    self.binding.observe_revision(revision);
                    self.start_sync_if_possible();
                }
                InboundEvent::RenderReady(_) => {}
                InboundEvent::Ordered { kind, body } => {
                    if let Err(error) = self.handle_ordered_event(kind, &body) {
                        self.publish_error(error);
                    }
                }
            }
        }
        for response in responses {
            self.handle_response(response.request_id, response.kind, &response.body);
        }
        if let Some(error) = disconnected {
            self.publish_disconnected(error.to_string());
            return true;
        }
        false
    }

    fn handle_ordered_event(&mut self, kind: MessageKind, body: &[u8]) -> Result<(), String> {
        match kind {
            MessageKind::TitleChangedEvent => {
                let event: terminal_core::TitleChangedEvent =
                    terminal_ipc::decode_body(body).map_err(|error| error.to_string())?;
                self.binding.observe_revision(event.revision);
            }
            MessageKind::ChildExitedEvent => {
                let event: terminal_core::ChildExitedEvent =
                    terminal_ipc::decode_body(body).map_err(|error| error.to_string())?;
                self.binding.observe_revision(event.revision);
            }
            MessageKind::BellEvent => {
                let event: terminal_core::BellEvent =
                    terminal_ipc::decode_body(body).map_err(|error| error.to_string())?;
                self.binding.observe_revision(event.revision);
            }
            MessageKind::RenderDeltaEvent => {
                // Kind 53 remains a compatibility event. It is a wake hint only
                // here; the journal response remains authoritative.
            }
            _ => return Err(format!("unexpected ordered daemon event {kind:?}")),
        }
        self.start_sync_if_possible();
        Ok(())
    }

    fn handle_response(&mut self, request_id: RequestId, kind: MessageKind, body: &[u8]) {
        let Some(context) = self.requests.remove(&request_id) else {
            return;
        };
        if !self.bindings.matches(context.identity)
            || !context.identity.matches(self.binding.identity)
        {
            return;
        }
        if kind == MessageKind::Error {
            let message = terminal_ipc::decode_body::<terminal_core::ErrorResponse>(body)
                .map(|error| format!("{}: {}", error.code, error.message))
                .unwrap_or_else(|error| error.to_string());
            if self.binding.sync_in_flight == Some(request_id) {
                self.binding.sync_in_flight = None;
            }
            self.publish_error(message);
            return;
        }
        if kind != context.expected_response {
            let error = format!(
                "daemon returned {kind:?}; expected {:?}",
                context.expected_response
            );
            if self.binding.sync_in_flight == Some(request_id) {
                self.binding.sync_in_flight = None;
            }
            self.publish_disconnected(error);
            return;
        }
        match context.operation {
            RequestOperation::Input => {
                if let Err(error) = validate_input_response(context.expected_response, body) {
                    self.publish_error(error.to_string());
                }
            }
            RequestOperation::Snapshot => {
                self.binding.sync_in_flight = None;
                match terminal_ipc::decode_body::<SnapshotResponse>(body) {
                    Ok(response) => self.publish_update(
                        WorkerUpdate::Snapshot(response.snapshot.clone()),
                        response.snapshot.revision,
                    ),
                    Err(error) => self.publish_error(error.to_string()),
                }
            }
            RequestOperation::Deltas => {
                self.binding.sync_in_flight = None;
                self.counters.ipc_delta_response();
                match terminal_ipc::decode_body::<DeltaSyncResponse>(body) {
                    Ok(DeltaSyncResponse::Deltas {
                        deltas,
                        current_revision,
                    }) => {
                        let target = deltas
                            .last()
                            .map(|delta| delta.new_revision)
                            .unwrap_or(current_revision);
                        self.binding.observe_revision(current_revision);
                        if target > self.binding.applied_revision {
                            self.publish_update(
                                WorkerUpdate::Deltas {
                                    deltas,
                                    current_revision,
                                },
                                target,
                            );
                        } else {
                            self.start_sync_if_possible();
                        }
                    }
                    Ok(DeltaSyncResponse::SnapshotRequired { current_revision }) => {
                        self.binding.observe_revision(current_revision);
                        self.binding.force_snapshot = true;
                        self.start_sync_if_possible();
                    }
                    Err(error) => self.publish_error(error.to_string()),
                }
            }
        }
    }

    fn publish_update(&mut self, update: WorkerUpdate, target_revision: Revision) {
        match self.updates.try_send(update) {
            Ok(()) => {
                self.binding.awaiting_ui_ack = Some(target_revision);
                self.counters.ipc_ui_notification();
                if let Err(error) = self.ui_wake_sender.try_send(())
                    && error.is_disconnected()
                {
                    self.pending_disconnect = true;
                }
            }
            Err(TrySendError::Full(update)) => {
                self.binding.pending_update = Some(update);
            }
            Err(TrySendError::Disconnected(_)) => {
                self.pending_disconnect = true;
            }
        }
    }

    fn try_publish_pending_update(&mut self) {
        let Some(update) = self.binding.pending_update.take() else {
            return;
        };
        let target_revision = match &update {
            WorkerUpdate::Snapshot(snapshot) => snapshot.revision,
            WorkerUpdate::Deltas {
                deltas,
                current_revision,
            } => deltas
                .last()
                .map(|delta| delta.new_revision)
                .unwrap_or(*current_revision),
            WorkerUpdate::Error(_) | WorkerUpdate::Disconnected(_) => self.binding.applied_revision,
        };
        self.publish_update(update, target_revision);
    }

    fn acknowledge(&mut self, revision: Revision) {
        if self.binding.acknowledge_ui(revision) {
            self.start_sync_if_possible();
        }
    }

    fn publish_error(&mut self, error: String) {
        if self.updates.try_send(WorkerUpdate::Error(error)).is_err() {
            self.pending_disconnect = true;
        } else {
            self.counters.ipc_ui_notification();
            if let Err(error) = self.ui_wake_sender.try_send(())
                && error.is_disconnected()
            {
                self.pending_disconnect = true;
            }
        }
    }

    fn publish_disconnected(&mut self, error: String) {
        if self
            .updates
            .try_send(WorkerUpdate::Disconnected(error))
            .is_ok()
        {
            let _ = self.ui_wake_sender.try_send(());
        }
        self.pending_disconnect = true;
    }

    fn shutdown_transport(&mut self) {
        let release = terminal_core::ReleaseControlRequest {
            session_id: self.binding.identity.session_id,
            attachment_id: self.binding.identity.attachment_id,
        };
        let detach = terminal_core::DetachSessionRequest {
            session_id: self.binding.identity.session_id,
            attachment_id: self.binding.identity.attachment_id,
        };
        let _ = self
            .client
            .submit(MessageKind::ReleaseControlRequest, &release);
        let _ = self
            .client
            .submit(MessageKind::DetachSessionRequest, &detach);
        self.client.shutdown();
    }
}

fn validate_input_response(kind: MessageKind, body: &[u8]) -> Result<(), String> {
    let result = match kind {
        MessageKind::TextInputResponse => {
            terminal_ipc::decode_body::<terminal_core::TextInputResponse>(body).map(|_| ())
        }
        MessageKind::ResizeResponse => {
            terminal_ipc::decode_body::<terminal_core::ResizeResponse>(body).map(|_| ())
        }
        MessageKind::KeyInputResponse
        | MessageKind::PasteResponse
        | MessageKind::FocusChangedResponse
        | MessageKind::MouseInputResponse => {
            terminal_ipc::decode_body::<terminal_core::InputDispatchResponse>(body).map(|_| ())
        }
        _ => return Err(format!("unexpected input response kind {kind:?}")),
    };
    result.map_err(|error| format!("{kind:?}: {error}"))
}

fn command_name(command: &WorkerCommand) -> &'static str {
    match command {
        WorkerCommand::Acknowledge(_) => "acknowledge",
        WorkerCommand::RequestSnapshot => "request_snapshot",
        WorkerCommand::Text(_) => "text",
        WorkerCommand::Key(_) => "key",
        WorkerCommand::Paste(_) => "paste",
        WorkerCommand::Focus(_) => "focus",
        WorkerCommand::Mouse(input) => match input.kind {
            terminal_core::MouseEventKind::Move => "mouse_move",
            terminal_core::MouseEventKind::Press => "mouse_press",
            terminal_core::MouseEventKind::Release => "mouse_release",
            terminal_core::MouseEventKind::WheelUp => "mouse_wheel_up",
            terminal_core::MouseEventKind::WheelDown => "mouse_wheel_down",
        },
        WorkerCommand::Resize(_) => "resize",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Shutdown;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Instant;

    #[test]
    fn hub_processes_commands_while_a_response_is_outstanding() {
        static NEXT_SOCKET: AtomicU64 = AtomicU64::new(2000);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "termstead-hub-{}-{}.sock",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("test socket binds");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("hub connects");
            let hello = terminal_ipc::read_frame(&mut stream).expect("client hello arrives");
            terminal_ipc::write_message(
                &mut stream,
                MessageKind::DaemonHello,
                hello.header.request_id,
                &terminal_core::DaemonHello {
                    protocol_minor: terminal_ipc::PROTOCOL_MINOR,
                    daemon_version: "test-daemon".to_owned(),
                    minimum_client_minor: terminal_ipc::MIN_PROTOCOL_MINOR,
                    capabilities: terminal_ipc::CAPABILITIES_V2,
                },
            )
            .expect("daemon hello is written");

            let first = terminal_ipc::read_frame(&mut stream).expect("first command arrives");
            let second = terminal_ipc::read_frame(&mut stream).expect("second command arrives");
            assert!(
                [first.header.message_kind, second.header.message_kind]
                    .contains(&(MessageKind::TextInputRequest as u16))
            );
            assert!(
                [first.header.message_kind, second.header.message_kind]
                    .contains(&(MessageKind::ResizeRequest as u16))
            );
            let _ = stream.shutdown(Shutdown::Both);
        });

        let (wake_sender, _wake_receiver) = std::sync::mpsc::sync_channel(8);
        let client = MultiplexedClient::connect(&path, IPC_IO_TIMEOUT, wake_sender)
            .expect("multiplexed client connects");
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([9; 16]),
            attachment_id: terminal_core::AttachmentId(14),
            generation: 1,
        };
        let mut bindings = BindingRegistry::default();
        bindings
            .register_editable(identity)
            .expect("binding is unique");
        let (updates, _update_receiver) = mpsc::sync_channel(1);
        let (ui_wake_sender, _ui_wake_receiver) = futures_mpsc::channel(1);
        let mut hub = HubState {
            client,
            bindings,
            binding: BindingState::new(identity, Revision(1), false),
            requests: HashMap::new(),
            updates,
            ui_wake_sender,
            sync_enabled: true,
            legacy_mode: false,
            counters: BenchmarkCounters::default(),
            pending_disconnect: false,
        };

        let started = Instant::now();
        assert!(!hub.handle_command(WorkerCommand::Text("input while waiting".to_owned())));
        assert!(!hub.handle_command(WorkerCommand::Resize(GridSize::default())));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "command handling waited for a response: {:?}",
            started.elapsed()
        );
        assert_eq!(hub.requests.len(), 2);

        drop(hub);
        server.join().expect("fake daemon exits cleanly");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn transport_wake_is_not_displaced_by_a_full_command_queue() {
        let inbox = Arc::new(HubInbox::new(1));
        inbox
            .try_send_command(WorkerCommand::Text("queued".to_owned()))
            .expect("command queue accepts its bounded item");

        HubWake(Arc::clone(&inbox))
            .try_wake()
            .expect("transport wake has a reserved edge-triggered slot");

        assert!(matches!(inbox.recv(), HubMessage::TransportReady));
        assert!(
            matches!(inbox.recv(), HubMessage::Command(WorkerCommand::Text(text)) if text == "queued")
        );
    }

    #[test]
    fn ui_ack_backpressure_keeps_one_update_and_newest_desired_revision() {
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([1; 16]),
            attachment_id: terminal_core::AttachmentId(7),
            generation: 1,
        };
        let mut binding = BindingState::new(identity, Revision(1), false);
        binding.awaiting_ui_ack = Some(Revision(2));

        for revision in 3..=100 {
            binding.observe_revision(Revision(revision));
            assert!(binding.pending_update.is_none());
            assert_eq!(binding.awaiting_ui_ack, Some(Revision(2)));
            assert!(!binding.can_start_sync());
        }

        assert_eq!(binding.newest_desired_revision, Revision(100));
        assert!(binding.acknowledge_ui(Revision(2)));
        assert_eq!(binding.applied_revision, Revision(2));
        assert!(binding.awaiting_ui_ack.is_none());
        assert!(binding.can_start_sync());
        assert_eq!(binding.newest_desired_revision, Revision(100));
    }

    #[test]
    fn stale_completion_identity_is_rejected_after_rebind_generation_changes() {
        let old = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([2; 16]),
            attachment_id: terminal_core::AttachmentId(8),
            generation: 1,
        };
        let rebound = BindingIdentity {
            generation: 2,
            ..old
        };

        assert!(old.matches(old));
        assert!(!old.matches(rebound));
    }

    #[test]
    fn binding_registry_rejects_duplicate_session_and_pane_bindings() {
        let first = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([4; 16]),
            attachment_id: terminal_core::AttachmentId(10),
            generation: 1,
        };
        let mut registry = BindingRegistry::default();
        registry.register_editable(first).unwrap();

        let duplicate_session = BindingIdentity {
            pane_id: PaneId::new(),
            attachment_id: terminal_core::AttachmentId(11),
            ..first
        };
        assert_eq!(
            registry.register_editable(duplicate_session),
            Err(BindingRegistrationError::SessionAlreadyBound(
                first.session_id
            ))
        );

        let duplicate_pane = BindingIdentity {
            session_id: SessionId([5; 16]),
            attachment_id: terminal_core::AttachmentId(12),
            ..first
        };
        assert_eq!(
            registry.register_editable(duplicate_pane),
            Err(BindingRegistrationError::PaneAlreadyBound(first.pane_id))
        );
    }

    #[test]
    fn revision_arriving_during_sync_is_retained_for_one_follow_up() {
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([6; 16]),
            attachment_id: terminal_core::AttachmentId(13),
            generation: 1,
        };
        let mut binding = BindingState::new(identity, Revision(10), false);
        binding.sync_in_flight = Some(RequestId(1));
        binding.observe_revision(Revision(12));
        binding.observe_revision(Revision(11));

        assert_eq!(binding.newest_desired_revision, Revision(12));
        assert!(!binding.can_start_sync());
        binding.sync_in_flight = None;
        assert!(binding.can_start_sync());
        assert!(binding.newest_desired_revision > binding.applied_revision);
    }

    #[test]
    fn event_mode_has_no_compatibility_deadline() {
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([3; 16]),
            attachment_id: terminal_core::AttachmentId(9),
            generation: 1,
        };
        assert!(
            BindingState::new(identity, Revision(4), false)
                .next_legacy_poll
                .is_none()
        );
        assert!(
            BindingState::new(identity, Revision(4), true)
                .next_legacy_poll
                .is_some()
        );
    }

    #[test]
    fn input_response_validation_preserves_each_wire_response_shape() {
        let unit = terminal_ipc::encode_body(&terminal_core::TextInputResponse).unwrap();
        let resize = terminal_ipc::encode_body(&terminal_core::ResizeResponse).unwrap();
        let dispatched =
            terminal_ipc::encode_body(&terminal_core::InputDispatchResponse { forwarded: true })
                .unwrap();

        assert!(validate_input_response(MessageKind::TextInputResponse, &unit).is_ok());
        assert!(validate_input_response(MessageKind::ResizeResponse, &resize).is_ok());
        assert!(validate_input_response(MessageKind::PasteResponse, &dispatched).is_ok());
        assert!(validate_input_response(MessageKind::PasteResponse, &unit).is_err());
    }
}
