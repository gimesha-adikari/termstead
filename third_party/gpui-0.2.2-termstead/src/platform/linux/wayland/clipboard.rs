use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::{FileDescriptor, Pipe};
use strum::IntoEnumIterator;
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::{
    BackgroundExecutor, ClipboardEntry, ClipboardItem, ClipboardRead, ClipboardReadCancellation,
    ClipboardReadError, ClipboardReadOptions, Image, ImageFormat, WaylandClientStatePtr, hash,
    platform::linux::platform::read_fd,
};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";

/// Text MIME types accepted from other programs, in deterministic preference order.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

fn select_text_mime(mime_types: &[String]) -> Option<&str> {
    ALLOWED_TEXT_MIME_TYPES
        .iter()
        .copied()
        .find(|allowed| mime_types.iter().any(|offered| offered == allowed))
}

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    self_mime: String,

    // Internal clipboard
    contents: Option<ClipboardItem>,
    primary_contents: Option<ClipboardItem>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match unsafe { read_fd(fd) } {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let mime_type = select_text_mime(&self.mime_types)?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    fn read_text_async(
        &self,
        connection: &Connection,
        background_executor: BackgroundExecutor,
        options: ClipboardReadOptions,
    ) -> ClipboardRead {
        let Some(mime_type) = select_text_mime(&self.mime_types) else {
            return ClipboardRead::ready(Err(ClipboardReadError::UnsupportedMime));
        };
        let pipe = match Pipe::new() {
            Ok(pipe) => pipe,
            Err(error) => {
                log::warn!("failed to create clipboard transfer pipe: {error:?}");
                return ClipboardRead::ready(Err(ClipboardReadError::TransferFailed));
            }
        };
        self.inner.receive_data(mime_type.to_owned(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let read_fd = pipe.read;
        drop(pipe.write);

        if let Err(error) = connection.flush() {
            log::warn!("failed to flush Wayland clipboard receive request: {error:?}");
            return ClipboardRead::ready(Err(ClipboardReadError::TransferFailed));
        }

        let cancellation = ClipboardReadCancellation::new();
        let worker_cancellation = cancellation.clone();
        let task = background_executor.spawn(async move {
            let bytes = read_pipe_bounded(read_fd, options, &worker_cancellation, None)?;
            text_item_from_bytes(bytes)
        });
        ClipboardRead::new(task, cancellation)
    }

    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        for format in ImageFormat::iter() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            if let Some(bytes) = self.read_bytes(connection, mime_type) {
                let id = hash(&bytes);
                return Some(ClipboardItem {
                    entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
                });
            }
        }
        None
    }
}

impl Clipboard {
    pub fn new(
        connection: Connection,
        loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    ) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            primary_contents: None,

            cached_read: None,
            current_offer: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, item: ClipboardItem) {
        self.contents = Some(item);
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.cached_read = None;
        self.current_offer = data_offer;
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self.contents.as_ref().and_then(|contents| contents.text()) {
            self.send_internal(fd, text.as_bytes().to_owned());
        }
    }

    pub fn send_primary(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self
            .primary_contents
            .as_ref()
            .and_then(|contents| contents.text())
        {
            self.send_internal(fd, text.as_bytes().to_owned());
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.contents.clone();
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    pub fn read_async(
        &mut self,
        background_executor: BackgroundExecutor,
        options: ClipboardReadOptions,
    ) -> ClipboardRead {
        let Some(offer) = self.current_offer.as_ref() else {
            return ClipboardRead::ready(Err(ClipboardReadError::NoClipboard));
        };
        if offer.has_mime_type(&self.self_mime) {
            return ClipboardRead::ready(
                self.contents
                    .clone()
                    .ok_or(ClipboardReadError::NoClipboard),
            );
        }
        offer.read_text_async(&self.connection, background_executor, options)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    fn send_internal(&self, fd: OwnedFd, bytes: Vec<u8>) {
        let mut written = 0;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let mut file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}

fn text_item_from_bytes(bytes: Vec<u8>) -> Result<ClipboardItem, ClipboardReadError> {
    let text = String::from_utf8(bytes).map_err(|_| ClipboardReadError::InvalidUtf8)?;
    Ok(ClipboardItem::new_string(text.replace("\r\n", "\n")))
}

#[cfg(feature = "clipboard-test-support")]
/// Runs the production Wayland clipboard pipe reader and text validation without
/// requiring a live Wayland offer.
pub fn clipboard_read_text_for_tests(
    read_fd: OwnedFd,
    options: ClipboardReadOptions,
    cancellation: &ClipboardReadCancellation,
    poll_entered: Option<&AtomicBool>,
) -> Result<String, ClipboardReadError> {
    let bytes = read_pipe_bounded(
        FileDescriptor::new(read_fd),
        options,
        cancellation,
        poll_entered,
    )?;
    text_item_from_bytes(bytes)?.text().ok_or(ClipboardReadError::TransferFailed)
}

fn read_pipe_bounded(
    mut fd: FileDescriptor,
    options: ClipboardReadOptions,
    cancellation: &ClipboardReadCancellation,
    poll_entered: Option<&AtomicBool>,
) -> Result<Vec<u8>, ClipboardReadError> {
    fd.set_non_blocking(true)
        .map_err(|_| ClipboardReadError::TransferFailed)?;
    let mut file = fd
        .as_file()
        .map_err(|_| ClipboardReadError::TransferFailed)?;
    let raw_fd = file.as_raw_fd();
    drop(fd);

    let deadline = Instant::now() + options.timeout;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        if cancellation.is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ClipboardReadError::TimedOut);
        }
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(100)
            .max(1) as i32;
        let mut poll_fd = libc::pollfd {
            fd: raw_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if let Some(poll_entered) = poll_entered {
            poll_entered.store(true, Ordering::Release);
        }
        let ready = unsafe { libc::poll(&mut poll_fd, 1, remaining_ms) };
        if ready == 0 {
            continue;
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(ClipboardReadError::TransferFailed);
        }

        loop {
            match file.read(&mut chunk) {
                Ok(0) => return Ok(bytes),
                Ok(read) => {
                    if bytes.len().saturating_add(read) > options.max_bytes {
                        return Err(ClipboardReadError::PayloadTooLarge);
                    }
                    bytes.extend_from_slice(&chunk[..read]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(ClipboardReadError::TransferFailed),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::{Duration, Instant};

    fn fd_count() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .expect("inspect test-process descriptors")
            .count()
    }

    fn read_pipe_with_writer(payload: Vec<u8>, max_bytes: usize) -> Result<Vec<u8>, ClipboardReadError> {
        let pipe = Pipe::new().expect("create transfer pipe");
        let read_fd = pipe.read;
        let write_fd = pipe.write;
        let reader = thread::spawn(move || {
            read_pipe_bounded(
                read_fd,
                ClipboardReadOptions {
                    max_bytes,
                    timeout: Duration::from_secs(3),
                },
                &ClipboardReadCancellation::new(),
                None,
            )
        });
        let writer = thread::spawn(move || {
            let mut file = write_fd.as_file().expect("duplicate transfer writer");
            let _ = file.write_all(&payload);
            drop(file);
            drop(write_fd);
        });
        let result = reader.join().expect("reader worker panicked");
        writer.join().expect("writer panicked");
        result
    }

    #[test]
    fn text_mime_selection_is_deterministic_and_prefers_utf8() {
        let offered = vec![
            "image/png".to_owned(),
            "text/plain".to_owned(),
            "UTF8_STRING".to_owned(),
            "text/plain;charset=utf-8".to_owned(),
        ];

        assert_eq!(
            select_text_mime(&offered),
            Some("text/plain;charset=utf-8")
        );
    }

    #[test]
    fn text_mime_selection_rejects_non_text_offers() {
        assert_eq!(
            select_text_mime(&["image/png".to_owned(), "application/octet-stream".to_owned()]),
            None
        );
    }

    #[test]
    fn bounded_pipe_reader_accepts_exact_cap_and_rejects_larger_payload() {
        let exact = Pipe::new().expect("create exact-cap pipe");
        let mut exact_writer = exact.write.as_file().expect("duplicate exact-cap writer");
        exact_writer.write_all(b"1234").expect("write exact-cap payload");
        drop(exact_writer);
        drop(exact.write);
        let cancellation = ClipboardReadCancellation::new();
        assert_eq!(
            read_pipe_bounded(
                exact.read,
                ClipboardReadOptions {
                    max_bytes: 4,
                    timeout: std::time::Duration::from_secs(1),
                },
                &cancellation,
                None,
            )
            .expect("read exact-cap payload"),
            b"1234"
        );

        let oversized = Pipe::new().expect("create oversized pipe");
        let mut oversized_writer = oversized.write.as_file().expect("duplicate oversized writer");
        oversized_writer
            .write_all(b"12345")
            .expect("write oversized payload");
        drop(oversized_writer);
        drop(oversized.write);
        assert_eq!(
            read_pipe_bounded(
                oversized.read,
                ClipboardReadOptions {
                    max_bytes: 4,
                    timeout: std::time::Duration::from_secs(1),
                },
                &ClipboardReadCancellation::new(),
                None,
            ),
            Err(ClipboardReadError::PayloadTooLarge)
        );
    }

    #[test]
    fn bounded_pipe_reader_times_out_and_honors_cancellation() {
        let stalled = Pipe::new().expect("create stalled pipe");
        let stalled_writer = stalled.write;
        assert_eq!(
            read_pipe_bounded(
                stalled.read,
                ClipboardReadOptions {
                    max_bytes: 4,
                    timeout: std::time::Duration::from_millis(20),
                },
                &ClipboardReadCancellation::new(),
                None,
            ),
            Err(ClipboardReadError::TimedOut)
        );
        drop(stalled_writer);

        let cancelled = Pipe::new().expect("create cancelled pipe");
        let cancelled_writer = cancelled.write;
        let cancellation = ClipboardReadCancellation::new();
        cancellation.cancel();
        assert_eq!(
            read_pipe_bounded(
                cancelled.read,
                ClipboardReadOptions {
                    max_bytes: 4,
                    timeout: std::time::Duration::from_secs(1),
                },
                &cancellation,
                None,
            ),
            Err(ClipboardReadError::Cancelled)
        );
        drop(cancelled_writer);
    }

    #[test]
    fn delayed_owner_preserves_bytes_and_reader_exits_after_owner_writes() {
        let baseline_fds = fd_count();
        let pipe = Pipe::new().expect("create delayed-owner pipe");
        let read_fd = pipe.read;
        let write_fd = pipe.write;
        let cancellation = ClipboardReadCancellation::new();
        let reader_cancellation = cancellation.clone();
        let started = Instant::now();
        let reader = thread::spawn(move || {
            read_pipe_bounded(
                read_fd,
                ClipboardReadOptions {
                    max_bytes: 1024,
                    timeout: Duration::from_secs(3),
                },
                &reader_cancellation,
                None,
            )
        });

        thread::sleep(Duration::from_secs(1));
        let text = "slow owner: café\n";
        let mut writer = write_fd.as_file().expect("duplicate delayed-owner writer");
        writer
            .write_all(text.as_bytes())
            .expect("write delayed-owner payload");
        drop(writer);
        drop(write_fd);

        let result = reader.join().expect("delayed reader worker panicked");
        let elapsed = started.elapsed();
        assert_eq!(result, Ok(text.as_bytes().to_vec()));
        assert!(elapsed >= Duration::from_millis(900), "elapsed={elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "elapsed={elapsed:?}");
        assert_eq!(fd_count(), baseline_fds, "delayed transfer leaked a descriptor");
        println!("slow_owner_elapsed_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
    }

    #[test]
    fn never_writing_owner_times_out_and_worker_closes_read_fd() {
        let baseline_fds = fd_count();
        let pipe = Pipe::new().expect("create never-writing pipe");
        let read_fd = pipe.read;
        let write_fd = pipe.write;
        let started = Instant::now();
        let reader = thread::spawn(move || {
            read_pipe_bounded(
                read_fd,
                ClipboardReadOptions {
                    max_bytes: 1024,
                    timeout: Duration::from_secs(3),
                },
                &ClipboardReadCancellation::new(),
                None,
            )
        });

        let result = reader.join().expect("timeout reader worker panicked");
        let elapsed = started.elapsed();
        drop(write_fd);
        assert_eq!(result, Err(ClipboardReadError::TimedOut));
        assert!(elapsed >= Duration::from_millis(2900), "elapsed={elapsed:?}");
        assert!(elapsed < Duration::from_secs(4), "elapsed={elapsed:?}");
        assert_eq!(fd_count(), baseline_fds, "timeout transfer leaked a descriptor");
        println!("never_write_timeout_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
    }

    #[test]
    fn cancellation_exits_before_deadline_and_closes_read_fd() {
        let baseline_fds = fd_count();
        let pipe = Pipe::new().expect("create cancellation pipe");
        let read_fd = pipe.read;
        let write_fd = pipe.write;
        let cancellation = ClipboardReadCancellation::new();
        let reader_cancellation = cancellation.clone();
        let reader = thread::spawn(move || {
            read_pipe_bounded(
                read_fd,
                ClipboardReadOptions {
                    max_bytes: 1024,
                    timeout: Duration::from_secs(3),
                },
                &reader_cancellation,
                None,
            )
        });

        thread::sleep(Duration::from_millis(100));
        let cancelled_at = Instant::now();
        cancellation.cancel();
        let result = reader.join().expect("cancelled reader worker panicked");
        let elapsed = cancelled_at.elapsed();
        drop(write_fd);
        assert_eq!(result, Err(ClipboardReadError::Cancelled));
        assert!(elapsed < Duration::from_millis(500), "elapsed={elapsed:?}");
        assert_eq!(fd_count(), baseline_fds, "cancelled transfer leaked a descriptor");
        println!("cancellation_latency_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
    }

    #[test]
    fn terminal_paste_limits_are_sixteen_mib_and_three_seconds() {
        let options = ClipboardReadOptions::terminal_paste();
        assert_eq!(options.max_bytes, 16 * 1024 * 1024);
        assert_eq!(options.timeout, Duration::from_secs(3));
    }

    #[test]
    fn payload_boundary_accepts_below_and_at_cap_but_not_above() {
        let cap = ClipboardReadOptions::terminal_paste().max_bytes;
        let under = vec![b'u'; cap - 1];
        let exact = vec![b'e'; cap];
        let over = vec![b'o'; cap + 1];

        assert_eq!(read_pipe_with_writer(under.clone(), cap), Ok(under));
        assert_eq!(read_pipe_with_writer(exact.clone(), cap), Ok(exact));
        assert_eq!(
            read_pipe_with_writer(over, cap),
            Err(ClipboardReadError::PayloadTooLarge)
        );
    }

    #[test]
    fn invalid_utf8_is_an_explicit_error_and_text_normalization_is_lossless() {
        assert_eq!(
            text_item_from_bytes(vec![0xff, 0xfe]),
            Err(ClipboardReadError::InvalidUtf8)
        );
        let item = text_item_from_bytes(b"a\r\nb".to_vec()).expect("valid UTF-8 text");
        assert_eq!(item.text().as_deref(), Some("a\nb"));
    }
}
