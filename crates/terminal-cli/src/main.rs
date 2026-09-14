#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::str::FromStr;

use clap::{Parser, Subcommand};
use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, CreateSessionRequest, DetachSessionRequest,
    ErrorCode, GridSize, ListSessionsRequest, ReleaseControlRequest, ResizeRequest, SessionId,
    SnapshotRequest, TextInputRequest,
};
use terminal_ipc::{Client, ClientError, MessageKind};

#[derive(Debug, Parser)]
#[command(name = "termctl", about = "Termstead control utility")]
struct Args {
    /// Unix socket path. Defaults to $XDG_RUNTIME_DIR/termstead/daemon.sock.
    #[arg(long, global = true, value_name = "PATH")]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    List,
    New {
        #[arg(long, value_name = "PATH")]
        cwd: Option<PathBuf>,
    },
    Snapshot {
        session: String,
    },
    Send {
        session: String,
        text: String,
    },
    Resize {
        session: String,
        columns: u16,
        rows: u16,
    },
}

fn main() {
    if let Err(error) = run(Args::parse()) {
        eprintln!("termctl: {error}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), CliError> {
    let socket = args.socket.unwrap_or_else(default_socket_path);
    let mut client = Client::connect(&socket)?;

    match args.command {
        Command::List => {
            let response = client.request::<_, terminal_core::ListSessionsResponse>(
                MessageKind::ListSessionsRequest,
                MessageKind::ListSessionsResponse,
                &ListSessionsRequest,
            )?;
            for session in response.sessions {
                println!(
                    "{}\t{:?}\t{}x{}\trevision={}\t{}",
                    session.session_id,
                    session.lifecycle,
                    session.size.columns,
                    session.size.rows,
                    session.revision.0,
                    session.title,
                );
            }
        }
        Command::New { cwd } => {
            let response = client.request::<_, terminal_core::CreateSessionResponse>(
                MessageKind::CreateSessionRequest,
                MessageKind::CreateSessionResponse,
                &CreateSessionRequest {
                    cwd: cwd.map(|path| path.into_os_string().into_vec()),
                    shell: None,
                    argv: Vec::new(),
                    size: GridSize::default(),
                },
            )?;
            println!("{}", response.session_id);
        }
        Command::Snapshot { session } => {
            let session_id = parse_session(&session)?;
            let attachment = client.request::<_, terminal_core::AttachSessionResponse>(
                MessageKind::AttachSessionRequest,
                MessageKind::AttachSessionResponse,
                &AttachSessionRequest { session_id },
            )?;
            let snapshot = client.request::<_, terminal_core::SnapshotResponse>(
                MessageKind::SnapshotRequest,
                MessageKind::SnapshotResponse,
                &SnapshotRequest {
                    session_id,
                    attachment_id: attachment.attachment_id,
                },
            )?;
            let _ = client.request::<_, terminal_core::DetachSessionResponse>(
                MessageKind::DetachSessionRequest,
                MessageKind::DetachSessionResponse,
                &DetachSessionRequest {
                    session_id,
                    attachment_id: attachment.attachment_id,
                },
            );
            print!("{}", snapshot_to_text(&snapshot.snapshot));
            io::stdout().flush()?;
        }
        Command::Send { session, text } => {
            let session_id = parse_session(&session)?;
            with_controller(&mut client, session_id, |client, attachment_id| {
                client
                    .request::<_, terminal_core::TextInputResponse>(
                        MessageKind::TextInputRequest,
                        MessageKind::TextInputResponse,
                        &TextInputRequest {
                            session_id,
                            attachment_id,
                            text,
                        },
                    )
                    .map(|_| ())
            })?;
        }
        Command::Resize {
            session,
            columns,
            rows,
        } => {
            let session_id = parse_session(&session)?;
            with_controller(&mut client, session_id, |client, attachment_id| {
                client
                    .request::<_, terminal_core::ResizeResponse>(
                        MessageKind::ResizeRequest,
                        MessageKind::ResizeResponse,
                        &ResizeRequest {
                            session_id,
                            attachment_id,
                            size: GridSize::new(columns, rows),
                        },
                    )
                    .map(|_| ())
            })?;
        }
    }
    Ok(())
}

fn with_controller<F>(
    client: &mut Client,
    session_id: SessionId,
    operation: F,
) -> Result<(), CliError>
where
    F: FnOnce(&mut Client, terminal_core::AttachmentId) -> Result<(), ClientError>,
{
    let attachment = client.request::<_, terminal_core::AttachSessionResponse>(
        MessageKind::AttachSessionRequest,
        MessageKind::AttachSessionResponse,
        &AttachSessionRequest { session_id },
    )?;
    let attachment_id = attachment.attachment_id;
    let acquired = client.request::<_, terminal_core::AcquireControlResponse>(
        MessageKind::AcquireControlRequest,
        MessageKind::AcquireControlResponse,
        &AcquireControlRequest {
            session_id,
            attachment_id,
        },
    );
    if let Err(error) = acquired {
        let _ = client.request::<_, terminal_core::DetachSessionResponse>(
            MessageKind::DetachSessionRequest,
            MessageKind::DetachSessionResponse,
            &DetachSessionRequest {
                session_id,
                attachment_id,
            },
        );
        return Err(error.into());
    }

    let operation_result = operation(client, attachment_id);
    let release_result = client.request::<_, terminal_core::ReleaseControlResponse>(
        MessageKind::ReleaseControlRequest,
        MessageKind::ReleaseControlResponse,
        &ReleaseControlRequest {
            session_id,
            attachment_id,
        },
    );
    let detach_result = client.request::<_, terminal_core::DetachSessionResponse>(
        MessageKind::DetachSessionRequest,
        MessageKind::DetachSessionResponse,
        &DetachSessionRequest {
            session_id,
            attachment_id,
        },
    );

    operation_result?;
    release_result.map_err(CliError::from)?;
    detach_result.map_err(CliError::from)?;
    Ok(())
}

fn parse_session(value: &str) -> Result<SessionId, CliError> {
    SessionId::from_str(value).map_err(|error| CliError::InvalidSession(error.to_string()))
}

fn default_socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime.join("termstead").join("daemon.sock")
}

pub fn snapshot_to_text(snapshot: &terminal_core::FullSnapshot) -> String {
    let mut output = String::new();
    for (row_index, row) in snapshot.rows.iter().enumerate() {
        let mut logical_cells: Vec<String> = row
            .iter()
            .filter(|cell| cell.width != 0)
            .map(|cell| {
                let mut value = String::new();
                value.push(cell.base);
                value.extend(cell.zero_width.iter().copied());
                value
            })
            .collect();
        while logical_cells.last().is_some_and(|cell| cell == " ") {
            logical_cells.pop();
        }
        for cell in logical_cells {
            output.push_str(&cell);
        }
        if row_index + 1 < snapshot.rows.len() {
            output.push('\n');
        }
    }
    output
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{0}")]
    Client(ClientError),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid session id: {0}")]
    InvalidSession(String),
    #[error("daemon returned {code}: {message}")]
    Remote { code: ErrorCode, message: String },
}

impl From<ClientError> for CliError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Remote { code, message } => Self::Remote { code, message },
            other => Self::Client(other),
        }
    }
}
