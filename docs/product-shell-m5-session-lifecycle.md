# Product Shell Milestone 5 — Session Discovery and Lifecycle

Status: implementation specification and evidence log.

Milestone 5 adds runtime session discovery and lifecycle controls to the
existing tabs/splits shell. It does not add persistence, reconnect, commands,
workspaces, or product chrome beyond a temporary session switcher and its
confirmation surface.

## Scope and ownership

The daemon remains authoritative for session identity, lifecycle, revision,
attachment/control availability, and termination. `WindowShell` owns only the
temporary overlay state and uses the existing process-wide `SessionHub`.

The runtime remains:

```text
WindowShell
  -> existing WorkspaceState/tabs/split tree
  -> existing PaneRuntime -> Entity<TermsteadView>
  -> one SessionHub
  -> one multiplexed daemon connection and reader
```

No overlay creates a socket, reader, worker, timer, or polling loop. Closing a
pane, tab, or window still releases control and detaches only; it never
terminates the daemon session. Termination is a separate, explicit,
confirmed action.

## Protocol change

Source inspection at the start of M5 found protocol major `1`, minor `2`,
with `RenderDeltaEvent` kind `53` and `RenderReadyEvent` kind `54`. M5
increments the minor exactly once to `3` and preserves major `1`.

The new capability `CAP_SESSION_LIFECYCLE_V1` is a single new bit. Current
Termstead advertises it; the synchronous `termctl` client continues to
advertise the legacy capability set and receives the legacy session-summary
shape. Existing message kinds and RenderReady semantics remain unchanged.

The new request pair uses previously unused kinds `55` and `56`:

```text
TerminateSessionRequest  { session_id }
TerminateSessionResponse { session_id, lifecycle, revision }
```

Session summaries gain only the compact daemon-owned control state needed by
the switcher: `Detached`, `Observed`, or `Controlled`. `Detached` means no
attachment exists, `Observed` means attachments exist without a controller,
and `Controlled` means another attachment currently owns editable control.
The application derives “Open here” from its local SessionId-to-PaneId
bindings, so private client identity is not placed on the wire.

For mixed-version operation, the daemon serializes the original summary shape
for clients that do not negotiate the M5 capability. The current app requests
the extended shape only when the capability is present. A peer with minor `2`
keeps the M2 RenderReady capability; a peer with minor `1` uses the existing
legacy polling compatibility path.

## Discovery and SessionHub routing

`OpenSessionSwitcher` sends one bounded `ListSessions` command through the
existing `SessionHub`. At most one list request is in flight. Repeated opens
while it is outstanding coalesce to one refresh intent. The response is
tagged with a discovery generation before reaching the shell; a response from
an earlier closed or reopened switcher generation is discarded and cannot
replace the current rows.

`AttachSession(session_id)` reserves a fresh PaneId and follows the existing
attach → acquire-control → snapshot transaction. Binding identity continues to
include PaneId, SessionId, AttachmentId, and generation. If the SessionId is
already bound in this app, the shell focuses its existing pane instead of
creating a second editable binding.

`TerminateSession(session_id)` is submitted only after the confirmation action
and is routed by SessionId through the same hub. Its completion is tagged with
the request generation and SessionId. A stale completion cannot mutate a newer
overlay or binding. The daemon calls the existing engine shutdown boundary;
the GUI never infers or kills a child PID.

The current event-mode hub remains wait-driven. It processes UI commands,
transport responses/events, UI acknowledgements, and shutdown notifications
without waiting synchronously for a discovery or termination response. No
periodic discovery deadline is active in event mode.

## Session switcher

The switcher is a temporary keyboard-focused overlay. It supports:

- filter text, Backspace, Up/Down selection, Enter, and Escape;
- `Ctrl+Shift+Space` as its only default shortcut;
- “Open here”, “Available”, “Controlled elsewhere”, and “Exited” state;
- focus of an existing SessionId without duplication;
- attach of a detached session through SessionHub;
- explicit confirmation before termination;
- empty, discovery-error, unavailable, and disconnected states.

While open, key events are consumed by the overlay and cannot reach the
terminal view. Closing it restores the previous pane focus unless a selected
attach completes, in which case the new pane is activated. No automatic
replacement session is created when a session exits.

## Daemon startup and shutdown

An explicit `--socket` remains connect-only and never silently selects another
path. For the default socket, Termstead first connects, then—only when the
socket is absent—attempts a bounded sibling `terminald --socket PATH` launch
under a per-socket startup lock and waits for the socket/handshake. Failure is
actionable and bounded. GUI shutdown still detaches bindings and does not stop
the daemon.

## Required proof

The M5 acceptance record must separately report:

- protocol/capability and legacy compatibility tests;
- detached/controlled metadata and exact terminate isolation;
- bounded/coalesced discovery and stale completion handling;
- existing-session focus and detached attach identity;
- close/detach survival and session-exit behavior;
- switcher keyboard focus isolation and empty/error states;
- bounded daemon startup failure and explicit-socket behavior;
- existing workspace, SessionHub, clipboard, renderer, Wayland/X11, and
  resource evidence.

M6 persistence/reconnect remains explicitly deferred.

## M5 implementation and acceptance evidence

Acceptance date: 2026-09-23. The implementation remained on
`product-shell-m5-session-lifecycle`; `main` was not modified.

The implementation adds the following narrow runtime pieces:

- `WindowShell` owns temporary switcher/termination-confirmation state and
  keeps the existing workspace, pane, terminal entity, and SessionHub
  ownership boundaries.
- `SessionHub` carries bounded global list/termination operations through the
  existing multiplexed connection. Discovery is one request at a time and
  newer refresh generations coalesce. Termination is daemon-authoritative and
  is submitted only after confirmation.
- Attach-to-existing follows the existing attach, acquire-control, and
  snapshot transaction. Pane/session/attachment/generation identity is
  checked at each asynchronous completion.
- Protocol major remains `1`; minor advances from `2` to `3`. The new
  `CAP_SESSION_LIFECYCLE_V1` capability gates extended summaries and kinds
  `55`/`56` (`TerminateSessionRequest`/`TerminateSessionResponse`). Legacy
  clients continue to receive the original list-summary shape.
- Default-socket startup now creates the already-selected socket directory
  before taking the per-socket startup lock. Explicit `--socket` remains
  connect-only and does not fall back to sibling-daemon startup.

The daemon lifecycle integration test
`lifecycle_metadata_and_termination_are_scoped_to_the_selected_session`
passed. It uses one current-protocol connection, observes detached/control
metadata for two sessions, terminates the selected session, and verifies that
the other session remains alive and unchanged. The terminal-app library had
48 passing tests; terminal-ipc 22; terminal-daemon library 10; phase1c 8;
terminal-engine 11; terminal-input 13; terminal-render 21; and the complete
workspace had 163 passing tests, 0 failures, and 0 ignored tests in both
normal and serialized runs. The exact production Wayland clipboard reader
suite had 8 passing tests, including the 3-second never-writer timeout,
polling-time cancellation, cancellation/timeout race, exact 16 MiB boundary,
invalid UTF-8, owner EOF, and FD cleanup cases.

The release feature builds passed for Wayland-only, X11-only, and dual
Wayland/X11 configurations. The workspace default release build, formatting,
clippy with warnings denied, and diff checks passed. No Cargo manifest or lock
file changed; no new runtime dependency, GPUI vendor change, renderer change,
clipboard change, or Vulkan-policy change was introduced.

### Real-host smoke

The real Wayland smoke passed with:

```text
mode=event
protocol_minor=3
render_ready_supported=true
session_lifecycle_supported=true
async_read=true
```

The smoke also observed a contiguous terminal startup, paint, resize, delta
application, bounded exit, and daemon session survival after GUI exit. The
default-socket smoke passed with `TERMSTEAD_STARTUP_MS=148.183` and a
post-exit `termctl list` entry still in `Running` state at revision 3. An
explicit unavailable `--socket` returned status 1 with the selected socket in
the error and did not start a fallback daemon.

Live switcher keypress/visual interaction was **NOT TESTED —
ENVIRONMENT-LIMITED**: the available desktop-control adapter exposed no
native application surface in this run. The source path consumes overlay key
events, restores the prior pane focus, renders empty/error/unavailable states,
and keeps termination behind confirmation; those behaviors remain covered by
source/model and lifecycle tests rather than a claimed physical keypress
result. Physical keyboard, mouse, IME, screenshot, and pixel-raster evidence
remain separate acceptance work.

### Resource confirmation

The existing M3 resource campaign was corrected only so its readiness matcher
also accounts for the already-emitted `pending_splits=0` field. This is an
acceptance-tool fix and is inert in normal Termstead runtime. A short
single-run confirmation was then collected with the intended Wayland-only
release artifact, `*intel_icd.json`, a two-second post-settlement warmup, a
five-second requested sample, and one-second sampling. Actual sampled windows
were at least the requested duration:

| tabs | actual seconds | GUI RSS/PSS/private KiB | daemon RSS/PSS/private KiB | shell RSS/PSS/private KiB | whole-set RSS/PSS/private KiB | GUI+daemon PSS KiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 5.974 | 32600 / 26667 / 26180 | 7448 / 5212 / 5196 | 8632 / 4884 / 4514 | 48680 / 36763 / 35890 | 31879 |
| 3 | 6.133 | 33604 / 27725 / 27232 | 11140 / 8903 / 8888 | 25836 / 13854 / 12896 | 70580 / 50482 / 49016 | 36628 |
| 10 | 5.381 | 36180 / 30294 / 29804 | 24084 / 21847 / 21832 | 86044 / 44572 / 42960 | 146308 / 96713 / 94596 | 52141 |

The ten-tab product-core PSS confirmation was 52,141 KiB, below the existing
70 MiB product-core contract. GUI threads remained 15; daemon threads were
5/9/23 for 1/3/10 sessions; the application still used one SessionHub and
one IPC reader. In event mode `legacy_polling_ticks=0`, and the benchmark
frame counters reported `retry_schedules=0` and `reschedule_requests=0`.
Inactive-tab logs showed `visible=false` and no post-settlement paint,
row-rebuild, model-update, or cursor-invalidation growth.

This is a short M5 confirmation, not a replacement for the previously
accepted five-run 30-second M3 resource campaign. The established M3
five-run resource evidence therefore remains the full-duration resource
baseline; a new five-run M5 campaign is a release follow-up if stronger
statistical confirmation is required.

### Decision

```text
PRODUCT SHELL MILESTONE 5: PASS WITH FOLLOW-UPS
SESSION LIFECYCLE HOLD: CLOSED
PRODUCT SHELL MILESTONE 6: READY
```

The follow-ups are limited to manual switcher/physical-input visual evidence
and the already-deferred persistence/reconnect/product-acceptance work. No M6
implementation was started.
