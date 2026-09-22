#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, ColorWire, CreateSessionRequest,
    DetachSessionRequest, ErrorCode, ErrorResponse, FullSnapshot, GridSize, ListSessionsRequest,
    SessionId, SnapshotRequest, TextInputRequest,
};
use terminal_ipc::{Client, ClientError, MessageKind, decode_body, read_frame, write_message};

struct DaemonProcess {
    child: Child,
    socket: PathBuf,
}

impl DaemonProcess {
    fn start() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let socket = std::env::temp_dir().join(format!(
            "termstead-test-{}-{unique}.sock",
            std::process::id()
        ));
        let child = Command::new(env!("CARGO_BIN_EXE_terminald"))
            .arg("--socket")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start terminald");
        let mut process = Self { child, socket };
        for _ in 0..200 {
            if process.socket.exists() && UnixStream::connect(&process.socket).is_ok() {
                return process;
            }
            if process.child.try_wait().expect("check terminald").is_some() {
                panic!("terminald exited before creating its socket");
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("terminald socket did not appear");
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).expect("connect to terminald")
    }

    fn create_session(&self) -> SessionId {
        let mut client = self.client();
        let response = client
            .request::<_, terminal_core::CreateSessionResponse>(
                MessageKind::CreateSessionRequest,
                MessageKind::CreateSessionResponse,
                &CreateSessionRequest {
                    cwd: None,
                    shell: Some(b"/bin/sh".to_vec()),
                    argv: Vec::new(),
                    size: GridSize::default(),
                },
            )
            .expect("create shell session");
        response.session_id
    }
}

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        if self.child.try_wait().expect("check terminald").is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

fn attach(client: &mut Client, session_id: SessionId) -> terminal_core::AttachSessionResponse {
    client
        .request::<_, terminal_core::AttachSessionResponse>(
            MessageKind::AttachSessionRequest,
            MessageKind::AttachSessionResponse,
            &AttachSessionRequest { session_id },
        )
        .expect("attach session")
}

fn acquire(client: &mut Client, session_id: SessionId, attachment_id: terminal_core::AttachmentId) {
    client
        .request::<_, terminal_core::AcquireControlResponse>(
            MessageKind::AcquireControlRequest,
            MessageKind::AcquireControlResponse,
            &AcquireControlRequest {
                session_id,
                attachment_id,
            },
        )
        .expect("acquire control");
}

fn controller_client(
    process: &DaemonProcess,
    session_id: SessionId,
) -> (Client, terminal_core::AttachmentId) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut client = process.client();
        let attachment = attach(&mut client, session_id);
        match client.request::<_, terminal_core::AcquireControlResponse>(
            MessageKind::AcquireControlRequest,
            MessageKind::AcquireControlResponse,
            &AcquireControlRequest {
                session_id,
                attachment_id: attachment.attachment_id,
            },
        ) {
            Ok(_) => return (client, attachment.attachment_id),
            Err(ClientError::Remote {
                code: ErrorCode::ControlBusy,
                ..
            }) if Instant::now() < deadline => {
                drop(client);
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("unexpected control error: {error}"),
        }
    }
}

fn send_text(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    text: &str,
) {
    client
        .request::<_, terminal_core::TextInputResponse>(
            MessageKind::TextInputRequest,
            MessageKind::TextInputResponse,
            &TextInputRequest {
                session_id,
                attachment_id,
                text: text.to_owned(),
            },
        )
        .expect("send text");
}

fn snapshot_once(process: &DaemonProcess, session_id: SessionId) -> FullSnapshot {
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    let response = client
        .request::<_, terminal_core::SnapshotResponse>(
            MessageKind::SnapshotRequest,
            MessageKind::SnapshotResponse,
            &SnapshotRequest {
                session_id,
                attachment_id: attachment.attachment_id,
            },
        )
        .expect("snapshot");
    let _ = client.request::<_, terminal_core::DetachSessionResponse>(
        MessageKind::DetachSessionRequest,
        MessageKind::DetachSessionResponse,
        &DetachSessionRequest {
            session_id,
            attachment_id: attachment.attachment_id,
        },
    );
    response.snapshot
}

fn snapshot_text(snapshot: &FullSnapshot) -> String {
    let mut output = String::new();
    for (row_index, row) in snapshot.rows.iter().enumerate() {
        let mut cells: Vec<String> = row
            .iter()
            .filter(|cell| cell.width != 0)
            .map(|cell| {
                let mut value = String::new();
                value.push(cell.base);
                value.extend(cell.zero_width.iter().copied());
                value
            })
            .collect();
        while cells.last().is_some_and(|cell| cell == " ") {
            cells.pop();
        }
        output.push_str(&cells.concat());
        if row_index + 1 < snapshot.rows.len() {
            output.push('\n');
        }
    }
    output
}

fn wait_for_text(process: &DaemonProcess, session_id: SessionId, marker: &str) -> FullSnapshot {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot = snapshot_once(process, session_id);
        if snapshot_text(&snapshot).contains(marker) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "snapshot never contained {marker:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn handshake_must_precede_commands() {
    let process = DaemonProcess::start();
    let mut stream = UnixStream::connect(&process.socket).expect("connect raw client");
    write_message(
        &mut stream,
        MessageKind::ListSessionsRequest,
        7,
        &ListSessionsRequest,
    )
    .expect("write invalid first message");
    let frame = read_frame(&mut stream).expect("read handshake error");
    assert_eq!(
        MessageKind::try_from(frame.header.message_kind).unwrap(),
        MessageKind::Error
    );
    let error: ErrorResponse = decode_body(&frame.body).expect("decode handshake error");
    assert_eq!(error.code, ErrorCode::BadRequest);
}

#[test]
fn controller_busy_is_reported_and_disconnect_releases_control() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut first = process.client();
    let first_attachment = attach(&mut first, session_id);
    acquire(&mut first, session_id, first_attachment.attachment_id);

    let mut second = process.client();
    let second_attachment = attach(&mut second, session_id);
    let error = second
        .request::<_, terminal_core::AcquireControlResponse>(
            MessageKind::AcquireControlRequest,
            MessageKind::AcquireControlResponse,
            &AcquireControlRequest {
                session_id,
                attachment_id: second_attachment.attachment_id,
            },
        )
        .expect_err("second controller acquisition should fail");
    assert!(matches!(
        error,
        ClientError::Remote {
            code: ErrorCode::ControlBusy,
            ..
        }
    ));
    drop(first);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut replacement = process.client();
        let attachment = attach(&mut replacement, session_id);
        match replacement.request::<_, terminal_core::AcquireControlResponse>(
            MessageKind::AcquireControlRequest,
            MessageKind::AcquireControlResponse,
            &AcquireControlRequest {
                session_id,
                attachment_id: attachment.attachment_id,
            },
        ) {
            Ok(_) => break,
            Err(ClientError::Remote {
                code: ErrorCode::ControlBusy,
                ..
            }) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Err(error) => panic!("unexpected control error: {error}"),
        }
    }
}

#[test]
fn persistence_and_detached_output_survive_client_disconnects() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "printf 'before-disconnect\\n'\n",
    );
    drop(client);

    let _ = wait_for_text(&process, session_id, "before-disconnect");
    let (mut next_client, next_attachment_id) = controller_client(&process, session_id);
    send_text(
        &mut next_client,
        session_id,
        next_attachment_id,
        "sleep 0.25; printf 'detached-output-marker\\n'\n",
    );
    drop(next_client);

    let snapshot = wait_for_text(&process, session_id, "detached-output-marker");
    let text = snapshot_text(&snapshot);
    assert!(text.contains("before-disconnect"));
    assert!(text.contains("detached-output-marker"));
}

#[test]
fn one_connection_can_attach_and_route_two_sessions() {
    let process = DaemonProcess::start();
    let first_session = process.create_session();
    let second_session = process.create_session();
    let mut client = process.client();

    let first = attach(&mut client, first_session);
    let second = attach(&mut client, second_session);
    assert_ne!(first.attachment_id, second.attachment_id);

    let first_snapshot: terminal_core::SnapshotResponse = client
        .request::<_, terminal_core::SnapshotResponse>(
            MessageKind::SnapshotRequest,
            MessageKind::SnapshotResponse,
            &SnapshotRequest {
                session_id: first_session,
                attachment_id: first.attachment_id,
            },
        )
        .expect("route first session snapshot");
    let second_snapshot: terminal_core::SnapshotResponse = client
        .request::<_, terminal_core::SnapshotResponse>(
            MessageKind::SnapshotRequest,
            MessageKind::SnapshotResponse,
            &SnapshotRequest {
                session_id: second_session,
                attachment_id: second.attachment_id,
            },
        )
        .expect("route second session snapshot");

    assert_eq!(first_snapshot.snapshot.session_id, first_session);
    assert_eq!(second_snapshot.snapshot.session_id, second_session);
}

#[test]
fn resize_updates_term_and_pty_dimensions() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    client
        .request::<_, terminal_core::ResizeResponse>(
            MessageKind::ResizeRequest,
            MessageKind::ResizeResponse,
            &terminal_core::ResizeRequest {
                session_id,
                attachment_id: attachment.attachment_id,
                size: GridSize::new(100, 30),
            },
        )
        .expect("resize");
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "stty size\n",
    );
    drop(client);

    let snapshot = wait_for_text(&process, session_id, "30 100");
    assert_eq!(snapshot.rows.len(), 30);
    assert!(snapshot.rows.iter().all(|row| row.len() == 100));
}

#[test]
fn alternate_screen_changes_and_restores_the_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "printf '\\033[?1049h'; printf '\\101\\114\\124\\055\\123\\103\\122\\105\\105\\116'\n",
    );
    drop(client);

    let alt_snapshot = wait_for_text(&process, session_id, "ALT-SCREEN");
    assert!(snapshot_text(&alt_snapshot).contains("ALT-SCREEN"));

    let (mut leave_client, leave_attachment_id) = controller_client(&process, session_id);
    send_text(
        &mut leave_client,
        session_id,
        leave_attachment_id,
        "printf '\\033[?1049l'\n",
    );
    drop(leave_client);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snapshot = snapshot_once(&process, session_id);
        assert_eq!(snapshot.rows.len(), 24);
        if !snapshot_text(&snapshot).contains("ALT-SCREEN") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "alternate screen did not restore"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn unicode_wide_combining_and_style_cells_are_structured() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "printf 'ASCII-Ω-界-é-\\033[31mRED\\033[1mBOLD\\033[0m\\n'; printf '\\123\\124\\131\\114\\105\\055\\104\\117\\116\\105\\n'\n",
    );
    drop(client);

    let snapshot = wait_for_text(&process, session_id, "STYLE-DONE");
    assert!(snapshot.rows.iter().flatten().any(|cell| cell.base == 'Ω'));
    assert!(
        snapshot
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.base == '界' && cell.width == 2)
    );
    assert!(snapshot.rows.iter().flatten().any(|cell| cell.width == 0));
    assert!(
        snapshot
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.zero_width.contains(&'́'))
    );
    assert!(
        snapshot
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.fg == ColorWire::Indexed(1))
    );
    assert!(
        snapshot
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.base == 'B' && cell.attrs & 0b10 != 0)
    );
    assert!(snapshot.rows.iter().all(|row| row.len() == 80));
}
