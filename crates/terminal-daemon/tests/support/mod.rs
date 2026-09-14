use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, CreateSessionRequest, DetachSessionRequest,
    FullSnapshot, GridSize, SessionId, SnapshotRequest, TextInputRequest,
};
use terminal_ipc::{Client, MessageKind};

pub struct DaemonProcess {
    child: Child,
    socket: PathBuf,
}

impl DaemonProcess {
    pub fn start() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let socket = std::env::temp_dir().join(format!(
            "termstead-phase1b-{}-{unique}.sock",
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

    pub fn client(&self) -> Client {
        Client::connect(&self.socket).expect("connect to terminald")
    }

    pub fn raw_stream(&self) -> UnixStream {
        UnixStream::connect(&self.socket).expect("connect raw client")
    }

    #[allow(dead_code)]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn create_session(&self) -> SessionId {
        let mut client = self.client();
        client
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
            .expect("create shell session")
            .session_id
    }

    #[allow(dead_code)]
    pub fn probe_path() -> &'static str {
        env!("CARGO_BIN_EXE_termprobe")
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

pub fn attach(client: &mut Client, session_id: SessionId) -> terminal_core::AttachSessionResponse {
    client
        .request::<_, terminal_core::AttachSessionResponse>(
            MessageKind::AttachSessionRequest,
            MessageKind::AttachSessionResponse,
            &AttachSessionRequest { session_id },
        )
        .expect("attach session")
}

pub fn acquire(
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

pub fn send_text(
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

pub fn snapshot_once(process: &DaemonProcess, session_id: SessionId) -> FullSnapshot {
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

pub fn snapshot_text(snapshot: &FullSnapshot) -> String {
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

pub fn wait_for_text(process: &DaemonProcess, session_id: SessionId, marker: &str) -> FullSnapshot {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let snapshot = snapshot_once(process, session_id);
        if snapshot_text(&snapshot).contains(marker) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "snapshot never contained {marker:?}; latest text={:?}",
            snapshot_text(&snapshot)
        );
        thread::sleep(Duration::from_millis(20));
    }
}
