#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, CellWire, ColorWire, DeltaSyncResponse,
    DetachSessionRequest, ErrorCode, FullSnapshot, GridSize, RenderDelta, RequestDeltasRequest,
    ResizeRequest, SessionId, SnapshotRequest, TextInputRequest,
};
use terminal_ipc::{CAP_RENDER_DELTA_V1, Client, ClientError, MessageKind};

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
            "termstead-phase1a-{}-{unique}.sock",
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
        client
            .request::<_, terminal_core::CreateSessionResponse>(
                MessageKind::CreateSessionRequest,
                MessageKind::CreateSessionResponse,
                &terminal_core::CreateSessionRequest {
                    cwd: None,
                    shell: Some(b"/bin/sh".to_vec()),
                    argv: Vec::new(),
                    size: GridSize::default(),
                },
            )
            .expect("create shell session")
            .session_id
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

fn attach(client: &mut Client, session_id: SessionId) -> terminal_core::AttachmentId {
    client
        .request::<_, terminal_core::AttachSessionResponse>(
            MessageKind::AttachSessionRequest,
            MessageKind::AttachSessionResponse,
            &AttachSessionRequest { session_id },
        )
        .expect("attach session")
        .attachment_id
}

fn controller_client(
    process: &DaemonProcess,
    session_id: SessionId,
) -> (Client, terminal_core::AttachmentId) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut client = process.client();
        let attachment_id = attach(&mut client, session_id);
        match client.request::<_, terminal_core::AcquireControlResponse>(
            MessageKind::AcquireControlRequest,
            MessageKind::AcquireControlResponse,
            &AcquireControlRequest {
                session_id,
                attachment_id,
            },
        ) {
            Ok(_) => return (client, attachment_id),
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

fn snapshot_for_attachment(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) -> FullSnapshot {
    client
        .request::<_, terminal_core::SnapshotResponse>(
            MessageKind::SnapshotRequest,
            MessageKind::SnapshotResponse,
            &SnapshotRequest {
                session_id,
                attachment_id,
            },
        )
        .expect("snapshot")
        .snapshot
}

fn observer_with_snapshot(
    process: &DaemonProcess,
    session_id: SessionId,
) -> (Client, terminal_core::AttachmentId, FullSnapshot) {
    let mut client = process.client();
    assert_ne!(client.daemon_capabilities() & CAP_RENDER_DELTA_V1, 0);
    let attachment_id = attach(&mut client, session_id);
    let snapshot = snapshot_for_attachment(&mut client, session_id, attachment_id);
    (client, attachment_id, snapshot)
}

fn fresh_snapshot(process: &DaemonProcess, session_id: SessionId) -> FullSnapshot {
    let mut client = process.client();
    let attachment_id = attach(&mut client, session_id);
    let snapshot = snapshot_for_attachment(&mut client, session_id, attachment_id);
    let _ = client.request::<_, terminal_core::DetachSessionResponse>(
        MessageKind::DetachSessionRequest,
        MessageKind::DetachSessionResponse,
        &DetachSessionRequest {
            session_id,
            attachment_id,
        },
    );
    snapshot
}

fn request_deltas(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    from_revision: terminal_core::Revision,
) -> DeltaSyncResponse {
    client
        .request::<_, DeltaSyncResponse>(
            MessageKind::RequestDeltasRequest,
            MessageKind::RequestDeltasResponse,
            &RequestDeltasRequest {
                session_id,
                attachment_id,
                from_revision,
            },
        )
        .expect("request deltas")
}

fn wait_for_deltas(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    from_revision: terminal_core::Revision,
) -> Vec<RenderDelta> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match request_deltas(client, session_id, attachment_id, from_revision) {
            DeltaSyncResponse::Deltas {
                deltas,
                current_revision,
            } if current_revision > from_revision && !deltas.is_empty() => return deltas,
            DeltaSyncResponse::Deltas { .. } if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            DeltaSyncResponse::SnapshotRequired { .. } => {
                panic!("delta chain unexpectedly requires a snapshot")
            }
            _ => panic!("render delta did not arrive before timeout"),
        }
    }
}

fn drain_deltas_until_quiet(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    from_revision: terminal_core::Revision,
) -> Vec<RenderDelta> {
    let deadline = Instant::now() + Duration::from_secs(3);
    // A shell can emit the command echo, mode transition, command output, and prompt in
    // separate PTY wakeups. Wait long enough for that final prompt before comparing against a
    // fresh snapshot; returning on the first quiet gap makes this equivalence test flaky under
    // parallel workspace load.
    let mut quiet_deadline = Instant::now() + Duration::from_millis(500);
    let mut current = from_revision;
    let mut collected = Vec::new();

    loop {
        match request_deltas(client, session_id, attachment_id, current) {
            DeltaSyncResponse::Deltas {
                deltas,
                current_revision,
            } if !deltas.is_empty() => {
                assert_chain(&deltas, current);
                current = current_revision;
                collected.extend(deltas);
                quiet_deadline = Instant::now() + Duration::from_millis(500);
            }
            DeltaSyncResponse::Deltas { .. } if Instant::now() >= quiet_deadline => {
                return collected;
            }
            DeltaSyncResponse::Deltas { .. } => {}
            DeltaSyncResponse::SnapshotRequired { .. } => {
                panic!("delta chain unexpectedly requires a snapshot")
            }
        }

        assert!(Instant::now() < deadline, "render deltas did not settle");
        thread::sleep(Duration::from_millis(10));
    }
}

fn blank_cell() -> CellWire {
    CellWire {
        base: ' ',
        zero_width: Vec::new(),
        fg: ColorWire::Default,
        bg: ColorWire::Default,
        underline_color: None,
        attrs: 0,
        width: 1,
        hyperlink: None,
    }
}

fn apply_delta(snapshot: &mut FullSnapshot, delta: &RenderDelta) {
    assert_eq!(snapshot.session_id, delta.session_id);
    assert_eq!(snapshot.revision, delta.base_revision);

    if let Some(size) = delta.size {
        snapshot.size = size;
        snapshot.rows = vec![vec![blank_cell(); usize::from(size.columns)]; usize::from(size.rows)];
    }
    if let Some(title) = &delta.title {
        snapshot.title = title.clone();
    }
    if let Some(display_offset) = delta.display_offset {
        snapshot.display_offset = display_offset;
    }
    if let Some(cursor) = &delta.cursor {
        snapshot.cursor = cursor.clone();
    }

    for row_delta in &delta.rows {
        let row = snapshot
            .rows
            .get_mut(usize::from(row_delta.row))
            .expect("delta row is in the snapshot");
        let start = usize::from(row_delta.start_column);
        let end = start + row_delta.cells.len();
        assert!(end <= row.len(), "delta row range exceeds snapshot row");
        row[start..end].clone_from_slice(&row_delta.cells);
    }
    snapshot.revision = delta.new_revision;
}

fn assert_chain(deltas: &[RenderDelta], mut expected: terminal_core::Revision) {
    for delta in deltas {
        assert_eq!(delta.base_revision, expected);
        expected = delta.new_revision;
    }
}

#[test]
fn snapshot_plus_multiple_delta_bursts_equals_fresh_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, base) = observer_with_snapshot(&process, session_id);
    let (mut controller, controller_id) = controller_client(&process, session_id);

    send_text(
        &mut controller,
        session_id,
        controller_id,
        "printf 'delta-one\\n'\n",
    );
    let first = wait_for_deltas(&mut observer, session_id, observer_id, base.revision);
    assert_chain(&first, base.revision);
    let mut reconstructed = base.clone();
    for delta in &first {
        apply_delta(&mut reconstructed, delta);
    }
    let first_tail = drain_deltas_until_quiet(
        &mut observer,
        session_id,
        observer_id,
        reconstructed.revision,
    );
    for delta in &first_tail {
        apply_delta(&mut reconstructed, delta);
    }
    let first_revision = reconstructed.revision;

    send_text(
        &mut controller,
        session_id,
        controller_id,
        "printf '\\033[31mRED\\033[0m\\n'\n",
    );
    let second = wait_for_deltas(&mut observer, session_id, observer_id, first_revision);
    assert_chain(&second, first_revision);
    for delta in &second {
        apply_delta(&mut reconstructed, delta);
    }
    let second_tail = drain_deltas_until_quiet(
        &mut observer,
        session_id,
        observer_id,
        reconstructed.revision,
    );
    for delta in &second_tail {
        apply_delta(&mut reconstructed, delta);
    }
    drop(controller);

    let fresh = fresh_snapshot(&process, session_id);
    assert_eq!(reconstructed, fresh);
    assert!(
        first
            .iter()
            .flat_map(|delta| &delta.rows)
            .map(|row| row.cells.len())
            .sum::<usize>()
            < 80 * 24,
        "localized updates should not serialize a full viewport"
    );
}

#[test]
fn unicode_and_style_deltas_equal_fresh_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, base) = observer_with_snapshot(&process, session_id);
    let (mut controller, controller_id) = controller_client(&process, session_id);

    send_text(
        &mut controller,
        session_id,
        controller_id,
        "printf 'ASCII-Ω-界-é-\\033[31mRED\\033[1mBOLD\\033[0m\\n'; printf '\\033]8;;https://example.com\\033\\\\LINK\\033]8;;\\033\\\\\\n'\n",
    );
    let deltas = wait_for_deltas(&mut observer, session_id, observer_id, base.revision);
    let mut reconstructed = base;
    for delta in &deltas {
        apply_delta(&mut reconstructed, delta);
    }
    let tail = drain_deltas_until_quiet(
        &mut observer,
        session_id,
        observer_id,
        reconstructed.revision,
    );
    for delta in &tail {
        apply_delta(&mut reconstructed, delta);
    }
    drop(controller);

    let fresh = fresh_snapshot(&process, session_id);
    assert_eq!(reconstructed, fresh);
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.base == 'Ω')
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.base == '界' && cell.width == 2)
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.width == 0)
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.zero_width.contains(&'́'))
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.fg == ColorWire::Indexed(1))
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.base == 'B' && cell.attrs & 0b10 != 0)
    );
    assert!(
        reconstructed
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.hyperlink.as_deref() == Some("https://example.com"))
    );
}

#[test]
fn resize_delta_equals_fresh_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, base) = observer_with_snapshot(&process, session_id);
    let (mut controller, controller_id) = controller_client(&process, session_id);

    controller
        .request::<_, terminal_core::ResizeResponse>(
            MessageKind::ResizeRequest,
            MessageKind::ResizeResponse,
            &ResizeRequest {
                session_id,
                attachment_id: controller_id,
                size: GridSize::new(100, 30),
            },
        )
        .expect("resize");

    let deltas = wait_for_deltas(&mut observer, session_id, observer_id, base.revision);
    assert_chain(&deltas, base.revision);
    let mut reconstructed = base;
    for delta in &deltas {
        apply_delta(&mut reconstructed, delta);
    }
    drop(controller);

    let fresh = fresh_snapshot(&process, session_id);
    assert_eq!(reconstructed, fresh);
    assert_eq!(reconstructed.size, GridSize::new(100, 30));
}

#[test]
fn alternate_screen_deltas_restore_the_primary_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, base) = observer_with_snapshot(&process, session_id);
    let (mut controller, controller_id) = controller_client(&process, session_id);

    send_text(
        &mut controller,
        session_id,
        controller_id,
        "printf '\\033[?1049h'; printf '\\101\\114\\124\\055\\123\\103\\122\\105\\105\\116'\n",
    );
    let enter_deltas =
        drain_deltas_until_quiet(&mut observer, session_id, observer_id, base.revision);
    let mut alternate = base.clone();
    for delta in &enter_deltas {
        apply_delta(&mut alternate, delta);
    }
    assert!(snapshot_text(&alternate).contains("ALT-SCREEN"));
    assert_eq!(alternate, fresh_snapshot(&process, session_id));

    send_text(
        &mut controller,
        session_id,
        controller_id,
        "printf '\\033[?1049l'\n",
    );
    let leave_deltas =
        drain_deltas_until_quiet(&mut observer, session_id, observer_id, alternate.revision);
    for delta in &leave_deltas {
        apply_delta(&mut alternate, delta);
    }
    drop(controller);

    assert_eq!(alternate, fresh_snapshot(&process, session_id));
    assert!(!snapshot_text(&alternate).contains("ALT-SCREEN"));
}

#[test]
fn current_revision_returns_zero_deltas_and_future_is_rejected() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, _base) = observer_with_snapshot(&process, session_id);
    let current = snapshot_for_attachment(&mut observer, session_id, observer_id);

    assert!(matches!(
        request_deltas(&mut observer, session_id, observer_id, current.revision),
        DeltaSyncResponse::Deltas {
            deltas,
            current_revision
        } if deltas.is_empty() && current_revision == current.revision
    ));

    let error = observer
        .request::<_, DeltaSyncResponse>(
            MessageKind::RequestDeltasRequest,
            MessageKind::RequestDeltasResponse,
            &RequestDeltasRequest {
                session_id,
                attachment_id: observer_id,
                from_revision: terminal_core::Revision(current.revision.0 + 1),
            },
        )
        .expect_err("future revision should be rejected");
    assert!(matches!(
        error,
        ClientError::Remote {
            code: ErrorCode::BadRequest,
            ..
        }
    ));
}

#[test]
fn evicted_delta_chain_requires_snapshot_recovery() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut observer, observer_id, base) = observer_with_snapshot(&process, session_id);
    let (mut controller, controller_id) = controller_client(&process, session_id);
    for index in 0..257_u16 {
        send_text(
            &mut controller,
            session_id,
            controller_id,
            &format!("printf 'evict-{index:03}\\n'\n"),
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = snapshot_for_attachment(&mut observer, session_id, observer_id);
            if snapshot_text(&snapshot).contains(&format!("evict-{index:03}")) {
                break;
            }
            assert!(Instant::now() < deadline, "terminal output did not arrive");
            thread::sleep(Duration::from_millis(5));
        }
    }

    let current = snapshot_for_attachment(&mut observer, session_id, observer_id).revision;
    assert!(current.0 > base.revision.0 + 256);
    assert!(matches!(
        request_deltas(&mut observer, session_id, observer_id, base.revision),
        DeltaSyncResponse::SnapshotRequired { current_revision } if current_revision == current
    ));
    drop(controller);
    let snapshot = fresh_snapshot(&process, session_id);
    assert_eq!(snapshot.revision, current);
}

#[test]
fn detached_session_keeps_processing_and_recovers_with_a_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut initial_client = process.client();
    let initial_attachment = attach(&mut initial_client, session_id);
    client_acquire(&mut initial_client, session_id, initial_attachment);
    let base = snapshot_for_attachment(&mut initial_client, session_id, initial_attachment);

    send_text(
        &mut initial_client,
        session_id,
        initial_attachment,
        "sleep 0.25; printf '\\104\\105\\124\\101\\103\\110\\105\\104-\\117\\125\\124\\120\\125\\124\\n'\n",
    );
    drop(initial_client);
    thread::sleep(Duration::from_millis(600));

    let mut replacement = process.client();
    let replacement_attachment = attach(&mut replacement, session_id);
    let snapshot = snapshot_for_attachment(&mut replacement, session_id, replacement_attachment);
    assert!(snapshot_text(&snapshot).contains("DETACHED-OUTPUT"));
    assert!(snapshot.revision > base.revision);
    assert!(matches!(
        request_deltas(
            &mut replacement,
            session_id,
            replacement_attachment,
            base.revision,
        ),
        DeltaSyncResponse::SnapshotRequired { current_revision }
            if current_revision == snapshot.revision
    ));
}

fn client_acquire(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) {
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

fn snapshot_text(snapshot: &FullSnapshot) -> String {
    let mut output = String::new();
    for (row_index, row) in snapshot.rows.iter().enumerate() {
        for cell in row.iter().filter(|cell| cell.width != 0) {
            output.push(cell.base);
            output.extend(cell.zero_width.iter().copied());
        }
        if row_index + 1 < snapshot.rows.len() {
            output.push('\n');
        }
    }
    output
}
