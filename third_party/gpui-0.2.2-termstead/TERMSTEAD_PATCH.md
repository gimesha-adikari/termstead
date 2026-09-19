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

The upstream Apache-2.0 license remains in `LICENSE-APACHE`. This file is
Termstead-specific provenance and patch documentation.

Rollback is explicit: remove the workspace `[patch.crates-io]` entry and this
directory, then regenerate the lockfile against the published registry crate.
