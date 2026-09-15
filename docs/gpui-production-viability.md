# Termstead GPUI production viability

Status: `GO WITH FOLLOW-UPS` for the minimal renderer/input architecture.
This is a viability record, not approval to start the full application UI.
The work was performed on `gpui-renderer-viability` from `main` commit
`81e704d` on 2026-09-15 in the Linux desktop environment described below.

## Scope and boundaries

The implementation proves the real data path:

```text
terminald -> FullSnapshot/RenderDelta -> TerminalModel
           -> retained GPUI canvas renderer -> native Linux window
```

and the semantic input direction:

```text
GPUI event/input-handler adapters -> project-owned semantic requests
                                  -> terminald -> terminal-input -> PTY
```

The daemon, engine, core, IPC, and semantic-input crates remain UI
independent. No tabs, splits, session browser, settings, command palette,
history UI, or window-chrome work is included.

## Production crates

* `crates/terminal-render/` owns the GPUI-dependent terminal model adapter,
  geometry, key-event adapter, row cache, text shaping, cell backgrounds,
  decorations, selection layer, and cursor layer. It consumes `terminal-core`
  wire types and never parses terminal escape sequences.
* `crates/terminal-app/` owns the `termstead` binary, the bounded IPC worker,
  session attach/control lifecycle, GPUI event handlers, local IME composition
  state, resize debounce, focus/mouse/clipboard adapters, and the minimal
  window.
* `scripts/termstead-gui-benchmark.sh` starts a fresh real daemon per
  scenario and measures release GUI, daemon, and shell processes using
  `/proc`.

`terminal-app` and `terminal-render` use `gpui = "=0.2.2"` with Wayland as the
default feature and an opt-in X11 feature. GPUI is not a dependency of
`terminal-core`, `terminal-ipc`, `terminal-input`, `terminal-engine`, or
`terminal-daemon`.

## Renderer design

`TerminalModel` is initialized from a validated `FullSnapshot` and stores the
session id, revision, grid size, title, display offset, `CellWire` rows,
`CursorWire`, dirty rows, and dirty regions. Snapshot replacement validates
the complete candidate before one atomic assignment. A delta is accepted only
when its session matches, `base_revision == local_revision`, and its new
revision is exactly one greater. A mismatch is non-mutating and requests a
fresh snapshot in the app worker.

`TerminalRenderer` uses one GPUI `canvas` and explicit `Window::paint_quad`
calls. It does not create one GPUI element per cell. Each row retains grouped
background runs and shaped text runs. Backgrounds cover complete logical cell
rectangles; equal adjacent colors are batched. Text is grouped only across
compatible normal-width cells. Wide leads are isolated, continuation cells
(`width = 0`) produce no glyph, and `zero_width` combining characters are
appended to their base cell's display text. Ligatures are disabled in the
base `Font` descriptor. Runs containing exactly one scalar per terminal
column use GPUI's fixed-width glyph positioning; combining-mark and wide-cell
runs do not, because GPUI 0.2.2 applies that option by shaped-glyph index
rather than terminal-cell index.

The renderer uses explicit ascent, descent, baseline, cell width, and cell
height metrics. Pixel-to-cell conversion rejects negative/out-of-grid points.
Scaled edge tests independently round both sides of each cell at 100%, 125%,
150%, and 200%, so fractional rounding cannot accumulate a gap. Resizes are
computed from the current logical metrics and `Window::scale_factor`, sent to
the daemon, and accepted back only through the authoritative snapshot/delta.

The wire style projection covers foreground/background/default/indexed/RGB
colors, inverse, bold, dim, italic, underline, undercurl, double/dotted/dashed
underline, strike-through, and hidden glyphs. Static selection is a separate
overlay layer. Cursor shape codes follow the existing wire contract:
block, underline, beam, hollow block, and hidden. Blinking changes only the
cursor layer and does not invalidate text rows.

The configured primary font is `DejaVu Sans Mono` at 14 logical pixels, with
`Noto Color Emoji`, `Noto Sans Symbols 2`, and `DejaVu Sans` recorded as
preferred fallback names. On Linux, GPUI 0.2.2's `FontFallbacks` field is
accepted by the public API but its Cosmic Text backend currently chooses the
fallback face from its system/script fallback database; the ordered custom
list is not applied by that backend. This is documented rather than hidden.
`fc-match` found the primary font, Noto Color Emoji, Noto Sans Symbols 2, and
Noto Sans CJK on this host. The runtime Unicode sample observed six fallback
font runs. GPUI reported zero `is_emoji` glyphs for that sample, so this run
does not establish color-emoji rendering or a pixel-level emoji result.

## Input and synchronization

The app performs the initial handshake, selects `--new`, `--session`, or the
first live session, attaches, acquires control, and obtains a full snapshot
before opening the window. All later Unix-socket reads run on a named standard
thread. GPUI callbacks send commands through a bounded channel; daemon updates
use a separate bounded channel. Mouse moves are dropped when the command
queue is full, while the worker applies deltas sequentially and waits for a
model revision acknowledgement before requesting the next chain.

Named, Unicode, function, numpad, modifier, location, press, repeat, and
release fields are mapped into the existing `KeyInput` shape. GPUI 0.2.2 does
not expose reliable physical shifted/base-layout alternatives, so those two
fields remain `None` instead of being fabricated from display text. Its
modifier-change event exposes Caps Lock but not Num Lock, so the app preserves
the former and reports the latter as unavailable rather than inventing state.
The first ordinary unmodified text event is committed through GPUI's
`EntityInputHandler`; modified, named, repeat, and release events use semantic
`KeyInput` requests.

IME composition is local to the view. Marked/preedit text updates the local
UTF-16-aware `EntityInputHandler` state only; it is never sent to the PTY.
Committed text uses the existing `TextInput` request, and unmark/cancel clears
the local composition. `bounds_for_range` returns the current terminal cursor
cell, which is sufficient for candidate-window placement. Non-BMP UTF-16
conversion is unit tested. No external Linux IME was configured, so a real
candidate-window composition is not claimed.

Mouse press, release, move, wheel, modifiers, and held-button state are
translated from logical pixels to zero-based terminal coordinates. Outside
points are ignored. Focus transitions use `FocusChanged`; resize is coalesced
for 60 ms. Clipboard copy writes through GPUI and paste always uses the
daemon-authoritative `PasteRequest`, preserving bracketed-paste semantics.

There is one material GPUI 0.2.2 limitation: on Wayland its synchronous
clipboard read drains a pipe serviced by the same event loop and can block the
GPUI event thread for an unresolved external offer. The app therefore refuses
the ordinary Wayland read/paste action and the bounded clipboard probe logs
the limitation while sending a known test payload through `PasteRequest`.
On the tested X11 path, GPUI clipboard write/read returned the test string and
the resulting paste delta was observed. GPUI's primary-selection API was not
exercised.

## Delta and cache evidence

The focused unit tests prove the following model/renderer plans:

```text
single-row delta       -> one dirty row and one row rebuild
three-row dirty plan   -> three row rebuilds
cursor-only delta      -> zero dirty text rows and zero row rebuilds
full snapshot/resize   -> every visible row dirty and rebuilt
```

The native Wayland release smoke produced these representative logs:

```text
TERMSTEAD_DELTA base=1 new=2 rows_changed=1 cells_changed=40 cursor_changed=true ... model_apply_us=55
TERMSTEAD_PAINT rows_rebuilt=1 shaped_runs=4 ... row_prepare_us=1496 paint_us=1497
TERMSTEAD_DELTA base=2 new=3 rows_changed=29 cells_changed=3277 ... model_apply_us=163
TERMSTEAD_PAINT rows_rebuilt=29 shaped_runs=32 ... row_prepare_us=1959 paint_us=1960
TERMSTEAD_PAINT rows_rebuilt=0 shaped_runs=0 ... paint_us=46 cursor_only=true
```

The longer continuous-output run repeatedly reported 23 or 28 changed rows
and the same 23 or 28 rebuilt rows, rather than rebuilding unrelated rows.
Model application was approximately 21--292 microseconds in that run; row
preparation was approximately 4.2--10.4 milliseconds for scrolling rows, with
20.6 milliseconds for the full resize rebuild. The initial 80x24 snapshot
rebuilt 24 rows, and the authoritative resize to 113x29 rebuilt all 29 rows.
Full-frame GPU repaint remains possible because
the canvas paints the visible surface, but the expensive CPU text preparation
is row-local.

## Release measurements

Command used for the stable run:

```bash
TERMSTEAD_GUI_SAMPLES=60 TERMSTEAD_GUI_EXIT_AFTER_MS=7000 \
  scripts/termstead-gui-benchmark.sh
```

The harness warmed each process for 0.8 seconds, collected up to 60 samples,
read RSS/PSS from `smaps_rollup`, and computed GUI CPU from the delta of
`utime + stime` in `/proc/<pid>/stat` using `CLK_TCK=100`. `/proc` collection
made the observed sample intervals about 108--112 ms; the actual sample count
was 55--57 per scenario because the bounded process exited. Values below are
medians in KiB and are separate process measurements from the final release
run.

```text
scenario          GUI RSS/PSS       daemon RSS/PSS     shell RSS/PSS    combined RSS   GUI CPU
idle              75404 / 38000     7516 / 5277        8596 / 4979      91516          1.790%
moderate-output   75100 / 37657    15024 / 12785       8620 / 4979      98744          1.619%
continuous        77892 / 40457    72216 / 69977       8636 / 4998     156840         31.727%
```

The simple idle combined RSS is about 89.3 MiB, above the existing 60 MiB
whole-product target; the target is therefore `MISSED`. RSS attribution from
an additional warm idle `/proc` inspection showed the release binary mapped
about 12.1 MiB RSS, LLVM about 39.8 MiB RSS (mostly shared, about 8.2 MiB PSS),
Vulkan/driver mappings several MiB, and the application heap/anonymous
regions roughly 6 MiB. This explains that the dominant GUI footprint is
framework/GPU/shared-library state, not a growing terminal row cache.

Five startup samples in the final run reported process-spawn to first-state
times of 106.159 ms median and 138.913 ms p95. The app's internal startup
marker was 90.538 ms median. This meets the warm 200 ms target in this
environment; a separate cold-ish 400 ms run was not measured. The final
steady-state sample measured GUI CPU at 1.790% idle and 1.619% under moderate
output, so the `<=0.5%` idle target is `MISSED` in this run. An earlier run
measured 0.491%, which makes the target non-stable rather than proven.

## Environment and visual evidence

```text
OS/kernel:       Linux 7.0.0-31-generic x86_64
desktop:         Ubuntu GNOME on Wayland
Wayland:         WAYLAND_DISPLAY=wayland-0
X11/XWayland:    DISPLAY=:0
Rust:            rustc 1.98.0 (88d9e12ae 2026-08-18)
GPUI:            0.2.2, Blade path
GPU evidence:    Intel Vulkan driver plus shared libLLVM mappings
```

The default release binary opened a real native Wayland window, displayed a
real daemon-owned shell snapshot, accepted a daemon-authoritative clipboard
test, processed resize, Unicode, CJK, combining, emoji, and box-drawing
cells, and consumed localized deltas. The opt-in X11 release binary also
opened under XWayland and completed the real GPUI clipboard read/write smoke.

Status boundaries:

```text
ASCII, daemon snapshot/deltas, resize, cell geometry       PASS
wide/continuation and combining model preservation          PASS (tests)
Unicode/CJK/box-drawing native shaping                      PARTIAL
font fallback selection                                     PARTIAL
emoji color/visual baseline                                 NOT TESTED
Powerline/Nerd font seam scoring                            NOT TESTED (font unavailable/unconfirmed)
styles/cursor/selection code paths                          PARTIAL (source + native paint logs)
100/125/150/200% geometry                                   PASS (deterministic tests)
pixel screenshots/golden visual comparison                  NOT TESTED
physical keyboard/mouse manual interaction                  NOT TESTED
external IME composition                                   NOT TESTED (handler tests pass)
Wayland clipboard read/paste                                PARTIAL (known safe fallback)
X11 clipboard read/paste                                    PASS (bounded smoke)
primary selection                                          NOT TESTED
```

Screenshot capture was attempted with the available Linux helpers. `scrot`,
`gnome-screenshot`, and ImageMagick `import` were unavailable; `spectacle`
was present but failed on GNOME Wayland because it requires KDE Plasma's KWin.
No screenshot or golden image is committed, and no screenshot-based visual
pass is claimed.

## Decision and follow-ups

The real daemon-to-native-window path, revision checks, atomic snapshots,
row-local cache behavior, semantic input boundaries, IME handler shape,
mouse/focus/resize mapping, and Wayland/X11 window startup establish that
GPUI 0.2.2 is viable for a minimal production terminal surface. The decision
is not an unconditional `GO` because Wayland clipboard reads are unsafe in
this GPUI version, Linux fallback order is not controllable through the public
API, the memory and final-run idle CPU targets are missed, and physical
IME/input/screenshot evidence is absent.

Recommended next task, not implemented here: evaluate an asynchronous
Wayland clipboard integration and a controlled font/fallback strategy on the
supported Linux baseline, then repeat the physical keyboard/IME/mouse and
golden-screenshot acceptance matrix before building any full Termstead UI.
