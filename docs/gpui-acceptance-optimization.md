# Termstead GPUI acceptance and resource optimization gate

Original gate date: 2026-09-18
Independent review date: 2026-09-19
Branch: `gpui-acceptance-optimization`
Starting `main`: `2427baf95e5e976f7d95770f7c5fefb6d64bc8ca`
Host: Linux 7.0.0-31-generic, Ubuntu GNOME on Wayland, six logical CPUs, `CLK_TCK=100`

This report is the bounded Linux acceptance and resource gate for the existing
minimal GPUI terminal surface. It does not expand the product into tabs,
panes, settings, themes, or a new document model. The implementation changes
on this branch are limited to benchmark-only isolation/instrumentation, a
synthetic static acceptance scene, one feature-graph correction, and a
measurement-harness correction described below.

The codebase-memory graph tools were not available in this session. Structural
claims were therefore checked against the actual repository source, Cargo
feature resolution, executable runs, and test output; no graph-based negative
claim is made.

## Gate conclusion

The GPUI terminal path remains functionally viable for narrow continued
development, but this review does not establish a reproducible whole-product
CPU pass. Three corrected normal full-path runs measured GUI CPU of 0.821%,
0.031%, and 0.275% (median 0.275%); the corresponding daemon CPU was 0.061%,
0.031%, and 0.031%, and the shell stayed below one tick. The latest three-run
median is below the 0.5% target, but the maximum is above it and an earlier
valid three-run set measured 1.808%, 1.748%, and 1.731%. The CPU result is
therefore close and variable, not a definitive pass or a control-only failure.

The combined RSS target is still clearly missed: the corrected full-path
median is 92,048 KiB against a 60 MiB ceiling. A matched Intel-only ICD probe
reduced the empty-window GUI from 73,672 KiB RSS / 48,599 KiB PSS to 25,416
KiB RSS / 18,988 KiB PSS, so the memory pressure is classified primarily as a
GPUI/Vulkan-loader/driver floor rather than terminal row state. Wayland
external clipboard reads, physical input, external IME, and compositor-pixel
acceptance remain open.

This review therefore ends in a design-gate hold. The frame-callback wake
behavior and synchronous Wayland clipboard boundary need a separate approved
design task before production readiness, while the narrow terminal surface
may continue to be developed without adding product UI scope.

## Isolation matrix

Every row below used the release binary, a two-second warm-up, and a 30-second
post-warm-up `/proc` sampling interval. CPU is the delta of process `utime +
stime`, not a one-sample instantaneous percentage. This is the original
single-run isolation matrix retained for layer attribution, not the repeated
CPU target decision. The corrected harness now records `utime` and `stime`
separately for the GUI, daemon, and shell.

| row | configuration | elapsed / samples | raw ticks | GUI CPU | GUI RSS / PSS KiB | GUI threads | material counters | result |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| A | Empty GPUI window; no daemon, model, IPC, or app pump | 32.956 s / 115 | 10 -> 48 (38) | 1.153% | 75,356 / 34,583 | 13 | 9 window paints; no terminal paints | measured |
| B | Static 80x24 model; daemon/IPC absent; blink disabled | 32.784 s / 114 | 11 -> 55 (44) | 1.342% | 83,136 / 37,155 | 13 | 24 row rebuilds; 5 terminal paints; no IPC | measured |
| C | Real daemon/shell initial snapshot; sync disabled; blink disabled | 32.907 s / 66 | 11 -> 41 (30) | 0.912% | 77,688 / 32,457 | 14 | 1 snapshot; 24 row rebuilds; 0 IPC deltas | measured |
| D | Real snapshot; sync disabled; cursor timer isolated | 32.515 s / 65 | 9 -> 11 (2) | 0.062% | 77,784 / 32,526 | 14 | 65 cursor-only invalidations; 65 window invalidations; 0 IPC deltas | partial isolation |
| E | Real snapshot; sync enabled; blink disabled | 32.498 s / 65 | 10 -> 12 (2) | 0.062% | 78,064 / 32,812 | 14 | 147 delta requests/responses; 2 deltas; 54 row rebuilds | measured |
| F | Full current app: sync and cursor scheduling enabled | 32.579 s / 65 | 11 -> 13 (2) | 0.061% | 78,104 / 32,857 | 14 | 148 delta requests/responses; 2 deltas; 54 row rebuilds | single-run baseline |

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

### Repeated CPU review runs

The corrected harness used `CLK_TCK=100`, a two-second warm-up, and a
post-warm-up interval of roughly 30 seconds. Each row below is an independent
process/daemon launch. CPU is computed from separate `/proc/<pid>/stat`
`utime` and `stime` deltas; daemon and shell values are included for the full
path. The earlier three normal full-path runs from the pre-correction harness
were 1.808%, 1.748%, and 1.731% GUI CPU with combined ticks only; they remain
corroborating evidence of variance but are not used in the separated-tick
summary.

| case | run | elapsed | GUI utime delta | GUI stime delta | GUI ticks | GUI CPU | daemon CPU | shell CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| empty window | 1 | 32.822 s | 13 | 7 | 20 | 0.609% | 0.000% | 0.000% |
| empty window | 2 | 32.790 s | 3 | 2 | 5 | 0.152% | 0.000% | 0.000% |
| empty window | 3 | 32.889 s | 14 | 10 | 24 | 0.730% | 0.000% | 0.000% |
| full Termstead | 1 | 32.871 s | 16 | 11 | 27 | 0.821% | 0.061% | 0.000% |
| full Termstead | 2 | 32.547 s | 0 | 1 | 1 | 0.031% | 0.031% | 0.000% |
| full Termstead | 3 | 32.729 s | 5 | 4 | 9 | 0.275% | 0.031% | 0.000% |

For the corrected set, empty-window GUI CPU is min 0.152%, median 0.609%,
max 0.730%. Full-path GUI CPU is min 0.031%, median 0.275%, max 0.821%;
full-path GUI plus daemon CPU is 0.882%, 0.061%, and 0.306% in run order
(min 0.061%, median 0.306%, max 0.882%). The full-path result is therefore
`CLOSE`, not a repeatable `PASS`.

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
recorded cursor-only paints without row-cache rebuilds. A fresh instrumented
full-path run recorded 147 request/response pairs over 35.166 seconds (4.180
per second), one snapshot, two deltas, 54 total row rebuilds, and zero cursor
invalidations because the authoritative snapshot did not advertise blinking.
After the initial snapshot and resize work, the idle terminal did not reshape
rows.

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

Renderer status is: idle steady state `PASS` for zero row reshaping after the
initial snapshot/resize; cursor-only update `PASS` with zero row-cache
rebuilds; localized row delta `PASS` with localized rebuild; full
snapshot/resize `PASS` for visible-row rebuild; initial static shaping `PARTIAL`
because warm/cold construction ranged from roughly 7 ms to 130 ms. Earlier
near-full-grid scroll preparation measured approximately 4--10 ms and remains
a future renderer optimization opportunity; no scroll-cache shifting was
implemented in this review.

## CPU, wake, and thread attribution

The full-path target cannot be judged from the old 0.061% single run or from
the empty-window control alone. The corrected repeated set has a full-path
median below 0.5%, but one of three runs is above it; the earlier normal
three-run set was materially higher. The corrected report therefore labels the
target `CLOSE` and the empty control `VARIABLE / INVESTIGATE`, rather than
claiming either a definitive pass or a control-only failure.

A direct 12.297-second empty-window trace recorded:

```text
epoll_pwait       1,415 calls, 97.29% of traced syscall time
timerfd_settime   1,417 calls,  2.71% of traced syscall time
```

The detailed five-second trace attributed 934 `epoll_pwait` and 934
`timerfd_settime` calls to the main `termstead` thread. The async I/O and zbus
helpers made only 16 and 3 calls respectively, with one additional pair from
the timer helper. `pidstat -t` over five one-second intervals attributed the
visible CPU to the GUI main thread; GPUI workers, timer, IPC, async I/O, and
zbus helper threads were 0.00% at the displayed resolution in that probe.
These are mostly blocking waits and timer programming, not evidence that
thousands of `epoll_pwait` calls are CPU-intensive. `perf stat` could not
collect hardware events because this host has `perf_event_paranoid=4` and the
process has no CAP_PERFMON/CAP_SYS_PTRACE/CAP_SYS_ADMIN; this is recorded as an
environment limitation.

Source inspection of the pinned GPUI 0.2.2 Wayland backend explains the wake
shape: a Wayland `wl_callback::Done` calls `window.frame()`, `frame()` submits
another surface frame callback, and the GPUI window callback calls
`complete_frame()` even when the scene is not dirty. This confirms the
framework/window event-loop wake behavior, but it is not proof that every
observed CPU tick is caused only by that loop. The app's own pump and IPC
timers are separately visible in the instrumentation, and the wake finding is
kept separate from the measured CPU target.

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
`libvulkan_lvp.so`, `libvulkan_nouveau.so`, and `libLLVM.so.21.1` during normal
ICD enumeration. `readelf -d` and `ldd` show no `libLLVM` dependency for the
Intel ICD, while `libvulkan_lvp.so` directly needs `libLLVM.so.21.1`. Therefore
the LLVM mapping is an enumeration footprint, not evidence that the terminal
is software-rendering.

A matched five-second post-ready empty-window probe showed the effect with
zero swap in both cases:

| loader environment | selected device | RSS / PSS KiB | relevant mappings |
| --- | --- | ---: | --- |
| default ICD discovery | Intel UHD 630 | 73,672 / 48,599 | Intel ICD, llvmpipe ICD, nouveau ICD, LLVM, loader |
| `VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/intel_icd.json` | Intel UHD 630 | 25,416 / 18,988 | Intel ICD and loader only |

The selected adapter is identical in both probes. The approximately 48 MiB
RSS and 30 MiB PSS reduction is directional evidence that a substantial part
of the GUI memory floor comes from ICD enumeration/driver mappings, not
terminal state or row caching. `ZED_DEVICE_ID=0x3e92` selected the same Intel
device but did not prevent llvmpipe/LLVM mappings; that variable filters the
adapter after Vulkan enumeration. Termstead does not hard-code
`VK_ICD_FILENAMES`, because doing so would be a portability and multi-GPU
policy decision. A launcher/package-level ICD policy or a future Blade
loader-selection hook is the next design task.

Memory miss classification: `MOSTLY GPUI/GPU-LOADER/DRIVER FLOOR`. This does
not waive the product RSS target; the full path remains above 60 MiB combined
RSS.

The three corrected 30-second full-path runs also retained the long-idle
`smaps_rollup` fields. The values below are medians of each process's per-run
sample medians; the combined RSS value is the median of the per-sample
GUI+daemon+shell sums.

| process | RSS KiB | PSS KiB | Private_Clean KiB | Private_Dirty KiB | Anonymous KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| GUI | 76,156 | 48,279 | 31,788 | 10,800 | 10,800 |
| daemon | 7,420 | 5,215 | 1,272 | 3,936 | 3,936 |
| shell | 8,476 | 4,959 | 272 | 4,292 | 4,292 |

Combined RSS median: `92,048 KiB`. PSS and private mappings are reported to
explain the RSS floor; they do not replace the RSS target.

## Feature matrix and GPUI version

The app already pins `gpui = 0.2.2` with `default-features = false`. The gate
found that the local `terminal-render` dependency had accidentally omitted
`default-features = false`, which re-enabled its Wayland default even for a
nominal X11-only app. That declaration is corrected on this branch.

After the correction, Cargo feature graphs and release builds produced:

| app features | graph result | binary size |
| --- | --- | ---: |
| `--no-default-features --features wayland` | GPUI `wayland`; no GPUI `x11` | 24,310,328 bytes |
| `--no-default-features --features x11` | GPUI `x11`; no GPUI `wayland` | 23,747,472 bytes |
| `--no-default-features --features 'wayland x11'` | both explicitly enabled | 26,118,672 bytes |

The corresponding feature graphs contain the expected backend crates: the
Wayland-only graph has `wayland-client` and no `x11rb`, the X11-only graph has
`x11rb` and no `wayland-client`, and the dual graph has both. The Wayland-only,
X11-only, and dual debug binaries each opened a bounded native window. The
Wayland and dual smokes exercised daemon snapshot, resize, delta, and the
bounded clipboard probe; the X11-only smoke completed a real GPUI clipboard
write/read round trip:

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
flag, with 24 rows rebuilt. A warm static run measured 7,203 microseconds of
row preparation and 7,563 microseconds of canvas paint; an earlier colder run
measured approximately 130,226 and 130,612 microseconds respectively. This is
one-time font/renderer construction variance, not steady-state row update
latency. Subsequent cursor-only paints were approximately 45--59
microseconds and rebuilt zero rows.

The `CellWire` scene uses width-2 leads with width-0 continuations for CJK and
emoji and a zero-width combining mark on `e`. Model validation and renderer
tests pass for wide/continuation and combining structures. This establishes
logical geometry and fallback execution, not color-emoji raster quality or
Powerline/Nerd Font visual quality. Emoji shaping/fallback is therefore
`PARTIAL`; color-emoji pixels are `NOT TESTED`. Powerline/Nerd Font visual
acceptance is `NOT TESTED — REQUIRED FONT UNAVAILABLE`. GPUI 0.2.2's Linux
text backend contains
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
path. Status is: X11 clipboard read/write `PASS`; Wayland clipboard write
`PASS` in the bounded native smoke; Wayland external clipboard read
`DEFERRED`; primary selection `NOT TESTED`.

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

Input status is: source/unit key mapping `PASS`; physical keyboard
`NOT TESTED`; physical mouse `NOT TESTED`; Kitty protocol from physical events
`NOT TESTED`; IME handler/source support `PARTIAL`; external IME composition
`NOT TESTED`.

No `wev`, `wtype`, `ydotool`, `evtest`, or `libinput` capture tool was
available, and no physical keyboard/mouse session was run. Physical key,
mouse, Kitty keyboard-protocol, drag, and IME candidate-window acceptance are
therefore **NOT TESTED**, not passed by the source handlers.

The available GNOME Shell screenshot D-Bus method returned `Screenshot is not
allowed`; the installed `spectacle` path is not usable for this GNOME Wayland
session. Compositor-pixel screenshot/golden validation is `NOT TESTED`.

## Quality gates

Passed on this branch:

- `cargo fmt --all -- --check`
- `cargo test --workspace -- --test-threads=1`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `bash -n scripts/termstead-gpui-acceptance.sh`
- `cargo clean && cargo build --release`
- release builds for Wayland-only, X11-only, dual, and the default Wayland app/daemon/CLI set
- the native Wayland GUI smoke with daemon snapshot, resize, delta, and bounded clipboard probe
- the X11-only native GUI smoke with clipboard read/write
- the 30-second six-row acceptance matrix and corrected repeated CPU pairs
- the matched Intel-only ICD comparison with loader logs and process mappings

The workspace suite passed with 106 tests, 0 failures, and 0 ignored tests on
the final default-parallel rerun (the serialized rerun also passed). Two
earlier default-parallel attempts exposed different timing-sensitive existing
daemon integration failures; each failed test passed in an isolated targeted
rerun. No daemon/backend source changed in this review, so the intermittent
failures are recorded as a host-concurrency limitation rather than silently
converted into a pass. The `perf` restriction and compositor screenshot denial
are also host limits.

## Target table

| target | status | evidence |
| --- | --- | --- |
| Full-path idle CPU `<=0.5%` | `CLOSE` | corrected three-run GUI-plus-daemon median 0.306%, range 0.061%--0.882%; earlier normal runs were higher |
| Combined RSS `<=60 MiB` | `MISSED` | corrected full-path median 92,048 KiB RSS |
| Warm startup `<=200 ms` | `MET` | release full-path `TERMSTEAD_STARTUP_MS` values 95.603, 114.191, 148.795, and 152.713 ms |
| Cold-ish startup `<=400 ms` | `NOT MEASURED` | no cold-cache/process-start protocol was run |

The warm-start marker covers the synchronous daemon handshake, initial
snapshot, window creation, and first terminal paint for these bounded runs. It
is not a compositor-pixel or cold-start measurement.

## Issues found during review

1. **Measurement symptom:** the original acceptance script reported only the
   combined GUI `utime + stime` tick field and did not report daemon or shell
   CPU. **Root cause:** the sampler schema had no separate process-stat fields
   for user/system time or child-process totals. **Fix:** the review added
   separate GUI, daemon, and shell `utime`/`stime` deltas, while preserving raw
   elapsed time and smaps medians; disappearing GUI stat files now terminate
   sampling instead of becoming a false zero, while child stats default safely
   to zero. **Regression evidence:** parser/race smokes produced valid fields,
   followed by three independent 30-second pairs using the corrected schema.
2. **Documentation symptom:** the prior report described one low full-path CPU
   result as stable while also discussing higher control measurements. **Root
   cause:** it did not include repeated normal-startup runs. **Fix:** the report
   now separates the full path, empty control, wake behavior, and repeated
   min/median/max CPU evidence; no product code was changed.

## Changes on this branch

1. Added hidden benchmark modes for empty GPUI, static 80x24, and real daemon
   scenarios, with counters for model updates, row cache work, cursor-only
   invalidations, window paints, IPC, and pump wakes.
2. Added `scripts/termstead-gpui-acceptance.sh` for reproducible long CPU,
   separate user/system tick, daemon/shell CPU, thread, and `smaps_rollup`
   measurements.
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
PARTIAL results above: CPU target closure, external Wayland clipboard read,
primary selection, physical keyboard/mouse, real IME composition,
Powerline/Nerd Font scoring, color-emoji pixels, compositor screenshots,
cold-start/input-to-frame latency, and a final portable GPU-loader policy.
