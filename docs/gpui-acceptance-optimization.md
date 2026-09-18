# Termstead GPUI acceptance and resource optimization gate

Date: 2026-09-18
Branch: `gpui-acceptance-optimization`
Starting `main`: `2427baf95e5e976f7d95770f7c5fefb6d64bc8ca`
Host: Linux 7.0.0-31-generic, Ubuntu GNOME on Wayland, six logical CPUs, `CLK_TCK=100`

This report is the bounded Linux acceptance and resource gate for the existing
minimal GPUI terminal surface. It does not expand the product into tabs,
panes, settings, themes, or a new document model. The implementation changes
on this branch are limited to benchmark-only isolation/instrumentation, a
synthetic static acceptance scene, and one feature-graph correction described
below.

The codebase-memory graph tools were not available in this session. Structural
claims were therefore checked against the actual repository source, Cargo
feature resolution, executable runs, and test output; no graph-based negative
claim is made.

## Gate conclusion

The GPUI terminal path is viable for continued narrow development on this
host. The 30-second full path is stable, uses the intended hardware Vulkan
device, applies snapshots and deltas without rebuilding unrelated rows, and
keeps IPC off the GPUI event thread. It is not production-ready yet because
the established resource floors are missed and several hard acceptance gates
remain untested or intentionally deferred.

The main resource finding is not a Termstead delta loop spinning at high CPU.
The no-sync/no-blink control removes the application synchronization work, and
the empty-window trace still shows the GPUI/Wayland event-loop timer path
waking repeatedly. The application pump itself is bounded at 250 ms when
idle, while the full path makes about 4.2 pull requests per second during this
bounded daemon workload.

## Isolation matrix

Every row below used the release binary, a two-second warm-up, and a 30-second
post-warm-up `/proc` sampling interval. CPU is the delta of process `utime +
stime`, not a one-sample instantaneous percentage. The raw sample elapsed
interval and raw ticks are retained so the low values are auditable.

| row | configuration | elapsed / samples | raw ticks | GUI CPU | GUI RSS / PSS KiB | GUI threads | material counters | result |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| A | Empty GPUI window; no daemon, model, IPC, or app pump | 32.956 s / 115 | 10 -> 48 (38) | 1.153% | 75,356 / 34,583 | 13 | 9 window paints; no terminal paints | measured |
| B | Static 80x24 model; daemon/IPC absent; blink disabled | 32.784 s / 114 | 11 -> 55 (44) | 1.342% | 83,136 / 37,155 | 13 | 24 row rebuilds; 5 terminal paints; no IPC | measured |
| C | Real daemon/shell initial snapshot; sync disabled; blink disabled | 32.907 s / 66 | 11 -> 41 (30) | 0.912% | 77,688 / 32,457 | 14 | 1 snapshot; 24 row rebuilds; 0 IPC deltas | measured |
| D | Real snapshot; sync disabled; cursor timer isolated | 32.515 s / 65 | 9 -> 11 (2) | 0.062% | 77,784 / 32,526 | 14 | 65 cursor-only invalidations; 65 window invalidations; 0 IPC deltas | partial isolation |
| E | Real snapshot; sync enabled; blink disabled | 32.498 s / 65 | 10 -> 12 (2) | 0.062% | 78,064 / 32,812 | 14 | 147 delta requests/responses; 2 deltas; 54 row rebuilds | measured |
| F | Full current app: sync and cursor scheduling enabled | 32.579 s / 65 | 11 -> 13 (2) | 0.061% | 78,104 / 32,857 | 14 | 148 delta requests/responses; 2 deltas; 54 row rebuilds | measured |

Rows C, E, and F had the real daemon and one shell child. Their median
combined RSS values were respectively 93,704 KiB, 92,800 KiB, and 94,112
KiB. Daemon thread count was 5 and shell thread count was 1. The complete raw
sampler also recorded `Private_Clean`, `Private_Dirty`, `Anonymous`,
`Shared_Clean`, `Shared_Dirty`, and `Swap` from `smaps_rollup`; the final
default run reported zero swap for these matrix rows.

The cursor-only row has an explicit log marker:

```text
TERMSTEAD_BENCHMARK_CURSOR_OVERRIDE blinking=true
TERMSTEAD_INITIAL_CURSOR ... blinking=true
TERMSTEAD_BENCHMARK_METRICS ... cursor_only_invalidations=65 ... ipc_delta_requests=0 ...
```

This override isolates the actual Termstead cursor timer and repaint path. It
is not a physical-shell or physical-device blinking acceptance result. The
unmodified real shell snapshot in rows C, E, and F reported `blinking=false`.

## Instrumentation findings

The benchmark-only counters distinguish the layers that can otherwise be
confused:

- `snapshot_applications` and `delta_applications` count model mutation.
- `row_cache_rebuilds` counts text-row preparation, not just model dirtiness.
- `terminal_canvas_paints` counts the terminal canvas paint callback.
- `window_invalidations` counts `cx.notify()` requests.
- `cursor_only_invalidations` proves that the cursor path does not dirty text rows.
- `ipc_delta_requests`, `ipc_delta_responses`, and `ipc_ui_notifications` count the pull loop and GPUI-side delivery.
- `ui_pump_wakes` counts the app's 33 ms active / 250 ms idle pump.

The no-sync/no-blink row recorded no IPC activity. The cursor isolation row
recorded cursor-only paints without row-cache rebuilds. The sync-only and full
rows both recorded two applied deltas and about 4.2 IPC pull cycles per
second, while the full row added no cursor work because the authoritative
snapshot did not advertise blinking.

The native Wayland smoke also observed the real daemon path:

```text
TERMSTEAD_PAINT rows_rebuilt=24 ...
TERMSTEAD_DELTA base=1 new=2 rows_changed=1 ...
TERMSTEAD_RESIZE columns=113 rows=29 cell_px=8x16
TERMSTEAD_DELTA base=3 new=4 rows_changed=1 ...
```

The focused renderer/model tests prove that a cursor-only delta rebuilds zero
text rows, a localized row delta rebuilds one row, and a full snapshot/resize
rebuilds the visible rows. This is source and test evidence, not a claim that
all physical scroll gestures have been accepted.

## CPU, wake, and thread attribution

The final matrix is below the previously recorded roughly 1.7% steady idle
observation, but it is above the existing `<=0.5%` product target when the
host's active compositor/GPU conditions produce the higher measurements.
The first corrected long matrix had an empty-window result of 0.304% and the
final clean run had 1.153%; this variance is why the raw ticks and elapsed
interval are retained and why the framework wake source is not inferred from
one CPU percentage.

A direct 12.297-second empty-window trace recorded:

```text
epoll_pwait       1,415 calls, 97.29% of traced syscall time
timerfd_settime   1,417 calls,  2.71% of traced syscall time
```

`pidstat -t` over five one-second intervals attributed the visible CPU to the
GUI main thread. GPUI worker, timer, IPC, async I/O, and zbus helper threads
were 0.00% at the displayed resolution in that probe. `perf stat` could not
collect hardware events because this host has `perf_event_paranoid=4` and the
process has no CAP_PERFMON/CAP_SYS_PTRACE/CAP_SYS_ADMIN; this is recorded as an
environment limitation.

Source inspection of the pinned GPUI 0.2.2 Wayland backend explains the wake
shape: a Wayland `wl_callback::Done` calls `window.frame()`, `frame()` submits
another surface frame callback, and the GPUI window callback completes the
frame even when the scene is not dirty. This is evidence of a framework/window
event-loop floor, not proof that every observed CPU tick is caused only by
that loop. The app's own pump and IPC timers are separately visible in the
instrumentation.

## Memory and Vulkan attribution

The selected Vulkan device is hardware:

```text
GPU0: Intel(R) UHD Graphics 630 (CFL GT2)
      deviceType = integrated GPU
      driverName = Intel open-source Mesa driver
GPU1: llvmpipe (LLVM 21.1.8, 256 bits)
      deviceType = CPU
```

The loader explicitly logged that it used
`/usr/lib/x86_64-linux-gnu/libvulkan_intel.so`. The process still mapped
`libvulkan_lvp.so` and `libLLVM.so.21.1` during normal ICD enumeration. The
Intel ICD has no `libLLVM` `NEEDED` entry; the llvmpipe ICD does. Therefore the
LLVM mapping is an enumeration footprint, not evidence that the terminal is
software-rendering.

A matched post-ready empty-window probe showed the effect:

| loader environment | selected device | RSS / PSS KiB | relevant mappings |
| --- | --- | ---: | --- |
| default ICD discovery | Intel UHD 630 | 71,164 / 32,161 | Intel ICD, llvmpipe ICD, LLVM, loader |
| `VK_ICD_FILENAMES=intel_icd.json` | Intel UHD 630 | 21,680 / 16,363 | Intel ICD and loader only |

The host had 9,872 KiB of swap in that short matched probe, so the comparison
is directional rather than a clean product floor. `ZED_DEVICE_ID=0x3e92`
selected the same Intel device but did not prevent llvmpipe/LLVM mappings;
that variable filters the adapter after Vulkan enumeration. Termstead does
not hard-code `VK_ICD_FILENAMES`, because doing so would be a portability and
multi-GPU policy decision. A launcher/package-level ICD policy or a future
Blade loader-selection hook is the next design task.

## Feature matrix and GPUI version

The app already pins `gpui = 0.2.2` with `default-features = false`. The gate
found that the local `terminal-render` dependency had accidentally omitted
`default-features = false`, which re-enabled its Wayland default even for a
nominal X11-only app. That declaration is corrected on this branch.

After the correction, Cargo graph checks and release builds produced:

| app features | graph result | binary size |
| --- | --- | ---: |
| `--no-default-features --features wayland` | Wayland only | 24,310,328 bytes |
| `--no-default-features --features x11` | X11 only | 23,747,472 bytes |
| `--no-default-features --features 'wayland x11'` | dual backend | 26,118,928 bytes |

The Wayland-only, X11-only, and dual binaries all opened a bounded empty
window under their corresponding available display path. The X11-only debug
smoke completed a real GPUI clipboard write/read round trip:

```text
read_back=Some("termstead clipboard viability")
```

The currently published crates.io/docs.rs package remains GPUI `0.2.2`, with
the expected `wayland`, `x11`, and Blade/font features documented in the
[GPUI 0.2.2 feature listing](https://docs.rs/crate/gpui/0.2.2/features).
The upstream Zed repository's current GPUI package also declares version
`0.2.2`, but its `main` branch has materially different workspace/platform
feature wiring; see the [upstream GPUI Cargo manifest](https://github.com/zed-industries/zed/blob/main/crates/gpui/Cargo.toml).
No upstream migration is attempted in this gate.

## Fonts, fallback, emoji, and geometry

Fontconfig on the host resolved:

```text
primary       DejaVu Sans Mono  -> /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf
emoji         Noto Color Emoji -> /usr/share/fonts/truetype/noto/NotoColorEmoji.ttf
symbols       Noto Sans Symbols2 -> /usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf
CJK           Noto Sans CJK SC -> /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc
```

There is a JetBrains Mono installation, but no Powerline or Nerd Font family:
`fc-match` falls back to Noto Sans for `Powerline`, `Symbols Nerd Font`, and
`JetBrainsMono Nerd Font`.

The static benchmark scene contains ASCII, CJK wide cells, emoji wide cells,
combining acute, box drawing, symbols, and Powerline private-use code points.
The renderer trace recorded 33 shaped runs, 6 fallback runs, and 1 emoji glyph
flag, with 24 rows rebuilt. The first shaping pass measured approximately
13,139 microseconds of row preparation and 13,492 microseconds of canvas
paint in the final long run; subsequent cursor-only paints were approximately
46 microseconds and rebuilt zero rows.

The `CellWire` scene uses width-2 leads with width-0 continuations for CJK and
emoji and a zero-width combining mark on `e`. Model validation and renderer
tests pass for wide/continuation and combining structures. This establishes
logical geometry and fallback execution, not color-emoji raster quality or
Powerline/Nerd Font visual quality. GPUI 0.2.2's Linux text backend contains
an explicit TODO around configurable fallback ordering and uses the system
script fallback database; the ordered fallback list in the renderer is not a
portable deterministic face-selection guarantee.

## Clipboard safety

The pinned GPUI Wayland implementation writes an external offer to a pipe,
flushes the Wayland connection, and synchronously drains the read end. The
read is performed through the same GPUI/Wayland event-loop state. An unresolved
external offer can therefore block the GPUI event thread. Termstead's Wayland
paste action refuses that read and its bounded probe records:

```text
read_back=NOT_ATTEMPTED_WAYLAND_GPUI_0_2_2
paste_path=KNOWN_TEST_TEXT
```

The known payload still goes through the authoritative daemon `PasteRequest`
path. X11 read/write passed in the real native smoke. GPUI exposes primary
selection read/write methods on both paths, but primary selection was not
exercised.

The safe follow-up is design-only first: either an upstream asynchronous GPUI
clipboard API, or a separately owned Wayland clipboard/event-loop adapter with
bounded cancellation and explicit lifetime/seat/offer ownership. A simple
thread around the current synchronous GPUI call is not accepted as a fix until
Wayland connection ownership and event dispatch are proven safe.

## Input, IME, mouse, and pixel boundaries

Source and unit evidence is positive for semantic key encoding, modifiers,
repeat/release, mouse coordinate mapping, wheel translation, bounded command
queues, UTF-16 ranges, marked/preedit text, cursor-cell IME bounds, wide-cell
geometry, and scale-aware edge math. The actual host had `ibus-daemon` active,
but the selected engine and GNOME input source were only `xkb:us::eng` / US
XKB. No external IME composition was performed.

No `wev`, `wtype`, `ydotool`, `evtest`, or `libinput` capture tool was
available, and no physical keyboard/mouse session was run. Physical key,
mouse, Kitty keyboard-protocol, drag, and IME candidate-window acceptance are
therefore **NOT TESTED**, not passed by the source handlers.

The available GNOME Shell screenshot D-Bus method returned `Screenshot is not
allowed`; the installed `spectacle` path is not usable for this GNOME Wayland
session. No compositor-pixel screenshot or golden-image comparison is claimed.

## Quality gates

Passed on this branch:

- `cargo fmt --all -- --check`
- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- release builds for Wayland-only, X11-only, dual, and the default Wayland app/daemon/CLI set
- the native Wayland GUI smoke with daemon snapshot, resize, delta, and bounded clipboard probe
- the X11-only native GUI smoke with clipboard read/write
- the 30-second six-row acceptance matrix and the 20-second Intel-ICD comparison matrix

The existing repository's unit/integration suite passed without a test
environment exemption. The `perf` restriction and compositor screenshot
denial are host limits, not silently converted into passes.

## Changes on this branch

1. Added hidden benchmark modes for empty GPUI, static 80x24, and real daemon
   scenarios, with counters for model updates, row cache work, cursor-only
   invalidations, window paints, IPC, and pump wakes.
2. Added `scripts/termstead-gpui-acceptance.sh` for reproducible long CPU,
   raw-tick, thread, and `smaps_rollup` measurements.
3. Added the synthetic fallback/emoji/geometry scene and explicit cursor-timer
   isolation marker. These are test-only controls and do not alter normal
   startup behavior.
4. Corrected `terminal-app`'s `terminal-render` dependency to disable its
   default Wayland feature so the X11-only feature build is genuinely X11-only.
5. Made no production timer, clipboard, renderer, GPU-loader, or UI-scope
   optimization without a causal proof and a separate design decision.

## Recommended next task

The next task should be a design-only mitigation gate, with no implementation
until approved: compare an upstream/locally patched GPUI frame-callback policy,
define a portable ICD-selection policy that preserves multi-GPU behavior, and
design an asynchronous Wayland clipboard boundary. That task should also
reserve a real physical keyboard/mouse/IME and compositor-pixel acceptance
session before any production decision.

Outstanding gates are intentionally kept separate from the measured PASS and
PARTIAL results above: CPU/resource target closure, external Wayland clipboard
read, primary selection, physical keyboard/mouse, real IME composition,
Powerline/Nerd Font scoring, color-emoji pixels, compositor screenshots,
cold-start/input-to-frame latency, and a final portable GPU-loader policy.
