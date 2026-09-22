# Product Shell Milestone 3 — Tabs and Application Commands Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add client-owned one-pane tabs and typed application commands while keeping one process-wide SessionHub, one daemon connection, and exactly one visible terminal canvas.

**Architecture:** Extend the existing `WorkspaceState` with stable tab/session identities and active-tab operations. Extend the existing SessionHub binding registry to create, synchronize, hide, reveal, and detach multiple daemon attachments over its single transport. `WindowShell` owns the workspace, tab runtime entities, minimal tab bar, and command routing; it renders only the active `TermsteadView`.

**Tech Stack:** Rust workspace, GPUI 0.2.2, existing `terminal-ipc::MultiplexedClient`, `terminal-core` daemon protocol, UUID-backed shell IDs, `std::sync` channels/condition variables, existing GPUI async wake bridge.

**Spec:** `docs/product-shell-architecture.md`, `docs/product-shell-v1-plan.md`, and the approved Product Shell Milestone 3 specification supplied with this task.

## Global Constraints

- Do not merge, push, or modify `main` after branching.
- Do not implement splits, `PaneNode::Split`, `SessionHub` redesign beyond multi-binding, persistence, palettes, session switchers, terminate-session protocol, multiple windows, or product chrome beyond a compact tab bar.
- Keep `terminal-core`, `terminal-ipc`, `terminal-daemon`, `terminal-engine`, `terminal-input`, `terminal-render`, `terminal-cli`, vendored GPUI, Vulkan policy, and clipboard implementation unchanged unless a direct compile blocker proves otherwise.
- Keep one process-wide SessionHub command thread and one multiplexed transport reader; never create a thread, timer, socket, poller, or worker per tab.
- Hidden tabs retain daemon attachments but have `visible=false`: no delta/snapshot requests, paint, cursor blink, row rebuild, input, IME, mouse, or paste work until reveal.
- Application shortcuts are exact and ordered before terminal input: `Ctrl+Shift+T`, `Ctrl+Shift+W`, `Ctrl+PageDown`, `Ctrl+PageUp`, and `Ctrl+Shift+V`.
- Close detaches/releases control but never terminates the daemon session.
- Every async update is checked by `PaneId`, `SessionId`, attachment identity, and generation before it changes UI state.

## Review Focus

- A tab close or delayed creation completion must not resurrect or steal a different tab; cover with cancelled-pending-create and generation tests.
- Hiding a tab while a sync is in flight must not publish hidden work or lose the newest revision; cover hide/reveal race and zero-work counters.
- Shortcut matching must not steal ordinary terminal `Ctrl+C`/Alt input or leak a consumed key release; cover exact modifier/release tests.
- The single capacity-one update channel must not grow or block when several hidden/visible bindings produce revisions; cover one-outstanding-update/newest-desired tests.
- Ten retained tabs must not multiply transport threads or periodic work; cover binding/thread-count and hidden instrumentation tests.

---

### Task 1: Establish the shell model and command contracts with red tests

**Files:**
- Modify: `crates/terminal-app/src/shell/model.rs`
- Create: `crates/terminal-app/src/commands.rs`
- Modify: `crates/terminal-app/src/lib.rs` (module declarations only after tests identify imports)
- Test: inline unit tests in the two modules

**Interfaces:**
- `WorkspaceState::empty`, `WorkspaceState::new_single_with_pane`, `add_tab`, `activate`, `next_tab`, `previous_tab`, `remove_tab`, `tab_by_id`, `tab_by_id_mut`, `active_tab`, and `pane_by_id`.
- `TabState::new(session_id, title)`, `TabState::with_pane(pane_id, session_id, title)`, and `TabState::title`.
- `AppCommand::{NewTab, CloseTab, NextTab, PreviousTab, Paste}`.
- `commands::KeySample`, `commands::ModifierSet`, `commands::CommandRouter`, `commands::CommandAvailability`, and `commands::command_metadata`.

- [ ] **Step 1: Write failing model tests** for empty-state invariants, first/multiple insertion, stable-ID activation, wraparound next/previous, inactive/middle/last/final removal, active repair, one-leaf-per-tab, and duplicate session/pane rejection.
- [ ] **Step 2: Run the focused model tests** with `cargo test -p terminal-app shell::model --lib`; expect compilation failures for the missing operations.
- [ ] **Step 3: Implement the minimal model** with `active_tab: Option<TabId>`, ordered `Vec<TabState>`, `PaneNode::Leaf` only, session identity on each tab, insertion immediately after the active tab, and deterministic active repair.
- [ ] **Step 4: Run the focused model tests** and confirm all model invariants pass without adding split/layout/persistence types.
- [ ] **Step 5: Write failing command tests** for exact default shortcuts, wrong modifiers, preserved `Ctrl+C`/Alt routing, repeat policy, availability, and consumed release tracking.
- [ ] **Step 6: Run the command tests** and confirm they fail before implementation.
- [ ] **Step 7: Implement `commands.rs`** as a pure metadata/router module. New/close do not repeat; next/previous may repeat; a matching press records its key token and a matching release is consumed exactly once.
- [ ] **Step 8: Run the model and command tests**, then commit `feat: add tab model and application commands`.

### Task 2: Convert SessionHub from one binding to bounded multi-binding

**Files:**
- Modify: `crates/terminal-app/src/session_hub.rs`
- Modify: `crates/terminal-app/src/lib.rs` for pane-tagged commands/updates and view call signatures
- Test: inline SessionHub tests

**Interfaces:**
- `SessionHubHandle::send(pane_id: PaneId, command: WorkerCommand) -> bool`.
- `SessionHubHandle::drain() -> Vec<WorkerUpdate>` where every terminal update carries `PaneId`.
- `WorkerCommand::{CreateSession, CloseBinding(PaneId), SetVisible(bool), ...existing commands...}` routed through a `HubCommand { pane_id, command }` envelope.
- `WorkerUpdate::{BindingReady, BindingFailed, Snapshot, Deltas, Error, Disconnected}` carrying pane identity; `BindingReady` carries `BindingIdentity` and `FullSnapshot`.

- [ ] **Step 1: Add failing pure SessionHub tests** for two simultaneous binding records, duplicate session/pane rejection, visibility suppressing sync, reveal scheduling one sync, hide-during-sync retaining desired revision, and close removing the binding before late completion.
- [ ] **Step 2: Run `cargo test -p terminal-app session_hub --lib`** and verify the new tests fail against the single `binding: BindingState` implementation.
- [ ] **Step 3: Replace `HubState.binding` with `HashMap<PaneId, BindingState>` plus the existing `BindingRegistry`; add `PendingCreate` state and per-pane request contexts without changing the transport.
- [ ] **Step 4: Implement nonblocking create flow**: `CreateSessionRequest` → `AttachSessionRequest` → `AcquireControlRequest` → `SnapshotRequest`, registering identity/generation before snapshot completion and publishing `BindingReady` only after the snapshot response. A cancelled pending create finishes cleanup through detach and never creates a UI tab.
- [ ] **Step 5: Implement close flow**: cancel the binding’s in-flight sync, remove registry/state immediately, submit best-effort `ReleaseControlRequest` and `DetachSessionRequest`, ignore late responses by identity/generation, and never send a terminate request.
- [ ] **Step 6: Implement visibility flow**: hidden bindings retain `newest_desired_revision` but do not start sync or publish authoritative updates; reveal starts at the last acknowledged revision and allows one in-flight sync.
- [ ] **Step 7: Make update delivery bounded across bindings** using the existing capacity-one channel plus one pending update per pane; never block the hub, and retry pending updates on the existing `UiUpdateDrained` wake. Initial `BindingReady` delivery is retained until consumed or the bridge disconnects.
- [ ] **Step 8: Update every request/response path** to validate pane/session/attachment/generation before applying it, including input, resize, title/child events, snapshot/delta completion, and cleanup responses.
- [ ] **Step 9: Run SessionHub tests**, add delayed-response command responsiveness and UI-ack backpressure tests, and commit `feat: support multiple SessionHub bindings`.

### Task 3: Make `TermsteadView` a pane-scoped, visibility-aware child

**Files:**
- Modify: `crates/terminal-app/src/lib.rs`
- Test: existing terminal-app tests plus new pure visibility/identity tests where possible

**Interfaces:**
- `TermsteadView::new(..., pane_id: PaneId, session_id: SessionId, ...)`.
- `TermsteadView::apply_updates(updates: impl IntoIterator<Item = WorkerUpdate>, cx: &mut Context<Self>)`.
- `TermsteadView::activate(window, cx)`, `deactivate(window, cx)`, and `paste_clipboard(window, cx)` active-state guard.

- [ ] **Step 1: Add failing tests** for update routing by pane, inactive views rejecting input/paste, and activation sending focus false/true only to the selected binding.
- [ ] **Step 2: Run the focused terminal-app tests** and confirm missing pane-scoped behavior fails.
- [ ] **Step 3: Add `pane_id`, `session_id`, and `visible` fields**; change all worker sends to include pane identity; split `pump` into `apply_updates` so the shell, not each child, drains the shared update channel.
- [ ] **Step 4: Guard cursor wake/pump/clipboard completion and input handlers with `visible`; cancel an active clipboard read on deactivation so a hidden tab cannot deliver paste to the wrong session.
- [ ] **Step 5:** Preserve existing terminal model, renderer, IME, mouse, resize, focus, and clipboard algorithms; only change routing/ownership arguments.
- [ ] **Step 6:** Run `cargo test -p terminal-app --lib`, `cargo test -p terminal-render --lib`, and `cargo test -p terminal-input --lib`; commit `refactor: scope terminal views to tab bindings`.

### Task 4: Add WindowShell tab runtime and compact TabBar

**Files:**
- Modify: `crates/terminal-app/src/shell/mod.rs`
- Create: `crates/terminal-app/src/shell/tabs.rs`
- Modify: `crates/terminal-app/src/lib.rs` module wiring and startup bridge
- Test: shell/tab unit tests and terminal-app tests

**Interfaces:**
- `WindowShell { workspace, worker, runtimes, pending_tabs, command_router }`.
- `WindowShell::pump_all`, `request_new_tab`, `close_active_tab`, `activate_tab`, `select_next_tab`, `select_previous_tab`.
- `TabBar::render(tabs, active_tab, shell_entity)` returns a compact GPUI element with stable tab IDs and new/close actions.

- [ ] **Step 1: Add failing shell tests** for exactly one initial runtime, active-only rendering, deterministic insertion, active selection repair, and no runtime object for a failed/cancelled create.
- [ ] **Step 2: Run the focused shell tests** and confirm they fail before the runtime map and tab bar exist.
- [ ] **Step 3: Implement `TabRuntime`** with `TabId`, `PaneId`, `SessionId`, `Entity<TermsteadView>`, and `title`; make `WindowShell` retain all entities but render only the active entity below the bar.
- [ ] **Step 4: Implement `pump_all`** to drain the one SessionHub update channel, install `BindingReady` entities, route updates by `PaneId`, and notify only affected active content. New tabs capture the active tab as their insertion/activation anchor so a later user switch prevents a late completion from stealing focus.
- [ ] **Step 5: Implement the tab bar** with a fixed compact height, stable IDs, title truncation/overflow clipping, active styling, per-tab close affordance, and a `+` new-tab affordance. No drag, middle-click, context menu, or product chrome.
- [ ] **Step 6: Implement tab switching** with old `Focus(false)`/hidden before workspace activation, new visible before `Focus(true)`/GPUI focus, one active entity in the render tree, and reveal-driven synchronization.
- [ ] **Step 7: Replace the root wake bridge** so the one futures wake receiver updates `WindowShell::pump_all` rather than a single terminal entity; preserve the existing resize/cursor one-shot timers inside the active view only.
- [ ] **Step 8: Run shell and terminal-app tests**, then commit `feat: render one active terminal per tab`.

### Task 5: Route typed shortcuts and basic tab clicks without terminal regressions

**Files:**
- Modify: `crates/terminal-app/src/shell/mod.rs`
- Modify: `crates/terminal-app/src/shell/tabs.rs`
- Modify: `crates/terminal-app/src/lib.rs` only to remove duplicate app-level paste interception if required by capture routing
- Test: command/router and shell interaction tests

- [ ] **Step 1: Add failing interaction tests** for all five shortcuts, exact modifier rejection, `Ctrl+C`/Alt fallthrough, consumed releases, New/Close repeat behavior, unavailable commands, and click selection/close by stable `TabId`.
- [ ] **Step 2: Run the focused tests** and confirm they fail before event capture/dispatch is wired.
- [ ] **Step 3: Attach `capture_key_down`/`capture_key_up` to the shell root**; dispatch application commands before the terminal child and stop propagation for matching press/repeat/release. `Paste` invokes the existing async clipboard method only on the active visible view.
- [ ] **Step 4: Attach tab item click and close affordance handlers** using captured stable IDs, never vector positions; keep close semantics detach-only.
- [ ] **Step 5: Run command, terminal-app, clipboard-reader, renderer, and input tests; commit `feat: wire product tab commands`.

### Task 6: Add M3 acceptance evidence and run the full gate

**Files:**
- Create: `docs/product-shell-m3-tabs-commands.md`
- Modify: only implementation files if focused corrections are required by tests
- Test/evidence: existing workspace, daemon, SessionHub, live Wayland/X11, and filtered resource procedures

- [ ] **Step 1: Run full formatting, clippy, normal/serialized workspace tests, release build, and diff check.**
- [ ] **Step 2: Run terminal-app, SessionHub, renderer, input, exact clipboard-reader, and relevant daemon/IPС tests with separate counts.
- [ ] **Step 3: Build default, Wayland-only, X11-only, and dual-feature release artifacts; verify the measured runtime artifact is the Wayland-only build.
- [ ] **Step 4: Run real Wayland and X11 M3 smokes: first tab, new tabs, three-tab switching, output/title/resize/focus/clipboard, close inactive/active/final, empty state/new tab, bounded shutdown, and session survival/reconnect. Mark physical input only if manually performed.
- [ ] **Step 5: Run one/three/ten-tab filtered resource scenarios with Intel ICD selection; record RSS/CPU/startup/thread counts, hidden paints/rows/deltas/snapshots/cursors, retry/reschedule counts, and one shared transport/hub thread pair.
- [ ] **Step 6: Audit the diff for no M4/protocol/backend/vendor/Vulkan/clipboard leakage, write the acceptance document, commit `docs: record product shell milestone 3 acceptance`, and stop on the feature branch clean.

## Self-review checklist

- The plan changes only terminal-app shell/command/SessionHub wiring plus the required acceptance document; no daemon protocol change is needed for tab-local state.
- All later interfaces use stable IDs and binding generations, not vector positions.
- The one process-wide channel remains bounded; hidden tabs do not request state.
- The initial synchronous bootstrap remains only for the first visible terminal; all later tab creation is nonblocking after command submission.
- The plan explicitly tests delayed creation, hide/reveal, close-late-completion, shortcut release, UI acknowledgement, and ten-tab thread/work accounting.
- Milestone 4 split/pane focus/resize and all later shell features remain excluded.
