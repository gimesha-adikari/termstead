# Product Shell Milestone 2 Implementation Plan

This plan executes `docs/product-shell-m2-session-hub-spec.md` on branch
`product-shell-m2-session-hub`. It begins at clean main
`b18b5d678af449b32696715363b95407ce4f54dc` and stops before Milestone 3.

## Phase 0 — source and baseline capture

1. Record branch, HEAD, status, disk space, and the exact current protocol
   constants.
2. Run focused baseline tests for `terminal-core`, `terminal-ipc`, daemon,
   terminal-app, renderer, input, and the existing clipboard reader.
3. Inspect all current request/event call paths and preserve the existing
   synchronous `Client` contract for `termctl`.

## Phase 1 — protocol payload and negotiation

1. Add `RenderReadyEvent { session_id, revision }` to `terminal-core`.
2. Increment `terminal-ipc::PROTOCOL_MINOR` by exactly one from the source
   value and keep the major unchanged.
3. Add the new capability bit and message kind `54` on the verified baseline.
4. Keep `RenderDeltaEvent` kind `53` unchanged.
5. Separate legacy capability advertisement from current event-capable
   advertisement.
6. Implement negotiated-minor masking and one-step legacy downgrade where
   required by the existing compatibility contract.
7. Add round-trip and mixed-minor tests before transport changes.

## Phase 2 — multiplexed terminal IPC

1. Add `terminal-ipc/src/transport.rs` with `MultiplexedClient`.
2. Implement handshake-before-reader startup, then one reader thread for the
   lifetime of the connection.
3. Implement the bounded pending map and request-ID allocator, including wrap
   and active-ID tests.
4. Serialize writes through the existing Unix stream without adding a writer
   thread.
5. Implement response routing, stale response handling, timeout removal, and
   disconnect failure.
6. Implement the bounded event inbox with per-session render-ready coalescing
   and overflow-to-disconnect behavior.
7. Add deterministic fake-server tests for out-of-order responses, interleaved
   events, blocked-reader shutdown, and pending-request cleanup.

## Phase 3 — daemon event production and backpressure

1. Track negotiated render-ready capability on each connection.
2. Make session subscribers capability-aware and attachment-aware.
3. Emit render-ready only after `record_render_delta` commits a new revision.
4. Replace the unbounded event channel with a bounded queue/condition-variable
   sink that coalesces render-ready revisions and fails closed on unsafe
   overflow.
5. Preserve child-exit/title/bell payloads and ordering.
6. Remove subscribers during explicit detach and connection teardown.
7. Add daemon tests for recipients, no-capability peers, unrelated sessions,
   bursts, slow consumers, and disconnect cleanup.

## Phase 4 — SessionHub

1. Add `terminal-app/src/session_hub.rs`.
2. Move connection/attach/acquire/snapshot setup into the one process-wide
   SessionHub command thread.
3. Add `SessionId ↔ PaneId` binding records and duplicate-binding rejection.
4. Route all terminal commands through the bounded SessionHub command queue.
5. Implement one synchronization request per session and newest-desired-revision
   coalescing.
6. Implement initial snapshot/event, in-flight event, stale event, journal gap,
   child-exit, and disconnect semantics.
7. Return updates tagged with stable session/pane identity; do not move
   TerminalModel or TerminalRenderer into the hub.
8. Add a process-wide fallback poller only when render-ready capability is
   absent. Keep it disabled and measurable in current/current mode.
9. Add SessionHub tests, using the real multiplexed transport where practical.

## Phase 5 — GPUI event bridge

1. Replace `WorkerHandle` as the terminal runtime owner with a SessionHub
   binding handle while keeping the existing `TermsteadView` entity.
2. Split `TermsteadView::pump` into authoritative update application and local
   one-shot work.
3. Start one awaitable GPUI bridge that receives bounded SessionHub updates and
   updates the existing terminal entity.
4. Remove the fixed-rate receiver drain and normal `RequestDeltas` loop.
5. Preserve startup focus, input/IME/mouse/clipboard/resize behavior, and
   daemon-authoritative `PasteRequest`.
6. Retain only one-shot resize debounce and cursor-blink scheduling as required
   by existing behavior.
7. Ensure shutdown closes the bridge, asks SessionHub to release/detach, shuts
   down the transport socket, joins both fixed application threads, and never
   waits indefinitely for daemon output.

## Phase 6 — verification and acceptance

1. Run formatting, clippy, workspace tests, serialized workspace tests, build,
   and diff checks.
2. Run focused protocol, transport, daemon, SessionHub, renderer, input, and
   clipboard tests with separate counts.
3. Build Wayland-only, X11-only, and dual-feature release artifacts.
4. Run the real Wayland smoke: startup, output, resize, clipboard, shutdown,
   session survival, and reconnect.
5. Run event-mode live output and verify idle polling is zero.
6. Run fixed-thread/one-connection evidence and shutdown/disconnect checks.
7. Run the filtered resource confirmation against the intended Wayland-only
   artifact. Record CPU, RSS, startup, threads, tasks, delta requests,
   reschedules, retries, paints, and row rebuilds.
8. Inspect the full diff for Milestone 3 leakage and critical-subsystem drift.

## Phase 7 — focused commits and stop state

Use the commit sequence from the specification. Before each commit run the
smallest affected test set; before the final commit run the complete quality
gates. Finish on `product-shell-m2-session-hub` with a clean working tree.

Do not merge, push, or implement tabs, splits, commands, persistence,
termination, session switching, or product chrome.
