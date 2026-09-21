# Termstead GPUI 0.2.2 patch

This directory is a reproducible, local patch of the published `gpui` 0.2.2
crate. The unmodified package was obtained from the Cargo registry and records
the following provenance in `.cargo_vcs_info.json`:

- source package: `gpui` 0.2.2
- source commit: `69e2130295c2649963eb639fc70b4f2ee8ea1624`
- crates.io checksum: `979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707`

Termstead carries the Blade-compatible Wayland frame-loop backport and a small
asynchronous Wayland **standard clipboard text-read** boundary. It does not
import the newer `gpui_linux` split, WGPU renderer, Vulkan policy, or current
upstream clipboard implementation wholesale. Primary selection remains
unchanged and deferred.

The vendored directory is intentionally a complete copy of the published
crate because Cargo's workspace-level `[patch.crates-io]` replacement resolves
the package from this directory. The reproducible source audit is:

```text
diff -qr /home/gimesha/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-0.2.2 \
  third_party/gpui-0.2.2-termstead
```

Compared with the pristine registry package, the semantic source differences
are limited to these files:

```text
Cargo.toml
src/app/async_context.rs
src/app.rs
src/platform/linux/headless/client.rs
src/platform/linux.rs
src/platform/linux/platform.rs
src/platform/linux/wayland.rs
src/platform.rs
src/platform/linux/wayland/client.rs
src/platform/linux/wayland/clipboard.rs
src/platform/linux/wayland/window.rs
src/platform/linux/x11/client.rs
src/platform/test/platform.rs
src/window.rs
```

The first-party benchmark switches and counters are outside the GPUI package;
they are hidden acceptance instrumentation and do not run in normal startup.
### Frame-loop backport

The frame-loop patch adds the Wayland scheduling hook, a calloop ping and paced
retry timer, demand-driven frame states, callback identity checks, and
close-safe cleanup.

### Asynchronous clipboard-read boundary

The clipboard patch preserves `read_from_clipboard()` and all existing write
and primary-selection behavior. It adds a Linux-only `ClipboardRead` platform
capability used by Termstead's paste path. On the Wayland event thread it
validates the current standard offer, selects deterministic UTF-8 text MIME,
creates a pipe, issues `wl_data_offer.receive`, and flushes the connection. It
then transfers only the read FD to GPUI's existing background executor. The
worker uses bounded polling and chunked reads, rejects payloads over 16 MiB,
times out after 3 seconds, supports cancellation, validates UTF-8, and returns
to the app executor. No Wayland proxy, seat, serial, or connection is moved
off the event thread. X11 exposes the same future-shaped API by preserving its
existing synchronous implementation; no X11 behavior changes.

The patch does not modify the renderer, Vulkan loader, frame policy beyond the
existing backport, or input policy. The platform/mac shader is byte-for-byte
identical to the registry source.

The `clipboard-test-support` feature is test-only plumbing for the supported
Termstead workspace target. It exposes the existing Wayland pipe reader and
its cancellation constructor to `terminal-app/tests/clipboard_reader.rs`; it
does not add a runtime dependency or enable the historical GPUI dev/test
graph. The test target supplies Unix pipes and executes the same reader and
UTF-8 conversion used by the live Wayland path. Its cancellation test may
also enable a test-only probe immediately before `poll` so that cancellation
is proven while the worker is in its blocking wait; normal production calls
pass no probe and have unchanged behavior.

The frame-loop files are the pre-existing backport surface:
`src/app/async_context.rs`, `src/platform/linux/wayland/window.rs`, and
`src/window.rs` (with the shared `src/app.rs`/`src/platform.rs` plumbing).
The incremental clipboard surface on this branch is the Linux platform
clipboard API and its adapters: `src/platform.rs`,
`src/platform/linux.rs`, `src/platform/linux/wayland.rs`,
`src/platform/linux/platform.rs`, `src/platform/linux/headless/client.rs`,
`src/platform/linux/wayland/client.rs`,
`src/platform/linux/wayland/clipboard.rs`,
`src/platform/linux/x11/client.rs`, and `src/platform/test/platform.rs`.
There are no other vendored source differences from the pristine package.

The upstream Apache-2.0 license remains in `LICENSE-APACHE`. This file is
Termstead-specific provenance and patch documentation.

Rollback is explicit: remove the workspace `[patch.crates-io]` entry and this
directory, then regenerate the lockfile against the published registry crate.
