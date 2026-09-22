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
in-flight synchronization where necessary, and starts delta recovery from the
last applied revision on reveal. A full snapshot is requested only when the
daemon reports that the delta journal cannot satisfy that revision. This
prevents a stale hidden UI acknowledgement from blocking the binding while
keeping reveal recovery bounded.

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

The focused terminal-app library suite passes with 41 tests, including the
finite acceptance-script parser test, 8 shell model tests, 6 command-router
tests, and 10 SessionHub tests. The renderer,
input, IPC, daemon, and exact production clipboard-reader suites pass with 21,
13, 21, 10, and 8 tests respectively. Both normal and serialized workspace
runs pass with 154 substantive tests and no failures; the 8 clipboard-reader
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
completion rejection. The finite acceptance script adds real daemon-backed
multi-tab interaction, rapid switching, hidden-tab reveal, close/recreate, and
three-/ten-tab resource evidence without claiming physical shortcut injection.
The live interaction evidence is complete for this gate; the tabs hold remains
open because the ten-tab total-RSS criterion is not met. No pixel-perfect claim
is made.

Current result: `PRODUCT SHELL MILESTONE 3: PASS WITH FOLLOW-UPS`.
The implementation is ready for review; the product-tabs acceptance hold is
open for the measured ten-tab total-RSS miss.

No protocol, daemon, terminal-engine, terminal-input, terminal-render, GPUI,
Vulkan-policy, or clipboard implementation changes are part of M3.

## Final multi-tab runtime acceptance

The final runtime gate used the hidden, finite `--benchmark-tab-script` control
path. It is disabled unless explicitly supplied, runs inside the real GPUI
window, dispatches `NewTab`, `NextTab`, `PreviousTab`, and `CloseTab` through
`WindowShell`, and creates real daemon sessions and SessionHub bindings. Its
`send:<index>:<text>` action was used only to generate controlled PTY output;
it still routes through the production `WorkerCommand::Text` and SessionHub
path. The hook does not mutate the model directly, add a timer or thread, or
change normal startup and keyboard behavior.

The corrected hidden-tab policy retains the newest desired revision while a tab
is inactive. Reveal starts `RequestDeltas` from the last applied revision and
falls back to a snapshot only after `SnapshotRequired`; it does not force a
snapshot merely because visibility changed.

The three-tab real Wayland run produced these stable identities:

| tab | TabId | PaneId | SessionId |
| --- | --- | --- | --- |
| A | `64661800-d326-4791-b6f6-30cd8564ffba` | `d4a2034b-ed62-40d1-8a78-27d54bdd318e` | `cd4da6bbecfd46428fb34c055fcf6dd6` |
| B | `d7b62d47-1e1c-4476-8b75-391977c1e438` | `b14f4fc3-be4b-4e14-a7ab-2f3276434068` | `812c7f7a97214740a0c931c28f914fea` |
| C | `ade8badf-8f9d-4e33-8bc8-329acede18b6` | `4fb57240-dcc7-4fef-9fa5-d09c31e7a1ca` | `d1e253fb940f449289c8ce5c89f44d0c` |

Creation, `C → A` wraparound, `A → B`, `B → A`, inactive close, active close,
close-all empty state, and NewTab-from-empty all passed. The hidden B test left
the model at revision 3 while controlled output advanced the daemon to
revision 4. B performed zero additional hidden paints, row rebuilds, model
updates, cursor invalidations, snapshot requests, or delta requests. Reveal
issued one delta request from revision 3 and applied revision 4. A repeated
hide/output/reveal cycle also passed. A controlled title fixture changed only
B's label to `B_TITLE`.

The app logs showed one `termstead-session-hub` runtime path for all tabs and
one process-wide event-mode transport; the three-tab and ten-tab runs had one
GUI process, no per-tab GUI reader/hub threads, and zero legacy polling ticks.
Closed sessions remained `Running` in `termctl list`, confirming CloseTab is a
detach rather than termination.

Resource evidence used real daemon-backed tabs and the Intel Vulkan filter. The
one-tab measurement is a confirmation sample; the three- and ten-tab rows are
single near-30-second acceptance samples (28.277 s and 27.458 s respectively),
not five-run campaigns and not full >=30 s campaigns:

| scenario | combined RSS | GUI / daemon / shell RSS | threads (GUI / daemon / shells) | result |
| --- | ---: | ---: | ---: | --- |
| one-tab acceptance benchmark, tab hook disabled | 48,204 KiB | 32,240 / 7,360 / 8,604 KiB | 15 / 5 / 1 | pass |
| three tabs, one active | 69,436 KiB | 32,988 / 10,688 / 25,760 KiB | 15 / 9 / 3 | measured |
| ten tabs, one active | 145,808 KiB | 35,864 / 24,060 / 85,884 KiB | 15 / 23 / 10 | total target miss |

The ten-tab run had nine inactive tabs with zero *additional* delta requests,
snapshot requests, paints, row rebuilds, cursor invalidations, and model
updates between the settled `ready` and `measure` dumps. Their cumulative
dumps retain the one initial snapshot and two initial deltas used to establish
each binding. Product-owned GUI plus daemon RSS was 59,924 KiB; the
total-combined 70 MiB criterion is not met after including ten real shell
processes. This remains an explicit acceptance follow-up rather than a waived
result.

The live X11 run passed startup, two-tab creation, switching, resize/paint,
CloseTab, bounded exit, and the existing clipboard probe. A fresh Wayland
clipboard probe after the M3 routing change produced one active-tab
`PasteRequest` through the asynchronous reader. Physical shortcuts and pixel
capture remain separate release follow-ups.

Current result: `PRODUCT SHELL MILESTONE 3: PASS WITH FOLLOW-UPS`.
Current tabs hold: `PRODUCT TABS HOLD: OPEN` because the approved ten-tab
total-combined RSS target is not met. Milestone 4 remains blocked.
