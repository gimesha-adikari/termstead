# Asynchronous Wayland clipboard acceptance

This records the bounded standard-clipboard text-read validation for the
`wayland-clipboard-async` branch. It is separate from primary selection, which
remains deferred.

## Implementation boundary

The Wayland event thread owns the current data offer, MIME validation,
`wl_data_offer.receive`, the connection flush, and the write end of a pipe.
Only the read end crosses to GPUI's existing background executor. The worker
sets the read FD non-blocking, polls in bounded chunks, enforces a 16 MiB
maximum and a 3 second deadline, checks cancellation, validates UTF-8, and
returns the result to the GPUI/app executor. Termstead keeps one active paste
request; a new request cancels and supersedes the previous request, and the
request ID is checked before emitting `PasteRequest`.

The GUI sends text through the existing daemon `PasteRequest` path. It does not
insert bracketed-paste escape sequences; bracketed-paste policy remains
daemon-authoritative.

The supported workspace test target enables GPUI's `clipboard-test-support`
feature and calls the same `read_pipe_bounded` and `text_item_from_bytes`
functions used by the Wayland background task. It supplies only Unix test
pipes; it does not build the standalone historical GPUI dev/test graph.

## Real-window rendering correction

The reported scattered-glyph regression reproduced in the pre-existing
`main` renderer source as well as the feature worktree. The terminal renderer
passed the total run width to GPUI's `TextRun.force_width`; GPUI interprets
that field as the advance assigned to each glyph. A run of `N` cells was
therefore spaced by `N * cell_width` per glyph. The narrow fix passes one
`cell_width` per glyph and adds a focused regression test. It does not change
font size, scale conversion, or renderer architecture.

On the live Wayland output (`DP-2`, scale 1, logical 1600x900), the fixed
metrics were font size 14, cell width 8.429 logical pixels, cell height
16.100, baseline 16.198, scale factor 1.000, with a 113x29 terminal grid.
The post-fix live window completed normal startup, resize, delta, and paint
passes. A pixel screenshot after the fix was `ENVIRONMENT-LIMITED` because the
available screenshot services denied capture; the numeric metrics and focused
renderer test are retained as the after evidence.

## Acceptance evidence

| Area | Result |
| --- | --- |
| Workspace tests | 119 passed, 0 failed, 0 ignored in serial and default runs |
| Clippy | `cargo clippy --workspace --all-targets --all-features -- -D warnings` passed |
| Production clipboard-reader tests | PASS: 8 tests through the supported workspace target; immediate, 750.190 ms delayed owner, 3.000847 s never-write timeout, 89.987 ms cancellation after poll-entry, 16 MiB - 1/exact/+1, invalid UTF-8, EOF, and near-deadline race |
| Live external Wayland text | PASS: `wl-copy` to Termstead to `PasteRequest`, 51 bytes |
| Live owner timeout | PASS: stopped owner produced `TimedOut` at the 3 second deadline |
| Shutdown during blocked read | PASS: stopped-owner app exited in 1.48 seconds before the deadline |
| Resize during blocked read | PASS: 100 programmatic resizes, 41 paints, resize/geometry marker emitted |
| 100 successful transfers | PASS: 100 requests, IDs 1 through 100, baseline 46 FDs, maximum 48 transient FDs, 14 threads throughout |
| Replacement | PASS: owner A read as 23 bytes, owner B as 50 bytes |
| X11-only smoke | PASS: self copy/read/paste and external `xclip` read |
| Renderer focused tests | PASS: 21 passed, including one-cell glyph advance regression |
| Idle resource runs | PASS: five filtered runs, combined RSS 42,796–43,040 KiB; combined CPU 0.033–0.100% |
| Startup runs | PASS: five filtered warm starts, process-to-first-state median 81.636 ms, p95 88.691 ms |

The standalone GPUI clipboard test binary remains `NOT TESTED — STANDALONE
HISTORICAL DEV GRAPH` because its historical dev/test graph links
`-lxkbcommon-x11`, while this environment has the runtime library but not its
development linker symlink. No linker hack or runtime dependency was added.
The supported production-reader target closes the acceptance gap: every reader
case executes the exact production implementation, and timeout/cancellation
assert `fcntl(F_GETFD) == EBADF` after the worker joins. The supported test
command is:

```text
cargo test -p terminal-app --test clipboard_reader \
  --features "wayland clipboard-test-support" -- --nocapture --test-threads=1
```

The 16 MiB + 1 case returns `PayloadTooLarge` after the complete attempted
payload is written; it is not truncated into a successful text result. The
empty owner-exit case records current pipe semantics: EOF is a valid empty text
transfer, while invalid bytes are rejected explicitly as `InvalidUtf8`.

The cancellation test waits for a feature-gated probe immediately before the
reader's `libc::poll` call, then cancels while the write end remains open.
Independent `strace` evidence captured `poll([{fd=5, events=POLLIN}], 1,
100) = 0 (Timeout)` and measured 90.633 ms cancellation latency. The correct
worst-case bound is therefore the configured 100 ms poll interval, not the
earlier microsecond result from cancelling before the worker entered its wait.

The review rerun of `wl-copy` from the noninteractive validation shell was
`ENVIRONMENT-LIMITED`: that owner did not publish a usable selection serial.
The existing visible-session live Wayland evidence remains PASS, and no
runtime clipboard code changed in this review.

WAYLAND CLIPBOARD HOLD ITEM: CLOSED

Peer coverage is intentionally bounded: GTK/editor, browser, and
Termstead-to-external-app clipboard paths are `NOT TESTED`; primary selection is
`DEFERRED`; compositor-pixel screenshot proof is `ENVIRONMENT-LIMITED`.
