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
`CursorWire`, dirty rows, and dirty regions. Snapshot replacement validates the
complete candidate—including dimensions, row/cell storage, wide-cell
structure, cursor bounds, and cursor shape—before one atomic assignment. The
replacement revision is the snapshot revision and every visible row is marked
dirty. A delta is accepted only when its session matches,
`base_revision == local_revision`, and its new revision is exactly one greater.
All row/column bounds and the effective cursor are checked before commit. A
mismatch or malformed delta is non-mutating and requests a fresh snapshot in
the app worker; there is no arbitrary gap repair.

`TerminalRenderer` uses one GPUI `canvas` and explicit `Window::paint_quad`
calls. It does not create one GPUI element per cell. Each row retains grouped
background runs and shaped text runs. Backgrounds cover complete logical cell
rectangles; equal adjacent colors are batched. Text is grouped only across
compatible normal-width cells: font/style/color/underline/strike-through and
decoration changes, wide leads, continuations, hidden cells, and combining
content terminate a run. Wide leads are isolated, continuation cells
(`width = 0`) produce no glyph, and `zero_width` combining characters remain
attached to their base cell without advancing another terminal column. The
model permits Alacritty's trailing wide spacer sentinel but rejects an orphan
continuation in the middle of a row. A partial wide-cell delta expands damage
around the lead/continuation or rejects stale structure rather than leaving an
invalid row.

The renderer explicitly disables `calt`, `clig`, `dlig`, and `liga` in the
GPUI 0.2.2 font features. This is intentional because GPUI's convenience
`disable_ligatures()` helper disables only `calt`; required ligatures remain
font-owned. Runs containing exactly one scalar per terminal column use GPUI's
fixed-width glyph positioning; combining-mark and wide-cell runs do not,
because GPUI 0.2.2 applies that option by shaped-glyph index rather than
terminal-cell index.

The renderer uses explicit ascent, descent, baseline, cell width, and cell
height metrics. The shaped-line paint origin is the row top; GPUI's shaped-line
baseline handling supplies the one internal baseline offset, while manual
decorations use the same metrics without adding it a second time.
Pixel-to-cell conversion rejects negative/out-of-grid points. Scaled edge tests
independently round both sides of 80 cells at 100%, 125%, 150%, and 200%, so
fractional rounding cannot accumulate a gap. Resizes are computed from the
current logical metrics and `Window::scale_factor`, sent to the daemon, and
accepted back only through the authoritative snapshot/delta. The same logical
metrics and scale are used for cell width/height, glyph origins, backgrounds,
selection, cursor, underlines, hit testing, and IME candidate bounds.

The wire style projection covers foreground/background/default/indexed/RGB
colors, inverse, bold, dim, italic, underline, undercurl, double/dotted/dashed
underline, strike-through, and hidden glyphs. Static selection is a separate
overlay layer. Cursor shape codes follow the existing wire contract: block,
underline, beam, hollow block, and hidden; unsupported wire shapes are
rejected. Blinking changes only the cursor layer and does not invalidate or
rebuild text rows.

The row cache is invalidated for every rendering input represented by the
current model: cell text and `zero_width` content, foreground/background and
underline colors, attributes, inverse/hidden state, wide/continuation state,
row count, font size, cell geometry, scale factor, and theme. Theme changes
clear the cache key; cursor and selection are overlays. Instrumentation counts
actual row preparation (`rows_rebuilt` and `row_prepare_duration`) separately
from model dirty flags and full GPUI canvas paint (`paint_duration`).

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
before opening the window. All later Unix-socket reads run on the named
`termstead-ipc-client` standard thread. GPUI callbacks send commands through a
bounded channel of 128; daemon updates use a separate bounded channel of 32.
Required commands use blocking backpressure, so text, keys, resize, focus,
paste, acknowledgements, and snapshot requests are not silently discarded.
Only high-rate mouse moves use nonblocking `try_send`; they remain in the same
queue, so a dropped move cannot overtake an ordered press or release. The
worker applies deltas sequentially and waits for a model revision
acknowledgement before requesting the next chain.

The request-based synchronization loop remains pull-based. After an
acknowledged update it requests the next delta chain; it waits up to 250 ms
while awaiting an acknowledgement, and the GPUI pump backs off from a 33 ms
active interval to a 250 ms idle interval. Cursor blinking briefly wakes the
active path but does not prepare text rows. This is bounded polling, not push
deltas, and its residual main-thread wakeups are recorded in the CPU follow-up
below.

The worker uses 500 ms Unix-socket I/O deadlines, receives an explicit
shutdown command, drops the update receiver to unblock a pending update send,
and joins the named thread after the GPUI run. Detach/control-release are
attempted on the normal shutdown path where the daemon connection still
permits them; connection loss reports an error instead of panicking the UI.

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
translated from logical pixels to zero-based terminal coordinates. Negative,
outside, and right/bottom-edge points are ignored; an ignored or disconnected
press rolls back its local held-button bit. Focus transitions use
`FocusChanged`; resize is coalesced for 60 ms. Clipboard copy writes through
GPUI and paste always uses the daemon-authoritative `PasteRequest`, preserving
bracketed-paste semantics.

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

The final native Wayland smoke produced these representative logs (the smoke
binary is the debug build; the release benchmark below supplies resource
measurements):

```text
TERMSTEAD_PAINT rows_rebuilt=24 shaped_runs=24 ... row_prepare_us=20560
TERMSTEAD_PAINT rows_rebuilt=0 shaped_runs=0 ... cursor_only=true
TERMSTEAD_DELTA base=1 new=2 rows_changed=1 cells_changed=40 cursor_changed=true ... model_apply_us=265
TERMSTEAD_PAINT rows_rebuilt=1 shaped_runs=4 ... row_prepare_us=14178
TERMSTEAD_RESIZE columns=113 rows=29 cell_px=8x16
TERMSTEAD_DELTA base=2 new=3 rows_changed=29 cells_changed=3277 ... model_apply_us=590
TERMSTEAD_PAINT rows_rebuilt=29 shaped_runs=34 ... row_prepare_us=39396
TERMSTEAD_DELTA base=3 new=4 rows_changed=1 cells_changed=29 cursor_changed=true ... model_apply_us=405
```

The final continuous-output benchmark repeatedly reported 28 changed rows
and 28 rebuilt rows, rather than rebuilding unrelated rows. The initial 80x24
snapshot rebuilt 24 rows, a single-row update rebuilt one row, and the
authoritative resize to 113x29 rebuilt all 29 rows. Cursor-only paints report
`rows_rebuilt=0`; the nonzero `paint_us` is the broader GPUI canvas repaint,
not text preparation. This distinguishes model dirty tracking, row render-data
rebuild, and GPUI frame repaint.

## Release measurements

Command used for the stable run:

```bash
TERMSTEAD_GUI_SAMPLES=60 TERMSTEAD_GUI_EXIT_AFTER_MS=7000 \
  scripts/termstead-gui-benchmark.sh
```

The harness warmed each process for 0.8 seconds, collected up to 60 samples,
read RSS/PSS from `smaps_rollup`, and computed GUI CPU from the delta of
`utime + stime` in `/proc/<pid>/stat` using `CLK_TCK=100`. `/proc` collection
made the observed sample intervals about 104--109 ms; the actual sample count
was 57--59 per scenario because the bounded process exited. Values below are
medians in KiB and are separate process measurements from the final clean
release run after the review correction.

```text
scenario          GUI RSS/PSS       daemon RSS/PSS     shell RSS/PSS    combined RSS   GUI CPU   ticks  samples interval
idle              73728 / 63894     7476 / 5243        8632 / 4979       89836        1.628%      10       59    104.1 ms
moderate-output   73792 / 63962    15044 / 12807       8612 / 4953       97448        1.623%      10       59    104.4 ms
continuous        75744 / 65920    72864 / 70627       8600 / 4962      157080       29.565%     183       57    108.6 ms
```

The simple idle combined RSS is about 87.7 MiB, above the existing 60 MiB
whole-product target; the GUI-only RSS target is also `MISSED` at about 72.0
MiB. A longer 20.007-second steady-state idle sample on the same clean release
measured 34 raw process ticks, giving `1.699%` CPU. `pidstat -t` attributed
the work to the main `termstead` thread (1.70% average); the
`termstead-ipc-client`, GPUI worker/timer, and other helper threads were 0.00%
at the displayed resolution. The short run's 1.628% idle result and the long
run's 1.699% result both miss the `<=0.5%` target.

The long idle `/proc/<pid>/smaps_rollup` sample recorded the following KiB:

```text
process   RSS    PSS    Pss_Anon  Pss_File  Pss_Shmem  Private_Dirty  Anonymous  Shared_Clean  Shared_Dirty
GUI       73672  63846  10724     53094     28         10728          10724      10644         16
daemon     7480   5243   3812      1431      0          3812           3812       2252          0
shell      8632   4979   4296       920      0          4296           4296       4068          0
```

An additional clean-release `/proc/<pid>/smaps` attribution found release
binary mappings at about 12.1 MiB RSS/PSS, `libLLVM` mappings at about 38.8
MiB RSS and 34.3 MiB PSS, Vulkan/driver mappings at about 8.6 MiB RSS/8.5 MiB
PSS, and the heap mapping at about 3.0 MiB RSS/PSS. Shared-library RSS is not
private application memory, and PSS depends on sharing with other processes;
both views are retained. The sustained-output daemon reached about 71.2 MiB
RSS and 69.0 MiB PSS in the continuous scenario, separate from the GUI and
consistent with the known bounded Alacritty live-scrollback behavior.

The five startup samples in this final benchmark reported process-spawn to
first-canvas-paint times of 119.509 ms median and 124.819 ms p95. The internal
marker median was 96.778 ms. `TERMSTEAD_STARTUP_MS` is emitted after the first
canvas paint has prepared the initial validated snapshot; it is not a
compositor-present timestamp. The warm `<=200 ms` target is `MET` for this
sample set. A controlled cold startup measurement was not performed
(`NOT MEASURED`), so cold-start performance remains an open acceptance gate.

The idle CPU investigation used `strace -f -c` for 15 seconds and observed
5,218 `epoll_pwait` calls and 5,220 `timerfd_settime` calls, identifying the
GPUI/main event loop timer path as the dominant wake source rather than the
IPC worker. `perf stat` was unavailable because this host has
`perf_event_paranoid=4` without CAP_PERFMON. The implementation's known
33 ms active/250 ms idle pump and 250 ms IPC acknowledgement wait are
therefore documented as a follow-up rather than claiming the GPUI framework
alone is causal.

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

The final default-feature debug binary opened a real native Wayland window,
displayed a real daemon-owned shell snapshot, accepted a daemon-authoritative
clipboard probe, processed resize, cursor updates, and localized deltas. The
final `--no-default-features --features x11` debug binary opened through the
available X11/XWayland path and completed the real GPUI clipboard read/write
smoke. Neither smoke automated physical keyboard or mouse interaction.

Status boundaries:

```text
ASCII, daemon snapshot/deltas, resize, cell geometry       PASS
wide/continuation and combining model preservation          PASS (tests + smoke)
Unicode/CJK/box-drawing native shaping                      PARTIAL
font fallback selection                                     PARTIAL
emoji fallback exercise / glyph result                      PARTIAL (fallback ran; zero emoji glyphs)
Powerline/Nerd font seam scoring                            NOT TESTED
styles/cursor/selection code paths                          PARTIAL (source + native paint logs)
100/125/150/200% geometry                                   PASS (deterministic tests)
pixel screenshots/golden visual comparison                  NOT TESTED
physical keyboard                                          NOT TESTED
physical mouse                                             NOT TESTED
external IME composition                                   NOT TESTED (handler tests pass)
Wayland clipboard PasteRequest architecture                 PASS
Wayland real GPUI clipboard read/paste                       DEFERRED (synchronous API unsafe)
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
is not an unconditional `GO`: the GUI RSS and idle CPU targets are missed,
cold startup is `NOT MEASURED`, Wayland clipboard reads are unsafe in this
GPUI version, and Linux fallback order is not controllable
through the public API, the emoji sample produced zero emoji glyphs, and
physical input, external IME, Powerline, and pixel-raster evidence remain
incomplete.

Recommended next task, not implemented here: a narrow acceptance/optimization
pass focused on idle CPU, steady-state memory, an asynchronous Wayland
clipboard strategy, controlled font fallback, emoji/fallback geometry,
physical keyboard and mouse, a real external IME, and pixel-level
box-drawing/Powerline validation. The full Termstead UI remains out of scope.
