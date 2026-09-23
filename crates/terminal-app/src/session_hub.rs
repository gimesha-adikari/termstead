use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures::channel::mpsc as futures_mpsc;
use terminal_core::{
    AcquireControlRequest, AcquireControlResponse, AttachSessionRequest, AttachSessionResponse,
    CreateSessionRequest, CreateSessionResponse, DeltaSyncResponse, FocusChangedRequest,
    FullSnapshot, GridSize, KeyInputRequest, ListSessionsRequest, ListSessionsResponse,
    MouseInputRequest, RenderReadyEvent, RequestDeltasRequest, Revision, SessionId,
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
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(5);

fn connect_with_bounded_startup(
    args: &AppArgs,
    socket: &Path,
    command_sender: &Arc<HubInbox>,
) -> Result<MultiplexedClient, String> {
    let connect =
        || MultiplexedClient::connect(socket, IPC_IO_TIMEOUT, HubWake(Arc::clone(command_sender)));

    match connect() {
        Ok(client) => return Ok(client),
        Err(error) if args.socket.is_some() => {
            return Err(format!(
                "cannot connect to terminald at {}: {error}",
                socket.display()
            ));
        }
        Err(error) if socket.exists() => {
            return Err(format!(
                "terminald socket exists but is unavailable at {}: {error}",
                socket.display()
            ));
        }
        Err(_) => {}
    }

    let executable = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("terminald")))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            format!(
                "cannot locate terminald beside Termstead; start terminald first or pass --socket {}",
                socket.display()
            )
        })?;
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "cannot create terminald socket directory {}: {error}",
                parent.display()
            )
        })?;
    }
    let lock_path = socket.with_extension("startup.lock");
    let lock = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path);
    let owns_lock = match lock {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
        Err(error) => {
            return Err(format!(
                "cannot coordinate terminald startup for {}: {error}",
                socket.display()
            ));
        }
    };

    if owns_lock {
        let spawn_result = Command::new(&executable)
            .arg("--socket")
            .arg(socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Err(error) = spawn_result {
            let _ = std::fs::remove_file(&lock_path);
            return Err(format!("failed to start terminald: {error}"));
        }
    }

    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    loop {
        let last_error = match connect() {
            Ok(client) => {
                if owns_lock {
                    let _ = std::fs::remove_file(&lock_path);
                }
                return Ok(client);
            }
            Err(error) => error.to_string(),
        };
        if Instant::now() >= deadline {
            if owns_lock {
                let _ = std::fs::remove_file(&lock_path);
            }
            return Err(format!(
                "terminald did not become ready at {} within {:?}: {}",
                socket.display(),
                DAEMON_START_TIMEOUT,
                last_error
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[derive(Debug)]
enum HubMessage {
    Command(HubCommand),
    TransportReady,
    Shutdown,
    UiUpdateDrained,
}

#[derive(Debug)]
struct HubCommand {
    pane_id: Option<PaneId>,
    command: WorkerCommand,
}

const HUB_COMMAND_CAPACITY: usize = 256;

struct HubInbox {
    state: Mutex<HubInboxState>,
    wake: Condvar,
    not_full: Condvar,
}

struct HubInboxState {
    commands: VecDeque<HubCommand>,
    capacity: usize,
    transport_ready: bool,
    ui_update_drained: bool,
    shutdown: bool,
}

#[derive(Debug)]
enum HubSendError {
    Full(HubCommand),
    Closed(HubCommand),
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

    fn send_command(&self, command: HubCommand) -> Result<(), HubSendError> {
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

    fn try_send_command(&self, command: HubCommand) -> Result<(), HubSendError> {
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

    fn remove(&mut self, identity: BindingIdentity) -> bool {
        let removed_session = self
            .by_session
            .remove(&identity.session_id)
            .is_some_and(|current| current == identity);
        if removed_session {
            self.by_pane.remove(&identity.pane_id);
        }
        removed_session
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
    visible: bool,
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
            visible: true,
        }
    }

    fn can_start_sync(&self) -> bool {
        self.visible
            && self.sync_in_flight.is_none()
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequestOperation {
    Snapshot,
    InitialSnapshot,
    Deltas,
    Input,
    CreateSession,
    AttachSession,
    AcquireControl,
    Cleanup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GlobalOperation {
    ListSessions {
        generation: u64,
    },
    TerminateSession {
        session_id: SessionId,
        generation: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct GlobalRequestContext {
    operation: GlobalOperation,
    expected_response: MessageKind,
}

fn global_operation_generation(operation: GlobalOperation) -> u64 {
    match operation {
        GlobalOperation::ListSessions { generation }
        | GlobalOperation::TerminateSession { generation, .. } => generation,
    }
}

#[derive(Clone, Copy, Debug)]
struct RequestContext {
    pane_id: PaneId,
    identity: Option<BindingIdentity>,
    operation: RequestOperation,
    expected_response: MessageKind,
}

struct PendingCreate {
    generation: u64,
    session_id: Option<SessionId>,
    attachment_id: Option<terminal_core::AttachmentId>,
    cancelled: bool,
    visible: bool,
    control_acquired: bool,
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

    pub(super) fn send(&self, pane_id: PaneId, command: WorkerCommand) -> bool {
        if self.disabled {
            return true;
        }
        let is_mouse_move = matches!(
            &command,
            WorkerCommand::Mouse(input) if input.kind == terminal_core::MouseEventKind::Move
        );
        let command_name = command_name(&command);
        let command = HubCommand {
            pane_id: Some(pane_id),
            command,
        };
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
            Err(HubSendError::Closed(_command)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=hub_disconnected",
                    command_name
                );
                false
            }
            Err(HubSendError::Full(_command)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=command_queue_full",
                    command_name
                );
                false
            }
        }
    }

    pub(super) fn send_global(&self, command: WorkerCommand) -> bool {
        if self.disabled {
            return true;
        }
        let command_name = command_name(&command);
        match self.commands.send_command(HubCommand {
            pane_id: None,
            command,
        }) {
            Ok(()) => true,
            Err(HubSendError::Closed(_)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=hub_disconnected",
                    command_name
                );
                false
            }
            Err(HubSendError::Full(_)) => {
                eprintln!(
                    "TERMSTEAD_IPC_COMMAND_DROPPED kind={} reason=command_queue_full",
                    command_name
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
    let mut client = connect_with_bounded_startup(args, &socket, &command_sender)?;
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
    counters.for_pane(pane_id).snapshot_request();

    let render_ready_supported = client.render_ready_supported();
    let legacy_mode = sync_enabled && !render_ready_supported;
    eprintln!(
        "TERMSTEAD_SESSION_HUB mode={} protocol_minor={} render_ready_supported={} session_lifecycle_supported={} sync_enabled={}",
        if legacy_mode { "legacy" } else { "event" },
        client.negotiated_protocol_minor(),
        render_ready_supported,
        client.session_lifecycle_supported(),
        sync_enabled,
    );
    let mut hub = HubState {
        client,
        bindings,
        binding_states: HashMap::from([(
            pane_id,
            BindingState::new(identity, snapshot.snapshot.revision, legacy_mode),
        )]),
        pending_creates: HashMap::new(),
        pending_unbound_updates: HashMap::new(),
        requests: HashMap::new(),
        global_requests: HashMap::new(),
        pending_discovery_generation: None,
        pending_global_update: None,
        updates,
        ui_wake_sender,
        sync_enabled,
        legacy_mode,
        counters,
        pending_disconnect: false,
    };
    for event in initial_events {
        if let InboundEvent::RenderReady(event) = event
            && event.session_id == identity.session_id
        {
            hub.binding_states
                .get_mut(&pane_id)
                .expect("initial binding exists")
                .observe_revision(event.revision);
        }
    }
    hub.start_sync_if_possible(pane_id);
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
    binding_states: HashMap<PaneId, BindingState>,
    pending_creates: HashMap<PaneId, PendingCreate>,
    pending_unbound_updates: HashMap<PaneId, WorkerUpdate>,
    requests: HashMap<RequestId, RequestContext>,
    global_requests: HashMap<RequestId, GlobalRequestContext>,
    pending_discovery_generation: Option<u64>,
    pending_global_update: Option<WorkerUpdate>,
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
                    .binding_states
                    .values()
                    .filter_map(|binding| binding.next_legacy_poll)
                    .min()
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

    fn handle_command(&mut self, command: HubCommand) -> bool {
        let HubCommand { pane_id, command } = command;
        match command {
            WorkerCommand::ListSessions { generation } => {
                self.request_list_sessions(generation);
            }
            WorkerCommand::TerminateSession {
                session_id,
                generation,
            } => self.request_terminate_session(session_id, generation),
            WorkerCommand::AttachSession(session_id) => {
                if let Some(pane_id) = pane_id {
                    self.start_attach_existing(pane_id, session_id);
                }
            }
            command => {
                let Some(pane_id) = pane_id else {
                    self.publish_global_failure(
                        0,
                        None,
                        "pane-bound command had no pane".to_owned(),
                    );
                    return false;
                };
                match command {
                    WorkerCommand::Acknowledge(revision) => self.acknowledge(pane_id, revision),
                    WorkerCommand::RequestSnapshot => {
                        if let Some(binding) = self.binding_states.get_mut(&pane_id) {
                            binding.force_snapshot = true;
                        }
                        self.start_sync_if_possible(pane_id);
                    }
                    WorkerCommand::CreateSession => self.start_create(pane_id),
                    WorkerCommand::CloseBinding => self.close_binding(pane_id),
                    WorkerCommand::SetVisible(visible) => self.set_visible(pane_id, visible),
                    WorkerCommand::Text(text) => self.submit_input(
                        pane_id,
                        MessageKind::TextInputRequest,
                        MessageKind::TextInputResponse,
                        &TextInputRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            text,
                        },
                    ),
                    WorkerCommand::Key(input) => self.submit_input(
                        pane_id,
                        MessageKind::KeyInputRequest,
                        MessageKind::KeyInputResponse,
                        &KeyInputRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            input,
                        },
                    ),
                    WorkerCommand::Paste(text) => self.submit_input(
                        pane_id,
                        MessageKind::PasteRequest,
                        MessageKind::PasteResponse,
                        &terminal_core::PasteRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            text,
                        },
                    ),
                    WorkerCommand::Focus(focused) => self.submit_input(
                        pane_id,
                        MessageKind::FocusChangedRequest,
                        MessageKind::FocusChangedResponse,
                        &FocusChangedRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            focused,
                        },
                    ),
                    WorkerCommand::Mouse(input) => self.submit_input(
                        pane_id,
                        MessageKind::MouseInputRequest,
                        MessageKind::MouseInputResponse,
                        &MouseInputRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            input,
                        },
                    ),
                    WorkerCommand::Resize(size) => self.submit_input(
                        pane_id,
                        MessageKind::ResizeRequest,
                        MessageKind::ResizeResponse,
                        &terminal_core::ResizeRequest {
                            session_id: self.session_id(pane_id),
                            attachment_id: self.attachment_id(pane_id),
                            size,
                        },
                    ),
                    WorkerCommand::ListSessions { .. }
                    | WorkerCommand::AttachSession(_)
                    | WorkerCommand::TerminateSession { .. } => unreachable!(),
                }
            }
        }
        false
    }

    fn session_id(&self, pane_id: PaneId) -> SessionId {
        self.binding_states
            .get(&pane_id)
            .map(|binding| binding.identity.session_id)
            .unwrap_or_default()
    }

    fn attachment_id(&self, pane_id: PaneId) -> terminal_core::AttachmentId {
        self.binding_states
            .get(&pane_id)
            .map(|binding| binding.identity.attachment_id)
            .unwrap_or(terminal_core::AttachmentId(0))
    }

    fn submit_input<T: serde::Serialize>(
        &mut self,
        pane_id: PaneId,
        request_kind: MessageKind,
        expected_response: MessageKind,
        request: &T,
    ) {
        let Some(identity) = self
            .binding_states
            .get(&pane_id)
            .map(|binding| binding.identity)
        else {
            return;
        };
        let context = RequestContext {
            pane_id,
            identity: Some(identity),
            operation: RequestOperation::Input,
            expected_response,
        };
        match self.submit(request_kind, request, context) {
            Ok(request_id) => {
                if self.counters.is_enabled() && request_kind == MessageKind::PasteRequest {
                    eprintln!(
                        "TERMSTEAD_PASTEREQUEST_TARGET request={request_id:?} pane_id={pane_id:?} session={} attachment={}",
                        identity.session_id, identity.attachment_id.0,
                    );
                }
            }
            Err(error) => self.publish_error(
                pane_id,
                format!("daemon input request could not be submitted: {error}"),
            ),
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

    fn start_create(&mut self, pane_id: PaneId) {
        if self.binding_states.contains_key(&pane_id) || self.pending_creates.contains_key(&pane_id)
        {
            return;
        }
        self.pending_creates.insert(
            pane_id,
            PendingCreate {
                generation: 1,
                session_id: None,
                attachment_id: None,
                cancelled: false,
                visible: false,
                control_acquired: false,
            },
        );
        let request = CreateSessionRequest {
            cwd: None,
            shell: None,
            argv: Vec::new(),
            size: GridSize::default(),
        };
        let context = RequestContext {
            pane_id,
            identity: None,
            operation: RequestOperation::CreateSession,
            expected_response: MessageKind::CreateSessionResponse,
        };
        if let Err(error) = self.submit(MessageKind::CreateSessionRequest, &request, context) {
            self.fail_pending_create(
                pane_id,
                format!("failed to create terminal session: {error}"),
            );
        }
    }

    fn start_attach_existing(&mut self, pane_id: PaneId, session_id: SessionId) {
        if self.binding_states.contains_key(&pane_id)
            || self.pending_creates.contains_key(&pane_id)
            || self.bindings.by_session.contains_key(&session_id)
        {
            self.publish_unbound_update(WorkerUpdate::BindingFailed {
                pane_id,
                error: "session is already attached in this window".to_owned(),
            });
            return;
        }
        self.pending_creates.insert(
            pane_id,
            PendingCreate {
                generation: 1,
                session_id: Some(session_id),
                attachment_id: None,
                cancelled: false,
                visible: true,
                control_acquired: false,
            },
        );
        let context = RequestContext {
            pane_id,
            identity: None,
            operation: RequestOperation::AttachSession,
            expected_response: MessageKind::AttachSessionResponse,
        };
        if let Err(error) = self.submit(
            MessageKind::AttachSessionRequest,
            &AttachSessionRequest { session_id },
            context,
        ) {
            self.fail_pending_create(pane_id, error.to_string());
        }
    }

    fn request_list_sessions(&mut self, generation: u64) {
        if self
            .global_requests
            .values()
            .any(|context| matches!(context.operation, GlobalOperation::ListSessions { .. }))
        {
            self.pending_discovery_generation = Some(
                self.pending_discovery_generation
                    .unwrap_or_default()
                    .max(generation),
            );
            return;
        }
        let context = GlobalRequestContext {
            operation: GlobalOperation::ListSessions { generation },
            expected_response: MessageKind::ListSessionsResponse,
        };
        match self.submit_global(
            MessageKind::ListSessionsRequest,
            &ListSessionsRequest,
            context,
        ) {
            Ok(_) => {}
            Err(error) => self.publish_global_failure(generation, None, error.to_string()),
        }
    }

    fn request_terminate_session(&mut self, session_id: SessionId, generation: u64) {
        if !self.client.session_lifecycle_supported() {
            self.publish_global_failure(
                generation,
                Some(session_id),
                "terminald does not support confirmed session termination".to_owned(),
            );
            return;
        }
        let context = GlobalRequestContext {
            operation: GlobalOperation::TerminateSession {
                session_id,
                generation,
            },
            expected_response: MessageKind::TerminateSessionResponse,
        };
        if let Err(error) = self.submit_global(
            MessageKind::TerminateSessionRequest,
            &terminal_core::TerminateSessionRequest { session_id },
            context,
        ) {
            self.publish_global_failure(generation, Some(session_id), error.to_string());
        }
    }

    fn submit_global<T: serde::Serialize>(
        &mut self,
        kind: MessageKind,
        body: &T,
        context: GlobalRequestContext,
    ) -> Result<RequestId, TransportError> {
        let request_id = self.client.submit(kind, body)?;
        self.global_requests.insert(request_id, context);
        Ok(request_id)
    }

    fn set_visible(&mut self, pane_id: PaneId, visible: bool) {
        if let Some(pending) = self.pending_creates.get_mut(&pane_id) {
            pending.visible = visible;
        }
        if let Some(binding) = self.binding_states.get_mut(&pane_id) {
            if self.counters.is_enabled() {
                eprintln!(
                    "TERMSTEAD_TAB_VISIBILITY pane={:?} session={} visible={visible}",
                    pane_id, binding.identity.session_id
                );
            }
            binding.visible = visible;
            if !visible {
                if let Some(request_id) = binding.sync_in_flight.take() {
                    self.client.cancel(request_id);
                    self.requests.remove(&request_id);
                }
                binding.awaiting_ui_ack = None;
                binding.pending_update = None;
                binding.next_legacy_poll = None;
            } else if self.legacy_mode {
                binding.next_legacy_poll = Some(Instant::now());
            }
        }
        if visible {
            self.start_sync_if_possible(pane_id);
        }
    }

    fn close_binding(&mut self, pane_id: PaneId) {
        if let Some(pending) = self.pending_creates.get_mut(&pane_id) {
            pending.cancelled = true;
            return;
        }
        let Some(binding) = self.binding_states.remove(&pane_id) else {
            return;
        };
        if self.counters.is_enabled() {
            eprintln!(
                "TERMSTEAD_TAB_DETACH pane={:?} session={} attachment={:?}",
                pane_id, binding.identity.session_id, binding.identity.attachment_id
            );
        }
        let request_ids = self
            .requests
            .iter()
            .filter_map(|(request_id, context)| (context.pane_id == pane_id).then_some(*request_id))
            .collect::<Vec<_>>();
        for request_id in request_ids {
            self.client.cancel(request_id);
            self.requests.remove(&request_id);
        }
        self.bindings.remove(binding.identity);
        self.submit_cleanup(binding.identity, true);
    }

    fn submit_cleanup(&mut self, identity: BindingIdentity, release: bool) {
        if release {
            let request = terminal_core::ReleaseControlRequest {
                session_id: identity.session_id,
                attachment_id: identity.attachment_id,
            };
            let context = RequestContext {
                pane_id: identity.pane_id,
                identity: Some(identity),
                operation: RequestOperation::Cleanup,
                expected_response: MessageKind::ReleaseControlResponse,
            };
            let _ = self.submit(MessageKind::ReleaseControlRequest, &request, context);
        }
        let request = terminal_core::DetachSessionRequest {
            session_id: identity.session_id,
            attachment_id: identity.attachment_id,
        };
        let context = RequestContext {
            pane_id: identity.pane_id,
            identity: Some(identity),
            operation: RequestOperation::Cleanup,
            expected_response: MessageKind::DetachSessionResponse,
        };
        let _ = self.submit(MessageKind::DetachSessionRequest, &request, context);
    }

    fn start_sync_if_possible(&mut self, pane_id: PaneId) {
        if !self.sync_enabled {
            return;
        }
        let Some(binding) = self.binding_states.get(&pane_id) else {
            return;
        };
        if !binding.can_start_sync()
            || binding
                .next_legacy_poll
                .is_some_and(|deadline| Instant::now() < deadline)
            || (!binding.force_snapshot
                && binding.newest_desired_revision <= binding.applied_revision
                && !self.legacy_mode)
        {
            return;
        }
        let identity = binding.identity;
        let force_snapshot = binding.force_snapshot;
        let applied_revision = binding.applied_revision;
        if force_snapshot {
            let request = SnapshotRequest {
                session_id: identity.session_id,
                attachment_id: identity.attachment_id,
            };
            let context = RequestContext {
                pane_id,
                identity: Some(identity),
                operation: RequestOperation::Snapshot,
                expected_response: MessageKind::SnapshotResponse,
            };
            match self.submit(MessageKind::SnapshotRequest, &request, context) {
                Ok(request_id) => {
                    if let Some(binding) = self.binding_states.get_mut(&pane_id) {
                        binding.sync_in_flight = Some(request_id);
                        binding.force_snapshot = false;
                    }
                    self.counters.for_pane(pane_id).snapshot_request();
                    if self.counters.is_enabled() {
                        eprintln!(
                            "TERMSTEAD_TAB_SYNC pane={:?} session={} kind=snapshot from_revision={} request={:?}",
                            pane_id, identity.session_id, applied_revision.0, request_id
                        );
                    }
                }
                Err(error) => {
                    self.publish_error(pane_id, format!("snapshot request failed: {error}"))
                }
            }
        } else {
            let request = RequestDeltasRequest {
                session_id: identity.session_id,
                attachment_id: identity.attachment_id,
                from_revision: applied_revision,
            };
            let context = RequestContext {
                pane_id,
                identity: Some(identity),
                operation: RequestOperation::Deltas,
                expected_response: MessageKind::RequestDeltasResponse,
            };
            match self.submit(MessageKind::RequestDeltasRequest, &request, context) {
                Ok(request_id) => {
                    if let Some(binding) = self.binding_states.get_mut(&pane_id) {
                        binding.sync_in_flight = Some(request_id);
                    }
                    self.counters.for_pane(pane_id).ipc_delta_request();
                    if self.counters.is_enabled() {
                        eprintln!(
                            "TERMSTEAD_TAB_SYNC pane={:?} session={} kind=deltas from_revision={} request={:?}",
                            pane_id, identity.session_id, applied_revision.0, request_id
                        );
                    }
                }
                Err(error) => self.publish_error(pane_id, format!("delta request failed: {error}")),
            }
        }
    }

    fn legacy_tick(&mut self) {
        self.counters.legacy_polling_tick();
        let panes = self
            .binding_states
            .iter_mut()
            .filter_map(|(pane_id, binding)| {
                if binding.visible {
                    binding.next_legacy_poll = Some(Instant::now());
                    Some(*pane_id)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        for pane_id in panes {
            self.start_sync_if_possible(pane_id);
            if let Some(binding) = self.binding_states.get_mut(&pane_id) {
                binding.next_legacy_poll = Some(Instant::now() + IPC_IDLE_POLL_INTERVAL);
            }
        }
    }

    fn process_transport(&mut self) -> bool {
        let TransportBatch {
            responses,
            events,
            disconnected,
        } = self.client.drain();
        let mut sync_panes = Vec::new();
        for event in events {
            match event {
                InboundEvent::RenderReady(RenderReadyEvent {
                    session_id,
                    revision,
                }) => {
                    if let Some(identity) = self.bindings.by_session.get(&session_id).copied()
                        && let Some(binding) = self.binding_states.get_mut(&identity.pane_id)
                    {
                        binding.observe_revision(revision);
                        if binding.visible {
                            sync_panes.push(identity.pane_id);
                        }
                    }
                }
                InboundEvent::Ordered { kind, body } => {
                    if let Some(pane_id) = self.handle_ordered_event(kind, &body) {
                        sync_panes.push(pane_id);
                    }
                }
            }
        }
        for pane_id in sync_panes {
            self.start_sync_if_possible(pane_id);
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

    fn handle_ordered_event(&mut self, kind: MessageKind, body: &[u8]) -> Option<PaneId> {
        let (session_id, revision, title) = match kind {
            MessageKind::TitleChangedEvent => {
                let event: terminal_core::TitleChangedEvent =
                    terminal_ipc::decode_body(body).ok()?;
                (event.session_id, event.revision, Some(event.title))
            }
            MessageKind::ChildExitedEvent => {
                let event: terminal_core::ChildExitedEvent =
                    terminal_ipc::decode_body(body).ok()?;
                (event.session_id, event.revision, None)
            }
            MessageKind::BellEvent => {
                let event: terminal_core::BellEvent = terminal_ipc::decode_body(body).ok()?;
                (event.session_id, event.revision, None)
            }
            MessageKind::RenderDeltaEvent => return None,
            _ => return None,
        };
        let identity = self.bindings.by_session.get(&session_id).copied()?;
        let visible = self
            .binding_states
            .get_mut(&identity.pane_id)
            .map(|binding| {
                binding.observe_revision(revision);
                binding.visible
            })?;
        if let Some(title) = title {
            self.publish_update(
                identity.pane_id,
                WorkerUpdate::Title {
                    pane_id: identity.pane_id,
                    title,
                },
                None,
                true,
            );
        }
        visible.then_some(identity.pane_id)
    }

    fn handle_response(&mut self, request_id: RequestId, kind: MessageKind, body: &[u8]) {
        if let Some(context) = self.global_requests.remove(&request_id) {
            self.handle_global_response(context, kind, body);
            return;
        }
        let Some(context) = self.requests.remove(&request_id) else {
            return;
        };
        if context.operation == RequestOperation::Cleanup {
            return;
        }
        if let Some(identity) = context.identity
            && (!self.bindings.matches(identity)
                || self
                    .binding_states
                    .get(&context.pane_id)
                    .is_none_or(|binding| !binding.identity.matches(identity)))
        {
            return;
        }
        if kind == MessageKind::Error {
            let message = terminal_ipc::decode_body::<terminal_core::ErrorResponse>(body)
                .map(|error| format!("{}: {}", error.code, error.message))
                .unwrap_or_else(|error| error.to_string());
            self.handle_request_error(context, message);
            return;
        }
        if kind != context.expected_response {
            self.handle_request_error(
                context,
                format!(
                    "daemon returned {kind:?}; expected {:?}",
                    context.expected_response
                ),
            );
            return;
        }
        match context.operation {
            RequestOperation::CreateSession => {
                let response: CreateSessionResponse = match terminal_ipc::decode_body(body) {
                    Ok(response) => response,
                    Err(error) => {
                        self.fail_pending_create(context.pane_id, error.to_string());
                        return;
                    }
                };
                let Some(pending) = self.pending_creates.get_mut(&context.pane_id) else {
                    return;
                };
                pending.session_id = Some(response.session_id);
                let request = AttachSessionRequest {
                    session_id: response.session_id,
                };
                let attach_context = RequestContext {
                    pane_id: context.pane_id,
                    identity: None,
                    operation: RequestOperation::AttachSession,
                    expected_response: MessageKind::AttachSessionResponse,
                };
                if let Err(error) =
                    self.submit(MessageKind::AttachSessionRequest, &request, attach_context)
                {
                    self.fail_pending_create(context.pane_id, error.to_string());
                }
            }
            RequestOperation::AttachSession => {
                let response: AttachSessionResponse = match terminal_ipc::decode_body(body) {
                    Ok(response) => response,
                    Err(error) => {
                        self.fail_pending_create(context.pane_id, error.to_string());
                        return;
                    }
                };
                let requested_session = self
                    .pending_creates
                    .get(&context.pane_id)
                    .and_then(|pending| pending.session_id);
                if requested_session != Some(response.session_id) {
                    let identity = BindingIdentity {
                        pane_id: context.pane_id,
                        session_id: response.session_id,
                        attachment_id: response.attachment_id,
                        generation: self
                            .pending_creates
                            .get(&context.pane_id)
                            .map_or(1, |pending| pending.generation),
                    };
                    self.submit_cleanup(identity, false);
                    self.fail_pending_create(
                        context.pane_id,
                        "daemon returned an attachment for an unexpected session".to_owned(),
                    );
                    return;
                }
                let cancelled = self
                    .pending_creates
                    .get(&context.pane_id)
                    .is_none_or(|pending| pending.cancelled);
                if cancelled {
                    self.submit_pending_detach(context.pane_id, response.attachment_id, false);
                    self.pending_creates.remove(&context.pane_id);
                    return;
                }
                if let Some(pending) = self.pending_creates.get_mut(&context.pane_id) {
                    pending.attachment_id = Some(response.attachment_id);
                }
                let request = AcquireControlRequest {
                    session_id: response.session_id,
                    attachment_id: response.attachment_id,
                };
                let acquire_context = RequestContext {
                    pane_id: context.pane_id,
                    identity: None,
                    operation: RequestOperation::AcquireControl,
                    expected_response: MessageKind::AcquireControlResponse,
                };
                if let Err(error) = self.submit(
                    MessageKind::AcquireControlRequest,
                    &request,
                    acquire_context,
                ) {
                    self.fail_pending_create(context.pane_id, error.to_string());
                }
            }
            RequestOperation::AcquireControl => {
                let response: AcquireControlResponse = match terminal_ipc::decode_body(body) {
                    Ok(response) => response,
                    Err(error) => {
                        self.fail_pending_create(context.pane_id, error.to_string());
                        return;
                    }
                };
                let Some(pending) = self.pending_creates.get(&context.pane_id) else {
                    return;
                };
                if pending.cancelled {
                    self.submit_pending_detach(context.pane_id, response.attachment_id, true);
                    self.pending_creates.remove(&context.pane_id);
                    return;
                }
                if pending.attachment_id != Some(response.attachment_id) {
                    let identity = BindingIdentity {
                        pane_id: context.pane_id,
                        session_id: pending
                            .session_id
                            .expect("attach response precedes acquire"),
                        attachment_id: response.attachment_id,
                        generation: pending.generation,
                    };
                    self.submit_cleanup(identity, false);
                    self.fail_pending_create(
                        context.pane_id,
                        "daemon returned control for an unexpected attachment".to_owned(),
                    );
                    return;
                }
                let identity = BindingIdentity {
                    pane_id: context.pane_id,
                    session_id: pending
                        .session_id
                        .expect("create response precedes acquire"),
                    attachment_id: response.attachment_id,
                    generation: pending.generation,
                };
                if let Err(error) = self.bindings.register_editable(identity) {
                    self.fail_pending_create(
                        context.pane_id,
                        format!("binding rejected: {error:?}"),
                    );
                    return;
                }
                let legacy_mode = self.legacy_mode;
                let visible = pending.visible;
                self.binding_states.insert(
                    context.pane_id,
                    BindingState {
                        visible,
                        ..BindingState::new(identity, Revision(0), legacy_mode)
                    },
                );
                if self.counters.is_enabled() {
                    eprintln!(
                        "TERMSTEAD_TAB_BINDING pane={:?} session={} attachment={:?} generation={} visible={visible}",
                        identity.pane_id,
                        identity.session_id,
                        identity.attachment_id,
                        identity.generation,
                    );
                }
                if let Some(pending) = self.pending_creates.get_mut(&context.pane_id) {
                    pending.control_acquired = true;
                }
                let request = SnapshotRequest {
                    session_id: identity.session_id,
                    attachment_id: identity.attachment_id,
                };
                let snapshot_context = RequestContext {
                    pane_id: context.pane_id,
                    identity: Some(identity),
                    operation: RequestOperation::InitialSnapshot,
                    expected_response: MessageKind::SnapshotResponse,
                };
                match self.submit(MessageKind::SnapshotRequest, &request, snapshot_context) {
                    Ok(_) => self.counters.for_pane(context.pane_id).snapshot_request(),
                    Err(error) => self.fail_pending_create(context.pane_id, error.to_string()),
                }
            }
            RequestOperation::InitialSnapshot => {
                let response: SnapshotResponse = match terminal_ipc::decode_body(body) {
                    Ok(response) => response,
                    Err(error) => {
                        self.fail_pending_create(context.pane_id, error.to_string());
                        return;
                    }
                };
                if self.pending_creates.remove(&context.pane_id).is_some() {
                    self.publish_update(
                        context.pane_id,
                        WorkerUpdate::BindingReady {
                            pane_id: context.pane_id,
                            snapshot: response.snapshot.clone(),
                        },
                        Some(response.snapshot.revision),
                        true,
                    );
                }
            }
            RequestOperation::Input => {
                if let Err(error) = validate_input_response(context.expected_response, body) {
                    self.publish_error(context.pane_id, error);
                }
            }
            RequestOperation::Snapshot => {
                self.finish_sync(context.pane_id, request_id);
                match terminal_ipc::decode_body::<SnapshotResponse>(body) {
                    Ok(response) => {
                        let visible = self
                            .binding_states
                            .get(&context.pane_id)
                            .is_some_and(|binding| binding.visible);
                        if visible {
                            self.publish_update(
                                context.pane_id,
                                WorkerUpdate::Snapshot {
                                    pane_id: context.pane_id,
                                    snapshot: response.snapshot.clone(),
                                },
                                Some(response.snapshot.revision),
                                false,
                            );
                        } else if let Some(binding) = self.binding_states.get_mut(&context.pane_id)
                        {
                            binding.observe_revision(response.snapshot.revision);
                        }
                    }
                    Err(error) => self.publish_error(context.pane_id, error.to_string()),
                }
            }
            RequestOperation::Deltas => {
                self.finish_sync(context.pane_id, request_id);
                self.counters.for_pane(context.pane_id).ipc_delta_response();
                match terminal_ipc::decode_body::<DeltaSyncResponse>(body) {
                    Ok(DeltaSyncResponse::Deltas {
                        deltas,
                        current_revision,
                    }) => {
                        let target = deltas
                            .last()
                            .map(|delta| delta.new_revision)
                            .unwrap_or(current_revision);
                        if self
                            .binding_states
                            .get(&context.pane_id)
                            .is_some_and(|binding| {
                                binding.visible && target > binding.applied_revision
                            })
                        {
                            self.publish_update(
                                context.pane_id,
                                WorkerUpdate::Deltas {
                                    pane_id: context.pane_id,
                                    deltas,
                                    current_revision,
                                },
                                Some(target),
                                false,
                            );
                        } else {
                            if let Some(binding) = self.binding_states.get_mut(&context.pane_id) {
                                binding.observe_revision(current_revision);
                            }
                            self.start_sync_if_possible(context.pane_id);
                        }
                    }
                    Ok(DeltaSyncResponse::SnapshotRequired { current_revision }) => {
                        if let Some(binding) = self.binding_states.get_mut(&context.pane_id) {
                            binding.observe_revision(current_revision);
                            binding.force_snapshot = true;
                        }
                        self.start_sync_if_possible(context.pane_id);
                    }
                    Err(error) => self.publish_error(context.pane_id, error.to_string()),
                }
            }
            RequestOperation::Cleanup => {}
        }
    }

    fn handle_global_response(
        &mut self,
        context: GlobalRequestContext,
        kind: MessageKind,
        body: &[u8],
    ) {
        if kind == MessageKind::Error {
            let error = terminal_ipc::decode_body::<terminal_core::ErrorResponse>(body)
                .map(|error| format!("{}: {}", error.code, error.message))
                .unwrap_or_else(|error| error.to_string());
            let session_id = match context.operation {
                GlobalOperation::TerminateSession { session_id, .. } => Some(session_id),
                GlobalOperation::ListSessions { .. } => None,
            };
            self.publish_global_failure(
                global_operation_generation(context.operation),
                session_id,
                error,
            );
            self.maybe_start_pending_discovery();
            return;
        }
        if kind != context.expected_response {
            self.publish_global_failure(
                global_operation_generation(context.operation),
                match context.operation {
                    GlobalOperation::TerminateSession { session_id, .. } => Some(session_id),
                    GlobalOperation::ListSessions { .. } => None,
                },
                format!(
                    "daemon returned {kind:?}; expected {:?}",
                    context.expected_response
                ),
            );
            self.maybe_start_pending_discovery();
            return;
        }
        match context.operation {
            GlobalOperation::ListSessions { generation } => {
                match terminal_ipc::decode_list_sessions_response(
                    body,
                    self.client.session_lifecycle_supported(),
                ) {
                    Ok(response) => self.publish_global_update(WorkerUpdate::SessionList {
                        generation,
                        sessions: response.sessions,
                    }),
                    Err(error) => self.publish_global_failure(generation, None, error.to_string()),
                }
                self.maybe_start_pending_discovery();
            }
            GlobalOperation::TerminateSession {
                session_id,
                generation,
            } => match terminal_ipc::decode_body::<terminal_core::TerminateSessionResponse>(body) {
                Ok(response) if response.session_id == session_id => {
                    self.publish_global_update(WorkerUpdate::SessionTerminated {
                        generation,
                        session_id: response.session_id,
                        lifecycle: response.lifecycle,
                        revision: response.revision,
                    })
                }
                Ok(response) => self.publish_global_failure(
                    generation,
                    Some(session_id),
                    format!(
                        "terminald returned termination for unexpected session {}",
                        response.session_id
                    ),
                ),
                Err(error) => {
                    self.publish_global_failure(generation, Some(session_id), error.to_string())
                }
            },
        }
    }

    fn finish_sync(&mut self, pane_id: PaneId, request_id: RequestId) {
        if let Some(binding) = self.binding_states.get_mut(&pane_id)
            && binding.sync_in_flight == Some(request_id)
        {
            binding.sync_in_flight = None;
        }
    }

    fn handle_request_error(&mut self, context: RequestContext, error: String) {
        match context.operation {
            RequestOperation::CreateSession
            | RequestOperation::AttachSession
            | RequestOperation::AcquireControl
            | RequestOperation::InitialSnapshot => self.fail_pending_create(context.pane_id, error),
            RequestOperation::Snapshot | RequestOperation::Deltas => {
                self.finish_sync_for_pane(context.pane_id);
                self.publish_error(context.pane_id, error);
            }
            RequestOperation::Input => self.publish_error(context.pane_id, error),
            RequestOperation::Cleanup => {}
        }
    }

    fn finish_sync_for_pane(&mut self, pane_id: PaneId) {
        if let Some(binding) = self.binding_states.get_mut(&pane_id) {
            binding.sync_in_flight = None;
        }
    }

    fn fail_pending_create(&mut self, pane_id: PaneId, error: String) {
        let Some(pending) = self.pending_creates.remove(&pane_id) else {
            return;
        };
        if let Some(identity) = self
            .binding_states
            .remove(&pane_id)
            .map(|binding| binding.identity)
        {
            self.bindings.remove(identity);
            self.submit_cleanup(identity, pending.control_acquired);
        } else if let (Some(session_id), Some(attachment_id)) =
            (pending.session_id, pending.attachment_id)
        {
            let identity = BindingIdentity {
                pane_id,
                session_id,
                attachment_id,
                generation: pending.generation,
            };
            self.submit_cleanup(identity, pending.control_acquired);
        }
        if !pending.cancelled {
            self.publish_unbound_update(WorkerUpdate::BindingFailed { pane_id, error });
        }
    }

    fn submit_pending_detach(
        &mut self,
        pane_id: PaneId,
        attachment_id: terminal_core::AttachmentId,
        release: bool,
    ) {
        let Some(pending) = self.pending_creates.get(&pane_id) else {
            return;
        };
        let Some(session_id) = pending.session_id else {
            return;
        };
        self.submit_cleanup(
            BindingIdentity {
                pane_id,
                session_id,
                attachment_id,
                generation: pending.generation,
            },
            release,
        );
    }

    fn publish_update(
        &mut self,
        pane_id: PaneId,
        update: WorkerUpdate,
        target_revision: Option<Revision>,
        force_delivery: bool,
    ) {
        if !force_delivery
            && self
                .binding_states
                .get(&pane_id)
                .is_none_or(|binding| !binding.visible)
        {
            return;
        }
        match self.updates.try_send(update) {
            Ok(()) => {
                if let Some(target_revision) = target_revision
                    && let Some(binding) = self.binding_states.get_mut(&pane_id)
                {
                    binding.awaiting_ui_ack = Some(target_revision);
                }
                self.counters.for_pane(pane_id).ipc_ui_notification();
                if let Err(error) = self.ui_wake_sender.try_send(())
                    && error.is_disconnected()
                {
                    self.pending_disconnect = true;
                }
            }
            Err(TrySendError::Full(update)) => {
                if let Some(binding) = self.binding_states.get_mut(&pane_id) {
                    retain_pending_update(binding, update, target_revision);
                } else {
                    self.pending_unbound_updates.insert(pane_id, update);
                }
            }
            Err(TrySendError::Disconnected(_)) => {
                self.pending_disconnect = true;
            }
        }
    }

    fn publish_unbound_update(&mut self, update: WorkerUpdate) {
        let Some(pane_id) = update.pane_id() else {
            self.pending_disconnect = true;
            return;
        };
        match self.updates.try_send(update) {
            Ok(()) => {
                self.counters.for_pane(pane_id).ipc_ui_notification();
                let _ = self.ui_wake_sender.try_send(());
            }
            Err(TrySendError::Full(update)) => {
                self.pending_unbound_updates.insert(pane_id, update);
            }
            Err(TrySendError::Disconnected(_)) => self.pending_disconnect = true,
        }
    }

    fn publish_global_update(&mut self, update: WorkerUpdate) {
        match self.updates.try_send(update) {
            Ok(()) => {
                let _ = self.ui_wake_sender.try_send(());
            }
            Err(TrySendError::Full(update)) => {
                let replaceable = match (&self.pending_global_update, &update) {
                    (
                        Some(WorkerUpdate::SessionList {
                            generation: existing_generation,
                            ..
                        }),
                        WorkerUpdate::SessionList {
                            generation: incoming_generation,
                            ..
                        },
                    ) => Some(*incoming_generation >= *existing_generation),
                    (None, _) => Some(true),
                    _ => None,
                };
                match replaceable {
                    Some(true) => self.pending_global_update = Some(update),
                    Some(false) => {}
                    None => {
                        // A termination result is not coalescible with a list
                        // refresh. Fail closed rather than silently dropping
                        // the authoritative action result.
                        self.pending_disconnect = true;
                    }
                }
            }
            Err(TrySendError::Disconnected(_)) => self.pending_disconnect = true,
        }
    }

    fn publish_global_failure(
        &mut self,
        generation: u64,
        session_id: Option<SessionId>,
        error: String,
    ) {
        self.publish_global_update(WorkerUpdate::SessionActionFailed {
            generation,
            session_id,
            error,
        });
    }

    fn maybe_start_pending_discovery(&mut self) {
        if self.pending_global_update.is_some() {
            return;
        }
        if let Some(generation) = self.pending_discovery_generation.take() {
            self.request_list_sessions(generation);
        }
    }

    fn try_publish_pending_update(&mut self) {
        if let Some(update) = self.pending_global_update.take() {
            self.publish_global_update(update);
            self.maybe_start_pending_discovery();
            return;
        }
        if let Some((&pane_id, update)) = self
            .pending_unbound_updates
            .iter()
            .next()
            .map(|(pane_id, update)| (pane_id, update.clone()))
        {
            self.pending_unbound_updates.remove(&pane_id);
            self.publish_unbound_update(update);
            return;
        }
        let Some(pane_id) = self
            .binding_states
            .iter()
            .find_map(|(pane_id, binding)| binding.pending_update.is_some().then_some(*pane_id))
        else {
            return;
        };
        let Some(update) = self
            .binding_states
            .get_mut(&pane_id)
            .and_then(|binding| binding.pending_update.take())
        else {
            return;
        };
        let target_revision = update_revision(&update);
        let force = matches!(
            update,
            WorkerUpdate::BindingReady { .. } | WorkerUpdate::Title { .. }
        );
        self.publish_update(pane_id, update, target_revision, force);
        if target_revision.is_none() {
            self.start_sync_if_possible(pane_id);
        }
        self.maybe_start_pending_discovery();
    }

    fn acknowledge(&mut self, pane_id: PaneId, revision: Revision) {
        if let Some(binding) = self.binding_states.get_mut(&pane_id)
            && binding.acknowledge_ui(revision)
        {
            self.start_sync_if_possible(pane_id);
        }
    }

    fn publish_error(&mut self, pane_id: PaneId, error: String) {
        self.publish_update(pane_id, WorkerUpdate::Error { pane_id, error }, None, true);
    }

    fn publish_disconnected(&mut self, error: String) {
        let update = WorkerUpdate::Disconnected {
            pane_id: None,
            error,
        };
        if self.updates.try_send(update).is_ok() {
            let _ = self.ui_wake_sender.try_send(());
        }
        self.pending_disconnect = true;
    }

    fn shutdown_transport(&mut self) {
        let identities = self
            .binding_states
            .values()
            .map(|binding| binding.identity)
            .collect::<Vec<_>>();
        for identity in identities {
            self.submit_cleanup(identity, true);
        }
        self.client.shutdown();
    }
}

fn update_revision(update: &WorkerUpdate) -> Option<Revision> {
    match update {
        WorkerUpdate::BindingReady { snapshot, .. } | WorkerUpdate::Snapshot { snapshot, .. } => {
            Some(snapshot.revision)
        }
        WorkerUpdate::Deltas {
            deltas,
            current_revision,
            ..
        } => Some(
            deltas
                .last()
                .map(|delta| delta.new_revision)
                .unwrap_or(*current_revision),
        ),
        WorkerUpdate::Title { .. }
        | WorkerUpdate::Error { .. }
        | WorkerUpdate::BindingFailed { .. }
        | WorkerUpdate::Disconnected { .. }
        | WorkerUpdate::SessionList { .. }
        | WorkerUpdate::SessionTerminated { .. }
        | WorkerUpdate::SessionActionFailed { .. } => None,
    }
}

fn retain_pending_update(
    binding: &mut BindingState,
    update: WorkerUpdate,
    target_revision: Option<Revision>,
) {
    if let Some(target_revision) = target_revision {
        binding.newest_desired_revision = binding.newest_desired_revision.max(target_revision);
    }
    let pending_is_authoritative = binding
        .pending_update
        .as_ref()
        .and_then(update_revision)
        .is_some();
    if !pending_is_authoritative {
        binding.pending_update = Some(update);
    }
}

impl WorkerUpdate {
    fn pane_id(&self) -> Option<PaneId> {
        match self {
            Self::BindingReady { pane_id, .. }
            | Self::Snapshot { pane_id, .. }
            | Self::Deltas { pane_id, .. }
            | Self::Title { pane_id, .. }
            | Self::Error { pane_id, .. }
            | Self::BindingFailed { pane_id, .. } => Some(*pane_id),
            Self::Disconnected { pane_id, .. } => *pane_id,
            Self::SessionList { .. }
            | Self::SessionTerminated { .. }
            | Self::SessionActionFailed { .. } => None,
        }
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
        WorkerCommand::CreateSession => "create_session",
        WorkerCommand::CloseBinding => "close_binding",
        WorkerCommand::SetVisible(_) => "set_visible",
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
        WorkerCommand::ListSessions { .. } => "list_sessions",
        WorkerCommand::AttachSession(_) => "attach_session",
        WorkerCommand::TerminateSession { .. } => "terminate_session",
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
            binding_states: HashMap::from([(
                identity.pane_id,
                BindingState::new(identity, Revision(1), false),
            )]),
            pending_creates: HashMap::new(),
            pending_unbound_updates: HashMap::new(),
            requests: HashMap::new(),
            global_requests: HashMap::new(),
            pending_discovery_generation: None,
            pending_global_update: None,
            updates,
            ui_wake_sender,
            sync_enabled: true,
            legacy_mode: false,
            counters: BenchmarkCounters::default(),
            pending_disconnect: false,
        };

        let started = Instant::now();
        assert!(!hub.handle_command(HubCommand {
            pane_id: Some(identity.pane_id),
            command: WorkerCommand::Text("input while waiting".to_owned()),
        }));
        assert!(!hub.handle_command(HubCommand {
            pane_id: Some(identity.pane_id),
            command: WorkerCommand::Resize(GridSize::default()),
        }));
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
            .try_send_command(HubCommand {
                pane_id: Some(PaneId::new()),
                command: WorkerCommand::Text("queued".to_owned()),
            })
            .expect("command queue accepts its bounded item");

        HubWake(Arc::clone(&inbox))
            .try_wake()
            .expect("transport wake has a reserved edge-triggered slot");

        assert!(matches!(inbox.recv(), HubMessage::TransportReady));
        assert!(matches!(
            inbox.recv(),
            HubMessage::Command(HubCommand {
                command: WorkerCommand::Text(text),
                ..
            }) if text == "queued"
        ));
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
    fn authoritative_pending_update_precedes_status_without_losing_revision() {
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([11; 16]),
            attachment_id: terminal_core::AttachmentId(16),
            generation: 1,
        };
        let pane_id = identity.pane_id;
        let mut binding = BindingState::new(identity, Revision(1), false);
        binding.pending_update = Some(WorkerUpdate::Title {
            pane_id,
            title: "old title".to_owned(),
        });

        let delta = WorkerUpdate::Deltas {
            pane_id,
            deltas: Vec::new(),
            current_revision: Revision(4),
        };
        retain_pending_update(&mut binding, delta, Some(Revision(4)));
        assert!(matches!(
            binding.pending_update,
            Some(WorkerUpdate::Deltas { .. })
        ));
        assert_eq!(binding.newest_desired_revision, Revision(4));

        retain_pending_update(
            &mut binding,
            WorkerUpdate::Title {
                pane_id,
                title: "new title".to_owned(),
            },
            None,
        );
        assert!(matches!(
            binding.pending_update,
            Some(WorkerUpdate::Deltas { .. })
        ));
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
    fn hidden_binding_retains_revision_without_becoming_syncable_until_reveal() {
        let identity = BindingIdentity {
            pane_id: PaneId::new(),
            session_id: SessionId([8; 16]),
            attachment_id: terminal_core::AttachmentId(15),
            generation: 1,
        };
        let mut binding = BindingState::new(identity, Revision(4), false);
        binding.visible = false;
        binding.observe_revision(Revision(9));

        assert_eq!(binding.newest_desired_revision, Revision(9));
        assert!(!binding.can_start_sync());

        binding.visible = true;
        assert!(binding.can_start_sync());
        assert!(!binding.force_snapshot);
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
