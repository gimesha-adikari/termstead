# Termstead GPUI final real-host acceptance

Acceptance date: `2026-09-22`  
Branch: `gpui-final-acceptance`  
Base `main`: `8c4764400b53bbdc9b4a2f7d6d94eeb9ed218c5b`  
GPUI: pinned Termstead GPUI 0.2.2 Blade backend

This is an acceptance record for the existing minimal terminal surface. It
does not approve or implement product-shell UI, tabs, splits, workspaces,
settings, themes, history, or a new renderer/frame-loop architecture.

## Decision

```text
GPUI FINAL ACCEPTANCE: GO WITH RELEASE FOLLOW-UPS
PRODUCT-SHELL DEVELOPMENT: UNBLOCKED
```

The real native Wayland window opened and completed daemon snapshot, resize,
delta, and paint work. The renderer correction is source- and test-verified,
and the live trace no longer has the scattered-glyph spacing signature. The
semantic keyboard/mouse/IME paths are covered by source tests, but a physical
device session and compositor-pixel capture were not available to this task.
Those remain release acceptance follow-ups, not claims of completed physical
or pixel acceptance.

## Host and display

```text
OS:              Ubuntu 26.04.1 LTS
Kernel:          Linux 7.0.0-31-generic x86_64
Desktop:         GNOME Shell 50.1 / Mutter session
Session:         Wayland (WAYLAND_DISPLAY=wayland-0)
X11 peer:        Xwayland DISPLAY=:0, X.Org 24.1.10
Output:          DP-2, LG Electronics 20", 1600x900, scale 1
Logical size:    1600x900
GPU:             Intel UHD Graphics 630, Mesa Intel driver 26.0.8
Also enumerated: llvmpipe (LLVM 21.1.8); no Termstead GPU policy change
Rust:            rustc 1.98.0 (88d9e12ae 2026-08-18)
Keyboard layout: US XKB (gsettings: [('xkb', 'us')])
IME framework:   IBus 1.5.34, active engine xkb:us::eng
```

GNOME exposes `scale-monitor-framebuffer` and `xwayland-native-scaling`, and
the Wayland compositor advertises `wp_fractional_scale_manager_v1`. The active
host scale was 100%; no display setting was changed to force 125%, 150%, or
200% during this acceptance task.

The configured primary font resolved to `/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf`.
Noto Color Emoji is installed. No Powerline/Nerd Font file is installed;
fontconfig falls back to Noto Sans for those family queries.

## Renderer review and real-window evidence

The original defect passed `columns * cell_width` as GPUI `TextRun.force_width`.
In the pinned GPUI source, `shape_line` forwards that value to line layout and
`line_layout.rs` applies it as `glyph_pos * force_width` for each shaped glyph.
The value is therefore a per-glyph advance, not the total run width. A run of
N cells was previously spaced by N cell widths per glyph, producing the
scattered prompt observed before `18ae5ad`.

The final renderer uses one `cell_width` per glyph only when the run has one
scalar per terminal column. Wide-cell and combining runs are excluded from
that forced-width path. No font size, DPI conversion, baseline math, viewport
grid calculation, cursor geometry, dirty-row policy, or fallback policy was
changed by this acceptance task.

The current focused renderer tests pass:

```text
forced_width_is_one_cell_per_glyph_not_the_full_run_width       PASS
combining_and_wide_runs_do_not_force_glyph_index_spacing       PASS
wide_and_combining_cells_are_preserved                         PASS
fractional_scale_edges_are_contiguous                         PASS
viewport_resize_uses_physical_cell_metrics                     PASS
```

The focused `terminal-render` suite is `21 passed, 0 failed`. The live
Wayland `termstead --new` smoke reported:

```text
font_size=14.000
cell_width=8.429 logical px
cell_height=16.100 logical px
baseline=16.198 logical px
scale_factor=1.000
initial grid=80x24, resized grid=113x29, resized cell=8x16 physical px
```

It completed a real daemon snapshot, localized cursor/delta updates, resize,
and full-grid resize repaint. A separate real-terminal fixture exercised
ASCII, light and heavy box drawing, CJK, combining marks, emoji, underline,
double underline, strike-through, inverse, and cursor control. The renderer
trace recorded `69` shaped runs, `10` fallback runs, and `4` emoji glyph flags
after resize. This is geometry/shaping evidence; it is not a pixel-golden
claim.

Before/after evidence is split honestly: the pre-fix real-window observation
was the scattered-glyph prompt described in the acceptance issue and is
explained by the per-glyph `force_width` semantics above. After the fix, the
focused regression test and the live contiguous-grid metrics pass. A fresh
pixel screenshot could not be captured on this host, so the visual after
claim remains `ENVIRONMENT-LIMITED` rather than pixel-perfect.

## Physical keyboard

| Area | Result | Evidence/limitation |
| --- | --- | --- |
| Letters, numbers, symbols, space, Enter, Tab, Backspace, Escape | `NOT TESTED` | No physical-input control/capture surface was available to this task. |
| Arrows, Home, End, Insert, Delete, PageUp, PageDown, F1-F12 | `NOT TESTED` | GPUI semantic mapping is covered by source tests only. |
| Press/repeat/release | `NOT TESTED` | No physical key event stream was collected. |
| Layout-dependent shifted punctuation | `NOT TESTED` | Host layout is US; no physical session was available. |

The `terminal-input` semantic suite passes 13 tests, including named keys,
Unicode, repeat/release, keypad, Kitty event forms, and modifier handling.
That is not substituted for physical keyboard evidence.

## Modifiers and locks

| Area | Result |
| --- | --- |
| Ctrl+C, Ctrl+D, Ctrl+Z, Ctrl+L, Ctrl+A, Ctrl+E, Ctrl+R | `NOT TESTED` physically; semantic/unit coverage `PASS` |
| Alt, Shift+arrow, Ctrl+arrow, Super | `NOT TESTED` physically; semantic/unit coverage `PASS` |
| CapsLock | `PARTIAL` — GPUI exposes Caps Lock state; no physical toggle run |
| NumLock/keypad | `FRAMEWORK LIMITATION` — GPUI 0.2.2 does not expose reliable Num Lock state; keypad semantic tests pass |
| Base-layout alternate key information | `FRAMEWORK LIMITATION` — GPUI does not expose reliable physical/base-layout alternatives |

The host's X11 compatibility query reported Num Lock on and Caps Lock off,
but this is host state, not evidence that Termstead received and encoded a
physical toggle event.

## Kitty keyboard protocol

`terminal-input` has passing exact-byte tests for Kitty disambiguation,
functional keys, event types, lock modifiers, associated text, and release
handling. No installed physical-event fixture or Wayland input-injection
tool was available, so physical press/repeat/release/modifier observation in a
Kitty-protocol application is `NOT TESTED`.

## Physical mouse and terminal mouse modes

| Area | Result | Evidence/limitation |
| --- | --- | --- |
| Left, middle, right click press/release | `NOT TESTED` | No physical pointer session was available. |
| Move, drag, edges, outside-content clicks | `NOT TESTED` | Source tests cover bounds and held-button rollback. |
| Wheel and modifier + wheel/click | `NOT TESTED` | Source/daemon mode tests pass; no physical event capture. |
| Normal/button/any-event/SGR reporting | `NOT TESTED` physically | Daemon and `terminal-input` protocol tests pass; no real vim/nvim/tmux/htop session was driven. |

The existing mouse tests pass, including zero-based-to-wire coordinate
conversion, tracking-mode filtering, disabled reporting, and alternate
scroll. No stale pressed-button state was observed in source tests; physical
confirmation remains a release follow-up.

## External IME

IBus is running and a real installed table engine was available. The engine
was switched from `xkb:us::eng` to `table:cangjie5` and restored to the
original engine successfully. No physical composition was entered because
this session had no physical input-control surface.

| IME case | Result |
| --- | --- |
| Preedit visible and withheld from PTY | `NOT TESTED` |
| Candidate navigation/selection | `NOT TESTED` |
| Exactly-once commit | `NOT TESTED` |
| Cancellation with no PTY bytes | `NOT TESTED` |
| Resize while composing | `NOT TESTED` |
| Cursor movement/candidate bounds | `NOT TESTED` |
| Non-BMP commit | `NOT TESTED` physically; UTF-16 source test `PASS` |

The local IME handler is already covered by source tests for marked text,
UTF-16 ranges, cursor-cell bounds, commit, and cancellation. A real IBus
candidate-window run remains required before release claims.

## Compositor lifecycle

| Scenario | Result |
| --- | --- |
| Native Wayland open, shell snapshot, paint | `PASS` |
| Programmatic rapid resize workload | `PASS` — current run completed with frame metrics and final resize; prior 100-resize evidence remains valid |
| Slow manual resize | `NOT TESTED` |
| Maximize/restore | `NOT TESTED` |
| Minimize/restore | `NOT TESTED` |
| Occlusion/reveal | `NOT TESTED` |
| Workspace switch | `NOT TESTED` |
| Fullscreen enter/leave | `NOT TESTED` |
| GNOME lock/unlock | `NOT TESTED — MANUAL ENVIRONMENT` |
| Display sleep/wake | `NOT TESTED — MANUAL ENVIRONMENT` |

The current rapid-resize run recorded `retry_schedules=0` and
`reschedule_requests=0`. The process exited normally. These are useful
programmatic lifecycle checks but do not replace compositor-manual evidence.

## Visual and scale matrix

| Scene | Result |
| --- | --- |
| ASCII and ordinary shell prompt | `PASS` for real-window model/paint trace; pixel capture pending |
| Light box drawing | `PARTIAL` — exercised in real fixture and renderer paths; no pixels |
| Heavy box drawing | `PARTIAL` — exercised in real fixture and renderer paths; no pixels |
| CJK/wide cells and continuation cells | `PARTIAL` — model/geometry and real shaping trace pass; no pixels |
| Combining marks | `PARTIAL` — model/geometry and real shaping trace pass; no pixels |
| Emoji fallback | `PARTIAL` — fallback and emoji glyph flags observed; color pixels not verified |
| Powerline/Nerd Font | `NOT TESTED — REQUIRED FONT UNAVAILABLE` |
| Underline/double underline/strike-through/inverse | `PARTIAL` — fixture and source paths exercised; no pixels |
| Cursor shapes/blinking | `PARTIAL` — source paths and cursor-only repaint counters pass; no pixel inspection |
| Selection rendering | `DEFERRED` for interaction; static overlay path remains source-covered |

| Real scale | Result |
| --- | --- |
| 100% | `PASS` — active compositor scale 1.0; live metrics use scale 1.0 |
| 125% | `PASS` deterministic geometry only; real compositor `NOT TESTED` |
| 150% | `PASS` deterministic geometry only; real compositor `NOT TESTED` |
| 200% | `PASS` deterministic geometry only; real compositor `NOT TESTED` |

## Pixel capture

The approved capture attempts were made without changing compositor policy:

```text
bundled screenshot helper: unavailable tools (no scrot, gnome-screenshot, or import+xdotool)
GNOME Shell Screenshot D-Bus: AccessDenied — Screenshot is not allowed
xdg-desktop-portal Screenshot: request handle created, no response before the bounded window closed
```

Status: `ENVIRONMENT-LIMITED`. No screenshot or golden comparison is claimed.

## Clipboard sanity

The live Wayland smoke used a foreground `wl-copy` owner with a known text
payload. Termstead's benchmark-only delayed paste path emitted only:

```text
TERMSTEAD_CLIPBOARD paste_action=PasteRequest request_id=1 bytes=27
```

The clipboard body was not logged. This confirms external Wayland text reaches
the existing daemon-authoritative `PasteRequest` path. Prior matching evidence
also records replacement A/B, 100-transfer descriptor/thread stability, and
blocked-read shutdown/resize behavior. Termstead-to-external-app copy remains
`NOT TESTED`; primary selection remains `DEFERRED`.

## Frame and resource sanity

No runtime source changed during this acceptance task, so the existing
five-run filtered campaign remains the controlling resource evidence:

```text
filtered combined RSS: 42,796–43,040 KiB       MET (<=60 MiB)
filtered combined CPU: 0.033–0.100%            MET (<=0.5%)
filtered warm startup: median 81.636 ms, p95 88.691 ms  MET (<=200 ms)
```

A new short default-loader confirmation was intentionally not substituted for
that campaign: it used roughly 1.1 seconds and only two GUI ticks, producing
`1.819%` from coarse tick resolution and default combined RSS `89,628 KiB`.
The default loader RSS miss is already documented by the Vulkan policy gate;
the accepted filtered mode is the stated target configuration.

After the live resize/scene checks, the relevant frame evidence remained:

```text
retry_schedules=0
reschedule_requests=0
cursor-only paints rebuilt 0 text rows
```

## Tests and builds

```text
workspace tests:              119 passed, 0 failed, 0 ignored
workspace serialized tests:   119 passed, 0 failed, 0 ignored
terminal-render:              21 passed, 0 failed
terminal-input:               13 passed, 0 failed
clipboard-reader:              8 passed, 0 failed
```

The exact production clipboard-reader command passed:

```bash
cargo test -p terminal-app --test clipboard_reader \
  --features "wayland clipboard-test-support" \
  -- --nocapture --test-threads=1
```

Release builds passed for Wayland-only, X11-only, and Wayland + X11. The
X11-only live smoke passed after one initial transient XWayland `EAGAIN`
startup failure; three subsequent basic X11 runs and two X11 clipboard runs
passed. No source correction was made for the transient event.

## Limitations and release follow-ups

```text
NOT TESTED:          physical keyboard, physical mouse, Kitty physical fixture,
                     real IME composition, manual compositor lifecycle,
                     Termstead-to-external-app clipboard, pixel capture
ENVIRONMENT-LIMITED: compositor screenshot services and physical input control
FRAMEWORK LIMITATION: reliable NumLock and physical base-layout alternatives
DEFERRED:            primary selection, interactive selection acceptance
NOT TESTED — FONT:   Powerline/Nerd Font visual acceptance
```

No product blocker was observed in the real native-window, renderer geometry,
semantic input, or clipboard sanity evidence. The physical-device, external
IME, compositor-lifecycle, and pixel gaps remain release follow-ups and must
be completed before a release acceptance claim.

## Commands used for this acceptance

```bash
git status --short --branch
git rev-parse HEAD
git rev-parse main
git switch -c gpui-final-acceptance
sed -n '1,350p' docs/gpui-production-viability.md
sed -n '1,447p' docs/gpui-acceptance-optimization.md
sed -n '1,190p' docs/gpui-mitigation-design.md
sed -n '620,940p' docs/gpui-mitigation-design.md
sed -n '1,419p' docs/gpui-frame-loop-mitigation.md
sed -n '1,436p' docs/gpui-vulkan-driver-policy.md
sed -n '1,110p' docs/wayland-clipboard-acceptance.md
wayland-info
vulkaninfo --summary
ibus engine
ibus list-engine
fc-match 'DejaVu Sans Mono'
fc-match 'Noto Color Emoji'
fc-match 'Noto Sans CJK'
fc-match 'Powerline'
fc-match 'Symbols Nerd Font'
TERMSTEAD_RENDER_TRACE=1 target/release/termstead --socket ... --new --exit-after-ms 5000
TERMSTEAD_RENDER_TRACE=1 target/release/termstead --benchmark-static-terminal --benchmark-instrumentation --exit-after-ms 3500
target/release/termctl --socket ... send ... <visual fixture>
TERMSTEAD_RENDER_TRACE=1 target/release/termstead --socket ... --session ... --exit-after-ms 4500
TERMSTEAD_RENDER_TRACE=1 target/release/termstead --socket ... --new \
  --benchmark-clipboard-paste-after-ms 1500 --exit-after-ms 5000
GPUI_FRAME_LOOP_METRICS=1 target/release/termstead --socket ... --new \
  --benchmark-instrumentation --benchmark-rapid-resize \
  --benchmark-measure-after-ms 1000 --exit-after-ms 4000
python3 /home/gimesha/.codex/skills/screenshot/scripts/take_screenshot.py --mode temp --active-window
gdbus call --session --dest org.gnome.Shell \
  --object-path /org/gnome/Shell/Screenshot \
  --method org.gnome.Shell.Screenshot.Screenshot false false /tmp/termstead-desktop-capture/screen.png
cargo test -p terminal-render -- --nocapture
cargo test -p terminal-input -- --nocapture
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo test --workspace -- --test-threads=1
cargo test -p terminal-app --test clipboard_reader --features "wayland clipboard-test-support" -- --nocapture --test-threads=1
cargo build --release
cargo build -p terminal-app --release --no-default-features --features wayland
cargo build -p terminal-app --release --no-default-features --features x11
cargo build -p terminal-app --release --no-default-features --features "wayland x11"
cargo tree -p terminal-app -e normal
cargo tree -p terminal-render -e normal
cargo tree -p terminal-daemon -e normal
cargo tree -p terminal-engine -e normal
cargo tree -p terminal-input -e normal
git diff --check
```

No source or system configuration was modified by these reads. No material
deviations from the acceptance scope were made.
