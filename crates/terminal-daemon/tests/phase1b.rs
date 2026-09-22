#![cfg(target_os = "linux")]

use std::thread;
use std::time::{Duration, Instant};

mod support;

use support::{DaemonProcess, acquire, attach, send_text, snapshot_text, wait_for_text};
use terminal_core::{
    ClientHello, DaemonHello, FocusChangedRequest, KeyEventType, KeyIdentity, KeyInput,
    KeyInputRequest, KeyLocation, KeyModifiers, ListSessionsRequest, ListSessionsResponse,
    MouseButton, MouseButtons, MouseEventKind, MouseInput, MouseInputRequest, PasteRequest,
    SessionId, SessionLifecycle,
};
use terminal_ipc::{Client, ClientError, MessageKind, decode_body, read_frame, write_message};

fn controller(
    process: &DaemonProcess,
    session_id: SessionId,
) -> (Client, terminal_core::AttachmentId) {
    let mut client = process.client();
    let attachment = attach(&mut client, session_id);
    acquire(&mut client, session_id, attachment.attachment_id);
    (client, attachment.attachment_id)
}

fn send_key(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    key: KeyIdentity,
    modifiers: KeyModifiers,
) -> terminal_core::InputDispatchResponse {
    client
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &KeyInputRequest {
                session_id,
                attachment_id,
                input: KeyInput {
                    key,
                    modifiers,
                    event_type: KeyEventType::Press,
                    location: KeyLocation::Standard,
                    associated_text: None,
                    shifted_key: None,
                    base_layout_key: None,
                },
            },
        )
        .expect("send semantic key")
}

fn send_paste(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    text: &str,
) -> terminal_core::InputDispatchResponse {
    client
        .request::<_, terminal_core::PasteResponse>(
            MessageKind::PasteRequest,
            MessageKind::PasteResponse,
            &PasteRequest {
                session_id,
                attachment_id,
                text: text.to_owned(),
            },
        )
        .expect("send paste")
}

fn send_focus(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    focused: bool,
) -> terminal_core::InputDispatchResponse {
    client
        .request::<_, terminal_core::FocusChangedResponse>(
            MessageKind::FocusChangedRequest,
            MessageKind::FocusChangedResponse,
            &FocusChangedRequest {
                session_id,
                attachment_id,
                focused,
            },
        )
        .expect("send focus event")
}

fn send_mouse_for_session(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    input: MouseInput,
) -> terminal_core::InputDispatchResponse {
    client
        .request::<_, terminal_core::MouseInputResponse>(
            MessageKind::MouseInputRequest,
            MessageKind::MouseInputResponse,
            &MouseInputRequest {
                session_id,
                attachment_id,
                input,
            },
        )
        .expect("send mouse event")
}

fn command_ready(probe: &str, mode: &str, label: &str, bytes: usize) -> String {
    format!("printf '{mode}'; printf 'READY-{label}\\n'; {probe} --label {label} --bytes {bytes}")
}

#[test]
fn protocol_minor_zero_client_remains_compatible() {
    let process = DaemonProcess::start();
    let mut stream = process.raw_stream();
    write_message(
        &mut stream,
        MessageKind::ClientHello,
        1,
        &ClientHello {
            protocol_minor: 0,
            client_version: "phase0-client".to_owned(),
            minimum_daemon_minor: 0,
            capabilities: 0,
        },
    )
    .expect("write legacy hello");
    let frame = read_frame(&mut stream).expect("read daemon hello");
    assert_eq!(
        MessageKind::try_from(frame.header.message_kind).unwrap(),
        MessageKind::DaemonHello
    );
    let hello: DaemonHello = decode_body(&frame.body).expect("decode daemon hello");
    assert_eq!(hello.protocol_minor, 0);
    assert_eq!(hello.minimum_client_minor, 0);
}

#[test]
fn application_cursor_mode_changes_semantic_arrow_bytes() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let probe = DaemonProcess::probe_path();
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{}; printf '\\033[?1l'; printf 'READY-normal\\n'; {probe} --label normal --bytes 3\n",
            command_ready(probe, "\\033[?1h", "app", 3),
        ),
    );

    let _ = wait_for_text(&process, session_id, "READY-app");
    assert!(
        send_key(
            &mut client,
            session_id,
            attachment_id,
            KeyIdentity::Named(terminal_core::NamedKey::ArrowUp),
            KeyModifiers::empty(),
        )
        .forwarded
    );
    let _ = wait_for_text(&process, session_id, "PROBE[app]:1b4f41");

    let _ = wait_for_text(&process, session_id, "READY-normal");
    assert!(
        send_key(
            &mut client,
            session_id,
            attachment_id,
            KeyIdentity::Named(terminal_core::NamedKey::ArrowUp),
            KeyModifiers::empty(),
        )
        .forwarded
    );
    let snapshot = wait_for_text(&process, session_id, "PROBE[normal]:1b5b41");
    assert!(snapshot_text(&snapshot).contains("PROBE[normal]:1b5b41"));
}

#[test]
fn bracketed_paste_is_mode_aware_and_normalizes_newlines() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let probe = DaemonProcess::probe_path();
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{}; printf '\\033[?2004l'; printf 'READY-plain\\n'; {probe} --label plain --bytes 2\n",
            command_ready(probe, "\\033[?2004h", "bracketed", 15)
        ),
    );
    let _ = wait_for_text(&process, session_id, "READY-bracketed");
    assert!(send_paste(&mut client, session_id, attachment_id, "a\r\nb").forwarded);
    let _ = wait_for_text(
        &process,
        session_id,
        "PROBE[bracketed]:1b5b3230307e610a621b5b3230317e",
    );

    let _ = wait_for_text(&process, session_id, "READY-plain");
    assert!(send_paste(&mut client, session_id, attachment_id, "x\n").forwarded);
    let snapshot = wait_for_text(&process, session_id, "PROBE[plain]:780a");
    assert!(snapshot_text(&snapshot).contains("PROBE[plain]:780a"));
}

#[test]
fn focus_reporting_only_forwards_when_enabled() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let probe = DaemonProcess::probe_path();
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{}; printf '\\033[?1004l'; printf 'READY-off\\n'; {probe} --label off --bytes 3\n",
            command_ready(probe, "\\033[?1004h", "on", 3)
        ),
    );
    let _ = wait_for_text(&process, session_id, "READY-on");
    assert!(send_focus(&mut client, session_id, attachment_id, true).forwarded);
    let _ = wait_for_text(&process, session_id, "PROBE[on]:1b5b49");

    let _ = wait_for_text(&process, session_id, "READY-off");
    assert!(!send_focus(&mut client, session_id, attachment_id, false).forwarded);
    let snapshot = wait_for_text(&process, session_id, "PROBE[off]:");
    assert!(snapshot_text(&snapshot).contains("PROBE[off]:"));
}

#[test]
fn mouse_tracking_uses_sgr_coordinates_and_disabled_reporting_is_a_noop() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let probe = DaemonProcess::probe_path();
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{}; printf '\\033[?1000l'; printf 'READY-off\\n'; {probe} --label off --bytes 1 --timeout-ms 300\n",
            command_ready(probe, "\\033[?1000h\\033[?1006h", "mouse", 10)
        ),
    );
    let _ = wait_for_text(&process, session_id, "READY-mouse");
    assert!(
        send_mouse_for_session(
            &mut client,
            session_id,
            attachment_id,
            MouseInput {
                kind: MouseEventKind::Press,
                button: Some(MouseButton::Left),
                buttons_down: MouseButtons::empty(),
                column: 2,
                row: 3,
                modifiers: KeyModifiers::empty(),
            },
        )
        .forwarded
    );
    let _ = wait_for_text(&process, session_id, "PROBE[mouse]:1b5b3c303b333b344d");

    let _ = wait_for_text(&process, session_id, "READY-off");
    assert!(
        !send_mouse_for_session(
            &mut client,
            session_id,
            attachment_id,
            MouseInput {
                kind: MouseEventKind::Press,
                button: Some(MouseButton::Left),
                buttons_down: MouseButtons::empty(),
                column: 2,
                row: 3,
                modifiers: KeyModifiers::empty(),
            },
        )
        .forwarded
    );
    let snapshot = wait_for_text(&process, session_id, "PROBE[off]:");
    assert!(snapshot_text(&snapshot).contains("PROBE[off]:"));
}

#[test]
fn kitty_keyboard_mode_encodes_control_key_with_event_protocol() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let probe = DaemonProcess::probe_path();
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{}; printf '\\033[>0u'; printf 'READY-off\\n'; {probe} --label off --bytes 1 --timeout-ms 300\n",
            command_ready(probe, "\\033[>3u", "kitty", 7)
        ),
    );
    let _ = wait_for_text(&process, session_id, "READY-kitty");
    assert!(
        send_key(
            &mut client,
            session_id,
            attachment_id,
            KeyIdentity::Unicode('c' as u32),
            KeyModifiers::CONTROL,
        )
        .forwarded
    );
    let _ = wait_for_text(&process, session_id, "PROBE[kitty]:1b5b39393b3575");

    let _ = wait_for_text(&process, session_id, "READY-off");
    assert!(
        send_key(
            &mut client,
            session_id,
            attachment_id,
            KeyIdentity::Unicode('c' as u32),
            KeyModifiers::CONTROL,
        )
        .forwarded
    );
}

#[test]
fn semantic_input_requires_controller_and_preserves_existing_text_input() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut observer = process.client();
    let observer_attachment = attach(&mut observer, session_id);
    let error = observer
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &KeyInputRequest {
                session_id,
                attachment_id: observer_attachment.attachment_id,
                input: KeyInput {
                    key: KeyIdentity::Unicode(0x11_0000),
                    modifiers: KeyModifiers::empty(),
                    event_type: KeyEventType::Press,
                    location: KeyLocation::Standard,
                    associated_text: None,
                    shifted_key: None,
                    base_layout_key: None,
                },
            },
        )
        .expect_err("observer must not send semantic input");
    assert!(matches!(
        error,
        terminal_ipc::ClientError::Remote {
            code: terminal_core::ErrorCode::ControlRequired,
            ..
        }
    ));

    let (mut controller_client, attachment_id) = controller(&process, session_id);
    send_text(
        &mut controller_client,
        session_id,
        attachment_id,
        "printf 'TEXT-COMPAT\\n'\n",
    );
    let snapshot = wait_for_text(&process, session_id, "TEXT-COMPAT");
    assert!(snapshot_text(&snapshot).contains("TEXT-COMPAT"));
}

#[test]
fn malformed_semantic_input_is_rejected_with_bad_request() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let (mut client, attachment_id) = controller(&process, session_id);
    let error = client
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &KeyInputRequest {
                session_id,
                attachment_id,
                input: KeyInput {
                    key: KeyIdentity::Unicode(0x11_0000),
                    modifiers: KeyModifiers::empty(),
                    event_type: KeyEventType::Press,
                    location: KeyLocation::Standard,
                    associated_text: None,
                    shifted_key: None,
                    base_layout_key: None,
                },
            },
        )
        .expect_err("invalid Unicode key must be rejected");
    assert!(matches!(
        error,
        terminal_ipc::ClientError::Remote {
            code: terminal_core::ErrorCode::BadRequest,
            ..
        }
    ));
}

#[test]
fn all_semantic_input_requests_require_the_current_controller() {
    let process = DaemonProcess::start();
    let session_id = process.create_session();
    let mut observer = process.client();
    let observer_attachment = attach(&mut observer, session_id);
    let mut wrong_connection = process.client();

    let key_request = KeyInputRequest {
        session_id,
        attachment_id: observer_attachment.attachment_id,
        input: KeyInput {
            key: KeyIdentity::Named(terminal_core::NamedKey::Escape),
            modifiers: KeyModifiers::empty(),
            event_type: KeyEventType::Press,
            location: KeyLocation::Standard,
            associated_text: None,
            shifted_key: None,
            base_layout_key: None,
        },
    };
    let paste_request = PasteRequest {
        session_id,
        attachment_id: observer_attachment.attachment_id,
        text: "p".to_owned(),
    };
    let focus_request = FocusChangedRequest {
        session_id,
        attachment_id: observer_attachment.attachment_id,
        focused: true,
    };
    let mouse_request = MouseInputRequest {
        session_id,
        attachment_id: observer_attachment.attachment_id,
        input: MouseInput {
            kind: MouseEventKind::Press,
            button: Some(MouseButton::Left),
            buttons_down: MouseButtons::empty(),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::empty(),
        },
    };

    let observer_key_error = observer
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &key_request,
        )
        .expect_err("observer key input must be rejected");
    assert!(matches!(
        observer_key_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::ControlRequired,
            ..
        }
    ));

    let observer_paste_error = observer
        .request::<_, terminal_core::PasteResponse>(
            MessageKind::PasteRequest,
            MessageKind::PasteResponse,
            &paste_request,
        )
        .expect_err("observer paste must be rejected");
    assert!(matches!(
        observer_paste_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::ControlRequired,
            ..
        }
    ));

    let observer_focus_error = observer
        .request::<_, terminal_core::FocusChangedResponse>(
            MessageKind::FocusChangedRequest,
            MessageKind::FocusChangedResponse,
            &focus_request,
        )
        .expect_err("observer focus input must be rejected");
    assert!(matches!(
        observer_focus_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::ControlRequired,
            ..
        }
    ));

    let observer_mouse_error = observer
        .request::<_, terminal_core::MouseInputResponse>(
            MessageKind::MouseInputRequest,
            MessageKind::MouseInputResponse,
            &mouse_request,
        )
        .expect_err("observer mouse input must be rejected");
    assert!(matches!(
        observer_mouse_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::ControlRequired,
            ..
        }
    ));

    let wrong_connection_error = wrong_connection
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &key_request,
        )
        .expect_err("an attachment cannot be reused from another connection");
    assert!(matches!(
        wrong_connection_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::NotFound,
            ..
        }
    ));

    let (mut controller_client, controller_attachment) = controller(&process, session_id);
    let mut controller_key = key_request.clone();
    controller_key.attachment_id = controller_attachment;
    assert!(
        controller_client
            .request::<_, terminal_core::KeyInputResponse>(
                MessageKind::KeyInputRequest,
                MessageKind::KeyInputResponse,
                &controller_key,
            )
            .expect("controller key input")
            .forwarded
    );

    let mut controller_paste = paste_request.clone();
    controller_paste.attachment_id = controller_attachment;
    assert!(
        controller_client
            .request::<_, terminal_core::PasteResponse>(
                MessageKind::PasteRequest,
                MessageKind::PasteResponse,
                &controller_paste,
            )
            .expect("controller paste")
            .forwarded
    );

    let mut controller_focus = focus_request.clone();
    controller_focus.attachment_id = controller_attachment;
    assert!(
        !controller_client
            .request::<_, terminal_core::FocusChangedResponse>(
                MessageKind::FocusChangedRequest,
                MessageKind::FocusChangedResponse,
                &controller_focus,
            )
            .expect("controller focus")
            .forwarded
    );

    let mut controller_mouse = mouse_request.clone();
    controller_mouse.attachment_id = controller_attachment;
    assert!(
        !controller_client
            .request::<_, terminal_core::MouseInputResponse>(
                MessageKind::MouseInputRequest,
                MessageKind::MouseInputResponse,
                &controller_mouse,
            )
            .expect("controller mouse")
            .forwarded
    );

    // Complete the two text inputs so the shell is at a prompt before exiting.
    send_text(
        &mut controller_client,
        session_id,
        controller_attachment,
        "\nexit\n",
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut client = process.client();
        let listed = client
            .request::<_, ListSessionsResponse>(
                MessageKind::ListSessionsRequest,
                MessageKind::ListSessionsResponse,
                &ListSessionsRequest,
            )
            .expect("list sessions");
        if listed.sessions.iter().any(|session| {
            session.session_id == session_id && session.lifecycle == SessionLifecycle::Exited
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "session did not exit");
        thread::sleep(Duration::from_millis(20));
    }

    let mut exited_key = controller_key;
    exited_key.input.key = KeyIdentity::Unicode('x' as u32);
    let exited_error = controller_client
        .request::<_, terminal_core::KeyInputResponse>(
            MessageKind::KeyInputRequest,
            MessageKind::KeyInputResponse,
            &exited_key,
        )
        .expect_err("key input after exit must fail");
    assert!(matches!(
        exited_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::SessionExited,
            ..
        }
    ));

    let exited_paste = controller_paste;
    let exited_error = controller_client
        .request::<_, terminal_core::PasteResponse>(
            MessageKind::PasteRequest,
            MessageKind::PasteResponse,
            &exited_paste,
        )
        .expect_err("paste after exit must fail");
    assert!(matches!(
        exited_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::SessionExited,
            ..
        }
    ));

    let exited_error = controller_client
        .request::<_, terminal_core::FocusChangedResponse>(
            MessageKind::FocusChangedRequest,
            MessageKind::FocusChangedResponse,
            &controller_focus,
        )
        .expect_err("focus input after exit must fail");
    assert!(matches!(
        exited_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::SessionExited,
            ..
        }
    ));

    let exited_error = controller_client
        .request::<_, terminal_core::MouseInputResponse>(
            MessageKind::MouseInputRequest,
            MessageKind::MouseInputResponse,
            &controller_mouse,
        )
        .expect_err("mouse input after exit must fail");
    assert!(matches!(
        exited_error,
        ClientError::Remote {
            code: terminal_core::ErrorCode::SessionExited,
            ..
        }
    ));
}
