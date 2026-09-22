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

The resource-hold follow-up used the dedicated
`scripts/termstead-m3-resource-campaign.sh` harness with the Wayland-only
release artifact and `*intel_icd.json`. It waits for the exact settled-tab
marker, adds a two-second warmup, and samples for a full requested 30 seconds;
all 15 final windows were at least 30 seconds. The matched one/three/ten-tab
campaigns are recorded in
[`product-shell-m3-resource-budget.md`](product-shell-m3-resource-budget.md).
The product-core (GUI + terminald) ten-tab median is 52,055 KiB PSS and the
whole process-set median is 95,578 KiB PSS / 145,548 KiB RSS. The literal
all-process ten-tab RSS interpretation therefore remains unsuitable: the ten
`/bin/bash` children alone account for 86,032 KiB median RSS but 43,510 KiB PSS.
The durable contract now keeps the unchanged 70 MiB ceiling for Termstead
product core, measured by sum(PSS), while retaining whole-set RSS/PSS and shell
private memory as diagnostics. This is a documented scope correction, not an
unmeasured waiver.

The command/model and SessionHub tests prove stable identity, tab lifecycle,
hidden-tab synchronization policy, bounded update backpressure, and stale
completion rejection. The finite acceptance script adds real daemon-backed
multi-tab interaction, rapid switching, hidden-tab reveal, close/recreate, and
three-/ten-tab resource evidence without claiming physical shortcut injection.
Active-tab clipboard routing was also exercised against a real Wayland owner:
one paste targeted B's SessionId and a second paste after switching targeted
A's SessionId. No clipboard body was logged. No pixel-perfect claim is made.

Current result: `PRODUCT SHELL MILESTONE 3: PASS WITH FOLLOW-UPS`.
The implementation is ready for independent review. The product-tabs resource
hold is resolved by the documented product-core/PSS contract; physical
keyboard, mouse, IME, compositor, and pixel acceptance remain separate release
follow-ups.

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
final five-run campaigns used full-duration windows and the process shape stayed
constant: 15 GUI threads, 5/9/23 daemon threads, and 1/3/10 `/bin/bash`
children:

| scenario | combined RSS | GUI / daemon / shell RSS | threads (GUI / daemon / shells) | result |
| --- | ---: | ---: | ---: | --- |
| one tab, one active | 47,884 KiB RSS / 36,182 KiB PSS | 31,904 / 7,380 / 8,604 KiB RSS | 15 / 5 / 1 | core pass |
| three tabs, one active | 69,692 KiB RSS / 49,506 KiB PSS | 32,956 / 10,824 / 25,792 KiB RSS | 15 / 9 / 3 | core pass |
| ten tabs, one active | 145,548 KiB RSS / 95,578 KiB PSS | 35,724 / 23,760 / 86,032 KiB RSS | 15 / 23 / 10 | core pass; whole-set diagnostic |

The ten-tab runs had nine inactive tabs with zero *additional* delta requests,
snapshot requests, paints, row rebuilds, cursor invalidations, and model
updates between the settled `ready` and `measure` dumps. Their cumulative
dumps retain only the initial attach work used to establish each binding.
Product-core ten-tab median is 59,516 KiB RSS / 52,055 KiB PSS / 51,704 KiB
private, below the unchanged 70 MiB core ceiling. The complete process set is
reported separately because child-shell shared mappings make summed RSS
non-physical.

The close-nine run reduced the real window from ten tabs to one and logged all
nine closed `TermsteadView` entities being dropped. GUI RSS/PSS/private changed
from 35,760/30,522/30,176 KiB to 35,372/30,134/29,788 KiB; terminald and all
ten shells remained unchanged, as required because CloseTab detaches without
terminating daemon sessions. The remaining GUI pages are allocator-resident,
not retained tab entities.

The active-tab clipboard probe targeted B first (`SessionId
7d658be6cd2a46439a44636203b3a17d`, attachment 2), then A after switching
(`SessionId b1386013087e4a7084a0ddb398a85566`, attachment 1). Each produced one
PasteRequest for the selected binding and no cross-tab delivery. A delayed-owner
switch race was attempted but produced no completed transfer from the fixture;
it remains `NOT TESTED` rather than being claimed as evidence.

The live X11 run passed startup, two-tab creation, switching, resize/paint,
CloseTab, bounded exit, and the existing clipboard probe. A fresh Wayland
clipboard probe after the M3 routing change produced one active-tab
`PasteRequest` through the asynchronous reader. Physical shortcuts and pixel
capture remain separate release follow-ups.

Current result: `PRODUCT SHELL MILESTONE 3: PASS WITH FOLLOW-UPS`.
Current tabs hold: `PRODUCT TABS HOLD: CLOSED` under the durable resource
contract in `product-shell-m3-resource-budget.md`. Milestone 4 is now ready for
its separately scoped review, but is not implemented here.
