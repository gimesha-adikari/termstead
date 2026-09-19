# Termstead GPUI Wayland frame-loop mitigation

Review date: 2026-09-19

This document records the implementation and acceptance review of the first
approved GPUI mitigation. It covers only a demand-driven Wayland frame loop
for the pinned GPUI 0.2.2 Blade backend. Vulkan loader policy, Wayland
clipboard reads, renderer redesign, and product UI remain outside this gate.

## Decision

```text
FRAME-LOOP MITIGATION: PASS WITH FOLLOW-UPS
```

The measured full Termstead path is below the whole-product idle CPU target,
the idle renderer does not continuously rebuild rows, and the Wayland loop
parks without a retry/reschedule stream in the measured idle windows. The
remaining compositor-state, physical-input, pixel, and clipboard acceptance
items are explicit follow-ups. The broader product decision is not silently
upgraded: the RSS target remains missed and the product still has separate
Wayland clipboard and physical/compositor gates.

## Scope and provenance

Review started from:

```text
main:                     be0154e740240c689266233b5559023046dec91b
gpui-frame-loop-backport: 6b3d4562baa8f51b5dc403d072f7f0577cd81f4d
```

The GPUI patch is a Cargo workspace `[patch.crates-io]` replacement containing
the published `gpui` 0.2.2 package. The package provenance is:

```text
source commit: 69e2130295c2649963eb639fc70b4f2ee8ea1624
crates.io checksum: 979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707
```

The vendor audit compared the package with the local Cargo registry copy. The
only semantic GPUI source differences are:

```text
src/app/async_context.rs
src/app.rs
src/platform.rs
src/platform/linux/wayland/client.rs
src/platform/linux/wayland/window.rs
src/window.rs
```

The complete directory is required by Cargo's local patch mechanism; it does
not mean the whole crate was independently rewritten. The platform/mac shader
is byte-for-byte equal to the registry source after review cleanup. No
`gpui_linux` split, WGPU renderer, Vulkan selection, clipboard, or input
policy was imported.

GPUI remains isolated to `terminal-app` and `terminal-render`. The daemon,
engine, input, IPC, and core crates have no normal GPUI dependency. The hidden
benchmark switches and counters are test-only instrumentation and normal
startup does not enable them.

## Backport behavior

The published Blade/Wayland path requested a frame from the Wayland callback
path and continued to submit frame work without a demand-driven parked state.
The backport adds the narrow platform hook and preserves the existing Blade
renderer and window ownership model:

- `PlatformWindow::schedule_frame` is a no-op by default. `AsyncApp::refresh`,
  effect flushing, and `Window::on_next_frame` use it to wake a platform that
  may be parked.
- Wayland owns one calloop `Ping` source. A request made while parked changes
  the state to `Scheduled` and pings the event loop; the ping dispatches only
  windows that are actually scheduled.
- A presented frame registers one `wl_surface.frame` callback. The callback
  object identity is checked before it clears the pending callback, so stale or
  duplicate events cannot advance a different frame lifecycle.
- Work requested while a frame is active is coalesced as
  `RescheduleRequested`. A paced `16,667 microsecond` retry timer handles the
  one required follow-up instead of immediate recursive re-entry.
- Window destruction changes the loop to terminal `Closed`, clears pending
  callback state, and ignores later wake, retry, and callback events.
- Configure, resize, decoration, background, and other real redraw causes
  call the same demand hook. The initial configure performs the first frame;
  later configure events request a redraw.

The state set is:

```text
Unconfigured -> Ticking -> AwaitingCallback -> Ticking
                         \-> Parked -> Scheduled -> Ticking
Ticking + new work -> RescheduleRequested -> RetryScheduled -> Ticking
any state on close -> Closed
```

`AwaitingCallback` is held until the matching Wayland callback arrives. A
window with no redraw, no pending presentation retry, and no callback work
parks. This is a small adaptation of the approved upstream scheduling idea;
it is not a wholesale current-main platform migration.

The approved policy remains:

```text
FRAME POLICY: BACKPORT
FRAME FALLBACK: WAIT
```

Rollback is the root `[patch.crates-io]` removal plus removal of the vendored
directory and lockfile regeneration against published GPUI 0.2.2. The
backport is intentionally isolated in the platform/window/app files and is a
candidate for a small upstreamable patch. A future upstream import must be
revalidated against the Blade-to-WGPU and Linux-platform churn rather than
being substituted by a version-number match.

## Measurement methodology

Release binaries were measured in the same Linux GNOME Wayland session with
`CLK_TCK=100`. Each key case used five independent runs, a two-second warm-up,
and a thirty-second post-warm-up measurement window. The harness retained
first/last `/proc/<pid>/stat` values, separate user/system ticks, elapsed
time, thread count, daemon process ticks, shell ticks when present, and
`smaps_rollup` samples. Benchmark counters and GPUI frame counters use the
same post-warm-up boundary.

For a zero tick delta the harness reports a bound rather than pretending that
zero is infinitely precise:

```text
resolution = 100 / (CLK_TCK * elapsed_seconds)
```

At roughly thirty seconds this host's bound is `0.033%`. Summary medians
treat a zero delta as zero while retaining the bound in each run's record.

The empty GPUI window is a control for framework behavior. It is not the
product CPU result. The product decision uses the full Termstead GUI plus
daemon path and retains the empty control to expose framework variability.

## CPU evidence

### Empty GPUI control

```text
target: empty GPUI window
window: 30 seconds after 2 second warm-up
```

| run | elapsed | GUI utime | GUI stime | GUI ticks | GUI CPU | daemon CPU | shell CPU |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 30.271 s | 0 | 0 | 0 | below measurement resolution (`<0.033%`) | `<0.033%` | `<0.033%` |
| 2 | 30.296 s | 0 | 0 | 0 | below measurement resolution (`<0.033%`) | `<0.033%` | `<0.033%` |
| 3 | 30.424 s | 2 | 1 | 3 | `0.099%` | `<0.033%` | `<0.033%` |
| 4 | 30.363 s | 0 | 0 | 0 | below measurement resolution (`<0.033%`) | `<0.033%` | `<0.033%` |
| 5 | 30.306 s | 0 | 0 | 0 | below measurement resolution (`<0.033%`) | `<0.033%` | `<0.033%` |

Treating zero deltas as zero, the empty-control GUI CPU is median `0.000%`,
minimum `0.000%`, maximum `0.099%`. The control's frame activity is variable:
post-window draws were `1`, `3`, `66`, `1`, and `1`, but all five runs had
`retry_schedules=0` and `reschedule_requests=0`. The higher draw-count run is
consistent with the existing short post-input/activation presentation grace;
it is not evidence of a permanent retry loop. An unpatched five-run control
on the same host measured `1.519%` to `1.709%` GUI CPU, median `1.524%`.

### Full Termstead path

This case includes the real terminal snapshot, daemon, IPC polling, cursor
and synchronization paths, and one idle shell. The combined result is the
sum of the measured GUI, daemon, and shell raw ticks; shell deltas were below
resolution in all five runs.

| run | elapsed | GUI utime/stime/ticks | GUI CPU | daemon utime/stime/ticks | daemon CPU | shell CPU | combined CPU |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 30.377 s | 1 / 1 / 2 | `0.066%` | 1 / 0 / 1 | `0.033%` | `<0.033%` | `0.099%` |
| 2 | 29.886 s | 2 / 1 / 3 | `0.100%` | 2 / 0 / 2 | `0.067%` | `<0.033%` | `0.167%` |
| 3 | 30.380 s | 1 / 1 / 2 | `0.066%` | 1 / 0 / 1 | `0.033%` | `<0.033%` | `0.099%` |
| 4 | 30.309 s | 0 / 1 / 1 | `0.033%` | 2 / 0 / 2 | `0.066%` | `<0.033%` | `0.099%` |
| 5 | 30.342 s | 1 / 1 / 2 | `0.066%` | 1 / 0 / 1 | `0.033%` | `<0.033%` | `0.099%` |

The full-path GUI CPU is median `0.066%`, minimum `0.033%`, maximum
`0.100%`. Daemon CPU is median `0.033%`, minimum `0.033%`, maximum `0.067%`.
Combined product CPU is median `0.099%`, minimum `0.099%`, maximum `0.167%`.

```text
Termstead full-path idle CPU <= 0.5%: MET on these five measured runs
GPUI empty-window control: VARIABLE, but no measured retry/reschedule loop
Wayland frame-callback wake behavior: CONFIRMED and demand-driven after patch
```

This corrects the earlier classification error: an isolated, noisy GPUI
control cannot turn a measured full product result into a CPU miss.

## Frame-loop and renderer counters

The five full-path post-window GPUI metric snapshots were:

| run | frame requests | callbacks armed/fired | retries | reschedules | parks | parked wakes | draws |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2 | 1 / 1 | 0 | 0 | 1 | 1 | 1 |
| 2 | 30 | 29 / 29 | 0 | 0 | 1 | 1 | 29 |
| 3 | 0 | 0 / 0 | 0 | 0 | 0 | 0 | 0 |
| 4 | 0 | 0 / 0 | 0 | 0 | 0 | 0 | 0 |
| 5 | 0 | 0 / 0 | 0 | 0 | 0 | 0 | 0 |

The first two runs include post-activation/cursor activity; the last three
are fully quiet after the measurement boundary. The important idle result is
zero retry and reschedule activity and zero row rebuilding.

The corresponding full-path application counters were:

| run | canvas paints | model updates | row rebuilds | IPC requests/responses | UI wakes |
|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 0 | 0 | 122 / 122 (`4.000/s`) | 122 |
| 2 | 2 | 0 | 0 | 122 / 122 (`3.999/s`) | 122 |
| 3 | 0 | 0 | 0 | 122 / 122 (`4.000/s`) | 122 |
| 4 | 0 | 0 | 0 | 122 / 122 (`4.000/s`) | 122 |
| 5 | 0 | 0 | 0 | 122 / 122 (`4.000/s`) | 122 |

The four-per-second pull synchronization is measurable as wake activity but
does not materially move the full-path CPU result above the target. It is
therefore recorded, not redesigned in this mitigation.

Focused secondary checks produced:

- static terminal: one initial 24-row rebuild; the fallback-rich cold shaping
  sample took `99.614 ms` on this run. Earlier comparable samples ranged from
  roughly `28.8 ms`; this is one-time scene construction, not steady-state
  row update latency.
- cursor-only: `10` canvas paints, `10` cursor-only invalidations, and `0`
  row-cache rebuilds in the short probe.
- sync-only and no-sync/no-blink: no post-window row rebuilds; polling remained
  approximately `3.999/s` when enabled.
- rapid resize: exactly `100` programmatic resize calls, with the final
  requested `720x373` bounds observed as the actual window bounds. The metric
  line is labelled `real-terminal-rapid-resize`, not full idle mode.
- continuous PTY output: `1,023` model/delta applications, `237` paints, and
  `6,636` row rebuilds, approximately 28 rebuilt rows per paint. There were
  `0` retry schedules and `0` reschedule requests.
- delayed localized output: two model/delta applications and two row
  rebuilds; the remaining prompt/cursor activity did not rebuild unrelated
  rows.
- close stress: three empty and three full short runs exited cleanly with no
  callback-after-close crash.

These checks preserve the renderer invariants: cursor-only changes do not
rebuild rows, localized changes rebuild only affected rows, and snapshot/
resize changes rebuild visible rows as needed. The frame-loop patch does not
change production renderer semantics.

## Syscall interpretation

A comparable five-second direct empty-window trace recorded:

| case | `epoll_pwait` | `timerfd_settime` |
|---|---:|---:|
| published/unpatched | 478 | 480 |
| patched | 147 | 149 |

The calls were made by the GPUI/Wayland event-loop activity observed in the
trace, and the patched run emitted no terminal paint work after its measured
idle boundary. `epoll_pwait` is a blocking wait; its call count is not a CPU
consumption metric. The trace therefore supports the wake/lifecycle finding
but does not, by itself, prove CPU cost or cause every process tick.

## Memory and GPU controls

Five long-idle full-path samples produced these per-process medians from
`/proc/<pid>/smaps_rollup`:

| process | RSS KiB | PSS KiB | Private_Clean KiB | Private_Dirty KiB | Anonymous KiB | Shared_Clean KiB | Shared_Dirty KiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| GUI | 75,668 | 69,737 | 58,400 | 10,744 | 10,744 | 6,480 | 20 |
| daemon | 7,448 | 5,243 | 1,296 | 3,936 | 3,936 | 2,216 | 0 |
| shell | 8,576 | 4,719 | 8 | 4,296 | 4,296 | 4,272 | 0 |

Combined RSS per run was `91,560`, `91,652`, `91,708`, `91,744`, and
`91,776 KiB`; median `91,708 KiB` (`~89.6 MiB`). Combined PSS was
approximately `79,751 KiB`. PSS explains sharing but does not replace the
unchanged `GUI + daemon + one idle shell <= 60 MiB RSS` target.

```text
RESOURCE MEMORY MISS: MOSTLY GPUI/GPU-LOADER/DRIVER FLOOR
```

The directional loader control used the same empty application mode,
warm-up, terminal workload, and selected adapter:

| loader discovery | RSS kB | PSS kB | Private_Clean kB | Private_Dirty kB | Anonymous kB |
|---|---:|---:|---:|---:|---:|
| system default | 74,212 | 68,724 | 58,404 | 9,916 | 9,916 |
| Intel-only control | 26,684 | 21,508 | 15,536 | 5,688 | 5,688 |

`vulkaninfo` and the application logs selected `Intel(R) UHD Graphics 630`
through the Intel Mesa Vulkan driver. The default loader also mapped the
software and other ICD libraries while enumerating manifests; `/proc/<pid>/maps`
showed `libvulkan_lvp.so` and `libLLVM.so.21.1`. `readelf`/`ldd` showed that
`libLLVM.so.21.1` is needed by the lavapipe ICD, not by the selected Intel ICD.
The Intel-only control mapped `libvulkan_intel.so`, selected the same Intel
adapter, and did not map `libLLVM`.

This is evidence about loader enumeration cost, not a product policy. No
`VK_ICD_FILENAMES`, Intel-specific path, fixed device ID, or environment
mutation was committed.

## Feature builds and startup

The three release feature builds all succeeded and had native smoke success:

| feature set | binary size | smoke |
|---|---:|---|
| Wayland only | 24,408,240 bytes | `TERMSTEAD_BENCHMARK_READY_MS=95.534` |
| X11 only | 26,335,400 bytes | `TERMSTEAD_BENCHMARK_READY_MS=64.405` |
| Wayland + X11 | 26,335,112 bytes | `TERMSTEAD_BENCHMARK_READY_MS=79.257` |

The feature graphs were inspected with `cargo tree -e features`: Wayland-only
contains the Wayland backend and no `x11rb`/`x11-clipboard`; X11-only contains
the X11 backend and no `wayland-client`; dual contains both. The pinned
`xkbcommon` target declaration exposes both subfeatures in Cargo's transitive
feature display, but that does not activate the other GPUI window backend.

Five fresh Wayland empty-window startup runs measured `80.100`, `93.386`,
`86.191`, `99.295`, and `71.891 ms`; median `86.191 ms`, minimum `71.891 ms`,
maximum `99.295 ms`.

```text
Warm startup <= 200 ms: MET
Cold-ish startup <= 400 ms: NOT MEASURED
```

The clean-build gate also verified that GPUI's private xkbcommon workaround
does not require a manual symlink or system modification.

## Acceptance status outside this mitigation

These items were not upgraded by the frame-loop result:

```text
Wayland external clipboard read: DEFERRED
Wayland clipboard write: previously bounded native smoke only
X11 clipboard: previously PASS on tested path
primary selection: NOT TESTED
physical keyboard: NOT TESTED
physical mouse: NOT TESTED
real external IME: NOT TESTED
Kitty protocol from physical GPUI events: NOT TESTED
occlusion/minimize/fullscreen/expose compositor matrix: NOT TESTED
GNOME lock/unlock and display sleep/wake: NOT TESTED
compositor-pixel screenshot/golden validation: NOT TESTED
emoji color-pixel quality: NOT TESTED
Powerline/Nerd Font: NOT TESTED — REQUIRED FONT UNAVAILABLE
```

The static scene's fallback instrumentation observed real fallback output and
one emoji glyph flag in the acceptance scene. That supports `emoji
shaping/fallback: PARTIAL`; it does not establish color-pixel quality or a
deterministic Termstead-controlled fallback order.

## Review issues and fixes

1. **Measurement boundary was not shared.** Lifetime counters could include
   startup work while `/proc` CPU was measured post-warm-up. The benchmark now
   snapshots counters at the explicit measurement marker, and GPUI metrics
   use the same delayed boundary. Regression evidence: five independent
   thirty-second runs with raw ticks and post-window counters.
2. **Rapid-resize scenario was mislabelled.** The metric line used the normal
   full-terminal label even when the hidden resize workload was active. The
   scenario naming and harness output now identify `real-terminal-rapid-resize`.
   Regression evidence: the bounded 100-resize run and final-bounds marker.
3. **Callback and close lifecycle needed explicit hardening.** The review
   added callback identity checks, duplicate-arm prevention, a terminal close
   state, and deterministic pure state tests. Regression evidence: seven
   frame-state tests and six clean close-stress runs.
4. **Vendored upstream drift.** The copied Metal shader had whitespace-only
   drift from the registry package. It was restored byte-for-byte; no shader
   behavior changed.

No Vulkan, clipboard, renderer architecture, or product UI mitigation was
implemented.

## Tests and validation

The review added four pure state tests to the original three, for seven
vendored frame-loop tests total. The isolated vendored-package run passed:

```text
7 passed, 0 failed, 0 ignored, 66 filtered
```

The Termstead workspace baseline remained `106 passed, 0 failed, 0 ignored`
in the full workspace test run. The final validation report records any
transient test-harness failures separately from product failures; a temporary
`/tmp` linker SIGBUS was caused by tmpfs space and was eliminated by rerunning
the isolated test with its target directory on the home filesystem.

## Gate summary

| target | result | evidence |
|---|---|---|
| full-path idle CPU `<= 0.5%` | **MET** | five-run combined median `0.099%`, maximum `0.167%` |
| combined RSS `<= 60 MiB` | **MISSED** | five-run median `91,708 KiB` |
| warm startup `<= 200 ms` | **MET** | five-run median `86.191 ms` |
| cold-ish startup `<= 400 ms` | **NOT MEASURED** | no cold-cache protocol was run |
| idle row reshaping/rebuilding | **PASS for measured cases** | zero idle row rebuilds; cursor-only zero rebuilds |
| demand-driven frame lifecycle | **PASS for measured cases** | no idle retry/reschedule stream; parked wake tests pass |

The frame-loop HOLD item is closed for the measured Wayland cases. The
overall product HOLD remains until the separate memory interpretation/policy,
Wayland clipboard boundary, physical input, compositor-state, and pixel
acceptance work is resolved according to the existing gates.

## Recommended next task

Do not start it as part of this review. The next bounded task is:

```text
Design and approve the portable Vulkan loader/device policy, retaining the
RSS target and user-environment precedence, before any implementation.
```
