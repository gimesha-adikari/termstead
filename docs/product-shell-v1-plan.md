# Termstead product shell V1 plan

This is the concise execution sequence for
`docs/product-shell-architecture.md`. The architecture document is the source
of truth for ownership, lifecycle, protocol, and interaction semantics.

## V1 outcome

V1 is one native Termstead window displaying one persisted default workspace.
The workspace contains ordered tabs; every tab contains a recursive split tree;
every terminal leaf refers to one daemon-owned session. Closing UI detaches.
Only a separately confirmed termination command kills a session.

## Required V1 features

- one default workspace with stable workspace/tab/pane identities;
- tabs with title, user label, active state, new, close, and keyboard switching;
- nested split-right and split-down panes, ratio resize, minimum size, focus,
  and parent collapse;
- one editable terminal pane per daemon session;
- process-wide event-driven `SessionHub`, with no worker/timer per tab;
- temporary session switcher for live daemon sessions;
- startup daemon discovery/activation and reconnectable GUI attachments;
- schema-versioned layout restoration and explicit missing-session state;
- first-class application commands and restrained default shortcuts;
- minimal command palette, empty state, inline errors, and destructive-action
  confirmation;
- system window decorations, a quiet in-content tab strip, and a separate
  product-shell theme boundary;
- file-based shell/font/palette configuration;
- preserved semantic input, `PasteRequest`, terminal renderer, frame loop,
  Vulkan policy, Wayland clipboard, and X11 behavior.

## Exclusions

- multiple windows and multiple named workspace switching;
- permanent sidebar and process monitor;
- searchable history and IDE features;
- settings/theme editor and arbitrary keybinding UI;
- duplicate observer views and control handoff;
- daemon crash/reboot session recovery;
- selection/copy UX, primary selection, and unrelated release-follow-up work.

## Milestones and dependencies

| Milestone | Deliverable | Depends on | Independent acceptance |
| --- | --- | --- | --- |
| 1. Shell skeleton | `WindowShell` and stable one-tab/one-pane model wrap the current `TermsteadView` without visible change | Accepted `main` | Existing terminal behavior, builds, resources, and smoke unchanged |
| 2. SessionHub | One multiplexed app transport; render-ready event; identity routing; no product polling loop per pane | 1 | One pane updates only on daemon/local events; disconnect and shutdown bounded |
| 3. Tabs and commands | `AppCommand`, `TabBar`, new/close/switch, one pane per tab, hidden-tab no-work | 2 | Multiple sessions switch correctly; inactive tabs paint/sync zero times |
| 4. Splits and focus | Recursive tree, nested splits, close collapse, focus navigation, ratio resize, minimum dimensions | 3 | Multi-pane input/deltas/resizes route to the intended session |
| 5. Discovery/lifecycle | Session switcher, attached-state metadata, explicit terminate request, empty/error state, daemon activation | 4 | Detach survives; kill confirms and affects only selected session |
| 6. Persistence/reconnect | Atomic default-workspace state, unavailable/exited leaves, reconnect, basic config file | 5 | GUI restart restores layout against the still-running daemon |
| 7. Palette/polish | Minimal palette, labels, active-state styling, notifications, keyboard/accessibility review | 6 | Every required action keyboard-accessible; focus restores correctly |
| 8. Acceptance | Full tests, feature builds, live Wayland/X11, resource and hidden-pane regression matrix | 7 | All V1 and resource criteria met with documented release follow-ups |

Milestone 2 must precede tabs and splits. Multiplying the current single-view
worker/polling shape would violate the idle-work and resource constraints.

## Protocol work

Tabs, splits, workspace layout, labels, and persistence are GUI-local and need
no daemon changes. V1 protocol work is limited to:

1. capability-gated render-ready wake events while snapshots/deltas stay
   authoritative;
2. a multiplexed request/event client over the existing Unix socket;
3. explicit terminate-session request/response;
4. summary metadata for detached versus controlled sessions.

Add a protocol-minor version and mixed-version tests. Do not send UI layout to
the daemon and do not migrate to Tokio.

## Acceptance criteria

### Correctness

- close pane/tab/window and quit detach without terminating sessions;
- terminate acts only after confirmation and only on the selected `SessionId`;
- one session cannot accidentally bind to two editable panes;
- input, focus, resize, clipboard, snapshot, and delta routing use stable pane
  and session identities;
- hidden panes recover by deltas or snapshot and cannot emit frames while
  hidden;
- persisted missing/dead session references are explicit and never replaced by
  an unrelated session;
- application shortcuts do not steal ordinary terminal shortcuts or leak
  unmatched Kitty release events;
- command palette, session switcher, and confirmations restore terminal focus.

### Product behavior

- first launch yields a focused terminal;
- one detached session reattaches automatically when no layout exists;
- several sessions open the session chooser instead of picking arbitrarily;
- tabs and split panes remain visually quiet, keyboard-operable, and native;
- no permanent sidebar, animation stream, or blank unexplained state.

### Resource guardrails

```text
idle whole-product CPU:             <= 0.5%
filtered combined RSS:              <= 70 MiB
warm startup:                       <= 200 ms
idle retry/reschedule stream:       0
idle row rebuilds:                  0
hidden pane paints/rebuilds:         0
idle task/thread growth per tab:     0
```

Measure one pane, ten inactive tabs, four visible panes, a split-heavy layout,
tab switching, resize, startup, and reconnect. Attribute GUI, daemon, and shell
CPU/RSS separately.

## First implementation task

Implement Milestone 1 only: introduce a `WindowShell` and stable shell model
around the current single `TermsteadView`.

Files:

- create `crates/terminal-app/src/shell/mod.rs`;
- create `crates/terminal-app/src/shell/model.rs`;
- modify `crates/terminal-app/src/lib.rs` only for module wiring and root entity
  construction;
- modify `crates/terminal-app/Cargo.toml` only for the workspace `uuid`
  dependency.

The runtime must still contain exactly one session worker, attachment, model,
renderer, canvas, and terminal focus target. There is no visible tab bar,
split, palette, persistence, daemon startup, or protocol change in this task.

Required tests:

1. initial workspace contains one tab and its one active leaf;
2. workspace, tab, and pane IDs are distinct and stable across reorder-safe
   lookup;
3. the wrapper owns and renders the existing terminal entity exactly once;
4. existing workspace and clipboard-reader tests pass;
5. Wayland-only, X11-only, and dual release builds pass;
6. a real Wayland smoke proves current snapshot/input/resize/paint/paste and
   shutdown behavior is unchanged;
7. one resource confirmation finds no new idle timer/thread and stays within
   the architecture document's Milestone 1 limits.

Commit this milestone separately. Do not start Milestone 2 in the same change.

## Completion gate

V1 implementation is complete only after all eight milestones pass their own
review and the final integrated correctness/resource gate. The GPUI physical
device, IME, pixel, scaling, font, external-copy, primary-selection, and
interactive-selection checklist remains separately tracked release work.
