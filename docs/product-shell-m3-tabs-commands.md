# Product Shell Milestone 3: Tabs and Application Commands

## Scope

Milestone 3 adds the first visible product-shell surface: one compact tab bar,
multiple daemon-backed terminal tabs, and typed application commands. Each tab
still contains exactly one terminal pane. Splits, pane focus/resize, command
palette, session switching, persistence, session termination, and additional
windows remain out of scope.

## Ownership and hierarchy

The runtime hierarchy is:

```text
Window
└── WindowShell
    ├── WorkspaceState
    │   ├── TabState(TabId, PaneId, SessionId, title)
    │   └── ...
    ├── TabRuntime(TabId, PaneId, SessionId, Entity<TermsteadView>)
    └── active TabBar + one active Entity<TermsteadView>
```

`WorkspaceState` is the client-owned stable model. `TabId`, `PaneId`, and
`WorkspaceId` are independently generated UUID-backed newtypes. The pure model
owns ordering and active-tab identity; `TabRuntime` keeps the GPUI entity and
the matching runtime identity outside the model.

The daemon remains authoritative for PTYs, terminal state, revisions, modes,
session lifetime, and attachment/controller rules. All tabs share the existing
process-wide `SessionHub` and multiplexed daemon connection. The hub owns
binding and revision-routing state, not GPUI entities or terminal models.

## Tab lifecycle

`NewTab` allocates a stable `PaneId`, submits `CreateSession` to the existing
SessionHub, then asynchronously attaches, acquires control, and requests the
initial snapshot. Only after `BindingReady` arrives does `WindowShell` create
the terminal entity and insert/activate the tab. A failed create/attach path
removes the pending tab and presents a lightweight error in the empty-state
surface.

`CloseTab` sends release-control and detach through SessionHub, removes the
client tab/entity/binding, and never terminates the daemon session or PTY.
Closing the active tab selects the next tab at the same position, otherwise the
previous tab; closing the final tab leaves an empty workspace where New Tab is
still available.

Tab labels prefer the daemon terminal title, fall back to a short SessionId,
and use `New Terminal` only for the pending/empty presentation. Title events
update the matching stable tab identity.

## Rendering and visibility

The tab bar is a compact static GPUI row. The rendered tree contains the tab
bar and only the active terminal entity. Inactive terminal entities remain
retained for state continuity but are not mounted, painted, focused, or given
cursor-blink work.

Switching tabs sends `SetVisible(false)` and `Focus(false)` to the old binding,
then makes the new entity visible/focused. SessionHub suppresses hidden
snapshot/delta delivery, retains the newest desired revision, cancels an
in-flight synchronization where necessary, and forces one authoritative
snapshot recovery on reveal. This prevents a stale hidden UI acknowledgement
from blocking the binding.

## Application commands

The M3 command set is:

| Command | Default shortcut | Availability | Repeat |
| --- | --- | --- | --- |
| `NewTab` | Ctrl+Shift+T | always | no |
| `CloseTab` | Ctrl+Shift+W | active tab | no |
| `NextTab` | Ctrl+PageDown | more than one tab | allowed |
| `PreviousTab` | Ctrl+PageUp | more than one tab | allowed |
| `Paste` | Ctrl+Shift+V | active terminal | no |

The WindowShell capture phase routes exact modifier matches before the terminal
input path. A consumed application press records its key identity, and the
matching release is consumed as well. Unmatched keys, including ordinary
terminal Ctrl/Alt combinations, continue to the existing semantic input path.
Mouse tab selection and close affordances dispatch through the same typed
command path and stable TabId targeting.

## Validation record

The focused terminal-app library suite passes with 40 tests, including 8 shell
model tests, 5 command-router tests, and 10 SessionHub tests. The renderer,
input, IPC, daemon, and exact production clipboard-reader suites pass with 21,
13, 21, 10, and 8 tests respectively. Both normal and serialized workspace
runs pass with 153 substantive tests and no failures; the 8 clipboard-reader
tests are a separately feature-gated integration suite.

The real Wayland release smoke reached negotiated protocol minor 2/event mode,
startup, initial snapshot, authoritative delta application, resize, and
terminal painting through the WindowShell root. The daemon session remained
running after GUI exit and a reconnect restored the same SessionId at revision
3. The final Wayland-only artifact was rebuilt immediately before this smoke;
X11-only and dual-feature release builds also passed.

Five independent 30-second filtered idle runs used the Wayland-only release
artifact with `*intel_icd.json`. Combined RSS was 47,932–48,272 KiB (median
48,056 KiB), combined process CPU was below 0.033% in four runs and 0.033% in
one, and every run reported zero legacy polling ticks, zero IPC delta requests,
zero model updates, zero row rebuilds, and zero retry/reschedule schedules.
The measured one-tab runtime shape was 15 GUI threads, 5 daemon threads, and
1 shell process thread. This is within the 48 MiB M3 RSS limit and the 0.5%
CPU limit.

The command/model and SessionHub tests prove stable identity, tab lifecycle,
hidden-tab synchronization policy, bounded update backpressure, and stale
completion rejection. They do not replace live multi-tab interaction proof.
No Wayland input injector is installed on this host, so physical tab
shortcuts, rapid switching, hidden-tab reveal, and three-/ten-tab resource
measurements remain explicitly untested rather than inferred. No pixel-perfect
claim is made.

Current result: `PRODUCT SHELL MILESTONE 3: PASS WITH FOLLOW-UPS`.
The implementation is ready for review, but the product-tabs acceptance hold
remains open until real multi-tab interaction and hidden-tab reveal are
performed on the host.

No protocol, daemon, terminal-engine, terminal-input, terminal-render, GPUI,
Vulkan-policy, or clipboard implementation changes are part of M3.
