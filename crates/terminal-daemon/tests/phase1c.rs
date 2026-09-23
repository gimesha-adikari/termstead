#![cfg(target_os = "linux")]

mod support;

use std::fs;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

use support::{DaemonProcess, acquire, attach, send_text, snapshot_once, snapshot_text};
use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, ClientHello, DaemonHello, DetachSessionRequest,
    ListSessionsRequest, ListSessionsResponse, ReleaseControlRequest, ResizeRequest,
    SessionControlState, SessionLifecycle,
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

fn read_response_frame(
    stream: &mut UnixStream,
    request_id: u64,
    expected: MessageKind,
) -> terminal_ipc::Frame {
    loop {
        let frame = read_frame(stream).expect("read current-protocol response");
        if frame.header.request_id == 0 {
            continue;
        }
        assert_eq!(frame.header.request_id, request_id);
        assert_eq!(
            MessageKind::try_from(frame.header.message_kind).unwrap(),
            expected
        );
        return frame;
    }
}

fn current_protocol_handshake(stream: &mut UnixStream) {
    write_message(
        stream,
        MessageKind::ClientHello,
        1,
        &ClientHello {
            protocol_minor: terminal_ipc::PROTOCOL_MINOR,
            client_version: "m5-phase1c-test".to_owned(),
            minimum_daemon_minor: terminal_ipc::MIN_PROTOCOL_MINOR,
            capabilities: terminal_ipc::CAPABILITIES_V3,
        },
    )
    .expect("write current-protocol handshake");
    let frame = read_response_frame(stream, 1, MessageKind::DaemonHello);
    let hello: DaemonHello = terminal_ipc::decode_body(&frame.body).expect("decode daemon hello");
    assert_eq!(hello.protocol_minor, terminal_ipc::PROTOCOL_MINOR);
    assert_ne!(
        hello.capabilities & terminal_ipc::CAP_SESSION_LIFECYCLE_V1,
        0
    );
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

#[test]
fn terminate_session_is_an_explicit_daemon_authoritative_request() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut stream = process.raw_stream();
    write_message(
        &mut stream,
        MessageKind::ClientHello,
        1,
        &terminal_core::ClientHello {
            protocol_minor: terminal_ipc::PROTOCOL_MINOR,
            client_version: "m5-test".to_owned(),
            minimum_daemon_minor: terminal_ipc::MIN_PROTOCOL_MINOR,
            capabilities: terminal_ipc::CAPABILITIES_V3,
        },
    )
    .expect("write M5 handshake");
    let hello = read_frame(&mut stream).expect("read M5 handshake");
    assert_eq!(
        MessageKind::try_from(hello.header.message_kind).unwrap(),
        MessageKind::DaemonHello
    );
    let _: terminal_core::DaemonHello =
        terminal_ipc::decode_body(&hello.body).expect("decode M5 handshake");
    write_message(
        &mut stream,
        MessageKind::TerminateSessionRequest,
        2,
        &terminal_core::TerminateSessionRequest { session_id },
    )
    .expect("write terminate request");
    let frame = read_frame(&mut stream).expect("read terminate response");
    assert_eq!(frame.header.request_id, 2);
    assert_eq!(
        MessageKind::try_from(frame.header.message_kind).unwrap(),
        MessageKind::TerminateSessionResponse
    );
    let response: terminal_core::TerminateSessionResponse =
        terminal_ipc::decode_body(&frame.body).expect("decode terminate response");
    assert_eq!(response.session_id, session_id);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        write_message(
            &mut stream,
            MessageKind::ListSessionsRequest,
            3,
            &ListSessionsRequest,
        )
        .expect("write list after termination");
        let frame = read_frame(&mut stream).expect("read list after termination");
        let listed: ListSessionsResponse =
            terminal_ipc::decode_body(&frame.body).expect("decode list after termination");
        if listed.sessions.iter().any(|summary| {
            summary.session_id == session_id && summary.lifecycle == SessionLifecycle::Exited
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "terminated session did not reach Exited lifecycle"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn lifecycle_metadata_and_termination_are_scoped_to_the_selected_session() {
    let process = DaemonProcess::start();
    let first_session = process.create_session();
    let second_session = process.create_session();
    let mut stream = process.raw_stream();
    current_protocol_handshake(&mut stream);

    write_message(
        &mut stream,
        MessageKind::ListSessionsRequest,
        2,
        &ListSessionsRequest,
    )
    .expect("list detached sessions");
    let listed: ListSessionsResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 2, MessageKind::ListSessionsResponse).body,
    )
    .expect("decode detached session list");
    assert_eq!(
        listed
            .sessions
            .iter()
            .find(|session| session.session_id == first_session)
            .expect("first session listed")
            .control_state,
        SessionControlState::Detached
    );
    assert_eq!(
        listed
            .sessions
            .iter()
            .find(|session| session.session_id == second_session)
            .expect("second session listed")
            .control_state,
        SessionControlState::Detached
    );

    write_message(
        &mut stream,
        MessageKind::AttachSessionRequest,
        3,
        &AttachSessionRequest {
            session_id: first_session,
        },
    )
    .expect("attach first session");
    let attachment: terminal_core::AttachSessionResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 3, MessageKind::AttachSessionResponse).body,
    )
    .expect("decode attachment");
    write_message(
        &mut stream,
        MessageKind::AcquireControlRequest,
        4,
        &AcquireControlRequest {
            session_id: first_session,
            attachment_id: attachment.attachment_id,
        },
    )
    .expect("acquire first-session control");
    let _: terminal_core::AcquireControlResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 4, MessageKind::AcquireControlResponse).body,
    )
    .expect("decode control response");

    write_message(
        &mut stream,
        MessageKind::ListSessionsRequest,
        5,
        &ListSessionsRequest,
    )
    .expect("list controlled session");
    let listed: ListSessionsResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 5, MessageKind::ListSessionsResponse).body,
    )
    .expect("decode controlled session list");
    assert_eq!(
        listed
            .sessions
            .iter()
            .find(|session| session.session_id == first_session)
            .expect("controlled first session listed")
            .control_state,
        SessionControlState::Controlled
    );

    write_message(
        &mut stream,
        MessageKind::TerminateSessionRequest,
        6,
        &terminal_core::TerminateSessionRequest {
            session_id: second_session,
        },
    )
    .expect("terminate second session");
    let terminated: terminal_core::TerminateSessionResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 6, MessageKind::TerminateSessionResponse).body,
    )
    .expect("decode termination response");
    assert_eq!(terminated.session_id, second_session);
    assert_eq!(terminated.lifecycle, SessionLifecycle::Exited);

    write_message(
        &mut stream,
        MessageKind::ListSessionsRequest,
        7,
        &ListSessionsRequest,
    )
    .expect("list after scoped termination");
    let listed: ListSessionsResponse = terminal_ipc::decode_body(
        &read_response_frame(&mut stream, 7, MessageKind::ListSessionsResponse).body,
    )
    .expect("decode post-termination list");
    let first = listed
        .sessions
        .iter()
        .find(|session| session.session_id == first_session)
        .expect("first session survives termination of second");
    let second = listed
        .sessions
        .iter()
        .find(|session| session.session_id == second_session)
        .expect("second session remains discoverable after termination");
    assert_ne!(first.lifecycle, SessionLifecycle::Exited);
    assert_eq!(first.control_state, SessionControlState::Controlled);
    assert_eq!(second.lifecycle, SessionLifecycle::Exited);
}
