# Termstead Product Shell Milestone 2

## Event-Driven Multiplexed SessionHub — Implementation Specification

Status: approved for implementation planning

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
   one SessionHub command thread, independent of the number of bindings.
8. No thread, timer, socket connection, or delta poller is created per session
   or pane.
9. One editable application binding exists for a `SessionId` at a time.
10. At most one authoritative synchronization request is in flight per
    session.
11. Every bounded queue has a defined overflow policy. Render-ready wake state
    is never silently discarded; overflow causes transport shutdown/recovery.
12. SessionHub owns transport, binding, routing, synchronization, and
    backpressure state only. It does not own GPUI entities, terminal models,
    renderers, tabs, splits, or workspace layout.

## Files and modules

### Planned production changes

- `Cargo.toml`
  - expose the already locked `futures` family as a workspace dependency if
    the GPUI foreground bridge needs a direct first-party dependency;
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
  - expose the multiplexed transport API and its bounded event signal.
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
  - add only the direct dependency needed for the GPUI awaitable bridge,
    preferably from the workspace dependency set.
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

## Multiplexed transport state machine

`MultiplexedClient` is a reusable `terminal-ipc` transport. Its ownership is:

```text
MultiplexedClient handle
├── writer mutex + writer shutdown clone
├── pending request map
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
writes through the writer mutex. The fixed SessionHub command thread is the
normal caller in Termstead; transport tests may submit concurrent requests to
prove response routing.

## Request-ID lifecycle

The allocator is protected by the pending-map lock and follows this algorithm:

1. candidate starts at the next counter value;
2. candidate `0` is skipped;
3. an ID already present in `pending` is skipped;
4. the counter advances with wrapping arithmetic;
5. if the bounded pending capacity has no available ID, submission fails with
   `TooManyInFlight`;
6. the ID is inserted in `pending` before the frame is written;
7. on write failure, it is removed and its waiter is failed;
8. on response, the reader removes exactly that entry and completes its waiter;
9. on timeout/cancellation, the caller removes the entry; a later response for
   that ID is classified as stale and ignored without mutating current state;
10. on disconnect, every remaining entry is completed with the same disconnect
    error and the map is cleared.

The configured maximum pending request count is `64` unless source/resource
review demonstrates a smaller value is sufficient. The constant is public to
tests and is included in resource/backpressure evidence.

## Response routing and event dispatch

The reader thread reads complete frames until EOF or a protocol/I/O failure.

- `request_id != 0`: look up the pending waiter and deliver the raw frame. An
  unknown ID is stale/late and is ignored with a diagnostic counter; it cannot
  block the reader. A malformed frame or impossible protocol state closes the
  transport and fails all pending requests.
- `request_id == 0`: decode the event kind. `RenderReadyEvent` is inserted into
  the bounded coalescing inbox. Existing child/title/bell events are inserted
  without changing their payload semantics. An unknown unsolicited kind closes
  the transport rather than being silently treated as a state update.

The SessionHub receives an edge-triggered `EventsReady` signal. The signal is
not one signal per event: the transport inbox records the newest render-ready
revision per session and only one wake is outstanding while the inbox is
nonempty. Draining resets the signal and rechecks for a race before returning.

## Event queue and coalescing algorithm

The transport event inbox is bounded by `64` queued logical events. It stores:

- at most one pending `RenderReadyEvent` per `SessionId`, retaining the maximum
  revision;
- existing child/title/bell events in FIFO order;
- a closed/overflow state.

When a render-ready event arrives:

1. if the same session is already pending, replace its revision with the
   maximum;
2. otherwise enqueue it if capacity permits;
3. if capacity is exhausted but an older render-ready entry can be coalesced,
   coalesce/replace that entry;
4. if no safe bounded representation exists, transition the transport to
   closed/overflow and fail pending requests. The SessionHub keeps the last
   authoritative model and reconnects/re-snapshots rather than accepting
   permanent staleness.

Non-render events are never allowed to grow without bound. If preserving their
ordering cannot be done within the bound, the connection is closed and the
existing disconnect/recovery path is used. The daemon-side event sink uses the
same policy before frames reach the socket.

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
unrelated sessions. Existing child-exit/title/bell events remain on the same
ordered per-connection event path and retain request ID zero.

The existing daemon event-writer thread remains one fixed thread per client
connection, as it is already part of the daemon architecture. Milestone 2 adds
no per-session client threads and does not create a new writer thread on the
application side.

## SessionHub state model

`SessionHub` is process-wide and runs on one fixed command thread. Its state is
conceptually:

```rust
struct SessionHubState {
    bindings_by_session: HashMap<SessionId, BindingState>,
    session_by_pane: HashMap<PaneId, SessionId>,
    transport: MultiplexedClient,
    render_ready_supported: bool,
}

struct BindingState {
    session_id: SessionId,
    pane_id: PaneId,
    attachment_id: AttachmentId,
    applied_revision: Revision,
    sync_in_flight: bool,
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

Synchronization algorithm:

1. Initial attach/acquire obtains a full snapshot.
2. The snapshot is sent to the GPUI bridge and the binding waits for its
   acknowledgement before considering further deltas applied.
3. A render-ready event with revision `r <= applied_revision` is ignored.
4. If a sync is in flight or the UI has not acknowledged its previous result,
   store `max(newest_desired_revision, r)` and issue no second request.
5. Otherwise request `RequestDeltas` from `applied_revision`.
6. A delta chain is sent to the matching `PaneId`; the application acknowledges
   the resulting revision.
7. `SnapshotRequired` requests and sends a full snapshot.
8. After acknowledgement, if the remembered desired revision is newer, issue
   exactly one next synchronization request.
9. A response whose session/pane identity is no longer registered is discarded
   and cannot update another pane.

Input, focus, mouse, paste, and resize commands are bounded commands tagged
with the binding's stable identities. They share the one transport and are
serialized by the SessionHub command thread. Mouse movement may use the
existing explicitly droppable policy; ordered input, focus, resize, and
revision acknowledgements apply backpressure.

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
- **Child exit interleaving:** child-exit and render-ready events preserve their
  event-path ordering; the authoritative terminal revision still comes from
  snapshot/delta response.
- **Disconnect with pending requests:** all waiters fail once; no request
  remains in the pending map; the SessionHub emits one disconnected update.
- **Shutdown while reader is blocked:** socket shutdown wakes the reader,
  reader joins, pending waiters fail, and the SessionHub command thread exits
  without waiting for a daemon event or periodic timeout.

## GPUI bridge

The normal app path uses one bounded awaitable update channel. A single GPUI
foreground task awaits the next SessionHub update and updates the existing
`Entity<TermsteadView>` by `PaneId`/binding identity. It calls `cx.notify()`
only after applying a changed snapshot/delta or local error state.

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

## Legacy fallback

If negotiated capabilities lack `CAP_RENDER_READY_EVENTS_V1`, the SessionHub
uses one process-wide compatibility poller in its command thread. It is enabled
only for that connection, never concurrently with event mode, and exposes a
dedicated fallback counter. It polls the authoritative `RequestDeltas` path at
the existing compatibility interval and is not multiplied by sessions/panes.

Current client/current daemon must negotiate event mode, so normal acceptance
must show fallback requests equal to zero. A mixed-version test must show the
fallback is selected only when the capability is absent.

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
- pending-request bound;
- concurrent out-of-order response routing;
- request ID zero event routing;
- render-ready coalescing to newest revision per session;
- bounded overflow closes/fails instead of growing;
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
- duplicate editable `SessionId` binding rejected;
- one in-flight sync per session;
- events during a sync coalesce and trigger one follow-up;
- stale events produce no fetch;
- journal gap requests a snapshot;
- initial snapshot/event race;
- disconnect/shutdown produces bounded completion;
- current daemon selects event mode and produces zero idle polling;
- legacy daemon selects isolated fallback polling.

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
