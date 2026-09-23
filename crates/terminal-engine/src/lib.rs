#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSendError, EventLoopSender, Msg};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, LineDamageBounds, Term, TermDamage, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use terminal_core::{
    CellWire, ColorWire, CreateSessionRequest, CursorWire, FullSnapshot, GridSize,
    InputDispatchResponse, KeyInput, MouseInput, RenderDelta, Revision, RowDelta, SessionId,
    SessionLifecycle, SessionSummary,
};
use terminal_input::{
    InputError, InputModeState, KittyKeyboardState, MouseEncoding, MouseTrackingMode, encode_focus,
    encode_key, encode_mouse, encode_paste,
};
use thiserror::Error;

#[derive(Clone, Debug)]
pub struct ShellSpec {
    pub cwd: Option<Vec<u8>>,
    pub shell: Option<Vec<u8>>,
    pub argv: Vec<Vec<u8>>,
}

impl From<&CreateSessionRequest> for ShellSpec {
    fn from(request: &CreateSessionRequest) -> Self {
        Self {
            cwd: request.cwd.clone(),
            shell: request.shell.clone(),
            argv: request.argv.clone(),
        }
    }
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("invalid terminal size; columns must be at least 2 and rows at least 1")]
    InvalidSize,
    #[error("{field} contains invalid UTF-8")]
    InvalidUtf8 { field: &'static str },
    #[error("failed to create PTY: {0}")]
    Pty(#[source] io::Error),
    #[error("failed to create terminal event loop: {0}")]
    EventLoop(#[source] io::Error),
    #[error("failed to send a message to the terminal event loop: {0}")]
    EventLoopSend(#[source] EventLoopSendError),
    #[error("the shell has exited")]
    Exited,
    #[error("terminal render-state conversion failed: {0}")]
    RenderState(String),
    #[error("semantic input encoding failed: {0}")]
    Input(#[from] InputError),
}

#[derive(Debug)]
pub enum EngineEvent {
    Dirty,
    Title(String),
    ResetTitle,
    PtyWrite(String),
    Bell,
    ChildExit(ExitStatus),
    Exit,
}

#[derive(Clone, Debug)]
struct EngineMetadata {
    lifecycle: SessionLifecycle,
    revision: Revision,
    size: GridSize,
    title: String,
    committed: Option<CommittedRenderState>,
}

#[derive(Clone, Debug)]
struct CommittedRenderState {
    size: GridSize,
    title: String,
    display_offset: u32,
    cursor: CursorWire,
    rows: Vec<Vec<CellWire>>,
}

/// Project-owned adapter for Alacritty terminal events.
///
/// The adapter updates the shared metadata synchronously with the terminal event and translates
/// the event into an engine event. In particular, `PtyWrite` is sent back through the Alacritty
/// event-loop channel rather than being discarded.
#[derive(Clone)]
pub struct EngineListener {
    metadata: Arc<Mutex<EngineMetadata>>,
    event_loop_sender: Arc<Mutex<Option<EventLoopSender>>>,
    events: Arc<Mutex<ListenerState>>,
}

struct ListenerState {
    events: Option<Sender<EngineEvent>>,
    child_exit_pending: bool,
}

impl EngineListener {
    fn new(metadata: Arc<Mutex<EngineMetadata>>, events: Sender<EngineEvent>) -> Self {
        Self {
            metadata,
            event_loop_sender: Arc::new(Mutex::new(None)),
            events: Arc::new(Mutex::new(ListenerState {
                events: Some(events),
                child_exit_pending: false,
            })),
        }
    }

    fn set_event_loop_sender(&self, sender: EventLoopSender) {
        *self
            .event_loop_sender
            .lock()
            .expect("event-loop sender mutex poisoned") = Some(sender);
    }
}

impl EventListener for EngineListener {
    fn send_event(&self, event: Event) {
        let child_exit = matches!(event, Event::ChildExit(_));
        let wakeup = matches!(event, Event::Wakeup);
        let exit = matches!(event, Event::Exit);
        let translated = match event {
            Event::Wakeup => EngineEvent::Dirty,
            Event::Title(title) => {
                self.metadata
                    .lock()
                    .expect("engine metadata mutex poisoned")
                    .title = title.clone();
                EngineEvent::Title(title)
            }
            Event::ResetTitle => {
                self.metadata
                    .lock()
                    .expect("engine metadata mutex poisoned")
                    .title
                    .clear();
                EngineEvent::ResetTitle
            }
            Event::PtyWrite(text) => {
                if let Some(sender) = self
                    .event_loop_sender
                    .lock()
                    .expect("event-loop sender mutex poisoned")
                    .clone()
                {
                    let _ = sender.send(Msg::Input(Cow::Owned(text.as_bytes().to_vec())));
                }
                EngineEvent::PtyWrite(text)
            }
            Event::Bell => EngineEvent::Bell,
            Event::ChildExit(status) => {
                self.metadata
                    .lock()
                    .expect("engine metadata mutex poisoned")
                    .lifecycle = SessionLifecycle::Exited;
                EngineEvent::ChildExit(status)
            }
            Event::Exit => {
                let mut metadata = self
                    .metadata
                    .lock()
                    .expect("engine metadata mutex poisoned");
                if metadata.lifecycle != SessionLifecycle::Exited {
                    metadata.lifecycle = SessionLifecycle::Exited;
                }
                EngineEvent::Exit
            }
            Event::CursorBlinkingChange | Event::MouseCursorDirty => EngineEvent::Dirty,
            Event::ClipboardStore(_, _)
            | Event::ClipboardLoad(_, _)
            | Event::ColorRequest(_, _)
            | Event::TextAreaSizeRequest(_) => return,
        };

        let mut state = self
            .events
            .lock()
            .expect("engine event state mutex poisoned");
        if child_exit {
            // Alacritty emits ChildExit, drains final PTY bytes, then emits Wakeup before its
            // event-loop thread returns. Keep the channel open through that final Wakeup so the
            // daemon can commit the last render state, then close it to reclaim the per-session
            // event-dispatch thread even though the exited session remains listed.
            state.child_exit_pending = true;
        }
        let close_after_send = exit || (wakeup && state.child_exit_pending);
        let sender = state.events.clone();
        if close_after_send {
            state.events = None;
            state.child_exit_pending = false;
            *self
                .event_loop_sender
                .lock()
                .expect("event-loop sender mutex poisoned") = None;
        }
        drop(state);
        if let Some(sender) = sender {
            let _ = sender.send(translated);
        }
    }
}

#[derive(Clone)]
pub struct EngineHandle {
    session_id: SessionId,
    terminal: Arc<FairMutex<Term<EngineListener>>>,
    event_loop_sender: Arc<Mutex<Option<EventLoopSender>>>,
    metadata: Arc<Mutex<EngineMetadata>>,
}

pub struct Engine {
    pub handle: EngineHandle,
    pub events: Receiver<EngineEvent>,
}

impl Engine {
    pub fn spawn(
        session_id: SessionId,
        request: &CreateSessionRequest,
    ) -> Result<Self, EngineError> {
        if !request.size.is_valid() {
            return Err(EngineError::InvalidSize);
        }

        let metadata = Arc::new(Mutex::new(EngineMetadata {
            lifecycle: SessionLifecycle::Starting,
            revision: Revision(1),
            size: request.size,
            title: String::new(),
            committed: None,
        }));
        let (events, event_receiver) = mpsc::channel();
        let listener = EngineListener::new(Arc::clone(&metadata), events);

        let options = build_pty_options(&ShellSpec::from(request))?;
        let window_size = to_window_size(request.size);
        let pty = tty::new(&options, window_size, session_window_id(session_id))
            .map_err(EngineError::Pty)?;
        let term_size = EngineTermSize::from(request.size);
        // Kitty keyboard protocol mode queries and updates are ignored by Alacritty unless the
        // terminal configuration opts into that parser support.
        let config = Config {
            kitty_keyboard: true,
            ..Config::default()
        };
        let terminal = Arc::new(FairMutex::new(Term::new(
            config,
            &term_size,
            listener.clone(),
        )));

        let event_loop = EventLoop::new(Arc::clone(&terminal), listener.clone(), pty, true, false)
            .map_err(EngineError::EventLoop)?;
        let event_loop_sender = event_loop.channel();
        listener.set_event_loop_sender(event_loop_sender.clone());
        let event_loop_sender_slot = Arc::clone(&listener.event_loop_sender);
        let _ = event_loop.spawn();

        metadata
            .lock()
            .expect("engine metadata mutex poisoned")
            .lifecycle = SessionLifecycle::Running;

        Ok(Self {
            handle: EngineHandle {
                session_id,
                terminal,
                event_loop_sender: event_loop_sender_slot,
                metadata,
            },
            events: event_receiver,
        })
    }
}

impl EngineHandle {
    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn snapshot(&self) -> Result<FullSnapshot, EngineError> {
        // Standalone engine callers still get a revision-consistent snapshot. The daemon uses
        // `collect_render_delta_and_snapshot` directly so it can journal the returned delta.
        let (_, snapshot) = self.collect_render_delta_and_snapshot()?;
        Ok(snapshot)
    }

    /// Collects and commits all Alacritty damage for one coherent render state.
    ///
    /// This is the sole owner of `Term::damage()` and `Term::reset_damage()`. Callers receive
    /// project-owned state only; clients never observe or consume Alacritty's transient damage.
    pub fn collect_render_delta(&self) -> Result<Option<RenderDelta>, EngineError> {
        let mut terminal = self.terminal.lock();
        let damage = collect_damage(&mut terminal);
        let result = {
            let mut metadata = self
                .metadata
                .lock()
                .expect("engine metadata mutex poisoned");
            build_render_delta(&terminal, damage, &mut metadata, self.session_id)
        };
        terminal.reset_damage();
        result
    }

    /// Collects one render delta and the matching full snapshot while the terminal remains
    /// locked. This closes the race where PTY parsing could otherwise change cells between
    /// revision publication and snapshot conversion.
    pub fn collect_render_delta_and_snapshot(
        &self,
    ) -> Result<(Option<RenderDelta>, FullSnapshot), EngineError> {
        let mut terminal = self.terminal.lock();
        let damage = collect_damage(&mut terminal);
        let mut metadata = self
            .metadata
            .lock()
            .expect("engine metadata mutex poisoned");
        let delta = build_render_delta(&terminal, damage, &mut metadata, self.session_id);
        terminal.reset_damage();
        let delta = delta?;
        let snapshot = snapshot_from_terminal(&terminal, &metadata, self.session_id)?;
        Ok((delta, snapshot))
    }

    #[must_use]
    pub fn summary(&self) -> SessionSummary {
        let metadata = self
            .metadata
            .lock()
            .expect("engine metadata mutex poisoned");
        SessionSummary {
            session_id: self.session_id,
            lifecycle: metadata.lifecycle,
            revision: metadata.revision,
            size: metadata.size,
            title: metadata.title.clone(),
            control_state: terminal_core::SessionControlState::Detached,
        }
    }

    pub fn send_text(&self, text: &str) -> Result<(), EngineError> {
        if self.is_exited() {
            return Err(EngineError::Exited);
        }
        self.send_event_loop_message(Msg::Input(Cow::Owned(text.as_bytes().to_vec())))
    }

    pub fn send_key(&self, input: &KeyInput) -> Result<InputDispatchResponse, EngineError> {
        self.encode_and_send(|modes| encode_key(input, modes))
    }

    pub fn paste(&self, text: &str) -> Result<InputDispatchResponse, EngineError> {
        self.encode_and_send(|modes| encode_paste(text, modes))
    }

    pub fn mouse_input(&self, input: &MouseInput) -> Result<InputDispatchResponse, EngineError> {
        self.encode_and_send(|modes| encode_mouse(input, modes))
    }

    pub fn set_focus(&self, focused: bool) -> Result<InputDispatchResponse, EngineError> {
        if self.is_exited() {
            return Err(EngineError::Exited);
        }
        let bytes = {
            let mut terminal = self.terminal.lock();
            let modes = input_mode_state_from_term_mode(*terminal.mode());
            terminal.is_focused = focused;
            encode_focus(focused, modes)
        };
        self.send_encoded_input(bytes)
    }

    fn encode_and_send<F>(&self, encode: F) -> Result<InputDispatchResponse, EngineError>
    where
        F: FnOnce(InputModeState) -> Result<Vec<u8>, InputError>,
    {
        if self.is_exited() {
            return Err(EngineError::Exited);
        }
        let bytes = {
            let terminal = self.terminal.lock();
            let modes = input_mode_state_from_term_mode(*terminal.mode());
            encode(modes)?
        };
        self.send_encoded_input(bytes)
    }

    fn send_encoded_input(&self, bytes: Vec<u8>) -> Result<InputDispatchResponse, EngineError> {
        if bytes.is_empty() {
            return Ok(InputDispatchResponse { forwarded: false });
        }
        self.send_event_loop_message(Msg::Input(Cow::Owned(bytes)))?;
        Ok(InputDispatchResponse { forwarded: true })
    }

    fn send_event_loop_message(&self, message: Msg) -> Result<(), EngineError> {
        let sender = self
            .event_loop_sender
            .lock()
            .expect("event-loop sender mutex poisoned")
            .clone()
            .ok_or(EngineError::Exited)?;
        sender.send(message).map_err(EngineError::EventLoopSend)
    }

    pub fn resize(&self, size: GridSize) -> Result<(), EngineError> {
        if !size.is_valid() {
            return Err(EngineError::InvalidSize);
        }
        if self.is_exited() {
            return Err(EngineError::Exited);
        }

        // Alacritty's Msg::Resize updates the kernel PTY window, but its event loop does not
        // resize Term. Keep the terminal grid and actual PTY dimensions synchronized explicitly.
        {
            let mut terminal = self.terminal.lock();
            terminal.resize(EngineTermSize::from(size));
            let mut metadata = self
                .metadata
                .lock()
                .expect("engine metadata mutex poisoned");
            metadata.size = size;
        }

        self.send_event_loop_message(Msg::Resize(to_window_size(size)))
    }

    #[must_use]
    pub fn is_exited(&self) -> bool {
        self.metadata
            .lock()
            .expect("engine metadata mutex poisoned")
            .lifecycle
            == SessionLifecycle::Exited
    }

    pub fn shutdown(&self) -> Result<(), EngineError> {
        self.send_event_loop_message(Msg::Shutdown)?;
        self.metadata
            .lock()
            .expect("engine metadata mutex poisoned")
            .lifecycle = SessionLifecycle::Exited;
        Ok(())
    }
}

/// Convert Alacritty's private terminal mode bitset into the project-owned semantic input
/// state. Input encoding is performed only after taking the authoritative terminal lock; daemon
/// code never reads raw Alacritty modes or independently encodes input bytes.
#[must_use]
pub fn input_mode_state_from_term_mode(mode: TermMode) -> InputModeState {
    let mouse_tracking = if mode.contains(TermMode::MOUSE_MOTION) {
        MouseTrackingMode::Motion
    } else if mode.contains(TermMode::MOUSE_DRAG) {
        MouseTrackingMode::Drag
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        MouseTrackingMode::Click
    } else {
        MouseTrackingMode::None
    };
    let mouse_encoding = if mode.contains(TermMode::SGR_MOUSE) {
        MouseEncoding::Sgr
    } else if mode.contains(TermMode::UTF8_MOUSE) {
        MouseEncoding::Utf8
    } else {
        MouseEncoding::Legacy
    };
    InputModeState {
        app_cursor: mode.contains(TermMode::APP_CURSOR),
        app_keypad: mode.contains(TermMode::APP_KEYPAD),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
        alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        alternate_screen: mode.contains(TermMode::ALT_SCREEN),
        mouse_tracking,
        mouse_encoding,
        kitty_keyboard: KittyKeyboardState {
            disambiguate_escape_codes: mode.contains(TermMode::DISAMBIGUATE_ESC_CODES),
            report_event_types: mode.contains(TermMode::REPORT_EVENT_TYPES),
            report_alternate_keys: mode.contains(TermMode::REPORT_ALTERNATE_KEYS),
            report_all_keys_as_escape: mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC),
            report_associated_text: mode.contains(TermMode::REPORT_ASSOCIATED_TEXT),
        },
    }
}

#[derive(Clone, Copy)]
struct EngineTermSize {
    columns: usize,
    rows: usize,
}

impl From<GridSize> for EngineTermSize {
    fn from(size: GridSize) -> Self {
        Self {
            columns: usize::from(size.columns),
            rows: usize::from(size.rows),
        }
    }
}

impl Dimensions for EngineTermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

fn build_pty_options(spec: &ShellSpec) -> Result<Options, EngineError> {
    let shell_bytes = spec
        .shell
        .clone()
        .or_else(|| env::var_os("SHELL").map(|value| value.into_vec()))
        .unwrap_or_else(|| b"/bin/sh".to_vec());
    let shell =
        String::from_utf8(shell_bytes).map_err(|_| EngineError::InvalidUtf8 { field: "shell" })?;
    let argv = spec
        .argv
        .iter()
        .map(|argument| {
            String::from_utf8(argument.clone())
                .map_err(|_| EngineError::InvalidUtf8 { field: "argv" })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cwd = spec
        .cwd
        .as_ref()
        .map(|bytes| PathBuf::from(OsString::from_vec(bytes.clone())));

    let mut env = HashMap::new();
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());

    Ok(Options {
        shell: Some(Shell::new(shell, argv)),
        working_directory: cwd,
        drain_on_exit: true,
        env,
    })
}

fn to_window_size(size: GridSize) -> WindowSize {
    WindowSize {
        num_lines: size.rows,
        num_cols: size.columns,
        cell_width: size.cell_width_px,
        cell_height: size.cell_height_px,
    }
}

fn session_window_id(session_id: SessionId) -> u64 {
    u64::from_be_bytes(
        session_id.0[0..8]
            .try_into()
            .expect("session id has 16 bytes"),
    )
}

#[derive(Clone, Debug)]
struct VisibleRenderState {
    rows: Vec<Vec<CellWire>>,
    cursor: CursorWire,
    display_offset: u32,
}

#[derive(Debug)]
enum CollectedDamage {
    Full,
    Partial(Vec<LineDamageBounds>),
}

/// The engine is the only owner allowed to consume Alacritty damage.
fn collect_damage<T>(terminal: &mut Term<T>) -> CollectedDamage {
    match terminal.damage() {
        TermDamage::Full => CollectedDamage::Full,
        TermDamage::Partial(lines) => CollectedDamage::Partial(lines.collect()),
    }
}

fn snapshot_from_terminal(
    terminal: &Term<EngineListener>,
    metadata: &EngineMetadata,
    session_id: SessionId,
) -> Result<FullSnapshot, EngineError> {
    let visible = visible_state_from_terminal(terminal, metadata.size)?;
    Ok(FullSnapshot {
        session_id,
        revision: metadata.revision,
        size: metadata.size,
        title: metadata.title.clone(),
        display_offset: visible.display_offset,
        cursor: visible.cursor,
        rows: visible.rows,
    })
}

fn visible_state_from_terminal<T>(
    terminal: &Term<T>,
    size: GridSize,
) -> Result<VisibleRenderState, EngineError>
where
    T: EventListener,
{
    let mut content = terminal.renderable_content();
    let rows_count = usize::from(size.rows);
    let columns_count = usize::from(size.columns);
    let mut rows = Vec::with_capacity(rows_count);

    for row_index in 0..rows_count {
        let mut row = Vec::with_capacity(columns_count);
        for column_index in 0..columns_count {
            let indexed = content.display_iter.next().ok_or_else(|| {
                EngineError::RenderState("Alacritty returned a short visible grid".to_owned())
            })?;
            let expected_line = row_index as i32 - content.display_offset as i32;
            if indexed.point.line.0 != expected_line || indexed.point.column.0 != column_index {
                return Err(EngineError::RenderState(
                    "Alacritty visible grid order changed".to_owned(),
                ));
            }
            row.push(cell_to_wire(indexed.cell));
        }
        rows.push(row);
    }
    if content.display_iter.next().is_some() {
        return Err(EngineError::RenderState(
            "Alacritty returned an oversized visible grid".to_owned(),
        ));
    }

    let cursor = content.cursor;
    let cursor_line = (cursor.point.line.0 + content.display_offset as i32)
        .clamp(0, rows_count.saturating_sub(1) as i32) as u16;
    let cursor_column = cursor.point.column.0.min(columns_count.saturating_sub(1)) as u16;
    let cursor_shape = cursor_shape_code(cursor.shape);
    let cursor_wire = CursorWire {
        row: cursor_line,
        column: cursor_column,
        shape: cursor_shape,
        visible: !matches!(cursor.shape, CursorShape::Hidden),
        blinking: terminal.cursor_style().blinking,
    };

    let display_offset = u32::try_from(content.display_offset)
        .map_err(|_| EngineError::RenderState("display offset exceeds u32".to_owned()))?;

    Ok(VisibleRenderState {
        rows,
        cursor: cursor_wire,
        display_offset,
    })
}

fn build_render_delta<T>(
    terminal: &Term<T>,
    damage: CollectedDamage,
    metadata: &mut EngineMetadata,
    session_id: SessionId,
) -> Result<Option<RenderDelta>, EngineError>
where
    T: EventListener,
{
    let visible = visible_state_from_terminal(terminal, metadata.size)?;
    let Some(previous) = metadata.committed.as_ref() else {
        // Revision 1 is the initial authoritative state. Establish its render baseline without
        // manufacturing a 1 -> 2 delta before any client has received a snapshot.
        metadata.committed = Some(CommittedRenderState {
            size: metadata.size,
            title: metadata.title.clone(),
            display_offset: visible.display_offset,
            cursor: visible.cursor,
            rows: visible.rows,
        });
        return Ok(None);
    };

    let size_changed = previous.size != metadata.size;
    let title_changed = previous.title != metadata.title;
    let cursor_changed = previous.cursor != visible.cursor;
    let display_offset_changed = previous.display_offset != visible.display_offset;

    let rows = if size_changed {
        full_row_deltas(&visible.rows)
    } else if matches!(damage, CollectedDamage::Full) {
        let changed = previous.rows != visible.rows;
        if changed {
            full_row_deltas(&visible.rows)
        } else {
            Vec::new()
        }
    } else {
        partial_row_deltas(previous, &visible, &damage)
            .unwrap_or_else(|| full_row_deltas(&visible.rows))
    };

    let has_render_change = !rows.is_empty()
        || size_changed
        || title_changed
        || cursor_changed
        || display_offset_changed;
    if !has_render_change {
        return Ok(None);
    }

    let base_revision = metadata.revision;
    let new_revision = Revision(
        base_revision
            .0
            .checked_add(1)
            .expect("terminal revision overflow"),
    );
    let delta = RenderDelta {
        session_id,
        base_revision,
        new_revision,
        size: size_changed.then_some(metadata.size),
        title: title_changed.then_some(metadata.title.clone()),
        display_offset: display_offset_changed.then_some(visible.display_offset),
        cursor: cursor_changed.then_some(visible.cursor.clone()),
        rows,
    };

    metadata.revision = new_revision;
    metadata.committed = Some(CommittedRenderState {
        size: metadata.size,
        title: metadata.title.clone(),
        display_offset: visible.display_offset,
        cursor: visible.cursor,
        rows: visible.rows,
    });

    Ok(Some(delta))
}

fn full_row_deltas(rows: &[Vec<CellWire>]) -> Vec<RowDelta> {
    rows.iter()
        .enumerate()
        .map(|(row, cells)| RowDelta {
            row: row as u16,
            start_column: 0,
            cells: cells.clone(),
        })
        .collect()
}

fn partial_row_deltas(
    previous: &CommittedRenderState,
    visible: &VisibleRenderState,
    damage: &CollectedDamage,
) -> Option<Vec<RowDelta>> {
    let CollectedDamage::Partial(lines) = damage else {
        return None;
    };
    if previous.rows.len() != visible.rows.len()
        || previous
            .rows
            .iter()
            .zip(&visible.rows)
            .any(|(old, new)| old.len() != new.len())
    {
        return None;
    }

    let mut ranges: Vec<Option<(usize, usize)>> = vec![None; visible.rows.len()];
    for line in lines {
        let row = visible.rows.get(line.line)?;
        if row.is_empty() || line.left > line.right || line.left >= row.len() {
            continue;
        }
        let mut start = line.left;
        let mut end = line.right.min(row.len() - 1);
        while start > 0 && row[start].width == 0 {
            start -= 1;
        }
        while end + 1 < row.len() && row[end].width == 2 {
            end += 1;
        }
        ranges[line.line] = Some(match ranges[line.line] {
            Some((old_start, old_end)) => (old_start.min(start), old_end.max(end)),
            None => (start, end),
        });
    }

    for (row_index, (old_row, new_row)) in previous.rows.iter().zip(&visible.rows).enumerate() {
        for column in 0..new_row.len() {
            if old_row[column] != new_row[column]
                && !ranges[row_index].is_some_and(|(start, end)| (start..=end).contains(&column))
            {
                return None;
            }
        }
    }

    Some(
        ranges
            .into_iter()
            .enumerate()
            .filter_map(|(row, range)| {
                let (start, end) = range?;
                (previous.rows[row][start..=end] != visible.rows[row][start..=end]).then_some(
                    RowDelta {
                        row: row as u16,
                        start_column: start as u16,
                        cells: visible.rows[row][start..=end].to_vec(),
                    },
                )
            })
            .collect(),
    )
}

fn cell_to_wire(cell: &Cell) -> CellWire {
    let width = if cell.flags.contains(Flags::WIDE_CHAR) {
        2
    } else if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        0
    } else {
        1
    };
    let attr_flags = Flags::INVERSE
        | Flags::BOLD
        | Flags::ITALIC
        | Flags::UNDERLINE
        | Flags::DIM
        | Flags::HIDDEN
        | Flags::STRIKEOUT
        | Flags::DOUBLE_UNDERLINE
        | Flags::UNDERCURL
        | Flags::DOTTED_UNDERLINE
        | Flags::DASHED_UNDERLINE;

    CellWire {
        base: cell.c,
        zero_width: cell.zerowidth().unwrap_or_default().to_vec(),
        fg: color_to_wire(cell.fg),
        bg: color_to_wire(cell.bg),
        underline_color: cell.underline_color().map(color_to_wire),
        attrs: (cell.flags & attr_flags).bits(),
        width,
        hyperlink: cell.hyperlink().map(|link| link.uri().to_owned()),
    }
}

fn color_to_wire(color: Color) -> ColorWire {
    match color {
        Color::Spec(rgb) => ColorWire::Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        },
        Color::Indexed(index) => ColorWire::Indexed(index),
        Color::Named(named) => match named {
            NamedColor::Foreground | NamedColor::Background => ColorWire::Default,
            NamedColor::Black
            | NamedColor::Red
            | NamedColor::Green
            | NamedColor::Yellow
            | NamedColor::Blue
            | NamedColor::Magenta
            | NamedColor::Cyan
            | NamedColor::White
            | NamedColor::BrightBlack
            | NamedColor::BrightRed
            | NamedColor::BrightGreen
            | NamedColor::BrightYellow
            | NamedColor::BrightBlue
            | NamedColor::BrightMagenta
            | NamedColor::BrightCyan
            | NamedColor::BrightWhite => ColorWire::Indexed(named as u8),
            NamedColor::Cursor
            | NamedColor::DimBlack
            | NamedColor::DimRed
            | NamedColor::DimGreen
            | NamedColor::DimYellow
            | NamedColor::DimBlue
            | NamedColor::DimMagenta
            | NamedColor::DimCyan
            | NamedColor::DimWhite
            | NamedColor::BrightForeground
            | NamedColor::DimForeground => ColorWire::Default,
        },
    }
}

fn cursor_shape_code(shape: CursorShape) -> u8 {
    match shape {
        CursorShape::Block => 0,
        CursorShape::Underline => 1,
        CursorShape::Beam => 2,
        CursorShape::HollowBlock => 3,
        CursorShape::Hidden => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use terminal_core::ColorWire;

    fn test_metadata(columns: u16, rows: u16) -> EngineMetadata {
        EngineMetadata {
            lifecycle: SessionLifecycle::Running,
            revision: Revision(1),
            size: GridSize::new(columns, rows),
            title: String::new(),
            committed: None,
        }
    }

    fn test_term(columns: u16, rows: u16) -> Term<VoidListener> {
        Term::new(
            Config::default(),
            &EngineTermSize {
                columns: usize::from(columns),
                rows: usize::from(rows),
            },
            VoidListener,
        )
    }

    fn commit_initial<T>(term: &mut Term<T>, metadata: &mut EngineMetadata)
    where
        T: EventListener,
    {
        let damage = collect_damage(term);
        let delta = build_render_delta(term, damage, metadata, SessionId([1; 16]))
            .expect("initial render state");
        assert!(delta.is_none());
        assert_eq!(metadata.revision, Revision(1));
        term.reset_damage();
    }

    #[test]
    fn default_shell_is_sh() {
        let spec = ShellSpec {
            cwd: None,
            shell: Some(b"/bin/sh".to_vec()),
            argv: Vec::new(),
        };
        let options = build_pty_options(&spec).expect("options");
        assert_eq!(options.env.get("TERM"), Some(&"xterm-256color".to_owned()));
        assert_eq!(options.env.get("COLORTERM"), Some(&"truecolor".to_owned()));
    }

    #[test]
    fn invalid_size_is_rejected() {
        assert!(!GridSize::new(1, 24).is_valid());
        assert!(!GridSize::new(80, 0).is_valid());
    }

    #[test]
    fn named_default_colors_map_to_default() {
        assert_eq!(
            color_to_wire(Color::Named(NamedColor::Foreground)),
            ColorWire::Default
        );
        assert_eq!(
            color_to_wire(Color::Named(NamedColor::Red)),
            ColorWire::Indexed(1)
        );
    }

    #[test]
    fn full_damage_converts_to_the_entire_visible_viewport() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);
        term.resize(EngineTermSize {
            columns: 11,
            rows: 4,
        });
        metadata.size = GridSize::new(11, 4);
        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("full damage");

        assert_eq!(delta.rows.len(), 4);
        assert!(delta.rows.iter().all(|row| row.start_column == 0));
        assert!(delta.rows.iter().all(|row| row.cells.len() == 11));
        term.reset_damage();
    }

    #[test]
    fn partial_damage_converts_to_a_localized_row_delta() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);

        let mut processor = alacritty_terminal::vte::ansi::Processor::<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        >::new();
        processor.advance(&mut term, b"x");
        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("partial damage");

        assert_eq!(delta.rows.len(), 1);
        assert!(delta.rows[0].cells.len() < 10);
        term.reset_damage();
    }

    #[test]
    fn unsafe_partial_damage_falls_back_to_the_full_viewport() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);

        let mut processor = alacritty_terminal::vte::ansi::Processor::<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        >::new();
        processor.advance(&mut term, b"\x1b[2;1Hrow-two");
        let damage = CollectedDamage::Partial(vec![LineDamageBounds::new(0, 0, 0)]);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("full fallback");

        assert_eq!(delta.rows.len(), 4);
        assert!(delta.rows.iter().all(|row| row.cells.len() == 10));
        term.reset_damage();
    }

    #[test]
    fn no_op_damage_does_not_advance_revision() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);

        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta");

        assert!(delta.is_none());
        assert_eq!(metadata.revision, Revision(1));
        term.reset_damage();
    }

    #[test]
    fn cursor_only_change_advances_revision_without_row_cells() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);

        let mut processor = alacritty_terminal::vte::ansi::Processor::<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        >::new();
        processor.advance(&mut term, b"\x1b[2C");
        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("cursor delta");

        assert!(delta.rows.is_empty());
        assert!(delta.cursor.is_some());
        term.reset_damage();
    }

    #[test]
    fn title_only_change_advances_revision_without_row_cells() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);
        metadata.title = "new title".to_owned();

        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("title delta");

        assert!(delta.rows.is_empty());
        assert_eq!(delta.title.as_deref(), Some("new title"));
        term.reset_damage();
    }

    #[test]
    fn resize_produces_a_full_viewport_delta_with_size() {
        let mut term = test_term(10, 4);
        let mut metadata = test_metadata(10, 4);
        commit_initial(&mut term, &mut metadata);

        term.resize(EngineTermSize {
            columns: 12,
            rows: 5,
        });
        metadata.size = GridSize::new(12, 5);
        let damage = collect_damage(&mut term);
        let delta = build_render_delta(&term, damage, &mut metadata, SessionId([1; 16]))
            .expect("render delta")
            .expect("resize delta");

        assert_eq!(delta.size, Some(GridSize::new(12, 5)));
        assert_eq!(delta.rows.len(), 5);
        assert!(delta.rows.iter().all(|row| row.cells.len() == 12));
        term.reset_damage();
    }

    #[test]
    fn alacritty_modes_convert_to_project_input_state_once() {
        let mode = TermMode::APP_CURSOR
            | TermMode::APP_KEYPAD
            | TermMode::BRACKETED_PASTE
            | TermMode::FOCUS_IN_OUT
            | TermMode::ALTERNATE_SCROLL
            | TermMode::ALT_SCREEN
            | TermMode::MOUSE_DRAG
            | TermMode::SGR_MOUSE
            | TermMode::DISAMBIGUATE_ESC_CODES
            | TermMode::REPORT_EVENT_TYPES
            | TermMode::REPORT_ALTERNATE_KEYS
            | TermMode::REPORT_ALL_KEYS_AS_ESC
            | TermMode::REPORT_ASSOCIATED_TEXT;
        let state = input_mode_state_from_term_mode(mode);

        assert!(state.app_cursor);
        assert!(state.app_keypad);
        assert!(state.bracketed_paste);
        assert!(state.focus_reporting);
        assert!(state.alternate_scroll);
        assert!(state.alternate_screen);
        assert_eq!(state.mouse_tracking, MouseTrackingMode::Drag);
        assert_eq!(state.mouse_encoding, MouseEncoding::Sgr);
        assert!(state.kitty_keyboard.disambiguate_escape_codes);
        assert!(state.kitty_keyboard.report_event_types);
        assert!(state.kitty_keyboard.report_alternate_keys);
        assert!(state.kitty_keyboard.report_all_keys_as_escape);
        assert!(state.kitty_keyboard.report_associated_text);
    }
}
