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
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty::{self, Options, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use terminal_core::{
    CellWire, ColorWire, CreateSessionRequest, CursorWire, FullSnapshot, GridSize, Revision,
    SessionId, SessionLifecycle, SessionSummary,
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
    #[error("terminal snapshot conversion failed: {0}")]
    Snapshot(String),
}

#[derive(Debug)]
pub enum EngineEvent {
    Wakeup,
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
}

impl EngineMetadata {
    fn bump_revision(&mut self) {
        self.revision = Revision(
            self.revision
                .0
                .checked_add(1)
                .expect("terminal revision overflow"),
        );
    }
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
    events: Sender<EngineEvent>,
}

impl EngineListener {
    fn new(metadata: Arc<Mutex<EngineMetadata>>, events: Sender<EngineEvent>) -> Self {
        Self {
            metadata,
            event_loop_sender: Arc::new(Mutex::new(None)),
            events,
        }
    }

    fn set_event_loop_sender(&self, sender: EventLoopSender) {
        *self
            .event_loop_sender
            .lock()
            .expect("event-loop sender mutex poisoned") = Some(sender);
    }

    fn bump_revision(&self) {
        self.metadata
            .lock()
            .expect("engine metadata mutex poisoned")
            .bump_revision();
    }
}

impl EventListener for EngineListener {
    fn send_event(&self, event: Event) {
        let translated = match event {
            Event::Wakeup => {
                self.bump_revision();
                EngineEvent::Wakeup
            }
            Event::Title(title) => {
                let mut metadata = self
                    .metadata
                    .lock()
                    .expect("engine metadata mutex poisoned");
                metadata.title = title.clone();
                metadata.bump_revision();
                EngineEvent::Title(title)
            }
            Event::ResetTitle => {
                let mut metadata = self
                    .metadata
                    .lock()
                    .expect("engine metadata mutex poisoned");
                metadata.title.clear();
                metadata.bump_revision();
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
                let mut metadata = self
                    .metadata
                    .lock()
                    .expect("engine metadata mutex poisoned");
                metadata.lifecycle = SessionLifecycle::Exited;
                metadata.bump_revision();
                EngineEvent::ChildExit(status)
            }
            Event::Exit => {
                let mut metadata = self
                    .metadata
                    .lock()
                    .expect("engine metadata mutex poisoned");
                if metadata.lifecycle != SessionLifecycle::Exited {
                    metadata.lifecycle = SessionLifecycle::Exited;
                    metadata.bump_revision();
                }
                EngineEvent::Exit
            }
            Event::CursorBlinkingChange | Event::MouseCursorDirty => {
                self.bump_revision();
                EngineEvent::Wakeup
            }
            Event::ClipboardStore(_, _)
            | Event::ClipboardLoad(_, _)
            | Event::ColorRequest(_, _)
            | Event::TextAreaSizeRequest(_) => return,
        };

        let _ = self.events.send(translated);
    }
}

#[derive(Clone)]
pub struct EngineHandle {
    session_id: SessionId,
    terminal: Arc<FairMutex<Term<EngineListener>>>,
    event_loop_sender: EventLoopSender,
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
        }));
        let (events, event_receiver) = mpsc::channel();
        let listener = EngineListener::new(Arc::clone(&metadata), events);

        let options = build_pty_options(&ShellSpec::from(request))?;
        let window_size = to_window_size(request.size);
        let pty = tty::new(&options, window_size, session_window_id(session_id))
            .map_err(EngineError::Pty)?;
        let term_size = EngineTermSize::from(request.size);
        let terminal = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &term_size,
            listener.clone(),
        )));

        let event_loop = EventLoop::new(Arc::clone(&terminal), listener.clone(), pty, true, false)
            .map_err(EngineError::EventLoop)?;
        let event_loop_sender = event_loop.channel();
        listener.set_event_loop_sender(event_loop_sender.clone());
        let _ = event_loop.spawn();

        metadata
            .lock()
            .expect("engine metadata mutex poisoned")
            .lifecycle = SessionLifecycle::Running;

        Ok(Self {
            handle: EngineHandle {
                session_id,
                terminal,
                event_loop_sender,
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
        let terminal = self.terminal.lock();
        let content = terminal.renderable_content();
        let metadata = self
            .metadata
            .lock()
            .expect("engine metadata mutex poisoned");
        snapshot_from_terminal(&terminal, content, &metadata, self.session_id)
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
        }
    }

    pub fn send_text(&self, text: &str) -> Result<(), EngineError> {
        if self.is_exited() {
            return Err(EngineError::Exited);
        }
        self.event_loop_sender
            .send(Msg::Input(Cow::Owned(text.as_bytes().to_vec())))
            .map_err(EngineError::EventLoopSend)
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
            metadata.bump_revision();
        }

        self.event_loop_sender
            .send(Msg::Resize(to_window_size(size)))
            .map_err(EngineError::EventLoopSend)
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
        self.event_loop_sender
            .send(Msg::Shutdown)
            .map_err(EngineError::EventLoopSend)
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

fn snapshot_from_terminal(
    terminal: &Term<EngineListener>,
    mut content: alacritty_terminal::term::RenderableContent<'_>,
    metadata: &EngineMetadata,
    session_id: SessionId,
) -> Result<FullSnapshot, EngineError> {
    let rows_count = usize::from(metadata.size.rows);
    let columns_count = usize::from(metadata.size.columns);
    let mut rows = Vec::with_capacity(rows_count);

    for row_index in 0..rows_count {
        let mut row = Vec::with_capacity(columns_count);
        for column_index in 0..columns_count {
            let indexed = content.display_iter.next().ok_or_else(|| {
                EngineError::Snapshot("Alacritty returned a short visible grid".to_owned())
            })?;
            let expected_line = row_index as i32 - content.display_offset as i32;
            if indexed.point.line.0 != expected_line || indexed.point.column.0 != column_index {
                return Err(EngineError::Snapshot(
                    "Alacritty visible grid order changed".to_owned(),
                ));
            }
            row.push(cell_to_wire(indexed.cell));
        }
        rows.push(row);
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

    Ok(FullSnapshot {
        session_id,
        revision: metadata.revision,
        size: metadata.size,
        title: metadata.title.clone(),
        display_offset: content.display_offset as u32,
        cursor: cursor_wire,
        rows,
    })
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
    use terminal_core::ColorWire;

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
}
