use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gpui::{
    ClipboardReadCancellation, ClipboardReadError, ClipboardReadOptions,
    clipboard_read_text_for_tests,
};

static ACTIVE_READERS: AtomicUsize = AtomicUsize::new(0);

type ReaderOutput = (Result<String, ClipboardReadError>, Duration);

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    let result = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(result, 0, "create test pipe");
    // SAFETY: pipe returned two owned descriptors on success.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("inspect test-process descriptors")
        .count()
}

fn spawn_reader(
    read_fd: OwnedFd,
    options: ClipboardReadOptions,
    cancellation: ClipboardReadCancellation,
    poll_entered: Option<Arc<AtomicBool>>,
) -> (JoinHandle<ReaderOutput>, RawFd) {
    let raw_fd = read_fd.as_raw_fd();
    ACTIVE_READERS.fetch_add(1, Ordering::AcqRel);
    let worker = thread::spawn(move || {
        let started = Instant::now();
        let result =
            clipboard_read_text_for_tests(read_fd, options, &cancellation, poll_entered.as_deref());
        ACTIVE_READERS.fetch_sub(1, Ordering::AcqRel);
        (result, started.elapsed())
    });
    (worker, raw_fd)
}

fn assert_reader_cleanup(raw_fd: RawFd, baseline_fds: usize, baseline_readers: usize) {
    let result = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
    assert_eq!(
        result, -1,
        "production reader must close its owned read FD after returning"
    );
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::EBADF),
        "reader FD must be invalid, not merely idle"
    );
    assert_eq!(fd_count(), baseline_fds, "reader must not leak descriptors");
    assert_eq!(
        ACTIVE_READERS.load(Ordering::Acquire),
        baseline_readers,
        "reader worker must return to its active baseline"
    );
}

fn write_payload(write_fd: OwnedFd, payload: Vec<u8>) -> JoinHandle<io::Result<usize>> {
    thread::spawn(move || {
        let expected = payload.len();
        let mut file = File::from(write_fd);
        file.write_all(&payload)?;
        Ok(expected)
    })
}

fn assert_successful_payload(
    payload: Vec<u8>,
    expected_text: &str,
    options: ClipboardReadOptions,
) -> Duration {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(read_fd, options, cancellation, None);
    let writer = write_payload(write_fd, payload.clone());

    let (result, elapsed) = reader.join().expect("reader worker must not panic");
    assert_eq!(
        writer
            .join()
            .expect("writer worker must not panic")
            .expect("write payload"),
        payload.len()
    );
    assert_eq!(
        result.expect("production reader should succeed"),
        expected_text
    );
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
    elapsed
}

#[test]
fn immediate_valid_text_uses_the_production_reader() {
    let elapsed = assert_successful_payload(
        b"termstead".to_vec(),
        "termstead",
        ClipboardReadOptions::terminal_paste(),
    );
    assert!(elapsed < Duration::from_millis(500));
}

#[test]
fn delayed_writer_succeeds_without_busy_spinning() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation,
        None,
    );
    let delay = Duration::from_millis(750);
    let writer = thread::spawn(move || {
        thread::sleep(delay);
        let mut file = File::from(write_fd);
        file.write_all("delayed clipboard ✓".as_bytes())
    });

    let (result, elapsed) = reader.join().expect("reader worker must not panic");
    writer
        .join()
        .expect("writer worker must not panic")
        .expect("write delayed payload");
    assert_eq!(
        result.expect("delayed payload should succeed"),
        "delayed clipboard ✓"
    );
    assert!(
        elapsed >= Duration::from_millis(600),
        "reader returned before the external delay: {elapsed:?}"
    );
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
    println!("delayed_success elapsed={elapsed:?}");
}

#[test]
fn never_writing_owner_times_out_and_closes_the_reader() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation,
        None,
    );

    let (result, elapsed) = reader.join().expect("reader worker must not panic");
    assert_eq!(result, Err(ClipboardReadError::TimedOut));
    assert!(
        (Duration::from_millis(2_800)..=Duration::from_millis(3_700)).contains(&elapsed),
        "configured 3-second deadline was not bounded: {elapsed:?}"
    );
    drop(write_fd);
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
    println!("never_write timeout_elapsed={elapsed:?}");
}

#[test]
fn cancellation_while_polling_ends_reader_before_the_deadline() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let poll_entered = Arc::new(AtomicBool::new(false));
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation.clone(),
        Some(poll_entered.clone()),
    );
    let wait_started = Instant::now();
    while !poll_entered.load(Ordering::Acquire) {
        assert!(
            wait_started.elapsed() < Duration::from_secs(1),
            "reader did not enter its polling loop"
        );
        thread::yield_now();
    }
    // The probe is stored immediately before libc::poll. Give the worker a
    // scheduling opportunity to enter the blocking wait before cancelling.
    thread::sleep(Duration::from_millis(10));
    let cancelled_at = Instant::now();
    cancellation.cancel();

    let (result, _) = reader.join().expect("reader worker must not panic");
    let cancellation_latency = cancelled_at.elapsed();
    assert_eq!(result, Err(ClipboardReadError::Cancelled));
    assert!(
        cancellation_latency < Duration::from_millis(500),
        "cancellation took too long: {cancellation_latency:?}"
    );
    drop(write_fd);
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
    println!("cancellation latency={cancellation_latency:?}");
}

#[test]
fn payload_limit_accepts_below_and_at_cap_but_rejects_without_truncation_above_it() {
    let cap = ClipboardReadOptions::terminal_paste().max_bytes;
    let under = vec![b'a'; cap - 1];
    let exact = vec![b'b'; cap];
    let over = vec![b'c'; cap + 1];

    let under_elapsed = assert_successful_payload(
        under,
        &"a".repeat(cap - 1),
        ClipboardReadOptions::terminal_paste(),
    );
    let exact_elapsed = assert_successful_payload(
        exact,
        &"b".repeat(cap),
        ClipboardReadOptions::terminal_paste(),
    );

    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation,
        None,
    );
    let writer = write_payload(write_fd, over);
    let (result, elapsed) = reader.join().expect("reader worker must not panic");
    assert_eq!(
        writer
            .join()
            .expect("writer worker must not panic")
            .expect("write oversize payload"),
        cap + 1
    );
    assert_eq!(result, Err(ClipboardReadError::PayloadTooLarge));
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);

    println!(
        "payload_boundary under={} elapsed={under_elapsed:?} exact={} elapsed={exact_elapsed:?} over={} elapsed={elapsed:?}",
        cap - 1,
        cap,
        cap + 1
    );
}

#[test]
fn invalid_utf8_is_rejected_without_lossy_conversion() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let writer = write_payload(write_fd, vec![0xff, 0xfe, b'x']);
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation,
        None,
    );

    let (result, _) = reader.join().expect("reader worker must not panic");
    assert_eq!(
        writer
            .join()
            .expect("writer worker must not panic")
            .expect("write invalid UTF-8"),
        3
    );
    assert_eq!(result, Err(ClipboardReadError::InvalidUtf8));
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
}

#[test]
fn owner_exit_at_eof_is_a_normal_empty_text_transfer() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    drop(write_fd);
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation,
        None,
    );

    let (result, _) = reader.join().expect("reader worker must not panic");
    assert_eq!(result, Ok(String::new()));
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
}

#[test]
fn cancellation_near_deadline_has_one_terminal_result_and_cleans_up() {
    let baseline_fds = fd_count();
    let baseline_readers = ACTIVE_READERS.load(Ordering::Acquire);
    let (read_fd, write_fd) = pipe();
    let cancellation = ClipboardReadCancellation::new_for_tests();
    let (reader, raw_fd) = spawn_reader(
        read_fd,
        ClipboardReadOptions::terminal_paste(),
        cancellation.clone(),
        None,
    );
    thread::sleep(Duration::from_millis(2_900));
    cancellation.cancel();

    let (result, elapsed) = reader.join().expect("reader worker must not panic");
    assert!(
        matches!(
            result,
            Err(ClipboardReadError::Cancelled) | Err(ClipboardReadError::TimedOut)
        ),
        "race must produce one bounded terminal result: {result:?}"
    );
    drop(write_fd);
    assert_reader_cleanup(raw_fd, baseline_fds, baseline_readers);
    println!("cancel_timeout_race elapsed={elapsed:?} result={result:?}");
}
