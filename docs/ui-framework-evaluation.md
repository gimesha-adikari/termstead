# Termstead UI framework and terminal renderer proof

Status: evaluation-only. This document records the isolated proof on branch
`ui-framework-proof`; the evaluated proof source is commit `6a1e081`. It does
not select or bootstrap the production UI.

## Environment and versions

The proof was run on 2026-09-15 against backend `main` commit
`be83906387eebe34985d1950104ea5f04b82bc5c`.

```text
OS/kernel:       Linux 7.0.0-31-generic x86_64
display:         Wayland (WAYLAND_DISPLAY=wayland-0, XDG_SESSION_TYPE=wayland)
X11 check:       Xwayland/X11 path on DISPLAY=:0; Xvfb GPUI surface was not usable
CPU:             Intel(R) Core(TM) i5-8500 CPU @ 3.00GHz, 6 logical CPUs
memory:          15511612 kB
Rust:            rustc 1.98.0 (88d9e12ae 2026-08-18)
Cargo:           cargo 1.98.0 (797e8a9bc 2026-08-05)
font:            DejaVu Sans Mono (fc-match monospace)
cell grid:       160 x 50, 8 x 16 logical pixels
scales:          100%, 125%, 150%, 200%
```

The two proof dependencies are isolated under `experiments/` and are not
dependencies of any production Termstead crate.

The shell workload is intentionally equivalent rather than widget-identical:
GPUI uses a focusable command-palette-like surface with key-event handling,
while Slint uses its standard `LineEdit`; both exercise command text state,
focus, a dropdown/menu action, tabs, and the same 10,000-row logical list.

GPUI:

```toml
gpui = "=0.2.2"
default-features = false
features = ["wayland"]
```

The proof also exposes an opt-in package `x11` feature. GPUI 0.2.2 still
retains `xkbcommon-x11` in its Linux dependency graph even when the GPUI
`x11` window feature is not selected. This host has the runtime soname but
not the development symlink; the experiment build script and benchmark use a
private linker link under ignored `target/` for the proof build. No system
directory, production source, or product dependency is modified.
The GPUI Linux renderer path observed in dependency/source inspection is
Blade.

Slint:

```toml
slint = "=1.17.1"
default-features = false
features = [
  "backend-winit-wayland",
  "renderer-femtovg",
  "accessibility",
  "compat-1-2",
]
```

The proof selects `winit-femtovg` explicitly through both the Slint backend
selector and `SLINT_BACKEND=winit-femtovg`. An opt-in package `x11` feature
adds `backend-winit-x11`. Slint 1.17.1 requires Rust 1.92 or newer, so the
isolated proof crate declares that toolchain floor independently of the
backend workspace floor.

## Shared workload and renderer model

`termstead-ui-common` owns the framework-neutral model and deterministic
workload. Both proofs use the same 10 tabs, 10,000-row logical list, command
palette state, text input state, dropdown state, toolbar-like tab row,
animation state, terminal grid, and workload names:

```text
idle, single-cell, one-row, multiple-rows, full-screen, scroll, flood
```

The terminal corpus includes ASCII, `é`, `λ`, CJK/Japanese, combining acute,
wide cells, emoji, box drawing, Powerline/Nerd-style code points, foreground
and background colors, bold, italic, underline, inverse, strike-through,
selection, and cursor geometry. The grid explicitly stores wide leading cells
as `width=2` and continuations as `width=0`.

The shared `PaintPlan` is the renderer proof boundary:

```text
grid -> dirty cell rectangles -> background runs -> glyph runs
     -> decorations -> selection -> cursor -> framework surface
```

`validate_geometry` checks adjacent cell edges at 100/125/150/200% and the
unit tests verify that a localized update visits one cell while a full update
visits 8,000 cells. Hidden-terminal plans visit zero cells. The Slint proof
uses one image surface rather than per-cell widgets; the image is a
deterministic proof raster, not a claim that the product font/raster stack is
complete.

### GPUI escape hatch

The GPUI proof uses a dedicated `canvas`, `ContentMask`, explicit background
quads, `Window::text_system().shape_line`, `ShapedLine::paint`, selection
and cursor quads, and `request_animation_frame`. It submits style-aware text
runs for dirty rows and does not create one framework widget per terminal
cell. This demonstrates pixel-aligned geometry, clipping, custom text
placement, explicit redraw, and a path to framework/GPU batching.

### Slint escape hatch

The Slint proof uses one `Image` as the terminal surface and standard Slint
`ListView`, `LineEdit`, `ComboBox`, button, layout, and accessibility
controls for the application shell. It does not create per-cell Slint
elements. This is a valid coarse escape hatch for an externally rasterized
terminal surface, but this proof does not establish direct Slint glyph-run
submission or a framework-owned partial texture update. That limitation is
material to the recommendation.

## Measurement method

The release harness is `scripts/ui-framework-benchmark.sh`. It builds the two
proof binaries with `cargo build --release`, requests a 900 ms proof window,
and samples only that proof process. Actual process lifetime is recorded; GPU
initialization and window-loop startup can make it longer than the requested
window. The script also reports the raw process CPU tick delta and labels a
zero-tick result as `below_tick_resolution` rather than as exact zero:

- peak RSS and PSS come from `/proc/<pid>/smaps_rollup` in KiB;
- CPU is the difference of `/proc/<pid>/stat` `utime + stime`, divided by
  wall time and `getconf CLK_TCK` (100 on this host);
- sampling cadence is approximately 20 ms;
- process-exit races are handled without blocking the proof;
- daemon and shell memory are not included in these process rows.

The CPU and elapsed values are startup-inclusive short-process samples, not
steady-state idle measurements. They must not be read as intrinsic frame
latency. The requested `exit-after-ms` is a bounded proof lifetime, not a
startup marker. The samples include framework initialization, proof
model/list construction, terminal-proof preparation, and native window
creation before the bounded event-loop lifetime. Warm/cold
spawn-to-first-interactive-frame p50/p95 and a true
keyboard-event-to-frame-completion p50/p95 are therefore `NOT MEASURED` by
this harness.

The proof was also run directly at all four scale factors and under the
Wayland and Xwayland/X11 paths. A native GPUI X11 run under Xvfb failed during
Blade surface creation with `PlatformNotSupported` because that Xvfb/Mesa
environment did not provide a presentable DRI3 surface; this is an
environment limitation, not a framework verdict. Slint ran under Xvfb X11.

## Release process results

The following are peak values from the final Wayland harness run. They include
framework startup and the requested 900 ms proof window; the observed elapsed
time ranged from about 0.91 s to 1.14 s.

```text
workload          GPUI RSS/PSS KiB       Slint RSS/PSS KiB
idle              135688 / 120672        100184 / 84870
single-cell       136188 / 121231        100240 / 85010
one-row           136080 / 121177        100292 / 85105
multiple-rows     136300 / 121456        100404 / 85063
full-screen       142584 / 127658        100212 / 84900
scroll            142528 / 127531        100704 / 85344
flood             142688 / 127706        100412 / 85146
four panes        142572 / 127631        100324 / 85129
10 hidden models   80520 / 70612         96316 / 81034
```

The same run reported startup-inclusive CPU values of 13.955%–19.411% for
GPUI and 16.146%–17.441% for Slint. These are short-process measurements, not
steady-state idle CPU; the harness does not claim that the 0.5% idle target
was measured.

These measurements are not a replacement for a co-resident product process
measurement. Adding the Phase 1C one-session daemon RSS (5,060 KiB) and direct
shell RSS (1,996 KiB) gives an approximate additive product footprint of:

```text
configuration       approximate UI + daemon + shell RSS
GPUI idle           135688 + 5060 + 1996 = 142744 KiB (~139.4 MiB)
Slint idle           100184 + 5060 + 1996 = 107240 KiB (~104.7 MiB)
```

Both observed additive sums exceed the existing future product target of 60
MiB RSS, but this does not validate or invalidate the final whole-product
target. The ≤60 MiB whole-product target is **NOT YET VALIDATED**. The
additive sum is intentionally labeled approximate; it was not captured in one
co-resident process sample.

Binary sizes from the optimized build were:

```text
binary                         file bytes     size text+data+bss
termstead-gpui-proof           24259000       17746243
termstead-slint-proof          31300656       23786678
```

The final benchmark build of both proof targets took 5.43 s with the
dependency cache populated; the subsequent full-workspace release build took
4.63 s from that warmed target. Build time and binary size are secondary
criteria.

## Renderer/workload observations

```text
case              GPUI proof metric                 Slint proof metric
idle              3 frames; 8,000 initial cells    1 image frame; 8,000 cells
single-cell       initial 8,000 + localized cell    initial image plan; 8,000
one-row           initial 8,000 + one row           initial image plan; 8,000
multiple-rows     initial 8,000 + five rows         initial image plan; 8,000
full-screen       24,000 cells over 3 frames       8,000 raster cells
four panes        96,000 cells over 3 frames       32,000 plan cells
hidden terminals  0 additional terminal cells     0 plan cells; 1x1 image
```

For the single-pane rows, the GPUI numbers include the actual canvas
paint/shaping work recorded by the proof. The four-pane count is the shared
logical repeated-pane plan metric described below. The Slint numbers are the
shared logical plan plus its one-image surface; the current proof does not
claim that replacing the image is a minimal partial update. This is why
Slint's single-cell/one-row entries are not directly comparable to GPUI's
localized canvas path.

The four-pane row is a bounded repeated-pane workload for planning and cost
accounting; it is not a production pane layout or a claim that four full
160x50 surfaces fit in the proof window. The exact visible-surface proof is the
single 160x50 terminal described above.

With `--animate --workload idle`, GPUI produced 17 frames in a 300 ms smoke
run while its terminal painted-cell total remained at the initial 8,000.
Slint updated only the status property and left the terminal image unchanged.
Neither proof uses a permanent terminal redraw loop while static.

The geometry smoke ran successfully at 1.0, 1.25, 1.5, and 2.0 scales for
both proof binaries. Automated screenshot capture was not available in this
Wayland/KDE-independent environment (`spectacle` requires KWin); no golden
pixel files are committed. Visual checks were limited to successful native
window creation and deterministic shared raster/geometry tests. Font fallback,
color emoji, glyph-atlas behavior, and pixel-level box/Powerline seam scoring
remain `NOT MEASURED`; the required code-point corpus and cell geometry are
present for the next renderer-focused proof.

## Daemon client smoke

Both proof binaries successfully connected to a temporary real `terminald`
Unix socket, selected one created session, performed `AttachSession`,
requested `FullSnapshot`, requested `RequestDeltas` from that snapshot
revision, and detached. The smoke observed a real 80x24 snapshot with 1,920
cells and no delta when already current. No daemon authority or IPC code was
changed.

## Input feasibility boundary

The GPUI proof received `KeyDownEvent` values containing a `Keystroke` with
logical `key`, optional typed `key_char`, modifiers, and an `is_held` flag.
That establishes a future adapter direction, but this proof did not establish
reliable physical key location/identity, complete press/repeat/release
semantics, associated text, or IME preedit/commit delivery. Those fields must
be verified against the framework/platform input path before mapping them to
Termstead's semantic input protocol. Mouse conversion was not wired.

## UI capability review

```text
capability                         GPUI                         Slint
Wayland                            PASS                         PASS
X11/Xwayland                       PASS                         PASS
exact cell geometry                PASS (unit + canvas)         PASS (unit + image)
no per-cell widgets                PASS                         PASS (one Image)
custom clipping/quads              PASS                         PASS via Image bounds
direct custom glyph placement      PASS via shape_line          NOT PROVED by image path
localized invalidation             PASS in proof canvas         NOT PROVED for Image replacement
10,000-row virtualization          PASS uniform_list             PASS ListView model
hidden terminal zero plan work     PASS                         PASS (constant 1x1 image)
keyboard semantic adapter          feasible; not wired          feasible; not wired
mouse/grid conversion              feasible; not wired          feasible; not wired
IME                                NOT MEASURED                 NOT MEASURED
clipboard                          framework API exists; not    framework API exists; not
                                   integrated                   integrated
accessibility shell                NOT MEASURED                 enabled feature; not measured
framework isolation                PASS                         PASS
```

The proof crates contain no production dependency edge from `terminal-core`,
`terminal-ipc`, `terminal-engine`, `terminal-daemon`, or
`terminal-input` to either UI framework. The production daemon dependency
tree contains neither GPUI nor Slint. The framework graphs do contain their
own async/font/window transitives, including Tokio in transitive GPUI/Slint
support crates; this is confined to experiments and is not a Termstead
production runtime decision.

## Unresolved gates before production UI work

The following remain explicit follow-up gates and were not passed by this
proof:

- steady-state production UI RSS/PSS;
- font-fallback quality and color-emoji raster quality;
- IME preedit/commit integration;
- clipboard integration;
- mouse semantic mapping;
- pixel-level box-drawing and Powerline validation;
- real production `terminal-render` integration;
- localized `RowDelta` to GPUI invalidation behavior.

## Target classification

```text
combined UI + daemon + one shell <= 60 MiB   NOT YET VALIDATED;
                                             proof sums exceed target
idle CPU <= 0.5%                             NOT MEASURED as steady-state;
                                             short startup-inclusive sample
                                             is not an idle claim
warm startup <= 200 ms                      NOT MEASURED
cold startup <= 400 ms                      NOT MEASURED
single-row terminal work                     GPUI PROVEN; Slint image path limited
hidden-terminal rendering                    MET for both proof plans
Wayland                                      MET for both
X11                                          MET through Xwayland/Slint Xvfb;
                                             native GPUI Xvfb path unavailable
terminal correctness                         geometry/corpus proof passes;
                                             pixel-golden fallback/emoji checks open
```

## Recommendation

**SELECT GPUI** for the next Termstead production renderer/UI viability stage,
without starting the production UI in this branch. This is a qualified
selection for the next stage, not an irreversible architectural commitment.

The reason is terminal-first rather than shell-widget convenience: GPUI
provided a direct, framework-owned canvas path with clipping, quads, text
shaping, style runs, and explicit frame invalidation. Slint demonstrated a
good application shell and virtualization story, but the isolated proof's
terminal escape hatch is an externally rasterized `Image`; it did not prove
direct glyph-run control or localized image updates. GPUI's pre-1.0 API churn
and larger measured process footprint remain engineering risks, so the future
production boundary should isolate the framework behind `app-ui` and
`terminal-render` adapters. This recommendation is not Phase 2 work.

## Upstream references

- [GPUI 0.2.2 API documentation](https://docs.rs/gpui/0.2.2/gpui/)
- [Slint Winit backend documentation](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backend_winit/)
- [Slint backend and renderer selection](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backends_and_renderers/)
