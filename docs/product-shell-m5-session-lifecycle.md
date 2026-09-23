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
tagged with a discovery generation before reaching the shell.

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
