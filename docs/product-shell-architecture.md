# Termstead product-shell architecture

Status: architecture ready with release follow-ups

Planning date: `2026-09-22`

Base `main`: `047b4a1336b6b1e0a6af8ded208a348412e43bb1`

This document defines the first usable Termstead application shell. It is a
design and sequencing record, not an implementation. The proven terminal,
daemon, renderer, frame-loop, Vulkan, and clipboard boundaries remain the
foundation.

## Decision

```text
PRODUCT SHELL ARCHITECTURE: READY WITH FOLLOW-UPS
FIRST PRODUCT-SHELL IMPLEMENTATION MILESTONE: READY
```

The follow-ups are release acceptance work already recorded in
`docs/gpui-final-acceptance.md`; they are not blockers for product-shell
implementation.

## Goals

V1 turns the proven single terminal surface into a native, keyboard-oriented
terminal product with:

- one native window containing tabs and recursively split terminal panes;
- one daemon-owned session per terminal pane;
- reconnectable sessions that survive GUI detach and GUI restart while
  `terminald` remains alive;
- explicit, non-destructive close semantics and a separate confirmed session
  termination action;
- a small application-command layer shared by shortcuts, chrome, and the
  command palette;
- a temporary session switcher instead of a permanent sidebar;
- client-side restoration of one default workspace layout;
- event-driven visible-session synchronization and demand-driven drawing;
- quiet native chrome that leaves most of the window to terminal content.

V1 is successful when ordinary terminal behavior remains unchanged inside a
shell that can create, arrange, focus, detach, restore, and deliberately
terminate sessions without confusing view lifetime with process lifetime.

## Non-goals

V1 is not an IDE or a general workspace platform. It does not include:

- multiple native windows or multiple named workspace switching;
- a permanent sidebar;
- process monitoring, searchable history, collaboration, or remote sessions;
- a settings UI, theme editor, extension system, or command marketplace;
- primary selection, interactive selection UX, or a new copy implementation;
- daemon persistence across daemon crashes, logout, reboot, or machine power
  loss;
- observer-mode duplicate views of one session;
- shell ownership, escape parsing, or terminal-mode interpretation in the GUI;
- Electron, WebView, Node, xterm.js, Tokio, per-cell GPUI widgets, or a polling
  loop per tab or pane.

## Architectural constraints

The following are invariants, not implementation preferences:

1. `terminald` owns PTYs, child processes, authoritative terminal state,
   terminal modes, revisions, and daemon-session lifetime.
2. The GUI owns windows, workspaces, tabs, pane layout, focus, overlays,
   commands, configuration presentation, and local layout persistence.
3. Input remains semantic until `terminal-engine` encodes it using the
   authoritative terminal modes. Paste remains a daemon-authoritative
   `PasteRequest`.
4. Terminal state reaches the GUI only as validated `FullSnapshot` and
   revision-contiguous `RenderDelta` values.
5. The terminal grid remains one optimized GPUI canvas. Product chrome may use
   ordinary GPUI elements; terminal cells may not.
6. The accepted GPUI frame-loop backport, asynchronous Wayland clipboard
   boundary, Vulkan policy, and renderer remain unchanged unless a separately
   proven defect requires a focused correction.
7. Hidden panes do not paint, blink, poll, or rebuild rows. Product chrome has
   no permanent timer or animation stream.
8. A UI close operation never kills a shell unless the user chooses the
   distinct, confirmed `TerminateSession` command.

## Current system boundaries

| Subsystem | Current responsibility | Product-shell disposition |
| --- | --- | --- |
| `terminal-core` | Stable daemon session IDs; attachment IDs; grid, snapshot, delta, input, lifecycle, and protocol body types | Keep UI-free. Add only versioned protocol types required by session discovery, render-ready notification, and explicit termination. |
| `terminal-input` | Encodes semantic key, paste, focus, and mouse input from daemon-authoritative modes | Unchanged. Application shortcuts must be removed before events reach this crate. |
| `terminal-engine` | Owns Alacritty terminal state, PTY/event loop, shell process, damage collection, revision projection, title, and input encoding | Unchanged for shell layout. A future explicit terminate request may call its existing shutdown boundary through the daemon. |
| `terminal-daemon` | Owns sessions, attachments, the single controller per session, bounded delta journals, snapshots/deltas, and connection cleanup | Remains authoritative. It does not learn about tabs, panes, workspaces, windows, or GUI persistence. |
| `terminal-ipc` | Frames Unix-socket messages and provides the current synchronous request client | Evolve behind a multiplexed app-level transport so one bounded connection can route responses and events for multiple sessions without Tokio. |
| `terminal-render` | Validates snapshots/deltas and paints the optimized terminal canvas with retained row data | Unchanged. One visible `TerminalCanvas` owns one model/renderer pair. Hidden canvases are not rendered. |
| `terminal-app` | Today owns one session worker, one `TermsteadView`, GPUI input/IME/mouse/clipboard, resize debounce, and the minimal window | Becomes the product shell. Existing behavior is wrapped and extracted incrementally rather than replaced. |
| `termctl` | Lists, creates, attaches, snapshots, sends, and resizes daemon sessions for control and diagnostics | Keep as a daemon diagnostic/control client. Add protocol commands only when the daemon API itself evolves. |
| vendored GPUI patch | Demand-driven Wayland frame scheduling and bounded asynchronous standard-clipboard reads | Frozen product foundation. Product-shell code consumes it but does not broaden the patch. |

The current daemon's “persistent session” guarantee is persistence across GUI
disconnect and GUI restart while the daemon process remains alive. The session
table is in memory; V1 does not claim daemon crash or reboot persistence.

## Approaches considered

### Recommended: client-owned layout referencing daemon sessions

The GUI persists stable workspace/tab/pane IDs and session references. The
daemon knows only sessions and attachments. This preserves current ownership,
lets layout evolve without protocol churn, and makes detach semantics explicit.

### Rejected: daemon-owned workspaces and layout

Putting tabs and splits in `terminald` would mix presentation with PTY state,
force protocol changes for every shell interaction, and make multiple clients
fight over UI policy. It is unnecessary for session persistence.

### Rejected: one session equals one tab

This simplifies the first tab bar but makes split panes an exception and
conflates view lifetime with process lifetime. A tab must own a pane tree, not
a session.

## V1 scope

| Tier | Scope |
| --- | --- |
| **V1 required** | One native window; one default workspace; tabs; nested horizontal and vertical splits; one daemon session per pane; active pane and active tab indication; daemon title plus optional user tab label; new tab; split right/down with a new session; close pane/tab as detach; pane focus and ratio resize; next/previous tab; event-driven visible-session updates; temporary session switcher; basic command palette; daemon discovery/auto-start; layout restoration; explicit confirmed session termination; lightweight empty/error/reconnect states; file-based basic configuration. |
| **V1 optional** | Drag tab reordering, mouse drag split resizing, window geometry restoration, and interactive copy/selection if each can land without delaying the required keyboard path or resource gate. |
| **V1.1** | Multiple named workspaces and workspace switcher; multiple native windows; moving tabs/panes between windows; observer views; explicit control handoff; direct tab-number shortcuts; configurable keybindings; richer session metadata and exit presentation. |
| **Later** | Process monitor, searchable/history UI, durable daemon restart recovery, settings UI, theme editor, sidebar, collaboration, remote orchestration, primary selection, extensions, and IDE features. |

## Workspace definition

A **workspace** is one client-owned, persistable arrangement of ordered tabs.
Each tab owns a recursive pane tree whose leaves reference daemon sessions.
A workspace does not own PTYs or processes, is not a native window, and is not
merely a bag of sessions.

V1 has one implicit workspace named `Default` and one native window displaying
it. The model uses a stable `WorkspaceId` from the start. V1.1 may add multiple
named workspaces and windows without changing tab, pane, or session semantics.
One workspace is displayed by at most one window until cross-window controller
and observer behavior is explicitly implemented.

## Hierarchy and conceptual state model

```text
ApplicationShell
├── configuration and ProductTheme
├── SessionHub (one multiplexed daemon connection and binding registry)
├── WorkspaceRegistry
│   └── WorkspaceState "Default"
│       ├── ordered TabId list
│       └── active TabId
└── WindowShell
    ├── displayed WorkspaceId
    ├── active overlay and focus-return target
    └── WorkspaceView
        └── TabState
            ├── optional user label
            ├── active PaneId
            └── PaneNode
                ├── Split(axis, ratio, first, second)
                └── Leaf(TerminalPaneState)
                    ├── SessionId / attachment state
                    └── TerminalCanvas
                        ├── TerminalModel
                        └── TerminalRenderer
```

Conceptual Rust types:

```rust
struct ApplicationState {
    workspaces: HashMap<WorkspaceId, WorkspaceState>,
    windows: HashMap<WindowId, WindowState>,
    session_hub: SessionHub,
    config: AppConfig,
    theme: ProductTheme,
}

struct WindowState {
    id: WindowId,
    workspace_id: WorkspaceId,
    overlay: Option<OverlayState>,
    focus_return: Option<PaneId>,
}

struct WorkspaceState {
    id: WorkspaceId,
    name: String,
    tabs: Vec<TabId>,
    tab_states: HashMap<TabId, TabState>,
    active_tab: Option<TabId>,
}

struct TabState {
    id: TabId,
    user_label: Option<String>,
    root: PaneNode,
    active_pane: PaneId,
}

enum PaneNode {
    Leaf(PaneId),
    Split {
        id: SplitId,
        axis: SplitAxis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

enum SplitAxis {
    Horizontal, // children laid left/right along the x axis
    Vertical,   // children laid top/bottom along the y axis
}

struct TerminalPaneState {
    id: PaneId,
    session_id: Option<SessionId>,
    attachment: AttachmentState,
    visibility: PaneVisibility,
    status: Option<PaneStatus>,
}

enum AttachmentState {
    Detached,
    Attaching,
    Controlled { attachment_id: AttachmentId },
    Unavailable { reason: String },
    Exited,
}
```

`WindowId`, `WorkspaceId`, `TabId`, `SplitId`, and `PaneId` are UUID-backed
newtypes. `SessionId` remains the daemon-owned identity. Vector positions are
ordering only and are never durable identity.

Runtime-only `TerminalModel`, `TerminalRenderer`, GPUI entities, focus handles,
attachments, IPC request IDs, clipboard requests, and overlay state are not
serialized. Persisted layout stores IDs, tree structure, ratios, labels,
session references, and active IDs.

## State ownership

| State | Authority/classification |
| --- | --- |
| PTY and shell process | daemon-authoritative |
| terminal grid, cursor, title, terminal modes, revision | daemon-authoritative; projected to a pane model through snapshots/deltas |
| session identity and lifecycle | daemon-authoritative |
| attachment/control ownership | daemon-authoritative; reflected by `SessionHub` |
| tab order and pane split tree | client-authoritative; persisted layout |
| active tab and active pane | client-authoritative; persisted as restoration hints |
| user tab label and workspace name | client-authoritative; persisted layout |
| pane bounds and terminal grid request | derived from current window layout and font metrics; daemon accepts authoritative resize only from the controller |
| native window size/position | compositor-authoritative at runtime; V1 optional persistence |
| terminal ANSI palette and foreground/background | persisted configuration consumed by `terminal-render` |
| product-shell colors and accents | `ProductTheme`, separate from terminal colors |
| font and shell launch defaults | persisted configuration; command-line overrides remain supported |
| keybindings | built-in V1 map; persisted overrides are V1.1 |
| command-palette query/selection | ephemeral UI state |
| IME preedit, clipboard request, notifications | ephemeral UI state |

## Session and attachment semantics

The daemon currently permits many observer attachments but exactly one
controller per session. Input, resize, focus, mouse, and paste require that
controller. V1 therefore enforces one editable pane per `SessionId` within one
Termstead application. Selecting a session already represented in the current
workspace focuses its existing pane instead of creating a duplicate.

If another process controls a session, V1 lists it as attached elsewhere and
does not create a misleading editable pane. Read-only observer panes and
control transfer are V1.1 protocol/UI work.

Inactive tabs keep their daemon attachment and controller so the shell is not
silently handed to another client, but they stop requesting render updates and
do not paint or blink. On reveal, the pane requests deltas from its last
applied revision; the bounded daemon journal returns a chain or requires a full
snapshot. This makes hidden output cheap and preserves correctness.

Visible panes in the active tab synchronize only after a daemon render-ready
event or a local operation that requires recovery. The event is a wake hint,
not state authority; `RequestDeltas` and `SnapshotRequest` remain authoritative.

### Action semantics

| Action | View effect | Daemon-session effect | Confirmation |
| --- | --- | --- | --- |
| `ClosePane` | Remove leaf, release control, detach; collapse its parent split | Session continues | No |
| `DetachSession` | Same terminal-view lifetime operation, exposed in session context UI | Session continues | No |
| `CloseTab` | Detach every pane in that tab, then remove tab | All referenced sessions continue | No |
| close last pane/tab | Leave a lightweight empty workspace window | Sessions continue | No |
| close window | Detach all panes displayed by the window | Sessions continue | No |
| `QuitTermstead` | Close all windows and detach all GUI attachments | Sessions and daemon continue | No; the result is stated in UI copy |
| `TerminateSession` | Mark all matching leaves exited/unavailable, then detach | Daemon explicitly terminates that PTY/shell | Yes, naming the session/title |
| daemon disconnect | Keep layout and last rendered model, disable input, show reconnect state | Unknown until reconnect | No modal dialog |

No close action is an alias for `TerminateSession`.

## Tab model

A tab is a client-owned pane-tree container. It can contain one or many nested
split panes. It has a stable `TabId`, an active `PaneId`, and an optional user
label.

The displayed title is:

1. the user label, when set;
2. the active pane's daemon terminal title, when non-empty;
3. `Terminal <short-session-id>`;
4. `New Terminal` while attaching.

Closing a tab detaches all leaves but does not terminate sessions. Closing its
last pane closes the tab. Closing the last tab leaves the empty state rather
than quitting the application or creating a session without user intent.

Tab drag reordering is optional V1. Keyboard switching and command-based
reordering are sufficient for the required path.

## Split-pane model

`PaneNode` is a recursive binary tree. `Horizontal` lays children left/right;
`Vertical` lays them top/bottom. Product commands use the unambiguous names
`SplitRight` and `SplitDown`, while labels may also say “Split Vertically” and
“Split Horizontally.”

Splitting the focused leaf replaces it with a split node whose first child is
the existing pane and whose second child is a new pane/session. Nested splits
need no special cases. Ratios are normalized floats but are clamped during
layout so each child retains a minimum of 20 columns by 4 rows when the window
can provide it. If the window is too small, the active pane receives priority
and the UI exposes a compact size warning rather than sending invalid sizes.

Resizing changes the nearest split ratio in the requested direction. A pane
close replaces its parent with the surviving sibling, preserving the sibling
subtree and choosing the closest surviving pane as active. Every affected
visible leaf computes its viewport independently and sends a coalesced daemon
resize through its controller. Hidden leaves are resized only when revealed.

Focus movement is geometry-based over current leaf bounds, not tree-order
guessing. “Next pane” uses stable depth-first visual order. Directional focus
chooses the nearest leaf whose rectangle lies in that direction, with overlap
preferred over diagonal distance.

## Application commands

All app UI entry points dispatch the same typed command:

```rust
enum AppCommand {
    NewTab,
    ClosePane,
    CloseTab,
    SplitRight,
    SplitDown,
    NextTab,
    PreviousTab,
    FocusNextPane,
    FocusPreviousPane,
    FocusPane(Direction),
    ResizePane(Direction, ResizeStep),
    OpenCommandPalette,
    OpenSessionSwitcher,
    AttachSession(SessionId),
    DetachSession(PaneId),
    TerminateSession(SessionId),
    Paste,
    Quit,
}
```

`commands` owns command identity, label, default shortcut, availability, and
destructive status. `WindowShell` dispatches layout/focus commands;
`ApplicationShell` dispatches session/window/application commands; the focused
`TerminalPane` handles terminal actions such as paste. Buttons, menu entries,
palette rows, and shortcuts never call model internals directly.

The V1 command palette is a command launcher: case-insensitive substring
filtering over command name and aliases, shortcut display, arrow navigation,
Enter to execute, and Escape to close. It does not search files, history,
processes, or remote providers.

## Focus and input routing

There is one application focus target at a time:

```text
GPUI key event
  -> active modal/overlay key handling
  -> exact enabled application shortcut match
  -> focused TerminalPane semantic/text input adapter
  -> terminald -> terminal-input -> PTY
```

Overlay open records the focused pane, sends terminal focus false, and moves
GPUI focus to the overlay. Overlay close restores that pane if it still exists,
sends terminal focus true, and otherwise focuses the active tab's active pane.
Tab/pane changes perform the same old-false/new-true transition.

Application shortcuts are matched only for exact combinations and only on key
press. A consumed press is tracked until release so Kitty applications cannot
receive an unmatched release. Ordinary terminal combinations such as
`Ctrl+C`, `Ctrl+D`, `Ctrl+Z`, `Ctrl+L`, `Ctrl+A`, `Ctrl+E`, `Ctrl+R`, Alt-key,
and unclaimed Shift/Ctrl-arrow sequences continue to the PTY.

### Restrained V1 defaults

| Action | Default |
| --- | --- |
| New tab | `Ctrl+Shift+T` |
| Close focused pane; closes tab when it is the only pane | `Ctrl+Shift+W` |
| Split right | `Ctrl+Shift+E` |
| Split down | `Ctrl+Shift+O` |
| Next/previous tab | `Ctrl+PageDown` / `Ctrl+PageUp` |
| Next/previous pane | `Ctrl+Shift+]` / `Ctrl+Shift+[` |
| Command palette | `Ctrl+Shift+P` |
| Session switcher | `Ctrl+Shift+Space` |
| Paste | `Ctrl+Shift+V` |
| Directional pane focus | command palette in initial V1; configurable bindings in V1.1 |
| Pane resize | command palette in initial V1; configurable bindings in V1.1 |
| Direct tab selection | no V1 default |
| Copy | deferred until interactive selection exists; no test-text behavior in product UI |
| Terminate session | no shortcut |

This set avoids claiming common terminal chords and avoids a large default
keymap. Commands without defaults remain fully keyboard-accessible through the
palette.

## Session discovery and switcher

V1 uses a dedicated temporary overlay backed by the command-palette list
primitive. It is not a permanent sidebar. Each row shows title, short session
ID, lifecycle, and attachment/control availability. CWD, foreground process,
creation time, and exit detail appear only when the daemon later supplies
them.

Selecting a detached live session attaches it to a new tab by default. When a
split target was explicitly requested, it fills that new leaf. Selecting a
session already present focuses its pane. A session controlled by another
client remains visible but unavailable for editable attachment.

The overlay supports keyboard filtering and navigation. The empty workspace
shows `New Terminal`, `Existing Sessions`, and the command-palette shortcut;
it is not a dashboard.

## Startup, daemon lifecycle, and reconnection

Installed V1 should prefer a systemd user socket/service so connecting to the
well-known Unix socket activates `terminald`. The GUI follows this bounded
sequence:

1. connect to the configured/default socket;
2. if absent, request systemd user activation where installed;
3. otherwise launch the sibling `terminald` executable as a detached daemon;
4. wait for the socket with a bounded startup deadline;
5. show an actionable nonmodal error if startup or negotiation fails.

An explicitly started daemon and `--socket` remain supported for development.
Closing Termstead never stops the daemon.

Startup policy after connection:

| Condition | Behavior |
| --- | --- |
| First launch or no sessions and no layout | Create one new terminal and focus it |
| One live detached session and no layout | Reattach it automatically |
| Several live sessions and no layout | Show the empty state with the session switcher open; do not choose arbitrarily |
| Valid saved layout | Restore leaves and attach their live sessions |
| Layout references a missing session | Keep an explicit unavailable leaf with `New replacement`, `Choose session`, and `Remove pane` actions |
| Layout references an exited session | Show its retained final snapshot where available and exited status; never restart it silently |
| IPC disconnect while open | Freeze last valid model, disable input, show reconnect status, and retry only after an explicit reconnect action or socket/service lifecycle notification |
| GUI restart while daemon lives | Restore layout, create fresh attachments, acquire control, and recover from snapshot/deltas |

Reconnection is a normal session-restoration path, not a modal error cascade.

## Persistence and configuration

V1 persists one schema-versioned default workspace under
`$XDG_STATE_HOME/termstead/layout-v1.json` using an atomic temporary-file
rename. It stores workspace/tab/pane/split IDs, tab order, tree axes and
ratios, session IDs, user labels, and last active IDs. It does not serialize
terminal cells, revisions, attachments, renderer caches, overlay state, or
clipboard/input state.

State is written after debounced structural changes and on orderly shutdown;
there is no file polling. Invalid files are preserved for diagnosis, ignored
for startup, and reported through a nonmodal notification. Dead session
references become unavailable leaves rather than being silently discarded.

V1 configuration is file-based at `$XDG_CONFIG_HOME/termstead/config.toml`
with command-line overrides. The initial supported keys are shell, font family,
font size, terminal foreground/background and ANSI palette, and product light
or dark preference. Existing Vulkan filter controls retain their current
specialized mechanism. A settings UI and arbitrary keybinding overrides are
V1.1.

Window geometry persistence is optional V1. The default layout and session
restoration are required; these are deliberately separate from shell-process
persistence.

## GPUI component boundaries

| Component | Responsibility | Rendering path |
| --- | --- | --- |
| `ApplicationShell` | Process-wide config/theme, workspace registry, daemon lifecycle, `SessionHub`, window registry | State/controller, no terminal painting |
| `WindowShell` | Root GPUI entity, command dispatch, active overlay, focus restoration | Normal GPUI layout |
| `TabBar` | Ordered tabs, active title, new/close affordances | Normal GPUI elements |
| `WorkspaceView` | Select active tab and empty state | Normal GPUI layout |
| `SplitContainer` | Recursive pane-tree layout, split handles, active-pane decoration | Normal GPUI layout |
| `TerminalPane` | Pane/session binding, focus, resize, IME/input/clipboard adapters, pane status | Normal GPUI container around canvas |
| `TerminalCanvas` | Existing `TerminalModel` and `TerminalRenderer`; hit testing and optimized paint | One GPUI `canvas`; no per-cell elements |
| `OverlayHost` | Palette, session switcher, confirmation surface | Normal GPUI overlay |
| `CommandPalette` | Filter and dispatch enabled application commands | Normal GPUI list/input |
| `SessionSwitcher` | Display daemon summaries and attach/focus actions | Reuses overlay/list mechanics |
| notification surface | Inline daemon/session/clipboard/error status | Nonmodal GPUI banner/toast; no persistent animation |

`TerminalPane` owns interaction context; `TerminalCanvas` owns only high-rate
terminal model and paint concerns. Tab bars, split handles, palette filtering,
and session discovery cannot invalidate renderer row caches directly.

## Window chrome and visual direction

V1 uses compositor/system window decorations and an in-client-area tab bar.
It does not build a custom client-side title bar. The layout is:

```text
system title bar and window controls
┌──────────────────────────────────────────────┐
│ tab strip                               [+]  │
├──────────────────────────────────────────────┤
│                                              │
│ active tab pane tree / terminal canvas(es)  │
│                                              │
└──────────────────────────────────────────────┘
```

Chrome is minimal, native, dense without being cramped, and static. Terminal
content dominates. Active tabs use label/shape and contrast; active panes use
a subtle border plus focus treatment, so state is not conveyed by color alone.
There are no gratuitous transitions or permanent animation timers.

`ProductTheme` is separate from `TerminalTheme`. It owns chrome background,
border, text, muted text, focus, warning, and destructive colors. Terminal ANSI
colors remain renderer configuration. The separation permits later dark/light
and user theme work without moving shell colors into terminal paint code.

## IPC implications

### No protocol change needed

- tabs, tab labels, workspaces, pane trees, active IDs, and window chrome;
- pane close/detach using existing release-control and detach requests;
- create, attach, resize, input, paste, snapshot, and delta recovery;
- one editable in-app pane per daemon session.

### Required during V1, after Milestone 1

1. Add `RenderReadyEvent { session_id: SessionId, revision: Revision }` and a
   new `MessageKind::RenderReadyEvent` rather than overloading the currently
   unused `RenderDeltaEvent` name. It is a wake hint; clients still request
   deltas and recover by snapshot. This prevents one poll loop per tab/pane.
2. A multiplexed `terminal-ipc` transport that routes response request IDs and
   request-ID-zero events over one bounded app connection. It uses standard
   threads/channels or nonblocking Unix I/O, not Tokio.
3. Explicit `TerminateSessionRequest/Response`, capability-gated and separate
   from detach. The daemon decides process termination and lifecycle.
4. Session-summary attachment metadata sufficient to distinguish detached,
   controlled by this app, and controlled elsewhere without exposing another
   client's private identity.

These changes require a protocol-minor increment, capability bits, mixed-version
tests, and `termctl` compatibility. None is part of the first coding milestone.

### Optional future enhancements

- current working directory, foreground process, creation time, and retained
  exit status in `SessionSummary`;
- explicit cooperative control transfer and observer-view policy;
- daemon-restart persistence and shell adoption;
- richer notification/event batching.

Current metadata already includes session ID, lifecycle, revision, grid size,
and title. `ChildExitedEvent` carries exit code/signal at event time, but that
detail is not retained in `SessionSummary`. Attached state, CWD, creation time,
foreground process, and durable exit detail are absent.

## Deferred capability boundaries

Process monitoring is later work. Its only V1 hook is the stable `SessionId`
and the session-summary projection boundary: future process/CWD metadata comes
from `terminald`, not GUI `/proc` polling and not the renderer.

Searchable terminal history is also later work. V1 keeps the terminal canvas
behind pane commands and stable session identity, but it does not add a history
store, renderer scraping API, or speculative search protocol. A future design
can add daemon-owned history/query semantics without changing the workspace,
tab, or split model.

## SessionHub and performance model

`SessionHub` is process-wide. It owns one multiplexed daemon transport, a
bounded command queue, attachment records, and routing from `SessionId` to
`PaneId`. It does not own GPUI entities or render models. It publishes bounded
session updates to the application executor, which applies them only to the
matching pane and invalidates only that pane.

There is no worker thread or timer per tab. A render-ready event coalesces by
session: if a request is already in flight, a later revision only records that
another recovery pass is needed. Hidden panes record that newer state exists
without fetching it. Revealing a pane performs one delta/snapshot recovery.

Only visible terminal canvases participate in layout and paint. Inactive tabs
are absent from the rendered GPUI tree, have no cursor-blink timer, and do not
rebuild rows. Visible pane cursor blinking schedules only the next required
phase and stops when hidden, unfocused where policy permits, or non-blinking.
Product chrome invalidates on state changes only.

V1 guardrails:

```text
whole-product idle CPU:             <= 0.5%
filtered combined RSS:              <= 70 MiB, with regressions attributed
warm startup to usable first pane:  <= 200 ms
idle retry/reschedule stream:       0
idle terminal row rebuilds:         0
hidden-pane paints/rebuilds:         0
idle per-tab/per-pane tasks:         0
```

The accepted filtered baseline is approximately 43 MiB combined RSS, idle CPU
well below 0.5%, and typical warm startup below 100 ms. The 70 MiB V1 ceiling
is a guardrail, not a target to consume.

## Error and accessibility behavior

- Daemon unavailable: empty shell with retry, startup diagnostics, and socket
  path; no blocking modal loop.
- Session exited: pane-local exited state and retained final content where
  available; detach and terminate actions disabled appropriately.
- IPC disconnected: last valid frame retained, input disabled, reconnect
  action visible.
- Rejected/malformed request: pane or notification error with command context;
  no panic and no silent state mutation.
- Renderer/platform startup failure: startup error surface or stderr fallback
  before a usable window exists.
- Clipboard error: short pane-local/nonmodal notification; terminal content is
  never logged.

Keyboard-only operation covers every required V1 action through shortcuts or
the palette. Focus is visibly indicated. Active state does not rely only on
color. Split minimums protect usable terminal dimensions. Session termination
is named, confirmed, and visually distinct from detach.

## Migration from the current app

The current `TermsteadView` remains operational throughout migration:

1. Wrap the existing view in `WindowShell` with a one-workspace/one-tab/
   one-pane state model and no visible behavior change.
2. Extract its IPC worker into the app-level `SessionHub` and add event-driven
   transport before more panes can exist.
3. Add tabs while each tab still has one leaf.
4. Generalize that leaf into the recursive split tree.
5. Add discovery, persistence, overlays, and polish around the same terminal
   pane/canvas.

The renderer and daemon client path are never replaced wholesale. Every
milestone leaves a usable terminal.

Proposed eventual `terminal-app` layout:

```text
crates/terminal-app/src/
  lib.rs                 # public run entry and module wiring
  bootstrap.rs           # args, Vulkan policy handoff, daemon startup
  app_state.rs           # ApplicationShell and workspace/window registry
  commands.rs            # AppCommand, metadata, shortcuts, availability
  session_hub.rs         # multiplexed connection and session routing
  shell/
    mod.rs               # WindowShell and root render/focus dispatch
    model.rs             # workspace/tab/pane tree and stable IDs
    tabs.rs              # TabBar
    splits.rs            # recursive SplitContainer layout
    overlays.rs          # palette, session switcher, confirmations
  terminal/
    mod.rs
    pane.rs              # session binding, input, IME, clipboard, resize
    canvas.rs            # existing TerminalModel/TerminalRenderer bridge
  persistence.rs         # config/state schema and atomic layout storage
  vulkan_policy.rs       # existing policy, unchanged
```

This is a destination, not a requirement to create every file at once. The
first milestone creates only `shell/mod.rs` and `shell/model.rs`, and modifies
`lib.rs` enough to wrap the current view.

## Data flows

### New terminal

```text
NewTab / SplitRight / SplitDown
  -> WindowShell reserves stable tab/pane IDs
  -> SessionHub CreateSessionRequest
  -> terminald spawns PTY/session and returns SessionId
  -> SessionHub attaches + acquires control + requests snapshot
  -> TerminalPane installs validated model
  -> visible TerminalCanvas invalidates once
```

If creation fails, the reserved leaf becomes an actionable error state; it
does not point at another session accidentally.

### Switching tabs

```text
old visible panes: Focus(false), stop blink, leave GPUI tree
  -> WorkspaceState.active_tab changes
  -> new panes enter GPUI tree and receive bounds
  -> SessionHub recovers deltas/snapshot for stale visible sessions
  -> active pane resize, Focus(true), one targeted invalidate
```

### Splitting a pane

```text
focused Leaf(A)
  -> replace with Split(first=Leaf(A), second=Leaf(B))
  -> create/attach session for B
  -> layout computes A/B bounds and coalesced resizes
  -> focus B after its initial snapshot
```

### Closing or detaching a pane

```text
ClosePane(PaneId)
  -> release controller + detach attachment
  -> remove leaf and collapse parent to surviving sibling
  -> choose nearest surviving focus target
  -> persist structural state
  -> daemon session keeps running
```

### Terminal input

```text
GPUI event
  -> overlay/app-shortcut routing
  -> TerminalPane semantic adapter
  -> SessionHub bounded command
  -> terminald validates controller
  -> terminal-engine reads authoritative modes
  -> terminal-input encodes bytes
  -> PTY
```

### Daemon delta to the correct pane

```text
terminal-engine commits revision
  -> terminald emits render-ready(SessionId, Revision)
  -> SessionHub coalesces and requests deltas for visible binding
  -> PaneId/SessionId/revision identity checks
  -> matching TerminalModel applies contiguous deltas or snapshot recovery
  -> matching visible canvas invalidates
```

### Reconnecting an existing session

```text
persisted leaf(SessionId)
  -> list sessions
  -> match live daemon identity
  -> attach + acquire control
  -> full snapshot (new AttachmentId)
  -> bind original PaneId to new runtime attachment
```

## Testing strategy

### Pure state/model tests

- stable IDs survive reorder and serialization round trips;
- split right/down, nested split, ratio clamp, and minimum size;
- close leaf collapses exactly one parent and preserves the sibling subtree;
- closing the last pane produces the empty workspace;
- active tab/pane repair after close, reorder, missing persisted IDs, and dead
  sessions;
- geometry-based directional focus and deterministic next-pane order;
- duplicate `SessionId` focuses the existing pane;
- app shortcut press/release consumption never leaks an unmatched terminal
  event;
- close/detach never produces a termination command;
- malformed persisted layout is rejected without partially mutating state.

### `terminal-app` integration tests

- command dispatch reaches the same model action from shortcut, palette, and
  chrome;
- one `SessionHub` routes interleaved responses/events to the correct pane;
- render-ready coalescing produces one in-flight sync per session;
- hidden pane receives no fetch/paint/blink work and recovers on reveal;
- control-busy session remains listed and cannot accept input;
- daemon disconnect freezes last model and reconnect replaces attachment;
- unavailable/dead saved session produces the intended leaf and actions;
- close pane/tab/window releases control and detaches without terminating;
- confirmed terminate uses only the explicit protocol request;
- overlay focus false/restore true reaches the correct session;
- product paste retains the asynchronous GPUI read and daemon `PasteRequest`.

### Real GPUI and daemon smoke tests

- first launch creates a usable focused terminal;
- tabs and nested splits render, resize, and accept input in the focused pane;
- output from two visible panes reaches only its own canvas;
- inactive tabs do not paint or consume idle worker activity;
- session survives window close and reattaches after GUI restart;
- command palette/session switcher keyboard flow restores terminal focus;
- Wayland clipboard paste, X11 build/smoke, IME path, and compositor resize stay
  intact;
- explicit kill terminates only the selected session after confirmation.

### Performance regression scenarios

Measure release builds for one tab/one pane idle, ten inactive tabs, four
visible split panes, a split-heavy workspace, tab switching, pane resizing,
startup, and reconnect. Record GUI/daemon/shell CPU and RSS, frame retry and
reschedule counts, row rebuilds, worker/thread count, and time to first usable
pane. Inactive tabs must add retained model memory only; they must not add
threads, timers, frame callbacks, or row rebuilds.

## Risks and prevention

| Risk | Prevention |
| --- | --- |
| Layout becomes daemon-authoritative | Keep all workspace/tab/pane types in `terminal-app`; protocol carries sessions only. |
| One worker/poll loop per pane | Land one multiplexed, event-driven `SessionHub` before tabs/splits scale. |
| Multiple panes control one session | Enforce one editable `SessionId` binding per application and honor daemon `ControlBusy`. |
| Inactive tabs consume frames | Remove them from rendered tree; stop blink/sync; assert zero hidden paints. |
| Hidden models become stale | Recover from last applied revision on reveal; accept snapshot fallback. |
| Pane close leaks controller/attachment | Make release/detach part of binding teardown and test disconnect fallback. |
| Shortcut interception breaks terminal apps | Exact app map only; preserve ordinary Ctrl/Alt chords; consume matching release for app actions. |
| Focus reports reach the wrong PTY | Central focus transition sends old false before new true and routes by stable pane/session IDs. |
| Split resize storms daemon | Reuse bounded debounce/coalescing per visible session. |
| Persisted layout points to dead sessions | Materialize explicit unavailable/exited leaves; never silently substitute identities. |
| Palette/sidebar scope expands | Palette launches application commands only; session switcher is temporary; no V1 sidebar. |
| Product theme contaminates terminal paint | Separate `ProductTheme` and `TerminalTheme`; shell never rewrites cell colors. |
| Daemon auto-start accidentally ties lifetime to GUI | Prefer systemd user activation; fallback daemon is detached; GUI quit only detaches. |

## Milestone sequence

1. **Shell skeleton around one terminal pane.** Add stable shell state and a
   `WindowShell` wrapper around the current `TermsteadView`; preserve all
   terminal behavior and protocol code.
2. **Event-driven `SessionHub`.** Multiplex one app connection, add the
   render-ready wake event, route updates by stable identity, and remove the
   product path's periodic UI/session polling before multiple panes exist.
3. **Tabs and application commands.** Add `TabBar`, new/close/switch commands,
   one session per one-pane tab, and inactive-tab no-work assertions.
4. **Recursive splits and focus.** Add split tree layout, nested panes,
   geometry-based focus, ratio resizing, collapse, minimum sizes, and
   per-visible-pane resize propagation.
5. **Session discovery and lifecycle.** Add the session switcher, attachment
   metadata, explicit confirmed terminate protocol, empty/error states, and
   daemon discovery/auto-start.
6. **Layout persistence and reconnect.** Add schema-versioned default-workspace
   persistence, unavailable/dead references, reconnect restoration, and basic
   file configuration.
7. **Command palette and shell polish.** Add the minimal palette, tab labels,
   active-state treatment, notifications, and accessibility/focus audit.
8. **V1 acceptance and resource gate.** Run model/integration/live Wayland and
   X11 checks plus the multi-tab/split CPU, RSS, startup, thread, and frame
   matrix.

Each milestone leaves a usable terminal and has an independent review gate.

## First implementation milestone

### Scope

Introduce the product-shell state/component skeleton around the existing
single terminal canvas. The visible window remains one full-size terminal with
no tab bar or product chrome. The milestone establishes stable IDs and the
ownership boundary that later tabs/splits use.

### Files

- Create `crates/terminal-app/src/shell/mod.rs` for `WindowShell`, passthrough
  rendering, and ownership of the current terminal entity.
- Create `crates/terminal-app/src/shell/model.rs` for UUID-backed
  `WorkspaceId`, `TabId`, `PaneId`, the one-leaf `PaneNode`, `TabState`, and
  `WorkspaceState` plus pure tests.
- Modify `crates/terminal-app/src/lib.rs` to declare the shell module, create
  the initial one-workspace/one-tab/one-pane state, and open `WindowShell`
  around the existing `TermsteadView`.
- Modify `crates/terminal-app/Cargo.toml` only to add the already-workspace
  `uuid` dependency needed for stable client IDs.

### Invariants

- daemon, core, IPC, engine, input, render, and vendored GPUI source are
  byte-for-byte unchanged;
- the same `WorkerHandle`, `SessionBinding`, `TerminalModel`,
  `TerminalRenderer`, input/IME/mouse/clipboard path, resize debounce, and
  shutdown behavior execute;
- exactly one terminal session, one attachment, one canvas, and one focus
  target exist at runtime;
- no visible tab bar, split, palette, persistence, daemon startup, or protocol
  feature is introduced;
- no additional timer, worker thread, poller, or redraw source is added.

### Tests

- pure model test: initial workspace has one tab whose active pane is its only
  leaf and all IDs are distinct/stable;
- pure model test: lookup by stable ID succeeds independently of vector index;
- wrapper test: `WindowShell` returns the same terminal entity as its only
  content and does not duplicate ownership;
- existing `terminal-app`, `terminal-render`, clipboard-reader, workspace, and
  feature-build gates remain green;
- one real Wayland smoke proves snapshot, input, resize, paint, clipboard paste,
  focus, and shutdown still use the current path.

### Acceptance criteria

```text
visible behavior:                    unchanged single terminal
workspace tests:                     all pass
Wayland-only / X11-only / dual:       release builds pass
idle whole-product CPU:              <= 0.5%
filtered combined RSS regression:    <= 2 MiB from accepted baseline
warm startup:                        <= 200 ms
idle retry/reschedule/row rebuilds:  unchanged accepted parked behavior
new idle tasks/threads/timers:        0
```

### Non-goals

Tabs, splits, commands beyond the existing terminal actions, a palette,
session switching, persistence, daemon auto-start, protocol changes, visual
chrome, and renderer refactoring are explicitly excluded.

## Release follow-ups kept separate

These accepted GPUI gaps remain release follow-ups and are not product-shell
architecture blockers:

- physical keyboard acceptance;
- physical mouse acceptance;
- physical Kitty keyboard-protocol fixture;
- real external IME composition;
- manual compositor lifecycle;
- compositor pixel capture;
- real 125%, 150%, and 200% compositor scaling;
- Powerline/Nerd Font visual acceptance;
- Termstead-to-external Wayland clipboard;
- primary selection;
- interactive selection acceptance.

They must not be silently converted into product-shell implementation claims.
