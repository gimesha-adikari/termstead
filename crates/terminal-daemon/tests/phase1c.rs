#![cfg(target_os = "linux")]

mod support;

use std::fs;
use std::thread;
use std::time::Duration;

use support::{DaemonProcess, acquire, attach, send_text, snapshot_once, snapshot_text};
use terminal_core::{
    DetachSessionRequest, ListSessionsRequest, ListSessionsResponse, ReleaseControlRequest,
    ResizeRequest, SessionLifecycle,
};
use terminal_ipc::{MessageKind, read_frame, write_message};

fn process_count(pid: u32, entry: &str) -> usize {
    fs::read_dir(format!("/proc/{pid}/{entry}"))
        .map(|entries| entries.flatten().count())
        .unwrap_or_default()
}

fn release(
    client: &mut terminal_ipc::Client,
    session_id: terminal_core::SessionId,
    attachment_id: terminal_core::AttachmentId,
) {
    client
        .request::<_, terminal_core::ReleaseControlResponse>(
            MessageKind::ReleaseControlRequest,
            MessageKind::ReleaseControlResponse,
            &ReleaseControlRequest {
                session_id,
                attachment_id,
            },
        )
        .expect("release control");
}

fn detach(
    client: &mut terminal_ipc::Client,
    session_id: terminal_core::SessionId,
    attachment_id: terminal_core::AttachmentId,
) {
    client
        .request::<_, terminal_core::DetachSessionResponse>(
            MessageKind::DetachSessionRequest,
            MessageKind::DetachSessionResponse,
            &DetachSessionRequest {
                session_id,
                attachment_id,
            },
        )
        .expect("detach");
}

#[test]
fn attachment_churn_returns_to_a_bounded_process_shape() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let baseline_threads = process_count(process.pid(), "task");
    let baseline_fds = process_count(process.pid(), "fd");

    for cycle in 0..100 {
        let mut client = process.client();
        let attachment = attach(&mut client, session_id);
        acquire(&mut client, session_id, attachment.attachment_id);
        send_text(
            &mut client,
            session_id,
            attachment.attachment_id,
            &format!("printf 'attachment-churn-{cycle}\\n'\n"),
        );
        release(&mut client, session_id, attachment.attachment_id);
        detach(&mut client, session_id, attachment.attachment_id);
    }

    thread::sleep(Duration::from_millis(100));
    let snapshot = snapshot_once(&process, session_id);
    assert!(snapshot_text(&snapshot).contains("attachment-churn-99"));
    assert!(process_count(process.pid(), "task") <= baseline_threads + 3);
    assert!(process_count(process.pid(), "fd") <= baseline_fds + 3);
}

#[test]
fn malformed_clients_do_not_affect_a_following_request() {
    let process = DaemonProcess::start();
    for _ in 0..100 {
        let mut stream = process.raw_stream();
        write_message(
            &mut stream,
            MessageKind::ListSessionsRequest,
            1,
            &ListSessionsRequest,
        )
        .expect("write malformed handshake");
        let frame = read_frame(&mut stream).expect("read malformed-handshake response");
        assert_eq!(
            MessageKind::try_from(frame.header.message_kind).unwrap(),
            MessageKind::Error
        );
    }

    let mut client = process.client();
    let response: ListSessionsResponse = client
        .request(
            MessageKind::ListSessionsRequest,
            MessageKind::ListSessionsResponse,
            &ListSessionsRequest,
        )
        .expect("daemon remains responsive");
    assert!(response.sessions.is_empty());
}

#[test]
fn resize_storm_preserves_a_valid_final_snapshot() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    let sizes = [
        terminal_core::GridSize::new(80, 24),
        terminal_core::GridSize::new(120, 40),
        terminal_core::GridSize::new(160, 50),
        terminal_core::GridSize::new(100, 30),
    ];

    for cycle in 0..40 {
        let size = sizes[cycle % sizes.len()];
        client
            .request::<_, terminal_core::ResizeResponse>(
                MessageKind::ResizeRequest,
                MessageKind::ResizeResponse,
                &ResizeRequest {
                    session_id,
                    attachment_id: attachment.attachment_id,
                    size,
                },
            )
            .expect("resize");
        send_text(
            &mut client,
            session_id,
            attachment.attachment_id,
            &format!("printf 'resize-storm-{cycle}\\n'\n"),
        );
    }

    let snapshot = snapshot_once(&process, session_id);
    assert_eq!(snapshot.size, sizes[39 % sizes.len()]);
    assert!(
        snapshot
            .rows
            .iter()
            .all(|row| row.len() == usize::from(snapshot.size.columns))
    );
}

#[test]
fn detached_output_stays_bounded_and_session_remains_snapshot_correct() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "i=0; while [ $i -lt 5000 ]; do printf 'bounded-output-%s\\n' \"$i\"; i=$((i+1)); done; printf 'detached-stress-marker\\n'\n",
    );
    drop(client);

    let snapshot = support::wait_for_text(&process, session_id, "detached-stress-marker");
    assert!(snapshot_text(&snapshot).contains("detached-stress-marker"));
    assert!(
        snapshot
            .rows
            .iter()
            .all(|row| row.len() == usize::from(snapshot.size.columns))
    );
}

#[test]
fn exited_session_is_reclaimed_without_breaking_list() {
    let process = DaemonProcess::start();
    let baseline_threads = process_count(process.pid(), "task");
    let baseline_fds = process_count(process.pid(), "fd");
    for cycle in 0..25 {
        let session_id = process.create_session();
        let mut client = process.client();
        let attachment = attach(&mut client, session_id);
        acquire(&mut client, session_id, attachment.attachment_id);
        send_text(
            &mut client,
            session_id,
            attachment.attachment_id,
            &format!("printf 'exit-cycle-{cycle}\\n'; exit\n"),
        );
        drop(client);
    }
    let mut client = process.client();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let response: ListSessionsResponse = loop {
        let response: ListSessionsResponse = client
            .request(
                MessageKind::ListSessionsRequest,
                MessageKind::ListSessionsResponse,
                &ListSessionsRequest,
            )
            .expect("list sessions after exits");
        if response.sessions.len() == 25
            && response
                .sessions
                .iter()
                .all(|summary| summary.lifecycle == SessionLifecycle::Exited)
        {
            break response;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sessions did not exit in time"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(response.sessions.len(), 25);
    while std::time::Instant::now() < deadline
        && process_count(process.pid(), "task") > baseline_threads + 5
    {
        thread::sleep(Duration::from_millis(20));
    }
    let final_threads = process_count(process.pid(), "task");
    let final_fds = process_count(process.pid(), "fd");
    println!(
        "exit churn resources: threads {baseline_threads}->{final_threads}, fds {baseline_fds}->{final_fds}"
    );
    assert!(final_threads <= baseline_threads + 5);
    assert!(final_fds <= baseline_fds + 3);
}

#[test]
fn exited_session_retains_final_snapshot_after_engine_cleanup() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    send_text(
        &mut client,
        session_id,
        attachment.attachment_id,
        "printf 'final-exit-snapshot-marker\\n'; exit\n",
    );
    drop(client);

    let snapshot = support::wait_for_text(&process, session_id, "final-exit-snapshot-marker");
    assert!(snapshot_text(&snapshot).contains("final-exit-snapshot-marker"));
    assert!(
        snapshot
            .rows
            .iter()
            .all(|row| { row.len() == usize::from(snapshot.size.columns) })
    );
}
