# Termstead Product Shell Milestone 2

## Event-Driven Multiplexed SessionHub — Implementation Specification

Status: approved for implementation

This specification covers Milestone 2 only. It replaces the current
single-terminal request/polling bridge with one process-wide event-driven
transport and SessionHub while leaving the visible application as one full-size
terminal. Tabs, splits, product commands, persistence, session switching,
termination, and product chrome remain out of scope.

## Baseline verified before planning

The current source defines:

- protocol major `1`;
- protocol minor `1`;
- request/response frames with a 20-byte header and a `u64` request ID;
- `request_id == 0` reserved for daemon-originated events;
- `RenderDeltaEvent` message kind `53`, currently unused by the daemon;
- five Phase 1 capability bits;
- a synchronous `terminal_ipc::Client` that owns one reader and one writer;
- a daemon connection reader plus an existing daemon-side event-writer thread;
- a terminal-app worker that polls `RequestDeltas` and a GPUI timer that drains
  worker updates.

The implementation must increment the actual current minor by exactly one. On
this baseline that means `1 -> 2`; the code and tests must derive/assert the
relationship rather than silently assuming a fixed target.

## Invariants

1. The protocol major remains `1`.
2. `RenderReadyEvent` is only a wake hint. `FullSnapshot` and `RenderDelta`
   remain authoritative.
3. `RenderDeltaEvent` kind `53` is not renamed, reused, or given new wire
   semantics.
4. Current Termstead and current terminald negotiate render-ready mode.
5. A client that does not advertise the render-ready capability receives no
   unsolicited render-ready frames.
6. `termctl` continues using the synchronous legacy client and remains usable
   without the new capability.
7. The application has one daemon connection, one transport reader thread, and
   one nonblocking SessionHub command/event thread, independent of the number
   of bindings.
8. No thread, timer, socket connection, or delta poller is created per session
   or pane.
9. One editable application binding exists for a `SessionId` at a time.
10. At most one authoritative synchronization request is in flight per
    session.
11. Every bounded queue has a defined overflow policy. A render-ready wake may
    only be coalesced with another wake for the same `SessionId`; it is never
    displaced by another session. If no bounded representation exists,
    transport shutdown/recovery is required.
12. SessionHub owns transport, binding, routing, synchronization, and
    backpressure state only. It does not own GPUI entities, terminal models,
    renderers, tabs, splits, or workspace layout.

## Files and modules

### Planned production changes

- `Cargo.toml`
  - inspect the public GPUI primitives before adding a direct async-channel
    dependency;
  - if an awaitable bounded wake cannot be built from existing primitives,
    expose the already locked `futures` family as a direct workspace dependency
    and document why;
  - do not add Tokio or a second async runtime.
- `Cargo.lock`
  - change only for the direct workspace dependency edge, if Cargo requires
    it; no unrelated churn.
- `crates/terminal-core/src/lib.rs`
  - add the serializable `RenderReadyEvent` payload.
- `crates/terminal-ipc/Cargo.toml`
  - retain the synchronous client dependencies and add only the minimal
    transport support dependency if implementation requires it.
- `crates/terminal-ipc/src/lib.rs`
  - increment protocol minor by exactly one from the verified source value;
  - add the capability and `MessageKind::RenderReadyEvent` without changing
    kind `53`;
  - preserve the legacy `Client` API and capability behavior;
  - expose the multiplexed transport API, nonblocking submission/completion
    state, and its bounded event signal.
- `crates/terminal-ipc/src/transport.rs`
  - new implementation module for the multiplexed request/event transport and
    its bounded coalescing event inbox.
- `crates/terminal-daemon/src/lib.rs`
  - negotiate the new capability/minor;
  - register capability-gated subscribers;
  - emit render-ready after committed revisions;
  - replace the unbounded event queue with bounded/coalescing delivery;
  - preserve existing child-exit, title, and bell event behavior.
- `crates/terminal-app/Cargo.toml`
  - add a direct async-channel dependency only if the existing public GPUI
    primitives are insufficient; record its exact resolved version and explain
    why it has no additional runtime/executor thread impact.
- `crates/terminal-app/src/session_hub.rs`
  - new process-wide SessionHub and binding/command/update types.
- `crates/terminal-app/src/lib.rs`
  - replace the normal worker/polling path with SessionHub commands and
    event-driven update application;
  - preserve input, IME, mouse, resize, clipboard, rendering, focus, and
    shutdown semantics;
  - remove the normal periodic delta request and receiver-pump loop;
  - retain only explicitly required one-shot local timers.
- `crates/terminal-app/src/shell/mod.rs`
  - pass the SessionHub binding handle into the existing single
    `TermsteadView`; keep the wrapper visually inert.

### Explicitly unchanged

`terminal-cli` source should remain unchanged unless compilation proves a
minimal shared-client API adjustment necessary. The following remain outside
the patch: `terminal-engine`, `terminal-input`, `terminal-render`,
`terminal-core` beyond the event payload, the frame-loop GPUI patch, Vulkan
policy, Wayland clipboard implementation, X11 clipboard behavior, and all
Milestone 3 product UI.

## Protocol and capability negotiation

### Wire additions

`terminal_core` receives:

```rust
struct RenderReadyEvent {
    session_id: SessionId,
    revision: Revision,
}
```

`terminal-ipc` adds:

- `CAP_RENDER_READY_EVENTS_V1 = 1 << 5`;
- `MessageKind::RenderReadyEvent` at the next unused event value, `54` on the
  verified baseline;
- `PROTOCOL_MINOR = old_protocol_minor + 1`;
- unchanged `PROTOCOL_MAJOR = 1`;
- a current capability aggregate that includes the new bit;
- a legacy aggregate that contains the existing five bits but not the new bit.

The frame header is unchanged. Render-ready frames have `request_id == 0` and
the new message kind. Requests always have a nonzero request ID.

## Multiplexing prerequisite verification

The current daemon protocol supports multiple session attachments on one Unix
connection. This was verified before implementation:

- `handle_connection` assigns one `connection_id` to the socket and passes that
  same value to every `dispatch_request` call;
- `AttachSessionRequest` contains its own `session_id`, and dispatch looks up
  that session before calling `Session::attach`;
- each `Session` owns its own attachment map keyed by `AttachmentId`, with
  `connection_id` stored only as ownership validation;
- all input, focus, mouse, resize, snapshot, and delta requests carry both
  `session_id` and `attachment_id` and validate them independently;
- `SessionManager::detach_connection` walks every session and removes only
  attachments belonging to the closing connection.

Therefore one connection can attach to Session A, attach to Session B, and
route later requests by their distinct session/attachment identities. No
connection-level single-session assumption or one-connection-per-session
workaround is required.

This prerequisite is recorded as:

```text
SESSIONHUB MULTIPLEX PREREQUISITE: SUPPORTED
```

### Negotiation rules

The current multiplexed client advertises the new capability and the new
protocol minor. The legacy synchronous `Client` advertises the legacy
capability aggregate and therefore cannot receive render-ready events from the
daemon.

The daemon computes an effective negotiated minor as the lower of its supported
minor and the client's advertised maximum, subject to both minimum-minor
constraints. It advertises the render-ready capability only when the effective
minor supports it and the daemon implements it. The daemon sends render-ready
events only when both the negotiated capability and the attachment/subscriber
condition are true.

For compatibility with an older daemon that rejects a newer advertised minor,
the shared client connection helper may retry once using the immediately
previous minor with the new capability bit removed. This retry is performed
during connection setup only. It is not a runtime polling mode. The fallback
connection is marked `render_ready_supported = false` and cannot run event mode
and polling mode simultaneously.

Mixed-version tests must cover:

- current/current: negotiated new minor and render-ready capability;
- current client/older daemon: downgraded or capability-absent compatibility;
- legacy client/current daemon: no render-ready frames;
- unsupported major: rejected;
- minimum-minor incompatibility: rejected.

### Handshake compatibility decision

Source inspection shows the current daemon explicitly rejects a
`ClientHello.protocol_minor` greater than its own `PROTOCOL_MINOR`; current
min/max validation therefore does not by itself permit a newer client to
connect to an older daemon. The implementation will use case **B**:

```text
normal negotiated min/max when accepted;
one bounded setup retry at the immediately previous minor when the peer
rejects the newer minor;
no runtime retry loop.
```

The daemon will also reply with the negotiated lower minor so an older client
can connect to the current daemon. The retry removes the render-ready
capability and marks the connection as legacy mode.

## Multiplexed transport state machine

`MultiplexedClient` is a reusable `terminal-ipc` transport. Its ownership is:

```text
MultiplexedClient handle
├── writer mutex + writer shutdown clone
├── pending request map and bounded response-completion inbox
├── request-ID allocator
├── bounded RenderReady/daemon-event inbox
├── transport state (Open/Closing/Closed)
└── one reader thread owning the read stream
```

Connection states:

1. `Connecting`: connect Unix socket, establish handshake timeouts, send
   `ClientHello`, validate `DaemonHello`, and determine capabilities.
2. `Open`: start the reader thread. Requests can be submitted concurrently;
   response frames are routed by ID and event frames are placed in the bounded
   event inbox.
3. `Closing`: reject new requests, shut down the socket clone to wake the
   reader, and fail all pending waiters.
4. `Closed`: reader joined, pending map empty, event inbox closed, and further
   requests return a disconnect error.

The transport does not create a writer thread. Request callers serialize frame
writes through the writer mutex. `submit` registers a request and returns its
nonzero request ID immediately after the bounded write attempt; it never waits
for a response. The reader thread later places the correlated completion in the
bounded response inbox and signals the SessionHub event loop. Transport tests
may submit concurrent requests to prove response routing, but no request gets
its own thread.

The SessionHub command thread therefore never performs
`send -> receive response -> continue`. It submits requests, records a request
context keyed by request ID, and continues processing UI commands, other
session commands, transport wake signals, daemon events, and shutdown. A
response completion is handled later as an inbound event.

## Request-ID lifecycle

The allocator is protected by the pending-map lock and follows this algorithm:

1. candidate starts at the next monotonically increasing counter value;
2. candidate `0` is never issued;
3. an ID already present in `pending` cannot be issued;
4. the counter advances without reuse;
5. if advancing would wrap after `u64::MAX`, the transport returns
   `RequestIdExhausted` and closes the connection;
6. if the bounded pending capacity is full, submission fails with
   `TooManyInFlight` without consuming a request ID;
7. the ID is inserted in `pending` before the frame is written;
8. on write failure, it is removed and the submission fails;
9. on response, the reader removes exactly that entry and places one
   completion in the inbound response inbox;
10. on cancellation or a request-level deadline, the entry is removed; a later
    response for that ID is stale and ignored without mutating current state;
11. on disconnect, every remaining entry is failed once and the map is cleared.

The handshake consumes request ID `1`; the operational allocator starts at `2`
and therefore never reuses the handshake response ID either.

The configured maximum pending request count is `64` unless source/resource
review demonstrates a smaller value is sufficient. The constant is public to
tests and is included in resource/backpressure evidence. A request ID is never
reused during one transport connection, including after cancellation.

## Unified SessionHub inbound loop

The SessionHub owns one bounded inbound command channel. Application commands,
transport wake signals, and shutdown are all represented as messages in that
channel. The transport reader never calls into GPUI and never blocks waiting
for the command thread; it inserts responses/events into the transport inbox
and sends one edge-triggered wake message.

The command/event loop is wait-driven:

```text
loop {
    message = if event_mode {
        inbound.recv()
    } else {
        inbound.recv_timeout(next_legacy_deadline - now)
    }

    match message {
        AppCommand(command) => submit_without_waiting(command),
        TransportReady => drain_responses_and_events(),
        Shutdown => close_and_exit(),
        LegacyDeadline => submit_due_compatibility_syncs(),
        Disconnected => fail_bindings_and_exit(),
    }
}
```

Current/current event mode has no periodic deadline. Legacy mode has one
process-wide compatibility deadline, never a sleep inside the command loop and
never one timer/deadline per session. A timed receive still accepts terminal
input, resize, focus, paste, and other commands immediately.

## Response routing and event dispatch

The reader thread reads complete frames until EOF or a protocol/I/O failure.

- `request_id != 0`: look up the pending request and place the raw frame in
  the bounded response-completion inbox. An unknown ID is stale/late and is
  ignored with a diagnostic counter; it cannot block the reader. A malformed
  frame or impossible protocol state closes the transport and fails all
  pending requests.
- `request_id == 0`: decode the event kind. `RenderReadyEvent` is inserted into
  the bounded coalescing inbox. Existing child/title/bell events are inserted
  without changing their payload semantics. An unknown unsolicited kind closes
  the transport rather than being silently treated as a state update.
- A response whose kind does not match its registered request context is a
  protocol fault: the affected binding is failed closed and the hub shuts down
  the transport rather than leaving an authoritative synchronization request
  permanently in flight.

The SessionHub receives an edge-triggered `TransportReady` signal. The signal
is not one signal per frame: the transport inbox records bounded response
completions and the newest render-ready revision per session, and only one wake
is outstanding while the inbox is nonempty. Draining resets the signal and
rechecks for a race before returning.

## Bounded socket writes

The application-side writer remains inline behind a mutex; no writer thread is
added. It retains a finite Unix-stream write timeout derived from the existing
IPC I/O timeout. A write that exceeds the timeout, returns `BrokenPipe`, or
otherwise fails is a transport failure: the request is removed from the
pending map, the submitter receives the bounded error, and the connection is
closed so other requests cannot depend on an ambiguous partially written
stream. The reader then fails all remaining pending requests and wakes the
SessionHub. The command/event loop never waits indefinitely for a socket writer
or terminald that has stopped reading.

## Event queue and coalescing algorithm

The transport inbound state is bounded by the pending-request limit for
response completions and by `64` logical event slots. It stores:

- `render_ready_by_session`: at most one pending `RenderReadyEvent` per
  `SessionId`, retaining the maximum revision;
- `ordered_events`: a bounded FIFO for child/title/bell events;
- a closed/overflow state.

When a render-ready event arrives:

1. if the same session is already pending, replace its revision with the
   maximum;
2. otherwise enqueue it if capacity permits;
3. if capacity is exhausted for a new session, transition the transport to
   closed/overflow and fail pending requests. Never evict, overwrite, or
   discard another session's final pending wake.

Non-render events are never allowed to grow without bound. Their existing FIFO
ordering is preserved within `ordered_events`. There is deliberately no strict
cross-type ordering guarantee between that FIFO and coalesced render-ready
wakes: render-ready is only a wake hint, while child/title/bell remain
independently observable. If either bounded structure cannot accept an event,
the connection is closed and the existing disconnect/recovery path is used.
The daemon-side event sink uses the same per-session-only coalescing rule
before frames reach the socket.

## Daemon emission and recipient isolation

The daemon records the authoritative delta/revision first. Only after that
commit succeeds does it enqueue `RenderReadyEvent { session_id, revision }`.

The recipient set is the session's current attached subscribers for the
connection. A connection receives the event only if:

- its attachment is valid for that session;
- the connection has not detached;
- the handshake negotiated the render-ready capability.

The session event map is removed on explicit detach and connection teardown.
Events for one session are never broadcast through a global connection list to
unrelated sessions. Existing child-exit/title/bell events remain in their
bounded per-connection FIFO and retain request ID zero. Render-ready wakes are
kept in a separate latest-by-session map; no strict ordering promise is made
between that map and the FIFO. Child exit remains independently observable,
while terminal contents and revisions are recovered through authoritative
snapshot/delta requests.

The existing daemon event-writer thread remains one fixed thread per client
connection, as it is already part of the daemon architecture. Milestone 2 adds
no new daemon thread per session and does not create a new writer thread on the
application side. If a bounded per-connection sink fills, the daemon closes
that client connection, removes its attachments, and continues PTY processing;
it never waits indefinitely for a slow GUI.

## SessionHub state model

`SessionHub` is process-wide and runs on one fixed command thread. Its state is
conceptually:

```rust
struct SessionHubState {
    bindings_by_session: HashMap<SessionId, BindingState>,
    session_by_pane: HashMap<PaneId, SessionId>,
    transport: MultiplexedClient,
    render_ready_supported: bool,
    inbound: HubInbound,
}

struct BindingState {
    session_id: SessionId,
    pane_id: PaneId,
    attachment_id: AttachmentId,
    generation: u64,
    applied_revision: Revision,
    sync_in_flight: Option<RequestId>,
    awaiting_ui_ack: Option<Revision>,
    newest_desired_revision: Option<Revision>,
    visible: bool,
}
```

The concrete representation may use one map plus reverse indexes, but the
invariants must remain explicit.

Registration rejects a second editable binding for the same `SessionId` and a
duplicate `PaneId`. A render-ready event for an unknown/stale binding is
ignored. A hidden binding records the newest desired revision without fetching;
Milestone 2 only has one visible pane, but this rule establishes the later tab
boundary.

Every asynchronous completion and acknowledgement is checked against
`PaneId`, `SessionId`, `AttachmentId`, and a binding generation token. Detach or
rebind increments the generation. A late completion for an earlier generation
is discarded even if a future binding reuses the same `PaneId`.

Synchronization algorithm:

1. Before the GPUI window is exposed, the bounded bootstrap phase performs
   connect, attach, acquire, and the initial snapshot using the same transport
   and a setup-only wait. Once the initial snapshot is ready, the SessionHub
   command/event loop never waits for a response; every runtime request context
   contains `PaneId`, `SessionId`, `AttachmentId`, and `generation`.
2. The response is sent to the GPUI bridge as the one pending authoritative
   update for that binding. The binding waits for its acknowledgement before
   considering the revision applied.
3. A render-ready event with revision `r <= applied_revision` is ignored.
4. If a sync is in flight or the UI has not acknowledged its previous result,
   store `max(newest_desired_revision, r)` and issue no second request.
5. Otherwise submit `RequestDeltas` from `applied_revision` and immediately
   return to the unified inbound loop.
6. A delta chain is placed in the one pending UI-update slot for the matching
   `PaneId`; the application acknowledges the resulting revision.
7. `SnapshotRequired` submits a full snapshot request through the same
   nonblocking path.
8. After acknowledgement, if the remembered desired revision is newer, submit
   exactly one next synchronization request.
9. A completion whose request context no longer matches `PaneId`, `SessionId`,
   `AttachmentId`, and `generation` is stale and discarded; it cannot update a
   replacement binding.

Input, focus, mouse, paste, and resize commands are bounded commands tagged
with the binding's stable identities. They share the one transport and are
submitted by the SessionHub command/event loop without waiting for a response.
Mouse movement may use the existing explicitly droppable policy; ordered
input, focus, resize, and revision acknowledgements apply backpressure.

### GPUI update backpressure

The SessionHub does not block on a GPUI update receiver. Each binding has at
most one unapplied authoritative update slot. A response is placed in that
slot only when the slot is empty; otherwise the binding records only the
newest desired revision and does not submit another synchronization request.
Non-authoritative status updates use a bounded coalescing slot. A single
edge-triggered GPUI wake token announces that a slot is available.

The GPUI bridge takes the slot, applies it to the matching model, and sends an
acknowledgement containing the same `PaneId`, `SessionId`, `AttachmentId`,
`generation`, and resulting revision. If the bridge closes or cannot accept a
wake, the binding/hub transitions to disconnected and releases transport
state; it never blocks the command thread forever.

## Race and lifecycle semantics

The implementation and tests must explicitly cover:

- **Event during initial snapshot:** event is queued by transport; after the
  snapshot is acknowledged, stale revisions are ignored and newer revisions
  trigger one recovery request.
- **Event during delta request:** the response completes the current request;
  the event is then coalesced and causes one follow-up only if newer than the
  acknowledged revision.
- **Multiple events during one request:** maximum revision per session is
  remembered; no request fan-out occurs.
- **Stale event:** event revision at or below the applied revision causes no
  request and no UI invalidation.
- **Journal gap:** the daemon's `SnapshotRequired` response causes a full
  snapshot, never a guessed or partial model update.
- **Child exit interleaving:** child-exit remains independently observable in
  the ordered non-coalescible event FIFO. No strict cross-type ordering with a
  coalesced render-ready wake is promised; the authoritative terminal revision
  still comes from snapshot/delta response.
- **Disconnect with pending requests:** all waiters fail once; no request
  remains in the pending map; the SessionHub emits one disconnected update.
- **Shutdown while reader is blocked:** socket shutdown wakes the reader,
  reader joins, pending waiters fail, and the SessionHub command thread exits
  without waiting for a daemon event or periodic timeout.

## GPUI bridge

Before adding a direct dependency, implementation must inspect the public GPUI
API. The pinned GPUI exposes `Task`, `Window::spawn`, `AsyncApp`, and timers,
but the current terminal-app does not have a public bounded awaitable channel
primitive available through its existing imports. If that remains true, use
the already locked `futures 0.3.x` channel family directly (resolved version
must be recorded) rather than adding another executor/runtime. If a smaller
existing primitive is sufficient, use it instead and do not add `futures`.

The normal app path uses one bounded wake-token channel plus a bounded
per-binding update-slot map. A single GPUI foreground task awaits the next
SessionHub wake and takes the matching update slot, then updates the existing
`Entity<TermsteadView>` by `PaneId`/binding identity. It calls `cx.notify()`
only after applying a changed snapshot/delta or local error state.

The SessionHub never blocks on this channel. A full wake channel means a wake
is already outstanding; a closed channel fails the binding/hub. Because one
authoritative update slot exists per binding and no next sync is submitted
until acknowledgement, newer revisions remain in `newest_desired_revision`
instead of creating an update queue.

The bridge must not:

- call `RequestDeltas` on a timer;
- drain a receiver from a fixed-rate timer;
- create one task or channel per pane;
- create a second terminal entity/canvas/focus target;
- add a shell invalidation stream.

The current `TermsteadView::pump` responsibilities are split into:

- event-driven authoritative update application;
- one-shot resize debounce work when bounds actually change;
- one-shot cursor blink scheduling only while a blinking cursor requires it.

No idle timer remains when there is no cursor blink or pending resize. Current
event mode must report zero delta requests during settled idle.

The wake-token path must have a deterministic backpressure test: hold the UI
acknowledgement, generate many newer render-ready events, prove exactly one
authoritative update remains outstanding, prove no update queue grows, retain
the newest desired revision, then acknowledge and observe one follow-up sync.

## Legacy fallback

If negotiated capabilities lack `CAP_RENDER_READY_EVENTS_V1`, the SessionHub
uses one process-wide compatibility scheduler in its command/event loop. The
loop uses a deadline-aware timed receive, so terminal commands continue to be
handled while the next compatibility deadline is pending. A compatibility tick
examines all visible bindings and submits due `RequestDeltas` requests without
waiting for their completions. It is enabled only for that connection, never
concurrently with event mode, and exposes a dedicated fallback counter. It is
not multiplied by sessions/panes and never calls `sleep` in the command loop.

Current client/current daemon must negotiate event mode, so normal acceptance
must show `legacy_polling_ticks = 0` and fallback requests equal to zero. A
mixed-version test must show the fallback is selected only when the capability
is absent.

## Required tests

### `terminal-core`

- `RenderReadyEvent` serialization round trip;
- equality and revision preservation;
- protocol payload compatibility with an older message set.

### `terminal-ipc`

- exact protocol minor increment and major stability;
- message kind `53` unchanged and new render-ready kind distinct;
- capability bits and aggregate masks;
- current/legacy handshake negotiation;
- request-ID allocation, wraparound, zero skip, active-ID skip;
- request-ID exhaustion at `u64::MAX` with no reuse;
- pending-request bound;
- concurrent out-of-order response routing;
- request ID zero event routing;
- render-ready coalescing to newest revision per session;
- bounded overflow closes/fails instead of growing;
- unique-session event-inbox saturation closes without evicting another
  session's final wake;
- same-session event burst leaves one pending wake at the highest revision;
- late/stale response policy;
- disconnect fails all pending requests exactly once;
- shutdown wakes a blocked reader and joins it.

### `terminal-daemon`

- render-ready emitted only after a committed revision;
- capable attached recipient receives the event;
- legacy/no-capability recipient receives no render-ready frame;
- unrelated session/connection receives no event;
- burst coalescing and bounded slow-consumer behavior;
- child/title/bell interleaving remains valid;
- detach and disconnect remove recipients;
- sessions remain alive after GUI connection teardown.

### `terminal-app` / SessionHub

- two logical sessions routed over one transport;
- one delayed authoritative response does not block an input, resize, focus,
  paste, or other session command;
- duplicate editable `SessionId` binding rejected;
- one in-flight sync per session;
- events during a sync coalesce and trigger one follow-up;
- stale events produce no fetch;
- journal gap requests a snapshot;
- initial snapshot/event race;
- disconnect/shutdown produces bounded completion;
- current daemon selects event mode and produces zero idle polling;
- legacy daemon selects isolated fallback polling.
- UI acknowledgement backpressure retains one update and the newest desired
  revision without queue growth, then resumes with one follow-up sync;
- detach/rebind generation rejects a late completion for the old binding.

### Existing regressions/live checks

- full workspace normal and serialized tests;
- renderer/input and exact clipboard-reader suites;
- Wayland-only, X11-only, and dual release builds;
- current real Wayland output, resize, clipboard, shutdown, and session
  survival smoke;
- one-connection and fixed-thread evidence;
- event-mode live output responsiveness;
- frame-loop counters: zero idle delta requests, retries, reschedules, and
  additional idle row rebuilds;
- filtered resource confirmation: RSS `<= 48 MiB`, CPU `<= 0.5%`, warm startup
  `<= 200 ms`, and constant thread/task count.

## Commit sequence

The implementation should be kept reviewable through focused commits:

1. `docs: specify event-driven SessionHub milestone`
2. `feat: add render-ready protocol capability`
3. `feat: add multiplexed terminal IPC transport`
4. `feat: emit bounded capability-gated render-ready events`
5. `feat: route terminal synchronization through SessionHub`
6. `test: validate event-driven SessionHub lifecycle`
7. `docs: record SessionHub acceptance evidence`

No commit may contain Milestone 3 UI or protocol work.
