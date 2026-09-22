# Product Shell Milestone 2 Implementation Plan

Status: approved for implementation

This plan executes `docs/product-shell-m2-session-hub-spec.md` on branch
`product-shell-m2-session-hub`. It begins at clean main
`b18b5d678af449b32696715363b95407ce4f54dc` and stops before Milestone 3.

## Phase 0 — source, prerequisite, and baseline capture

1. Record branch, HEAD, status, disk space, and the exact current protocol
   constants.
2. Run focused baseline tests for `terminal-core`, `terminal-ipc`, daemon,
   terminal-app, renderer, input, and the existing clipboard reader.
3. Inspect all current request/event call paths and preserve the existing
   synchronous `Client` contract for `termctl`.
4. Verify one daemon Unix connection can attach to multiple `SessionId` values
   and route requests by independent `AttachmentId`/`SessionId` fields. Record
   `SESSIONHUB MULTIPLEX PREREQUISITE: SUPPORTED` before continuing; stop for
   architecture review if it is not supported.

## Phase 1 — protocol payload and negotiation

1. Add `RenderReadyEvent { session_id, revision }` to `terminal-core`.
2. Increment `terminal-ipc::PROTOCOL_MINOR` by exactly one from the source
   value and keep the major unchanged.
3. Add the new capability bit and message kind `54` on the verified baseline.
4. Keep `RenderDeltaEvent` kind `53` unchanged.
5. Separate legacy capability advertisement from current event-capable
   advertisement.
6. Implement negotiated-minor masking and the one bounded legacy downgrade
   required by the current daemon's explicit newer-minor rejection. Do not add
   a runtime retry loop.
7. Add round-trip and mixed-minor tests before transport changes.

## Phase 2 — multiplexed terminal IPC

1. Add `terminal-ipc/src/transport.rs` with `MultiplexedClient`.
2. Implement handshake-before-reader startup, then one reader thread for the
   lifetime of the connection.
3. Implement the bounded pending map and nonblocking `submit` API. Request
   completions go into a bounded transport inbox; the caller never waits on a
   response receiver.
4. Implement monotonically increasing request IDs with zero skipped and
   fail-closed `RequestIdExhausted` at wrap; never reuse an ID on one
   connection.
5. Serialize writes through the existing Unix stream without adding a writer
   thread; preserve a finite write timeout and roll back pending registration
   on failure.
6. Implement response routing, stale response handling, timeout removal, and
   disconnect failure.
7. Implement separate bounded response, same-session render-ready, and ordered
   non-render event state; overflow closes rather than evicts another session's
   wake.
8. Add deterministic fake-server tests for out-of-order responses, interleaved
   events, blocked-reader shutdown, pending-request cleanup, delayed writes,
   ID exhaustion, and unique-session saturation.

## Phase 3 — daemon event production and backpressure

1. Track negotiated render-ready capability on each connection.
2. Make session subscribers capability-aware and attachment-aware.
3. Emit render-ready only after `record_render_delta` commits a new revision.
4. Replace the unbounded event channel with separate bounded ordered-event and
   same-session render-ready state that fails closed on unsafe overflow.
5. Preserve child-exit/title/bell payloads and their FIFO ordering; do not
   promise strict cross-type ordering against coalesced render-ready wakes.
6. Remove subscribers during explicit detach and connection teardown.
7. Add daemon tests for recipients, no-capability peers, unrelated sessions,
   bursts, slow consumers, and disconnect cleanup.

## Phase 4 — SessionHub

1. Add `terminal-app/src/session_hub.rs`.
2. Move connection/attach/acquire/snapshot setup into the one process-wide
   SessionHub command thread. This is a bounded pre-window bootstrap wait;
   after the initial snapshot is delivered, the runtime command/event loop
   submits requests without waiting for responses.
3. Add `SessionId ↔ PaneId` binding records and duplicate-binding rejection.
4. Route all terminal commands through the bounded SessionHub command/event
   queue.
5. Implement a unified wait-driven loop for app commands, transport wake,
   response completions, daemon events, shutdown, and the optional legacy
   deadline. Never synchronously wait for a response on the command thread.
6. Implement one synchronization request per session and newest-desired-revision
   coalescing.
7. Implement initial snapshot/event, in-flight event, stale event, journal gap,
   child-exit, detach/rebind generation, and disconnect semantics.
8. Return updates tagged with stable session/pane identity; do not move
   TerminalModel or TerminalRenderer into the hub.
9. Add one process-wide deadline-aware fallback scheduler only when render-ready
   capability is absent. Keep it disabled and measurable in current/current
   mode.
10. Add SessionHub tests, using the real multiplexed transport where practical.
    Include delayed-response responsiveness and two-session routing over one
    connection.

## Phase 5 — GPUI event bridge

1. Replace `WorkerHandle` as the terminal runtime owner with a SessionHub
   binding handle while keeping the existing `TermsteadView` entity.
2. Split `TermsteadView::pump` into authoritative update application and local
   one-shot work.
3. Start one awaitable GPUI wake bridge that takes bounded per-binding update
   slots and updates the existing terminal entity.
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
5. Run event-mode live output and verify idle polling and legacy ticks are
   zero.
6. Run fixed-thread/one-connection evidence and shutdown/disconnect checks.
7. Run the filtered resource confirmation against the intended Wayland-only
   artifact. Record CPU, RSS, startup, threads, tasks, delta requests,
   reschedules, retries, paints, and row rebuilds.
8. Inspect the full diff for Milestone 3 leakage and critical-subsystem drift.

Required deterministic stress cases in Phase 6:

- delayed `RequestDeltas`/`Snapshot` response while input or resize commands
  continue to execute;
- one unacknowledged UI update while many newer render-ready revisions arrive;
- distinct-session render-ready inbox saturation, which must disconnect rather
  than evict another session's final wake;
- same-session burst coalescing to one highest-revision wake;
- request-ID exhaustion at `u64::MAX` with no reuse;
- blocked-reader shutdown and all-pending completion failure.

## Phase 7 — focused commits and stop state

Use the commit sequence from the specification. Before each commit run the
smallest affected test set; before the final commit run the complete quality
gates. Finish on `product-shell-m2-session-hub` with a clean working tree.

Do not merge, push, or implement tabs, splits, commands, persistence,
termination, session switching, or product chrome.
