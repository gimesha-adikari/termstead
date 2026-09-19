# Termstead GPUI 0.2.2 patch

This directory is a reproducible, local patch of the published `gpui` 0.2.2
crate. The unmodified package was obtained from the Cargo registry and records
the following provenance in `.cargo_vcs_info.json`:

- source package: `gpui` 0.2.2
- source commit: `69e2130295c2649963eb639fc70b4f2ee8ea1624`
- crates.io checksum: `979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707`

Termstead carries only the Blade-compatible Wayland frame-loop backport. It
does not import the newer `gpui_linux` split, WGPU renderer, Vulkan policy, or
clipboard changes from current upstream.

The vendored directory is intentionally a complete copy of the published
crate because Cargo's workspace-level `[patch.crates-io]` replacement resolves
the package from this directory. The reproducible source audit is:

```text
diff -qr /home/gimesha/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-0.2.2 \
  third_party/gpui-0.2.2-termstead
```

Apart from this file, the semantic source differences are limited to:

```text
src/app/async_context.rs
src/app.rs
src/platform.rs
src/platform/linux/wayland/client.rs
src/platform/linux/wayland/window.rs
src/window.rs
```

The first-party benchmark switches and counters are outside the GPUI package;
they are hidden acceptance instrumentation and do not run in normal startup.
The semantic GPUI patch adds the Wayland scheduling hook, a calloop ping and
paced retry timer, demand-driven frame states, callback identity checks, and
close-safe cleanup. It does not modify the renderer, Vulkan loader, clipboard,
or input policy. The platform/mac shader is byte-for-byte identical to the
registry source.

The upstream Apache-2.0 license remains in `LICENSE-APACHE`. This file is
Termstead-specific provenance and patch documentation.

Rollback is explicit: remove the workspace `[patch.crates-io]` entry and this
directory, then regenerate the lockfile against the published registry crate.
