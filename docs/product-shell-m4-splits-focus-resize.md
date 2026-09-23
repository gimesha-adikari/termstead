# Termstead Product Shell Milestone 4

## Scope

Milestone 4 adds recursive split panes, pane focus, pane ratio resizing, and
pane-close collapse to the existing product shell. It keeps the implementation
GUI-local: the daemon protocol, terminal engine, renderer, input semantics,
clipboard boundary, and Vulkan policy remain unchanged.

The runtime still has one process-wide `SessionHub`, one daemon connection, and
one transport reader. Each leaf owns one daemon-backed `SessionId` and one
`TermsteadView`, while the shell owns the tree and routing metadata.

## Model

The shell model is:

```text
WorkspaceState
  tabs: Vec<TabState>
  active_tab: TabId?

TabState
  id: TabId
  active_pane: PaneId
  root: PaneNode
  pane -> SessionId
  pane -> title

PaneNode
  Leaf(PaneId)
  Split { id: SplitId, axis, ratio, first, second }
```

`WorkspaceId`, `TabId`, `PaneId`, and `SplitId` are strongly typed UUID-backed
identities. They are generated independently and are not vector positions.
Leaf traversal is deterministic depth-first, first-child before second-child.

`Horizontal` lays children left-to-right. `Vertical` lays children top-to-
bottom. Splitting replaces a leaf with a split whose first child is the
existing pane and whose second child is the newly created pane.

Pane removal collapses the nearest parent split. Closing the last pane closes
the tab by detaching its binding; it does not terminate the daemon session.

## Commands

The typed command boundary is:

| Command | Default shortcut | Behavior |
| --- | --- | --- |
| `SplitRight` | `Ctrl+Shift+E` | create a right-hand pane |
| `SplitDown` | `Ctrl+Shift+O` | create a lower pane |
| `ClosePane` | `Ctrl+Shift+W` | detach/collapse the focused pane |
| `FocusNextPane` | `Ctrl+Shift+]` | DFS next, wrapping |
| `FocusPreviousPane` | `Ctrl+Shift+[` | DFS previous, wrapping |
| `FocusPane(Direction)` | command-only | geometry-based directional focus |
| `ResizePane(Direction, ResizeStep)` | command-only | adjust nearest relevant split |
| `CloseTab` | tab button/targeted action | close a specific tab |

Directional focus does not wrap. Next/previous pane focus wraps. Resize uses a
small ratio step of `0.05` and clamps ratios to `[0.05, 0.95]`.

## Async split lifecycle

Split creation is transactional:

1. The shell records a pending split intent and asks the existing SessionHub to
   create a new session/binding.
2. The pane tree is unchanged while the request is outstanding.
3. On `BindingReady`, the shell verifies that the source tab and leaf still
   exist, creates exactly one new `TermsteadView`, and commits the split.
4. If the source was closed or the intent was cancelled, the new binding is
   immediately closed and no tree mutation occurs.

The same identity path prevents late binding completions from becoming an
unowned pane. Active-pane activation is applied only after the new view exists.

## Visibility and input

All panes in the active tab are visible and receive authoritative updates. Only
the active pane receives focus and terminal input. Inactive tabs hide every
pane and retain the SessionHub visibility/backpressure behavior already used by
Milestone 3. A pane click activates that stable `PaneId` before focus is moved.

Every visible pane gets an independent recursive layout rectangle. Layout uses
the terminal renderer's cell metrics, requests a 20-column by 4-row minimum
when the available space permits, and degrades deterministically for smaller
windows. Separators and the active-pane border are static; there are no shell
timers, pollers, or additional invalidation streams.

## Acceptance hooks

The finite benchmark-only script accepts:

```text
split-right, split-down, pane-next, pane-prev,
pane-left, pane-right, pane-up, pane-down,
resize-left, resize-right, resize-up, resize-down,
send-pane:<depth-first-index>:<text>, close-pane,
new, next, prev, paste, close:<tab-index>, dump:<label>, wait:<ms>, exit
```

The script dispatches typed `AppCommand` values and reports stable pane/session
identities and per-pane counters. It is disabled unless explicitly supplied as
the benchmark-only command-line option.

## Tests

The focused model tests cover initial hierarchy, identity separation, stable
lookup, nested traversal, directional focus, split/collapse, ratio clamping,
minimum geometry, active-state repair, and duplicate session/pane rejection.
The command and acceptance-parser tests cover the M4 shortcuts and typed
script actions. Existing SessionHub, renderer, input, clipboard, Wayland, X11,
frame-loop, and resource gates remain applicable and are not replaced by this
document.

## Explicitly deferred

Milestone 4 does not add tabs beyond the existing M3 tab model, application
commands beyond the typed split/focus/resize/close operations above, a session
switcher, command palette, persistence, termination protocol, multiple
windows, product chrome, or primary selection.

## Validation record

The focused terminal-app suite passed 45 tests, including the recursive model,
command, shell-routing, and acceptance-hook tests. The workspace passed 158
tests in both normal and serialized modes. The renderer and input suites passed
21 and 13 tests respectively; the production clipboard-reader suite passed
8/8 cases. Format, workspace clippy with `-D warnings`, release build, and
Wayland-only, X11-only, and dual-feature release builds passed. Existing GPUI
future-incompatibility warnings remain confined to the pinned vendored GPUI
package.

The final Wayland smoke used the benchmark-only script
`split-right,split-down,pane-prev,resize-right,close-pane` with waits and state
dumps. It observed one tab, three independent visible pane entities and
sessions, focus movement, layout resize, and collapse back to two panes. The
run exited cleanly with no panic or runtime error. The complete stderr evidence
is retained at `/tmp/termstead-m4-final.stderr` for the validation run.

The primary smoke was run in the host's Wayland session (`wayland-0`); pixel
screenshot capture was not performed in this environment. A separate X11
smoke is recorded below.
The M4 implementation made no changes to protocol, backend, renderer, input,
clipboard, daemon, or dependency configuration.

## Resource acceptance

The external acceptance harness used the Wayland-only release artifact,
`*intel_icd.json`, a two-second post-settle warmup, and a 30-second sampled
window. All primary samples were at least 30 seconds. Values below are KiB;
each process group is reported as RSS/PSS/private, and shell processes are
diagnostic workload rather than product-core memory.

| settled scenario | runs | actual seconds min/median/max | GUI | terminald | shells | product-core PSS | whole set RSS/PSS/private |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 tab / 1 pane | 5 | 30.253/30.325/30.533 | 32188/27262/27004 | 7416/5192/5176 | 8584/4494/4292 | 32454 | 48188/36948/36472 |
| 1 tab / 4 visible panes | 5 | 30.415/30.500/30.657 | 33020/28210/28012 | 11624/9387/9372 | 34252/17772/17176 | 37597 | 78896/55369/54560 |
| 4 visible panes + 6 inactive tabs / 10 sessions | 5 | 30.142/30.274/30.461 | 35288/30384/30136 | 22792/20556/20544 | 85680/43995/42948 | 50940 | 143760/94935/93628 |

The 10-session split-heavy run retained one process-wide application
transport/SessionHub path, 15 GUI threads, 23 daemon threads, and 10 shell
children. The six inactive tabs stayed hidden; their settled ready/measure
counters were unchanged, with no additional synchronization, paints, row
rebuilds, cursor invalidations, or model updates. The four-pane CPU primary
campaign had component medians of GUI 0.098%, daemon 0.033%, shell 0.000%; a
single combined 0.522% sample did not reproduce in a second five-run campaign
(all five rerun combined samples were 0.000%). The source and logs show no
periodic pane/layout wake source. One-pane and ten-session component maxima
were 0.066% and 0.033% respectively.

The unchanged M3 product-core contract therefore remains met: GUI plus
terminald, measured by sum(PSS), stays below the 70 MiB ceiling for all three
scenarios. Whole-set RSS/PSS/private and child-shell values remain visible so
shared mappings and workload cost are not hidden.

The final Wayland split smoke with GPUI instrumentation reported
`retry_schedules=0`, `reschedule_requests=0`, `park_transitions=7`, and
`legacy_polling_ticks=0`; the shell introduced no independent frame or polling
stream. Its lifetime counters were 42 terminal paints, 182 row-cache rebuilds,
and 8 window invalidations while the scripted split/focus/resize/close actions
were active. These are active-scenario counters, not a claim of zero work
during legitimate terminal cursor activity.

## X11 smoke and session survival

An X11-only release build was run on `DISPLAY=:0` with `WAYLAND_DISPLAY` and
`XDG_SESSION_TYPE` unset. The same split-right, nested split-down, focus,
resize, and close/collapse script exited successfully with three visible
panes before collapse and no panic or runtime error. A private-daemon survival
probe closed split views and then `termctl list` reported all three daemon
sessions as `Running`, confirming pane close detaches without termination.
