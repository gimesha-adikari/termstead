# Product Shell Milestone 2 — SessionHub Acceptance

Status: `PASS WITH FOLLOW-UPS`

Branch: `product-shell-m2-session-hub`

Base main: `b18b5d678af449b32696715363b95407ce4f54dc`

This record covers the event-driven multiplexed SessionHub boundary only. It
does not implement or validate Milestone 3 tabs, splits, commands, persistence,
or product chrome.

## Protocol and prerequisite

Source inspection and the `one_connection_can_attach_and_route_two_sessions`
integration test establish that one daemon connection can own attachments for
multiple sessions. The connection has one `connection_id`; each attach request
names a `SessionId`, creates an `AttachmentId`, and later requests validate both
the session and attachment against that connection. Disconnect cleanup walks
all attachments owned by the connection. The multiplex prerequisite is therefore
`SUPPORTED`.

The protocol remains major `1` and increments minor `1 -> 2`. Existing
`RenderDeltaEvent` kind `53` is unchanged. `RenderReadyEvent` is kind `54` and
contains only `SessionId` plus the committed `Revision`; it is a wake hint, not
terminal authority. Full snapshots and delta responses remain authoritative.
The new capability is negotiated only at minor `2`. The legacy synchronous
`Client` advertises the previous capability set, so `termctl` receives no
unsolicited RenderReady frames. The multiplex client accepts normal min/max
negotiation; it retains one bounded setup retry at the previous minor only when
the peer explicitly rejects the newer handshake.

## Transport and backpressure

`MultiplexedClient` owns one Unix socket, one writer mutex, and one fixed reader
thread. The SessionHub command thread performs bounded writes directly; there
is no writer thread. The configured socket write timeout is `500 ms`. A failed
write closes the connection and clears all pending registrations, so a failed
submission cannot leave a live pending request behind.

The handshake consumes request ID `1`. Operational request IDs start at `2`,
increase monotonically, never reuse an ID during the connection, skip zero, and
fail closed with `RequestIdExhausted` before wrap. Pending requests are bounded
at `64`.

Transport events use separate bounded state:

- RenderReady entries are coalesced only by `SessionId`, retaining the highest
  revision for that session.
- A new session consumes a distinct logical slot; if the `64`-session bound is
  full, the connection closes rather than evicting another session's final wake.
- Non-coalescible events retain a bounded FIFO of `64` entries.
- RenderReady and ordered events have no artificial cross-type ordering promise.
- Disconnect, malformed frames, and bounded-inbox overflow fail closed and
  require reconnect/snapshot recovery.

The daemon applies the same coalescing rule in each connection's bounded event
sink. RenderReady is published only after an authoritative render revision is
committed and only to subscribers attached to that session. The existing
per-client event writer has a finite write timeout and closes the client on
failure; no daemon thread is created per session.

## SessionHub and GPUI bridge

The application creates one process-wide `termstead-session-hub` command thread
and one transport reader thread. The hub owns transport/routing state,
`SessionId`/`PaneId` bindings, attachment identity, generation, applied and
desired revisions, and one in-flight synchronization request. It does not own a
`TerminalModel`, `TerminalRenderer`, GPUI entity, canvas, tab, split, or layout.

The command/event loop waits on a condition variable for application commands,
transport readiness, UI acknowledgement, shutdown, or—only in legacy mode—the
next compatibility deadline. Current negotiated event mode has no periodic
compatibility deadline. Runtime commands submit and return immediately while a
response is outstanding. A bounded pre-window bootstrap performs connect,
attach, acquire, and the initial snapshot with a setup-only wait before the
window is exposed.

Authoritative UI updates use a capacity-one channel and one pending slot. A
binding cannot issue another sync while one request or one UI acknowledgement
is outstanding. Newer RenderReady revisions update only
`newest_desired_revision`; after the matching pane acknowledgement advances
`applied_revision`, at most one follow-up sync is submitted. A closed GPUI bridge
fails the binding/hub instead of blocking the command thread.

The current visible application still has one binding because tabs and splits
are Milestone 3. The internal registry rejects duplicate `SessionId` and
`PaneId` bindings and every asynchronous completion validates pane, session,
attachment, and generation identity.

## Deterministic evidence

The following focused cases execute the production transport/SessionHub code:

- immediate and out-of-order multiplexed submissions use the real reader and
  request correlation;
- SessionHub command handling accepts input and resize while two responses are
  deliberately withheld;
- same-session RenderReady bursts retain one highest revision;
- distinct-session saturation fails closed without evicting the first wake;
- request IDs reserve the handshake ID and fail closed at exhaustion;
- blocked reader shutdown wakes and joins the reader thread;
- UI acknowledgement backpressure retains one outstanding update and the newest
  desired revision;
- stale binding generations are rejected;
- a revision arriving during an in-flight sync causes one follow-up path;
- duplicate session/pane bindings are rejected;
- per-kind input response decoding preserves the existing wire shapes.

The full workspace and serialized workspace suites both pass after the final
changes. The exact production-reader clipboard suite remains passing with all
eight cases. Renderer and terminal-input suites remain passing.

## Live Wayland evidence

Host: Ubuntu GNOME on Wayland, GNOME Shell `50.1`, Linux `7.0.0-31-generic`,
Intel UHD Graphics 630 using `i915`, `WAYLAND_DISPLAY=wayland-0`, XKB layout
`us`, GNOME scale factor `1`.

Release Wayland-only smoke after the final transport correction reported:

```text
TERMSTEAD_SESSION_HUB mode=event protocol_minor=2 render_ready_supported=true
TERMSTEAD_RESIZE columns=113 rows=29 cell_px=8x16
TERMSTEAD_CLIPBOARD paste_action=PasteRequest request_id=1 bytes=22
```

The real window opened, painted a contiguous terminal surface, applied the
resize delta, and consumed an external `wl-copy` payload without logging its
contents. A new session survived GUI exit: `termctl list` reported it still
running at revision `3`, and reopening the same `SessionId` restored revision
`3`. The process returned after bounded exit requests. No physical-input or
pixel-screenshot claim is made here.

## Resource confirmation

Five independent `real-terminal-full` runs used the accepted release
Wayland-only binary, Intel ICD filter `*intel_icd.json`, two-second warm-up,
30-second `/proc` measurement, 250 ms sampling, and `CLK_TCK=100`.

| metric | run values | min | median | max |
| --- | --- | ---: | ---: | ---: |
| combined RSS (KiB) | 43508, 44016, 44032, 43072, 44088 | 43072 | 44016 | 44088 |
| GUI CPU (%) | 0.066, <0.033, 0.329, 0.559, 0.033 | <0.033 | 0.066 | 0.559 |

The accepted prior filtered RSS median was `42,808 KiB`; the new median is
`44,016 KiB`, a measured increase of `1,208 KiB` (`1.18 MiB`), within the
approved `+2 MiB` limit. The CPU median is well below `0.5%`, and the runs show
`legacy_polling_ticks=0`, `retry_schedules=0`, and `reschedule_requests=0`.
One 30-second sample measured `0.559%`; it is recorded as a host/tick-level
outlier rather than discarded. This is why the milestone remains
`PASS WITH FOLLOW-UPS` rather than claiming a stronger all-sample CPU pass.

The measured GUI/daemon/shell thread counts were stable at approximately
`15/5/1`; the new architecture adds one fixed hub thread and one fixed IPC
reader thread, not per-session workers or pollers.

Independent review confirmation used nine complete aggregate samples from the
same Wayland-only, Intel-filtered, 30-second protocol. Combined RSS values were
`45084, 44856, 44696, 45068, 44976, 44848, 44932, 44908, 45100 KiB`, giving a
min/median/max of `44696/44932/45100 KiB`. Against the accepted M1 median of
`43228 KiB`, the median increase is `1704 KiB` (`1.66 MiB`), below the `+2 MiB`
limit. GUI CPU values were `<0.033, <0.033, <0.033, 0.099, <0.033, <0.033,
<0.033, 0.165, 0.399%`; no value exceeded `0.5%`. Ten startup markers from
the same artifact ranged from `50.097` to `75.396 ms`; the median was
`53.4405 ms` and the nearest-rank p95 was `75.396 ms`. One replacement probe
completed the measurement window and instrumentation but did not emit the
wrapper aggregate line, so it is not counted as a CPU/RSS sample.

The only direct async dependency added is the already-locked `futures`
`0.3.34` channel family. It supplies the bounded GPUI wake-token stream that
the existing `Window::spawn` bridge awaits; it adds no executor or runtime
thread. `serde` remains the existing workspace version (`1.0.229`) for the
transport request types. `Cargo.lock` changed only in the `terminal-app`
dependency edge list; no new package version or backend feature was added.

## Issue found and corrected

The first real resize smoke exposed a response-shape mismatch: the hub decoded
unit `ResizeResponse` and `TextInputResponse` frames as
`InputDispatchResponse`, causing a frame-body deserialization error after the
resize request. The root cause was an over-broad response decoder in the new
hub. The fix validates each existing response kind against its actual wire
type, with a focused regression test. The subsequent release Wayland startup,
resize, clipboard, and reconnect smokes completed without that error.

The independent review also corrected three bounded-lifecycle edges. The
multiplex handshake now retries only for an explicit remote
`ProtocolMismatch`, never for arbitrary malformed handshake failures; a
wrong response kind fails the affected hub binding closed instead of leaving a
sync request stuck; and an attach operation that commits a pending revision
publishes the wake to existing subscribers. Focused IPC, SessionHub, and
daemon tests remain passing after these corrections.

The pre-window setup wait is also bounded to five seconds per response and
cancels the request before failing startup; this keeps a daemon that accepts a
socket but stops responding from holding application startup indefinitely.

## Limitations and follow-ups

- `NOT TESTED`: physical keyboard/mouse/IME acceptance; that belongs to the
  separate real-host gate.
- `NOT TESTED`: pixel screenshot capture in this run.
- `DEFERRED`: Milestone 3 tabs, splits, SessionHub-visible multi-pane UI,
  commands, persistence, and product chrome.
- `DEFERRED`: broader compositor/desktop matrix.
- `FOLLOW-UP`: repeat filtered CPU confirmation if the single `0.559%` sample
  becomes reproducible; no persistent polling or invalidation source was found.

Decision: `PRODUCT SHELL MILESTONE 2: PASS WITH FOLLOW-UPS`.
